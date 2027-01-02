//! Creating a site (BG4 part a), and managing its domains (BG44, BG4j).
//!
//! [`create_site`], called from both `trovato site create` (the CLI) and the
//! network admin screen (`routes::admin_network`), is the one code path that inserts the
//! `tenant` row, its `tenant_domain` row(s), the `user_tenant` row for
//! the owner, the site's seeded roles with the owner holding `owner`
//! (`services::site_roles`), and bumps `CacheKind::TenantDomains` so a host-mode server
//! serves the new site at once, with no restart. [`add_domain`],
//! [`remove_domain`] and [`set_primary_domain`] change a site's domains the
//! same way, and [`list_sites`] is what the network admin screen lists.

use anyhow::{Context, Result};
use sqlx::PgPool;
use uuid::Uuid;

use crate::models::tenant::{
    DEFAULT_TENANT_ID, RESERVED_LABELS, Tenant, TenantDomain, is_reserved_domain, normalize_host,
};

/// A site just created: enough for a caller to report it or link to it.
#[derive(Debug, Clone)]
pub struct CreatedSite {
    /// The site's tenant row.
    pub tenant: Tenant,
    /// Its primary domain, `{machine_name}.{base_domain}`, when a base
    /// domain is configured.
    pub primary_domain: Option<String>,
    /// The site's owner: an account of the site.
    pub owner_id: Uuid,
}

/// Why a request to create a site or change its domains was refused: what
/// the caller asked for, not a failure of the database. The admin screen
/// shows each beside the field it is about; the CLI prints the message.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    /// The machine name is not a lowercase slug.
    #[error("machine_name must be lowercase letters, digits, `-` or `_` (got {0:?})")]
    MachineNameInvalid(String),
    /// The machine name names a hostname label and holds a `_`.
    #[error("machine_name {0:?} names the site's hostname and may not contain `_` (use `-`)")]
    MachineNameUnderscore(String),
    /// The machine name is a label the network keeps for itself.
    #[error("{0} is reserved and cannot name a site")]
    MachineNameReserved(String),
    /// Another site already has this machine name.
    #[error("a site named {0} already exists")]
    MachineNameTaken(String),
    /// The site's address would be the network host.
    #[error("{0} is the main site's host name and cannot be a hosted site's domain")]
    NetworkHost(String),
    /// Not a hostname at all.
    #[error("{0} is not a valid hostname")]
    HostnameInvalid(String),
    /// A reserved name, asked for as a new site's custom domain
    /// ([`is_reserved_domain`]).
    #[error("{0} cannot be used as a custom domain")]
    CustomDomainReserved(String),
    /// A reserved name, asked for as another domain of a site (`may_take`).
    #[error("{hostname} cannot be a domain of {site}")]
    HostnameReserved {
        /// The hostname asked for, normalised.
        hostname: String,
        /// The site's machine name.
        site: String,
    },
    /// Another site, or this one, already answers on it.
    #[error("{hostname} is already a domain of {holder}")]
    HostnameTaken {
        /// The hostname asked for, normalised.
        hostname: String,
        /// The machine name of the site that holds it.
        holder: String,
    },
    /// The hostname is not one of this site's domains.
    #[error("{hostname} is not a domain of {site}")]
    NotADomainOfSite {
        /// The hostname asked for, normalised.
        hostname: String,
        /// The site's machine name.
        site: String,
    },
    /// The primary domain is the site's address; another must be made
    /// primary before it is removed.
    #[error("{0} is the site's primary domain: make another domain primary first")]
    PrimaryDomain(String),
    /// No site has this machine name.
    #[error("no site with machine name '{0}'")]
    NoSuchSite(String),
    /// No account has this id.
    #[error("no such user: {0}")]
    NoSuchUser(Uuid),
    /// The owner's username or address is not one an account may have.
    #[error("owner {0}")]
    OwnerInvalid(String),
}

/// Create a site: a tenant, its domain row(s), and the owner's membership.
///
/// The owner is an account of the site. When `owner_user_id` names a plain
/// network account that nothing references (no administrator flag, no
/// network role, no item, revision, comment, file or configuration revision
/// of its own on the network), the site adopts it: the account keeps its id,
/// name, address and password and belongs to the site from then on. Any other
/// account (an operator, one the network or another site still references)
/// stays where it is, and the site gets an account of its own, a copy with a
/// new id, the same name, display name and address, and no password.
///
/// `machine_name` must be a lowercase ASCII slug (letters, digits, `-`, `_`),
/// matching the constraint every other machine-name field in the kernel
/// already enforces. When `base_domain` is configured, the site's primary
/// domain is `{machine_name}.{base_domain}`; `custom_domain`, if given, is
/// added as a second, non-primary row after the same reserved-host check the
/// admin screen and the CLI both call through here for.
pub async fn create_site(
    pool: &PgPool,
    name: &str,
    machine_name: &str,
    owner_user_id: Uuid,
    base_domain: Option<&str>,
    network_host: Option<&str>,
    custom_domain: Option<&str>,
) -> Result<CreatedSite> {
    create_site_inner(
        pool,
        None,
        name,
        machine_name,
        Owner::Adopt(owner_user_id),
        base_domain,
        network_host,
        custom_domain,
    )
    .await
}

/// [`create_site`], with the tenant id `id` when one is given, a random one
/// otherwise: `trovato generate --demo` writes the same ids on every run.
#[allow(clippy::too_many_arguments)] // create_site's arguments plus the id
pub async fn create_site_with_id(
    pool: &PgPool,
    id: Option<Uuid>,
    name: &str,
    machine_name: &str,
    owner_user_id: Uuid,
    base_domain: Option<&str>,
    network_host: Option<&str>,
    custom_domain: Option<&str>,
) -> Result<CreatedSite> {
    create_site_inner(
        pool,
        id,
        name,
        machine_name,
        Owner::Existing(owner_user_id),
        base_domain,
        network_host,
        custom_domain,
    )
    .await
}

/// [`create_site`] for an owner who has no account yet: the site is created
/// with a new account `owner_name` (address `owner_mail`, which may be
/// empty) of its own, holding no password; `trovato user reset-password
/// --site` sets one. The account belongs to the new site and to no other
/// tenant.
#[allow(clippy::too_many_arguments)] // create_site's arguments, the owner by name
pub async fn create_site_with_new_owner(
    pool: &PgPool,
    name: &str,
    machine_name: &str,
    owner_name: &str,
    owner_mail: &str,
    base_domain: Option<&str>,
    network_host: Option<&str>,
    custom_domain: Option<&str>,
) -> Result<CreatedSite> {
    create_site_inner(
        pool,
        None,
        name,
        machine_name,
        Owner::New {
            name: owner_name.trim().to_string(),
            mail: owner_mail.trim().to_string(),
        },
        base_domain,
        network_host,
        custom_domain,
    )
    .await
}

/// Move the free network account `source` to the site `tenant`: whether it
/// was free. Free is a default tenant account with no administrator role, no
/// network role and no row of the network's it authored or owns; the
/// seeded network membership goes with the move.
async fn adopt_account(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    source: Uuid,
    tenant: Uuid,
) -> Result<bool> {
    use crate::models::tenant::DEFAULT_TENANT_ID;
    // The whole account first, holding nothing of it: whoever holds a reference
    // to it may change it before they are done, and would wait for the update
    // below while it waits for them (`users_site_change_waits`).
    super::user_erasure::hold_whole(tx, source)
        .await
        .context("failed to hold the owner's account")?;
    // Its profile's address does not go along, so what led there on the site it leaves
    // would lead nowhere.
    let links = crate::content::profile_kind::LinksTo::read(tx, source).await?;
    crate::content::profile_kind::hold_language(tx, source).await?;
    let moved = sqlx::query(
        "UPDATE users SET tenant_id = $2 \
         WHERE id = $1 AND tenant_id = $3 AND service_kind IS NULL \
           AND NOT EXISTS (SELECT 1 FROM user_roles WHERE user_id = $1) \
           AND NOT EXISTS (SELECT 1 FROM item WHERE author_id = $1 AND kind <> 4) \
           AND NOT EXISTS (SELECT 1 FROM item_revision r WHERE r.author_id = $1 \
             AND NOT EXISTS (SELECT 1 FROM item p \
                             WHERE p.id = r.item_id AND p.author_id = $1 AND p.kind = 4)) \
           AND NOT EXISTS (SELECT 1 FROM file_managed WHERE owner_id = $1) \
           AND NOT EXISTS (SELECT 1 FROM config_revision WHERE author_id = $1) \
           AND NOT EXISTS (SELECT 1 FROM user_tenant WHERE user_id = $1 AND tenant_id <> $3)",
    )
    .bind(source)
    .bind(tenant)
    .bind(DEFAULT_TENANT_ID)
    .execute(&mut **tx)
    .await
    .context("failed to adopt the owner's account")?
    .rows_affected()
        > 0;
    if moved {
        links.delete(tx).await?;
        sqlx::query("DELETE FROM user_tenant WHERE user_id = $1 AND tenant_id = $2")
            .bind(source)
            .bind(DEFAULT_TENANT_ID)
            .execute(&mut **tx)
            .await
            .context("failed to end the owner's network membership")?;
    }
    Ok(moved)
}

/// The id of the account a site holds for the network account `source`:
/// the same on every run, and different for every site, so a site created
/// again with the same id holds the same account. `trovato generate --demo`
/// writes the other people of a site under it.
pub fn site_account_id(site: Uuid, source: Uuid) -> Uuid {
    Uuid::new_v5(&site, source.as_bytes())
}

/// Who owns a site being created.
enum Owner {
    /// An account that exists. It belongs to another tenant than the new
    /// site, so the site gets an account of its own with the same name,
    /// display name and address, no password, and that is its owner.
    Existing(Uuid),
    /// An account that exists: adopted by the site when it is free (see
    /// [`create_site`]), copied as [`Owner::Existing`] otherwise.
    Adopt(Uuid),
    /// An account the site is created with.
    New { name: String, mail: String },
}

#[allow(clippy::too_many_arguments)] // create_site's arguments plus the id
async fn create_site_inner(
    pool: &PgPool,
    id: Option<Uuid>,
    name: &str,
    machine_name: &str,
    owner: Owner,
    base_domain: Option<&str>,
    network_host: Option<&str>,
    custom_domain: Option<&str>,
) -> Result<CreatedSite> {
    check_machine_name(machine_name, base_domain)?;
    let primary_domain = base_domain.map(|base| format!("{machine_name}.{base}"));
    if let (Some(primary), Some(network_host)) = (&primary_domain, network_host)
        && primary == network_host
    {
        return Err(Refusal::NetworkHost(primary.clone()).into());
    }

    let custom_domain = custom_domain
        .map(|d| check_custom_domain(d, base_domain, network_host))
        .transpose()?;

    if Tenant::find_by_machine_name(pool, machine_name)
        .await?
        .is_some()
    {
        return Err(Refusal::MachineNameTaken(machine_name.to_string()).into());
    }
    if let Some(hostname) = &custom_domain {
        refuse_taken(pool, hostname).await?;
    }
    // The owner's name, address and display name for the site's own account.
    // The anonymous account (the nil id) has a row but is nobody: it cannot
    // sign in, so it can own nothing.
    let (owner_name, owner_mail, owner_display) = match &owner {
        Owner::Existing(id) | Owner::Adopt(id) => {
            let row: Option<(String, String, String)> = if id.is_nil() {
                None
            } else {
                sqlx::query_as("SELECT name, mail, display_name FROM users WHERE id = $1")
                    .bind(id)
                    .fetch_optional(pool)
                    .await?
            };
            row.ok_or(Refusal::NoSuchUser(*id))?
        }
        Owner::New { name, mail } => {
            if name.is_empty() {
                return Err(Refusal::NoSuchUser(Uuid::nil()).into());
            }
            if let Err(why) = crate::routes::helpers::validate_username(name) {
                return Err(Refusal::OwnerInvalid(why.to_string()).into());
            }
            if name.eq_ignore_ascii_case("anonymous") {
                return Err(Refusal::OwnerInvalid("name anonymous is reserved".into()).into());
            }
            if !mail.is_empty() && (!mail.contains('@') || mail.chars().any(char::is_whitespace)) {
                return Err(Refusal::OwnerInvalid("address is not valid".into()).into());
            }
            (name.clone(), mail.clone(), String::new())
        }
    };

    let mut tx = pool.begin().await?;

    // The site's `system` and `author` roles are granted `create {type}
    // content` for each network type below. Hold the types until this commits,
    // so one deleted meanwhile waits and takes those grants with it. The rows
    // cover the types there are now; the first lock, which `ItemType::delete`
    // takes alone, covers one made after this and deleted before it commits.
    // The locks come in the order they do there, so the two never deadlock.
    for lock in [
        "SELECT pg_advisory_xact_lock_shared(96, 2)",
        "SELECT pg_advisory_xact_lock_shared(96, 1)",
        "SELECT 1 FROM item_type ORDER BY type FOR KEY SHARE",
    ] {
        sqlx::query(lock)
            .execute(&mut *tx)
            .await
            .context("failed to lock the item types")?;
    }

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
    .await;
    // The check above passed, but another create of the same name may have
    // committed since: the unique index decides, and says so as a refusal.
    let tenant = match tenant {
        Ok(tenant) => tenant,
        Err(e) if is_unique_violation(&e) => {
            return Err(Refusal::MachineNameTaken(machine_name.to_string()).into());
        }
        Err(e) => return Err(anyhow::Error::new(e).context("failed to create tenant")),
    };

    if let Some(hostname) = &primary_domain {
        let inserted = sqlx::query(
            r#"
            INSERT INTO tenant_domain (id, tenant_id, hostname, is_primary, created)
            VALUES (gen_random_uuid(), $1, $2, TRUE, EXTRACT(EPOCH FROM NOW())::BIGINT)
            "#,
        )
        .bind(tenant.id)
        .bind(hostname)
        .execute(&mut *tx)
        .await;
        if let Err(e) = inserted {
            drop(tx);
            return Err(domain_insert_failed(pool, hostname, e).await);
        }
    }
    if let Some(hostname) = &custom_domain {
        let inserted = sqlx::query(
            r#"
            INSERT INTO tenant_domain (id, tenant_id, hostname, is_primary, created)
            VALUES (gen_random_uuid(), $1, $2, FALSE, EXTRACT(EPOCH FROM NOW())::BIGINT)
            "#,
        )
        .bind(tenant.id)
        .bind(hostname)
        .execute(&mut *tx)
        .await;
        if let Err(e) = inserted {
            drop(tx);
            return Err(domain_insert_failed(pool, hostname, e).await);
        }
    }

    // The owner is an account of the site: made here, never a network one.
    let adopted = match &owner {
        Owner::Adopt(source) => adopt_account(&mut tx, *source, tenant.id).await?,
        _ => false,
    };
    let owner_user_id = match &owner {
        Owner::Adopt(source) if adopted => *source,
        Owner::Existing(source) | Owner::Adopt(source) => site_account_id(tenant.id, *source),
        Owner::New { .. } => Uuid::now_v7(),
    };
    if !adopted {
        sqlx::query(
            "INSERT INTO users (id, name, pass, mail, display_name, tenant_id) \
             VALUES ($1, $2, '', $3, $4, $5)",
        )
        .bind(owner_user_id)
        .bind(&owner_name)
        .bind(&owner_mail)
        .bind(&owner_display)
        .bind(tenant.id)
        .execute(&mut *tx)
        .await
        .context("failed to create the owner's account")?;
        crate::content::profile_kind::create_in(&mut tx, &[owner_user_id]).await?;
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

    // The site's own owner, author and moderator roles, the owner holding
    // the first (hosted tenancy part 8).
    crate::services::site_roles::seed_site_in(&mut tx, tenant.id, owner_user_id).await?;
    // Its own copy of each of the network's ordinary roles, assigned to
    // nobody, of the main site's item types and group types and of its three
    // standard categories, each recording where it came from (hosted tenancy part S4).
    crate::services::site_templates::copy_into_new_site_in(&mut tx, tenant.id).await?;

    // The main menu a visitor finds there, for its owner to edit (BG79).
    crate::services::site_menu::seed_in(&mut tx, tenant.id).await?;
    // The other standard menus, empty until the owner adds a link (BG100).
    crate::services::standard_menus::place_on_new_site(&mut tx, tenant.id).await?;

    tx.commit().await?;

    crate::menu::invalidate_config_menus();
    use crate::cache::generation::CacheKind;
    // Its copies of the main site's templates.
    for kind in [
        CacheKind::ContentTypes,
        CacheKind::GroupTypes,
        CacheKind::Lenses,
        CacheKind::Gather,
    ] {
        crate::cache::generation::bump_tenant(kind, tenant.id);
    }
    crate::cache::generation::bump(CacheKind::TenantDomains);
    if adopted {
        // Kept with the site they were on.
        crate::cache::generation::bump_all(&[CacheKind::Users, CacheKind::Items]);
        crate::edge_cache::purge([crate::edge_cache::tags::ITEMS]);
    }

    Ok(CreatedSite {
        tenant,
        primary_domain,
        owner_id: owner_user_id,
    })
}

/// Add `hostname` to the existing site `machine_name` as a further,
/// non-primary domain, live without a restart, and return it normalised.
///
/// Refused when the name is reserved (`may_take`) or already routed,
/// naming the site that holds it.
pub async fn add_domain(
    pool: &PgPool,
    machine_name: &str,
    hostname: &str,
    base_domain: Option<&str>,
    network_host: Option<&str>,
) -> Result<String> {
    let hostname =
        normalize_host(hostname).ok_or_else(|| Refusal::HostnameInvalid(hostname.to_string()))?;
    let tenant = tenant_named(pool, machine_name).await?;
    if !may_take(&hostname, tenant.id, base_domain, network_host) {
        return Err(Refusal::HostnameReserved {
            hostname,
            site: machine_name.to_string(),
        }
        .into());
    }
    refuse_taken(pool, &hostname).await?;
    let inserted = sqlx::query(
        "INSERT INTO tenant_domain (id, tenant_id, hostname, is_primary, created) \
         VALUES (gen_random_uuid(), $1, $2, FALSE, EXTRACT(EPOCH FROM NOW())::BIGINT)",
    )
    .bind(tenant.id)
    .bind(&hostname)
    .execute(pool)
    .await;
    if let Err(e) = inserted {
        return Err(domain_insert_failed(pool, &hostname, e).await);
    }
    crate::cache::generation::bump(crate::cache::generation::CacheKind::TenantDomains);
    Ok(hostname)
}

/// Remove `hostname` from the site `machine_name`, live without a restart:
/// the host answers the unknown host's `404` once every server has reloaded
/// its domain directory. The site's primary domain is refused
/// ([`Refusal::PrimaryDomain`]): it is the site's address, so another domain
/// is made primary ([`set_primary_domain`]) first. Returns the hostname
/// removed, normalised.
///
/// Read and deleted under the same lock on the site's row that
/// [`set_primary_domain`] takes, so the two never interleave: a domain being
/// made primary is not removed between its check and its update, and a
/// removal that finds its domain gone or made primary meanwhile is refused,
/// never reported as done.
pub async fn remove_domain(pool: &PgPool, machine_name: &str, hostname: &str) -> Result<String> {
    let tenant = tenant_named(pool, machine_name).await?;
    let hostname = normalize_host(hostname).unwrap_or_else(|| hostname.trim().to_lowercase());
    let mut tx = pool.begin().await?;
    lock_site(&mut tx, tenant.id).await?;
    let is_primary: Option<bool> = sqlx::query_scalar(
        "SELECT is_primary FROM tenant_domain WHERE tenant_id = $1 AND hostname = $2",
    )
    .bind(tenant.id)
    .bind(&hostname)
    .fetch_optional(&mut *tx)
    .await
    .context("failed to read the site's domain")?;
    match is_primary {
        None => {
            return Err(Refusal::NotADomainOfSite {
                hostname,
                site: machine_name.to_string(),
            }
            .into());
        }
        Some(true) => return Err(Refusal::PrimaryDomain(hostname).into()),
        Some(false) => {}
    }
    let removed = sqlx::query(
        "DELETE FROM tenant_domain WHERE tenant_id = $1 AND hostname = $2 AND NOT is_primary",
    )
    .bind(tenant.id)
    .bind(&hostname)
    .execute(&mut *tx)
    .await
    .with_context(|| format!("failed to remove {hostname}"))?
    .rows_affected();
    if removed != 1 {
        anyhow::bail!("{hostname} was not removed: {removed} rows matched under the site's lock");
    }
    tx.commit()
        .await
        .with_context(|| format!("failed to remove {hostname}"))?;
    crate::cache::generation::bump(crate::cache::generation::CacheKind::TenantDomains);
    Ok(hostname)
}

/// Lock the site `tenant`'s row until `tx` ends: every change to which of
/// its domains exist and which is primary takes this lock first.
async fn lock_site(tx: &mut sqlx::PgConnection, tenant: Uuid) -> Result<()> {
    sqlx::query("SELECT id FROM tenant WHERE id = $1 FOR UPDATE")
        .bind(tenant)
        .execute(&mut *tx)
        .await
        .context("failed to lock the site")?;
    Ok(())
}

/// Whether `e` is a unique constraint violation.
fn is_unique_violation(e: &sqlx::Error) -> bool {
    e.as_database_error()
        .and_then(|db| db.code())
        .is_some_and(|code| code == "23505")
}

/// The error for a failed insert of `hostname` as a domain: when another
/// site took it after the check that it was free, the refusal naming that
/// site, as the check would have given; otherwise the failure itself.
async fn domain_insert_failed(pool: &PgPool, hostname: &str, e: sqlx::Error) -> anyhow::Error {
    if is_unique_violation(&e) {
        return match refuse_taken(pool, hostname).await {
            Err(refusal) => refusal,
            Ok(()) => Refusal::HostnameTaken {
                hostname: hostname.to_string(),
                holder: "another site".to_string(),
            }
            .into(),
        };
    }
    anyhow::Error::new(e).context(format!("failed to add the domain {hostname}"))
}

/// Make `hostname`, already one of the site `machine_name`'s domains, its
/// primary domain: the address its own absolute links name. The old primary
/// stays a domain of the site. Cleared and set in one transaction, under a
/// lock on the site's row, so the site never has two primaries
/// (`uq_tenant_domain_primary`) and two changes at once do not collide.
/// Live without a restart. Returns whether anything changed.
pub async fn set_primary_domain(pool: &PgPool, machine_name: &str, hostname: &str) -> Result<bool> {
    let tenant = tenant_named(pool, machine_name).await?;
    let hostname = normalize_host(hostname).unwrap_or_else(|| hostname.trim().to_lowercase());
    let mut tx = pool.begin().await?;
    lock_site(&mut tx, tenant.id).await?;
    let is_primary: Option<bool> = sqlx::query_scalar(
        "SELECT is_primary FROM tenant_domain WHERE tenant_id = $1 AND hostname = $2",
    )
    .bind(tenant.id)
    .bind(&hostname)
    .fetch_optional(&mut *tx)
    .await
    .context("failed to read the site's domain")?;
    match is_primary {
        None => {
            return Err(Refusal::NotADomainOfSite {
                hostname,
                site: machine_name.to_string(),
            }
            .into());
        }
        Some(true) => return Ok(false),
        Some(false) => {}
    }
    sqlx::query("UPDATE tenant_domain SET is_primary = FALSE WHERE tenant_id = $1 AND is_primary")
        .bind(tenant.id)
        .execute(&mut *tx)
        .await
        .context("failed to clear the site's primary domain")?;
    let promoted = sqlx::query(
        "UPDATE tenant_domain SET is_primary = TRUE WHERE tenant_id = $1 AND hostname = $2",
    )
    .bind(tenant.id)
    .bind(&hostname)
    .execute(&mut *tx)
    .await
    .context("failed to set the site's primary domain")?
    .rows_affected();
    if promoted != 1 {
        // Rolled back with `tx`: the old primary stays primary.
        anyhow::bail!(
            "{hostname} was not made primary: {promoted} rows matched under the site's lock"
        );
    }
    tx.commit()
        .await
        .context("failed to set the site's primary domain")?;
    crate::cache::generation::bump(crate::cache::generation::CacheKind::TenantDomains);
    Ok(true)
}

/// One site as the network admin screen lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiteSummary {
    /// The site's id.
    pub id: Uuid,
    /// Its display name.
    pub name: String,
    /// Its machine name.
    pub machine_name: String,
    /// Whether it is enabled (`tenant.status`); a disabled site answers
    /// `503` to everyone but its members.
    pub enabled: bool,
    /// Its domains, the primary one first, then oldest first.
    pub domains: Vec<SiteDomain>,
    /// How many active members it has.
    pub members: i64,
}

impl SiteSummary {
    /// The site's primary domain, if it has one.
    pub fn primary_domain(&self) -> Option<&str> {
        self.domains
            .iter()
            .find(|d| d.is_primary)
            .map(|d| d.hostname.as_str())
    }
}

/// One domain of a site.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiteDomain {
    /// The hostname, normalised.
    pub hostname: String,
    /// Whether it is the site's primary domain.
    pub is_primary: bool,
}

/// Every site of the network (every tenant but the default one, which is
/// the network itself), by machine name, with its domains and member count.
pub async fn list_sites(pool: &PgPool) -> Result<Vec<SiteSummary>> {
    let sites = sqlx::query_as::<_, (Uuid, String, String, bool, i64)>(
        "SELECT t.id, t.name, t.machine_name, t.status, \
                (SELECT COUNT(*) FROM user_tenant ut JOIN users u ON u.id = ut.user_id \
                  WHERE ut.tenant_id = t.id AND ut.is_active AND u.service_kind IS NULL) \
         FROM tenant t WHERE t.id <> $1 ORDER BY t.machine_name",
    )
    .bind(DEFAULT_TENANT_ID)
    .fetch_all(pool)
    .await
    .context("failed to list the sites")?;
    let domains = sqlx::query_as::<_, (Uuid, String, bool)>(
        "SELECT tenant_id, hostname, is_primary FROM tenant_domain WHERE tenant_id <> $1 \
         ORDER BY is_primary DESC, created, hostname",
    )
    .bind(DEFAULT_TENANT_ID)
    .fetch_all(pool)
    .await
    .context("failed to list the sites' domains")?;
    let mut by_site: std::collections::HashMap<Uuid, Vec<SiteDomain>> =
        std::collections::HashMap::new();
    for (tenant, hostname, is_primary) in domains {
        by_site.entry(tenant).or_default().push(SiteDomain {
            hostname,
            is_primary,
        });
    }
    Ok(sites
        .into_iter()
        .map(|(id, name, machine_name, enabled, members)| SiteSummary {
            domains: by_site.remove(&id).unwrap_or_default(),
            id,
            name,
            machine_name,
            enabled,
            members,
        })
        .collect())
}

/// The domains of the site `tenant`, the primary one first, then oldest
/// first.
pub async fn domains_of(pool: &PgPool, tenant: Uuid) -> Result<Vec<SiteDomain>> {
    let rows = sqlx::query_as::<_, (String, bool)>(
        "SELECT hostname, is_primary FROM tenant_domain WHERE tenant_id = $1 \
         ORDER BY is_primary DESC, created, hostname",
    )
    .bind(tenant)
    .fetch_all(pool)
    .await
    .context("failed to list the site's domains")?;
    Ok(rows
        .into_iter()
        .map(|(hostname, is_primary)| SiteDomain {
            hostname,
            is_primary,
        })
        .collect())
}

/// The tenant `machine_name` names, or [`Refusal::NoSuchSite`].
async fn tenant_named(pool: &PgPool, machine_name: &str) -> Result<Tenant> {
    Tenant::find_by_machine_name(pool, machine_name)
        .await?
        .ok_or_else(|| Refusal::NoSuchSite(machine_name.to_string()).into())
}

/// Refuse `hostname` when a site already answers on it, naming the site.
async fn refuse_taken(pool: &PgPool, hostname: &str) -> Result<()> {
    if let Some(taken) = TenantDomain::find_by_hostname(pool, hostname).await? {
        let holder = Tenant::find_by_id(pool, taken.tenant_id)
            .await?
            .map_or_else(|| taken.tenant_id.to_string(), |t| t.machine_name);
        return Err(Refusal::HostnameTaken {
            hostname: hostname.to_string(),
            holder,
        }
        .into());
    }
    Ok(())
}

/// Check a new site's machine name: a lowercase slug of letters, digits, `-` and `_`,
/// without `_` when it names a hostname under `base_domain`, and not a
/// reserved label.
pub fn check_machine_name(machine_name: &str, base_domain: Option<&str>) -> Result<(), Refusal> {
    if !is_valid_machine_name(machine_name) {
        return Err(Refusal::MachineNameInvalid(machine_name.to_string()));
    }
    // The primary hostname is `{machine_name}.{base_domain}`, and `_` is not
    // allowed in a public DNS label (a certificate authority refuses it).
    if base_domain.is_some() && machine_name.contains('_') {
        return Err(Refusal::MachineNameUnderscore(machine_name.to_string()));
    }
    if RESERVED_LABELS.contains(&machine_name) {
        return Err(Refusal::MachineNameReserved(machine_name.to_string()));
    }
    Ok(())
}

/// Check a new site's custom domain and return it normalised: a hostname,
/// and not a reserved one ([`is_reserved_domain`]).
pub fn check_custom_domain(
    domain: &str,
    base_domain: Option<&str>,
    network_host: Option<&str>,
) -> Result<String, Refusal> {
    let normalized =
        normalize_host(domain).ok_or_else(|| Refusal::HostnameInvalid(domain.to_string()))?;
    if is_reserved_domain(&normalized, base_domain, network_host) {
        return Err(Refusal::CustomDomainReserved(normalized));
    }
    Ok(normalized)
}

/// Whether the site `tenant` may take `hostname`: never a reserved name
/// ([`is_reserved_domain`]), except that the default site, the network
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
        for ok in ["jibnotes", "my-blog", "site_2"] {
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
    fn a_new_sites_name_and_custom_domain_are_checked_with_a_reason() {
        let base = Some("trovato.blog");
        assert_eq!(check_machine_name("my-blog", base), Ok(()));
        assert_eq!(check_machine_name("site_2", None), Ok(()));
        assert_eq!(
            check_machine_name("My Site", base),
            Err(Refusal::MachineNameInvalid("My Site".to_string()))
        );
        assert_eq!(
            check_machine_name("site_2", base),
            Err(Refusal::MachineNameUnderscore("site_2".to_string()))
        );
        assert_eq!(
            check_machine_name("www", base),
            Err(Refusal::MachineNameReserved("www".to_string()))
        );
        assert_eq!(
            check_custom_domain("Site.Example.ORG.", base, Some("trovato.site")),
            Ok("site.example.org".to_string())
        );
        for reserved in ["a.trovato.blog", "trovato.site", "localhost"] {
            assert_eq!(
                check_custom_domain(reserved, base, Some("trovato.site")),
                Err(Refusal::CustomDomainReserved(reserved.to_string())),
                "{reserved}"
            );
        }
        assert_eq!(
            check_custom_domain("10.0.0.1", base, None),
            Err(Refusal::HostnameInvalid("10.0.0.1".to_string()))
        );
    }

    #[test]
    fn a_site_lists_its_primary_domain() {
        let site = SiteSummary {
            id: Uuid::nil(),
            name: "B".to_string(),
            machine_name: "b".to_string(),
            enabled: true,
            domains: vec![
                SiteDomain {
                    hostname: "b.example.org".to_string(),
                    is_primary: false,
                },
                SiteDomain {
                    hostname: "b.trovato.blog".to_string(),
                    is_primary: true,
                },
            ],
            members: 1,
        };
        assert_eq!(site.primary_domain(), Some("b.trovato.blog"));
    }

    #[test]
    fn only_the_default_site_may_take_the_base_domain_apex() {
        let site = Uuid::now_v7();
        for (hostname, tenant, base, allowed) in [
            ("trovato.blog", DEFAULT_TENANT_ID, "trovato.blog", true),
            ("trovato.blog", site, "trovato.blog", false),
            ("trovato.site", DEFAULT_TENANT_ID, "trovato.blog", false),
            ("a.trovato.blog", DEFAULT_TENANT_ID, "trovato.blog", false),
            ("site.example.org", site, "trovato.blog", true),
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
