//! Site roles, membership and disabling a site (hosted tenancy part 8).
//!
//! A site role is an ordinary Trovato role (`roles`, `role_permissions`)
//! that belongs to one site (`roles.tenant_id`), assigned to that site's
//! members on that site only (`user_tenant_role`). A user's effective roles
//! on a request are their network wide roles plus what they are assigned on
//! the request's site ([`crate::permissions::PermissionService`] reads
//! both), so every permission check, group role mapping and `bypass group
//! access` read them with no change of their own. See
//! `docs/design/hosted-tenancy.md`, "Roles".
//!
//! Every site starts with [`OWNER`], [`AUTHOR`] and [`MODERATOR`] (seeded by
//! [`crate::services::tenant_service::create_site`]) and may add its own
//! with [`add_role`]. It also starts with its own [`ANONYMOUS`] and
//! [`AUTHENTICATED`] roles, which nobody is assigned: on the site's own host
//! a visitor who is not signed in holds the first and every signed in
//! account the second, in place of the network's roles of those names
//! (BG52b). The database seeds them whenever a site is inserted (the
//! `site_implicit_roles` migration's trigger), holding what the network's
//! roles grant that a site role may hold, so a new site lets everyone do
//! what they could before until a grant is taken away with
//! [`remove_permissions`]. No site role holds a network only permission
//! ([`crate::models::role::is_network_only`]): refused here when granted,
//! and dropped again when read.
//!
//! These functions take a pool, not the server's state, so `trovato site`
//! calls the same ones the admin screens do. Each bumps the generations it
//! affects; a caller holding a [`crate::permissions::PermissionService`]
//! clears its own copy at once with `clear_local_tenant`.
//!
//! A site's roles are changed in two ways (BG145). The command line names a
//! site and a role by their machine names ([`add_role`],
//! [`remove_permissions`], [`delete_role`]). The site's own role screens and
//! the role tools (`tools::role_ops`) act on one role of one site by its id
//! ([`create_site_role`], [`update_site_role`], [`set_site_role_grants`],
//! [`delete_site_role`]). Both write through the same functions here, so both
//! meet the same refusals ([`RoleRefused`]) and leave the same security
//! events the network's roles do. Who may make a change is the caller's
//! question ([`crate::services::people::Authority`]).

use anyhow::{Context, Result, bail};
use sqlx::PgPool;
use uuid::Uuid;

use crate::audit::SecurityEventKind;
use crate::cache::generation::{CacheKind, bump, bump_tenant};
use crate::i18n::UiMessage;
use crate::middleware::SiteRateLimits;
use crate::models::Role;
use crate::models::role::well_known::{
    ANONYMOUS_MACHINE_NAME, ANONYMOUS_ROLE_ID, ANONYMOUS_ROLE_LABEL, AUTHENTICATED_MACHINE_NAME,
    AUTHENTICATED_ROLE_ID, AUTHENTICATED_ROLE_LABEL,
};
use crate::models::role::{ANONYMOUS_NO_FACTOR, GrantDiff, refuse_retired, site_role_may_hold};
use crate::models::tenant::{DEFAULT_TENANT_ID, Tenant};
use crate::services::audit::AuditTrail;
use crate::services::people::ADMINISTER_SITE_MEMBERS;
use crate::services::role::{grants_event_in, record_grants, record_role, role_event};

/// The site role every site's creator holds: everything on the site's
/// content, its members and its groups.
pub const OWNER: &str = "owner";
/// The site role that writes: their own content and comments on it.
pub const AUTHOR: &str = "author";
/// The site role that moderates comments.
pub const MODERATOR: &str = "moderator";
/// The site role its `system` service account acts with: what the site's
/// background work may do there. Seeded by the database with the site, edited
/// like any role, and assigned to nobody.
pub const SYSTEM: &str = "system";

/// What [`OWNER`] lists on its site. The role carries the every permission
/// setting (`roles.is_admin`), so its holders do everything on the site,
/// whatever is listed: the list is what a check that reads the stored grants,
/// or a token narrower than `full`, finds.
pub const OWNER_PERMISSIONS: &[&str] = &[
    "access content",
    "search content",
    "edit own content",
    "edit any content",
    "delete own content",
    "delete any content",
    "publish content",
    "view own unpublished content",
    "view revisions",
    "delete revisions",
    "view latest version",
    "access content overview",
    "use editorial transition create_new_draft",
    "use editorial transition publish",
    "use editorial transition archive",
    "use editorial transition archived_draft",
    "use editorial transition archived_published",
    "access administration pages",
    "administer categories",
    "create category terms",
    "edit category terms",
    "delete category terms",
    "access files",
    "access media overview",
    "create media",
    "edit own media",
    "edit any media",
    "delete own media",
    "delete any media",
    "administer media",
    "administer comments",
    "post comments",
    "edit own comments",
    "delete own comments",
    "skip comment approval",
    "administer redirects",
    "administer groups",
    "bypass group access",
    "view own site mail",
    "administer site members",
    "administer site item types",
    "administer site gathers",
    "administer site text formats",
    "administer site group types",
    "administer site plugins",
    "administer site settings",
    "administer site tiles",
    "administer site menus",
    "view site audit trail",
    "administer site stages",
    "use stages",
    "publish stages",
    "use filtered_html",
    "use page builder",
];

/// What [`AUTHOR`] holds on its site, besides `create {type} content` for each
/// network content type there is when the site is made ([`seed_site_in`]).
pub const AUTHOR_PERMISSIONS: &[&str] = &[
    "access content",
    "search content",
    "edit own content",
    "delete own content",
    "publish content",
    "view own unpublished content",
    "access content overview",
    "access files",
    "access media overview",
    "create media",
    "edit own media",
    "delete own media",
    "post comments",
    "edit own comments",
    "delete own comments",
    "use filtered_html",
    "use page builder",
];

/// What [`MODERATOR`] holds on its site.
pub const MODERATOR_PERMISSIONS: &[&str] = &[
    "access content",
    "administer comments",
    "post comments",
    "skip comment approval",
];

/// The site role a visitor who is not signed in holds on the site's own
/// host, in place of the network's `anonymous user` there.
pub const ANONYMOUS: &str = ANONYMOUS_MACHINE_NAME;
/// The site role every signed in account holds on the site's own host, in
/// place of the network's `authenticated user` there.
pub const AUTHENTICATED: &str = AUTHENTICATED_MACHINE_NAME;

/// A site's two implicit roles, each with the network role it is seeded
/// from (by the database, when the site is inserted): held by everyone the
/// network role is held by, on the site's own host, and assigned to nobody.
pub const IMPLICIT_ROLES: [(&str, Uuid); 2] = [
    (ANONYMOUS, ANONYMOUS_ROLE_ID),
    (AUTHENTICATED, AUTHENTICATED_ROLE_ID),
];

/// Whether `name` is one of a site's [`IMPLICIT_ROLES`], which nobody is
/// assigned.
pub fn is_implicit(name: &str) -> bool {
    IMPLICIT_ROLES.iter().any(|(implicit, _)| *implicit == name)
}

/// The roles every site is created with, and what each holds.
pub const SEEDED_ROLES: &[(&str, &[&str])] = &[
    (OWNER, OWNER_PERMISSIONS),
    (AUTHOR, AUTHOR_PERMISSIONS),
    (MODERATOR, MODERATOR_PERMISSIONS),
];

/// A site role's storage key in `roles.name`, which is unique network wide
/// (every plugin migration's `ON CONFLICT (name)` names that key): the role's
/// name on its site, then `@` and the site's id. The name the role is known
/// by, on its site and to group types, is `roles.machine_name`.
///
/// A site's two implicit roles keep the storage key the database seeds them
/// under (`anonymous user@<site>`), whatever their label is now, so seeding and
/// this function find the same row.
fn storage_name(tenant: Uuid, name: &str) -> String {
    format!("{}@{tenant}", implicit_label(name).unwrap_or(name))
}

/// The label a site's implicit role starts with, `None` for any other role.
fn implicit_label(machine_name: &str) -> Option<&'static str> {
    match machine_name {
        ANONYMOUS => Some(ANONYMOUS_ROLE_LABEL),
        AUTHENTICATED => Some(AUTHENTICATED_ROLE_LABEL),
        _ => None,
    }
}

/// A role name a site may use: the role's machine name, which names it for
/// good on this site (the same shape as a network role's) and so cannot hold
/// the `@` the storage key reserves. Its label starts as the same text.
fn validate_role_name(name: &str) -> Result<()> {
    if !crate::models::role::is_valid_machine_name(name) {
        bail!(
            "a site role's name is its machine name: lowercase letters, digits and \
             underscores, at most {} long",
            crate::models::role::MACHINE_NAME_MAX
        );
    }
    Ok(())
}

/// The longest a site role's label may be, in characters.
pub const LABEL_MAX: usize = 255;

/// Why a change to a site's role was refused: what the caller asked for, not
/// a failure of the database. The command line prints it, and the tools and
/// screens show it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RoleRefused {
    /// The site has no such role: also the answer for a role of the network
    /// or of another site.
    #[error("no such role")]
    NotFound,
    /// The label cannot be the role's.
    #[error("{}", english(.0))]
    Label(UiMessage),
    /// The machine name cannot be a new role's.
    #[error("{}", english(.0))]
    MachineName(UiMessage),
    /// The role may not gain or lose this permission.
    #[error("{0}")]
    Permission(String),
    /// The role is one the site keeps, or keeps as it is.
    #[error("{0}")]
    Kept(String),
}

/// `message` in the words it was written in, its values filled in.
pub(crate) fn english(message: &UiMessage) -> String {
    message.text(None, "en")
}

/// Refuse every network only permission in `permissions`.
fn refuse_network_only(tenant: Uuid, permissions: &[&str]) -> Result<()> {
    if let Some(p) = permissions.iter().find(|p| !site_role_may_hold(tenant, p)) {
        return Err(RoleRefused::Permission(format!(
            "{p:?} is a network permission and no site role may hold it"
        ))
        .into());
    }
    Ok(())
}

/// Whether the role `machine_name` holds every permission of its site and is
/// changed by nobody: the [`OWNER`] role.
pub fn holds_everything(machine_name: &str) -> bool {
    machine_name == OWNER
}

/// Whether the role `machine_name` may never be given `permission`: an
/// implicit role is held by everyone it names, so managing the site's members
/// is never its.
pub fn never_holds(machine_name: &str, permission: &str) -> bool {
    is_implicit(machine_name) && permission == ADMINISTER_SITE_MEMBERS
}

/// Refuse giving `add` to, or taking `remove` from, the site's role
/// `machine_name`, whoever asks: a network only permission, a permission
/// under the name it had before it was renamed, managing members to an
/// implicit role, a permission that decides nothing any more, and anything
/// taken from the [`OWNER`] role.
///
/// # Errors
///
/// [`RoleRefused::Permission`].
pub fn refuse_grants(
    tenant: Uuid,
    machine_name: &str,
    add: &[&str],
    remove: &[&str],
) -> Result<()> {
    refuse_network_only(tenant, add)?;
    refuse_renamed(add)?;
    for p in add {
        refuse_retired(p).map_err(|e| RoleRefused::Permission(e.to_string()))?;
    }
    if let Some(p) = add.iter().find(|p| never_holds(machine_name, p)) {
        return Err(RoleRefused::Permission(format!(
            "{p:?} cannot be given to {machine_name:?}, which everyone it names holds"
        ))
        .into());
    }
    if holds_everything(machine_name) && !remove.is_empty() {
        return Err(RoleRefused::Kept(OWNER_KEEPS_ALL.to_string()).into());
    }
    Ok(())
}

/// The site `machine_name` names. Never the default tenant: that is the
/// network itself, whose roles are the network's (`trovato user role-add`).
pub async fn find_site(pool: &PgPool, machine_name: &str) -> Result<Tenant> {
    let tenant = Tenant::find_by_machine_name(pool, machine_name)
        .await?
        .with_context(|| format!("no such site: {machine_name}"))?;
    if tenant.id == DEFAULT_TENANT_ID {
        bail!("the default tenant is the network itself; its roles are the network's");
    }
    Ok(tenant)
}

/// Refuse every permission in `permissions` named as a site permission was
/// before it was renamed, naming its current name: a grant stored under the
/// old name would be accepted and never checked.
fn refuse_renamed(permissions: &[&str]) -> Result<()> {
    for p in permissions {
        if let Some(current) = crate::models::role::renamed_site_permission(p) {
            return Err(RoleRefused::Permission(format!("{p:?} is now {current:?}")).into());
        }
    }
    Ok(())
}

/// Create `name` on `tenant` holding `permissions`, on `conn`, as one of the
/// roles a site is created with ([`SEEDED_ROLES`]): it requires a second factor
/// only when [`crate::models::role::requires_factor_by_default`] says a seeded
/// role does. Returns the role's id. Used by site creation, in its transaction.
pub async fn create_role_in(
    conn: &mut sqlx::PgConnection,
    tenant: Uuid,
    name: &str,
    permissions: &[&str],
) -> Result<Uuid> {
    // Site creation's own roles, which the site's creation stands for.
    let audit = AuditTrail::disabled();
    Ok(
        create_role_counted_in(conn, &audit, tenant, name, None, permissions, true)
            .await?
            .role
            .id,
    )
}

/// What [`add_role_counted`] did: the role, and how many of the permissions
/// it was given it did not already hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RoleGrantsAdded {
    /// The role's id.
    pub id: Uuid,
    /// Grants written; 0 when the role already held every permission given.
    pub added: u64,
}

/// What [`create_role_counted_in`] did, for the rows written once it commits.
pub(crate) struct RoleAdded {
    pub(crate) role: Role,
    /// Whether this made the role, rather than finding it.
    pub(crate) created: bool,
    pub(crate) diff: GrantDiff,
}

/// A role of the site as a write on it reads it, its label as
/// [`Role::name`].
const ROLE_COLUMNS: &str = "id, machine_name, COALESCE(local_name, machine_name) AS name, \
     created, is_admin, requires_second_factor, second_factor_by_default, tenant_id";

/// [`create_role_in`], counting the grants it wrote. A role it makes is
/// labelled `label`, or its name when that is `None`; a role the site has
/// already keeps its label. Every site role is inserted through here. A role
/// it makes requires a second factor as a new role does by default, or as a
/// role the site is `seeded` with does ([`insert_role_in`]).
pub(crate) async fn create_role_counted_in(
    conn: &mut sqlx::PgConnection,
    audit: &AuditTrail,
    tenant: Uuid,
    name: &str,
    label: Option<&str>,
    permissions: &[&str],
    seeded: bool,
) -> Result<RoleAdded> {
    validate_role_name(name)?;
    refuse_grants(tenant, name, permissions, &[])?;
    // A role of the site with this machine name is the role meant, whatever
    // its storage key is (a migrated site role keeps the key it was created
    // under): its permissions are added to rather than a second one made.
    let (role, created) = match role_by_name_in(conn, tenant, name).await? {
        Some(role) => (role, false),
        None => {
            let label = implicit_label(name).or(label).unwrap_or(name);
            (
                insert_role_in(conn, audit, tenant, name, label, seeded, None).await?,
                true,
            )
        }
    };
    let diff = change_grants_in(conn, audit, tenant, &role, permissions, &[]).await?;
    Ok(RoleAdded {
        role,
        created,
        diff,
    })
}

/// Insert the site's role `machine_name`, listing nothing, on `conn` with its
/// `role.created`. The [`OWNER`] role alone has the every permission setting.
/// It requires a second factor by default as
/// [`crate::models::role::requires_factor_by_default`] says for a role made
/// now, or for one the site is `seeded` with, unless `wanted` says. A role
/// made requiring one requires it by default (B676).
async fn insert_role_in(
    conn: &mut sqlx::PgConnection,
    audit: &AuditTrail,
    tenant: Uuid,
    machine_name: &str,
    label: &str,
    seeded: bool,
    wanted: Option<bool>,
) -> Result<Role> {
    // An existing row of the storage name is this site's role only when it
    // belongs to this site: a network role that happens to hold the name is
    // never updated, so it can never be given the site role's permissions,
    // nor have its second factor setting changed.
    let is_admin = holds_everything(machine_name);
    let required = wanted.unwrap_or_else(|| {
        crate::models::role::requires_factor_by_default(machine_name, is_admin, seeded)
    }) && machine_name != ANONYMOUS;
    let role = sqlx::query_as::<_, Role>(sqlx::AssertSqlSafe(format!(
        "INSERT INTO roles (id, name, tenant_id, local_name, machine_name, is_admin, \
         requires_second_factor, second_factor_by_default) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $7) \
         ON CONFLICT (name) DO UPDATE SET name = EXCLUDED.name \
         WHERE roles.tenant_id = EXCLUDED.tenant_id RETURNING {ROLE_COLUMNS}"
    )))
    .bind(Uuid::now_v7())
    .bind(storage_name(tenant, machine_name))
    .bind(tenant)
    .bind(label)
    .bind(machine_name)
    .bind(is_admin)
    .bind(required)
    .fetch_optional(&mut *conn)
    .await
    .context("failed to create the site role")?
    .with_context(|| {
        format!("the role name {machine_name:?} is taken by a network role on this install")
    })?;
    let mut event = role_event(SecurityEventKind::RoleCreated, role.id, &role.name);
    if role.requires_factor() {
        event = event.detail("requires_second_factor_now", true);
    }
    audit.security_in(conn, event).await?;
    Ok(role)
}

/// Give `add` to and take `remove` from the site's role `role` on `conn`, with
/// the `role.permissions_changed` naming what changed. Every grant and
/// revocation on a site's role goes through here, so through
/// [`refuse_grants`].
pub(crate) async fn change_grants_in(
    conn: &mut sqlx::PgConnection,
    audit: &AuditTrail,
    tenant: Uuid,
    role: &Role,
    add: &[&str],
    remove: &[&str],
) -> Result<GrantDiff> {
    refuse_grants(tenant, &role.machine_name, add, remove)?;
    let mut diff = GrantDiff::default();
    for permission in add {
        if Role::add_permission(&mut *conn, role.id, permission).await? {
            diff.granted.push((*permission).to_string());
        }
    }
    for permission in remove {
        if Role::remove_permission(&mut *conn, role.id, permission).await? {
            diff.revoked.push((*permission).to_string());
        }
    }
    grants_event_in(audit, conn, role.id, &role.name, &diff).await?;
    Ok(diff)
}

/// The site's own role named `machine_name`, locked until `conn`'s
/// transaction ends; `None` when it has none.
pub(crate) async fn role_by_name_in(
    conn: &mut sqlx::PgConnection,
    tenant: Uuid,
    machine_name: &str,
) -> Result<Option<Role>> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {ROLE_COLUMNS} FROM roles WHERE tenant_id = $1 AND machine_name = $2 FOR UPDATE"
    )))
    .bind(tenant)
    .bind(machine_name)
    .fetch_optional(conn)
    .await
    .context("failed to look for the site role")
}

/// The site's own role `id`, locked as [`role_by_name_in`] does. A role of
/// the network or of another site is [`RoleRefused::NotFound`], as one that
/// does not exist is.
async fn role_by_id_in(conn: &mut sqlx::PgConnection, tenant: Uuid, id: Uuid) -> Result<Role> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {ROLE_COLUMNS} FROM roles WHERE tenant_id = $1 AND id = $2 \
         AND machine_name IS NOT NULL FOR UPDATE"
    )))
    .bind(tenant)
    .bind(id)
    .fetch_optional(conn)
    .await
    .context("failed to look for the site role")?
    .ok_or_else(|| RoleRefused::NotFound.into())
}

/// What follows a committed change to a site's roles: every server drops what
/// it cached of the site's permissions, and the edge cache what it keeps, a
/// page cached for a visitor the role no longer lets see it included.
pub(crate) fn roles_changed(tenant: Uuid) {
    bump_tenant(CacheKind::Permissions, tenant);
    crate::edge_cache::purge_everything();
}

/// Seed [`SEEDED_ROLES`] on a new site and make `owner` a member holding
/// [`OWNER`], on the site creation's own transaction. The site's
/// [`IMPLICIT_ROLES`] are already there: inserting the site seeded them.
///
/// [`AUTHOR`] may create an item of every network content type there is now,
/// so authors write from the first day. A type added later, the network's or
/// the site's own, is given to it by an owner.
pub async fn seed_site_in(conn: &mut sqlx::PgConnection, tenant: Uuid, owner: Uuid) -> Result<()> {
    let mut owner_role = None;
    for (name, permissions) in SEEDED_ROLES {
        let id = create_role_in(conn, tenant, name, permissions).await?;
        if *name == OWNER {
            owner_role = Some(id);
        } else if *name == AUTHOR {
            sqlx::query(
                "INSERT INTO role_permissions (role_id, permission) \
                 SELECT $1, 'create ' || type || ' content' FROM item_type WHERE kind = $2 \
                 ON CONFLICT DO NOTHING",
            )
            .bind(id)
            .bind(crate::content::kind::CONTENT_KIND)
            .execute(&mut *conn)
            .await
            .context("failed to let the site's authors create content")?;
        }
    }
    let owner_role = owner_role.context("the owner role was not seeded")?;
    sqlx::query(
        "INSERT INTO user_tenant_role (user_id, tenant_id, role_id) VALUES ($1, $2, $3) \
         ON CONFLICT DO NOTHING",
    )
    .bind(owner)
    .bind(tenant)
    .bind(owner_role)
    .execute(&mut *conn)
    .await
    .context("failed to assign the owner role")?;
    Ok(())
}

/// Add a role of the site's own, or add permissions to one it has: `name`
/// on the site `machine_name`, holding `permissions` as well as what it
/// already holds. A network only permission is refused, and nothing is
/// written. The role is the site's alone: it grants nothing on any other
/// site, and no other site sees it.
pub async fn add_role(
    pool: &PgPool,
    machine_name: &str,
    name: &str,
    permissions: &[&str],
) -> Result<Uuid> {
    Ok(add_role_counted(pool, machine_name, name, permissions)
        .await?
        .id)
}

/// [`add_role`], saying how many grants it added: a rerun with the same
/// permissions adds none, so a setup script run twice reports no change.
pub async fn add_role_counted(
    pool: &PgPool,
    machine_name: &str,
    name: &str,
    permissions: &[&str],
) -> Result<RoleGrantsAdded> {
    let tenant = find_site(pool, machine_name).await?;
    let audit = AuditTrail::offline(pool.clone()).await;
    let mut tx = pool.begin().await?;
    let RoleAdded {
        role,
        created,
        diff,
    } = create_role_counted_in(&mut tx, &audit, tenant.id, name, None, permissions, false).await?;
    tx.commit().await?;
    bump_tenant(CacheKind::Permissions, tenant.id);
    if created {
        record_role(&audit, tenant.id, "create", role.id, &role.name).await;
    }
    record_grants(&audit, tenant.id, role.id, &role.name, &diff).await;
    Ok(RoleGrantsAdded {
        id: role.id,
        added: diff.granted.len() as u64,
    })
}

/// One of a site's own roles and the permissions stored for it, as
/// [`list_role_grants`] shows them.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct RoleGrants {
    /// The role's machine name on the site.
    pub role: String,
    /// Its permissions, sorted by byte order.
    pub permissions: Vec<String>,
}

/// The site `machine_name`'s own roles and the permissions stored for each,
/// as [`add_role`] and the seeding wrote them and [`remove_permissions`]
/// takes them: every role of the site, or only `role` (an error when the
/// site has no role of that name). Roles and permissions are sorted by byte
/// order, so the listing is the same on every database. A network role is
/// never listed.
pub async fn list_role_grants(
    pool: &PgPool,
    machine_name: &str,
    role: Option<&str>,
) -> Result<Vec<RoleGrants>> {
    let tenant = find_site(pool, machine_name).await?;
    let rows: Vec<(String, Option<String>)> = sqlx::query_as(
        "SELECT r.machine_name, p.permission FROM roles r \
         LEFT JOIN role_permissions p ON p.role_id = r.id \
         WHERE r.tenant_id = $1 AND r.machine_name IS NOT NULL \
           AND ($2::text IS NULL OR r.machine_name = $2)",
    )
    .bind(tenant.id)
    .bind(role)
    .fetch_all(pool)
    .await
    .context("failed to list the site's role grants")?;
    let mut grouped: std::collections::BTreeMap<String, Vec<String>> =
        std::collections::BTreeMap::new();
    for (name, permission) in rows {
        let held = grouped.entry(name).or_default();
        if let Some(permission) = permission {
            held.push(permission);
        }
    }
    if let Some(role) = role
        && grouped.is_empty()
    {
        bail!("no role {role:?} on site {machine_name}");
    }
    Ok(grouped
        .into_iter()
        .map(|(role, mut permissions)| {
            permissions.sort();
            RoleGrants { role, permissions }
        })
        .collect())
}

/// Why `name` may not be deleted from a site, `None` when it may: every site
/// has its [`SEEDED_ROLES`] and its [`IMPLICIT_ROLES`], which the rest of
/// the kernel names.
pub fn kept_role(name: &str) -> Option<&'static str> {
    if SEEDED_ROLES.iter().any(|(seeded, _)| *seeded == name) {
        Some("every site has it from its creation, and site creation and membership name it")
    } else if is_implicit(name) {
        Some("every site has it: it is what visitors and signed in accounts hold on the site")
    } else if name == SYSTEM {
        Some("it is what the site's background work holds, through the site's `system` account")
    } else {
        None
    }
}

/// Delete the site `machine_name`'s own role `name`, one the site added:
/// its grants and every assignment of it on the site go with it. A seeded
/// role ([`SEEDED_ROLES`]) or an implicit one ([`IMPLICIT_ROLES`]) is
/// refused, naming why; take permissions from it with
/// [`remove_permissions`] instead. Pages the edge cache keeps are purged, as
/// for [`remove_permissions`].
pub async fn delete_role(pool: &PgPool, machine_name: &str, name: &str) -> Result<()> {
    if let Some(why) = kept_role(name) {
        bail!(
            "{name:?} cannot be deleted: {why}; take permissions from it with --permission instead"
        );
    }
    let tenant = find_site(pool, machine_name).await?;
    let audit = AuditTrail::offline(pool.clone()).await;
    let mut tx = pool.begin().await?;
    let role = role_by_name_in(&mut tx, tenant.id, name)
        .await?
        .with_context(|| format!("no role {name:?} on site {machine_name}"))?;
    delete_in(tx, &audit, tenant.id, &role).await
}

/// Delete `role`, locked by `tx`, with its `role.deleted`, and commit.
async fn delete_in(
    mut tx: sqlx::Transaction<'_, sqlx::Postgres>,
    audit: &AuditTrail,
    tenant: Uuid,
    role: &Role,
) -> Result<()> {
    // Its grants and assignments go by the foreign keys' cascade.
    sqlx::query("DELETE FROM roles WHERE tenant_id = $1 AND id = $2")
        .bind(tenant)
        .bind(role.id)
        .execute(&mut *tx)
        .await
        .context("failed to delete the role")?;
    audit
        .security_in(
            &mut tx,
            role_event(SecurityEventKind::RoleDeleted, role.id, &role.name),
        )
        .await?;
    tx.commit().await?;
    roles_changed(tenant);
    record_role(audit, tenant, "delete", role.id, &role.name).await;
    Ok(())
}

/// Take `permissions` from the site `machine_name`'s own role `name`. Returns
/// how many it held. Only the site's own role is touched: a network role of
/// the name is never changed here. Taking `access content` from the site's
/// [`ANONYMOUS`] role closes the site's published items to visitors who are
/// not signed in; taking it from [`AUTHENTICATED`] as well closes them to
/// every account that holds no role granting it there. Pages the edge cache
/// keeps are purged, so none it served before still answers after.
pub async fn remove_permissions(
    pool: &PgPool,
    machine_name: &str,
    name: &str,
    permissions: &[&str],
) -> Result<u64> {
    let tenant = find_site(pool, machine_name).await?;
    let audit = AuditTrail::offline(pool.clone()).await;
    let mut tx = pool.begin().await?;
    let role = role_by_name_in(&mut tx, tenant.id, name)
        .await?
        .with_context(|| format!("no role {name:?} on site {machine_name}"))?;
    let diff = change_grants_in(&mut tx, &audit, tenant.id, &role, &[], permissions).await?;
    tx.commit().await?;
    if diff.is_empty() {
        return Ok(0);
    }
    roles_changed(tenant.id);
    record_grants(&audit, tenant.id, role.id, &role.name, &diff).await;
    Ok(diff.revoked.len() as u64)
}

/// One of a site's own roles as its role screens and tools show it.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct SiteRole {
    /// The role, its label as [`Role::name`].
    #[sqlx(flatten)]
    pub role: Role,
    /// How many people hold it: the site's active members it is assigned to,
    /// never a service account. 0 for an implicit role, which nobody is
    /// assigned.
    pub members: i64,
    /// Its permissions, sorted by byte order.
    pub permissions: Vec<String>,
}

/// The site `tenant`'s own roles by label, or only the role `id`. A role of
/// the network or of another site is never read, whatever its id.
///
/// # Errors
///
/// When the roles cannot be read.
pub async fn site_roles(pool: &PgPool, tenant: Uuid, id: Option<Uuid>) -> Result<Vec<SiteRole>> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {ROLE_COLUMNS}, \
                (SELECT COUNT(*) FROM user_tenant_role utr \
                 JOIN user_tenant ut ON ut.user_id = utr.user_id \
                   AND ut.tenant_id = utr.tenant_id AND ut.is_active \
                 JOIN users u ON u.id = utr.user_id AND u.service_kind IS NULL \
                 WHERE utr.role_id = roles.id AND utr.tenant_id = roles.tenant_id) AS members, \
                ARRAY(SELECT p.permission::text FROM role_permissions p \
                      WHERE p.role_id = roles.id ORDER BY p.permission COLLATE \"C\") \
                  AS permissions \
         FROM roles WHERE tenant_id = $1 AND machine_name IS NOT NULL \
           AND ($2::uuid IS NULL OR id = $2) \
         ORDER BY lower(COALESCE(local_name, machine_name)), id"
    )))
    .bind(tenant)
    .bind(id)
    .fetch_all(pool)
    .await
    .context("failed to read the site's roles")
}

/// What is wrong with `label` (already trimmed) as the label of the site's
/// role `editing`, or of a new one; `None` when nothing is. A label is
/// refused when another role of the site has it. Labels that were the same
/// before stay: no index says they differ.
///
/// # Errors
///
/// When the site's roles cannot be read.
pub async fn label_problem<'e, E: sqlx::PgExecutor<'e>>(
    conn: E,
    tenant: Uuid,
    editing: Option<Uuid>,
    label: &str,
) -> Result<Option<UiMessage>> {
    if label.is_empty() {
        return Ok(Some(UiMessage::new("Role name is required.")));
    }
    if label.chars().count() > LABEL_MAX {
        return Ok(Some(
            UiMessage::new("A role's label is at most {max} characters long.")
                .arg("max", LABEL_MAX.to_string()),
        ));
    }
    if label.chars().any(char::is_control) {
        return Ok(Some(UiMessage::new(
            "A role's label cannot hold line breaks or other control characters.",
        )));
    }
    let taken: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM roles WHERE tenant_id = $1 \
           AND COALESCE(local_name, machine_name) = $2 AND ($3::uuid IS NULL OR id <> $3))",
    )
    .bind(tenant)
    .bind(label)
    .bind(editing)
    .fetch_one(conn)
    .await
    .context("failed to look for a role with the label")?;
    Ok(taken.then(|| UiMessage::new("A role named '{name}' already exists.").arg("name", label)))
}

/// What is wrong with `machine_name` for a new role of the site, `None` when
/// nothing is.
///
/// # Errors
///
/// When the site's roles cannot be read.
pub async fn machine_name_problem<'e, E: sqlx::PgExecutor<'e>>(
    conn: E,
    tenant: Uuid,
    machine_name: &str,
) -> Result<Option<UiMessage>> {
    if !crate::models::role::is_valid_machine_name(machine_name) {
        return Ok(Some(UiMessage::new(
            "A machine name is lowercase letters, digits and underscores.",
        )));
    }
    let taken: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM roles WHERE tenant_id = $1 AND machine_name = $2)",
    )
    .bind(tenant)
    .bind(machine_name)
    .fetch_one(conn)
    .await
    .context("failed to look for a role with the machine name")?;
    Ok(taken.then(|| {
        UiMessage::new("A role with the machine name '{name}' already exists.")
            .arg("name", machine_name)
    }))
}

/// Let one change at a time name a role of the site, until `conn`'s
/// transaction ends: no index refuses a label twice, so the check and the
/// write that relies on it must not have another's between them.
pub(crate) async fn lock_labels(conn: &mut sqlx::PgConnection, tenant: Uuid) -> Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(9403, hashtext($1::text))")
        .bind(tenant)
        .execute(conn)
        .await
        .context("failed to lock the site's role labels")?;
    Ok(())
}

/// Create a role of the site's own, holding nothing, with its `role.created`.
/// `label` is trimmed.
///
/// # Errors
///
/// As [`create_site_role_requiring`].
pub async fn create_site_role(
    pool: &PgPool,
    audit: &AuditTrail,
    tenant: Uuid,
    machine_name: &str,
    label: &str,
) -> Result<Role> {
    create_site_role_requiring(pool, audit, tenant, machine_name, label, None).await
}

/// [`create_site_role`], requiring a second factor of its holders when
/// `requires_second_factor` says so, and when it does not say, as a new role
/// does by default ([`crate::models::role::requires_factor_by_default`]).
///
/// # Errors
///
/// [`RoleRefused`] when either name cannot be the role's, or a statement's
/// failure; then nothing is written.
pub async fn create_site_role_requiring(
    pool: &PgPool,
    audit: &AuditTrail,
    tenant: Uuid,
    machine_name: &str,
    label: &str,
    requires_second_factor: Option<bool>,
) -> Result<Role> {
    let label = label.trim();
    let mut tx = pool.begin().await?;
    lock_labels(&mut tx, tenant).await?;
    if let Some(problem) = label_problem(&mut *tx, tenant, None, label).await? {
        return Err(RoleRefused::Label(problem).into());
    }
    if let Some(problem) = machine_name_problem(&mut *tx, tenant, machine_name).await? {
        return Err(RoleRefused::MachineName(problem).into());
    }
    let role = insert_role_in(
        &mut tx,
        audit,
        tenant,
        machine_name,
        label,
        false,
        requires_second_factor,
    )
    .await?;
    tx.commit().await?;
    roles_changed(tenant);
    record_role(audit, tenant, "create", role.id, &role.name).await;
    Ok(role)
}

/// Set whether the site's role `role` requires a second factor, on `conn`.
async fn set_requires_factor(
    conn: &mut sqlx::PgConnection,
    tenant: Uuid,
    role: &mut Role,
    required: bool,
) -> Result<()> {
    if required && role.machine_name == ANONYMOUS {
        return Err(RoleRefused::Kept(ANONYMOUS_NO_FACTOR.to_string()).into());
    }
    // Set by hand, so not by default (B676).
    sqlx::query(
        "UPDATE roles SET requires_second_factor = $3, second_factor_by_default = FALSE \
         WHERE tenant_id = $1 AND id = $2",
    )
    .bind(tenant)
    .bind(role.id)
    .bind(required)
    .execute(conn)
    .await
    .context("failed to set whether the role requires a second factor")?;
    role.requires_second_factor = Some(required);
    role.second_factor_by_default = false;
    Ok(())
}

/// Refuse a change to the site's [`SYSTEM`] role, which its people see and do
/// not change.
///
/// # Errors
///
/// [`RoleRefused::Kept`].
pub fn refuse_read_only(machine_name: &str) -> Result<()> {
    if machine_name == SYSTEM {
        return Err(RoleRefused::Kept(READ_ONLY.to_string()).into());
    }
    Ok(())
}

/// Why the [`SYSTEM`] role is not changed from the site.
pub const READ_ONLY: &str = "The system role is read only: it is what the site's background work \
                             may do, and the network's operator sets it.";

/// Refuse a change to what the [`OWNER`] role may do: its holders do
/// everything on the site, so there is nothing to give it or take from it.
///
/// # Errors
///
/// [`RoleRefused::Kept`].
pub fn refuse_owner_grants(machine_name: &str) -> Result<()> {
    if holds_everything(machine_name) {
        return Err(RoleRefused::Kept(OWNER_KEEPS_ALL.to_string()).into());
    }
    Ok(())
}

/// Why nothing is given to the [`OWNER`] role or taken from it.
pub const OWNER_KEEPS_ALL: &str = "The owner role always keeps every permission of the site, so \
                                   that someone can always manage it. Give people another role \
                                   to let them do less.";

/// Change the label of the site's role `id`, and whether it requires a second
/// factor when `requires_second_factor` says, with its `role.changed`. `label`
/// is trimmed. The machine name stays, so nothing that refers to the role is
/// affected. What it already has is no change and no event.
///
/// # Errors
///
/// [`RoleRefused`], or a statement's failure; then nothing is written.
pub async fn update_site_role(
    pool: &PgPool,
    audit: &AuditTrail,
    tenant: Uuid,
    id: Uuid,
    label: &str,
    requires_second_factor: Option<bool>,
) -> Result<Role> {
    let label = label.trim();
    let mut tx = pool.begin().await?;
    lock_labels(&mut tx, tenant).await?;
    let mut role = role_by_id_in(&mut tx, tenant, id).await?;
    refuse_read_only(&role.machine_name)?;
    let required = requires_second_factor.filter(|wanted| *wanted != role.requires_factor());
    if role.name == label && required.is_none() {
        return Ok(role);
    }
    if role.name != label {
        if let Some(problem) = label_problem(&mut *tx, tenant, Some(id), label).await? {
            return Err(RoleRefused::Label(problem).into());
        }
        sqlx::query("UPDATE roles SET local_name = $3 WHERE tenant_id = $1 AND id = $2")
            .bind(tenant)
            .bind(id)
            .bind(label)
            .execute(&mut *tx)
            .await
            .context("failed to change the role's label")?;
        role.name = label.to_string();
    }
    let mut event = role_event(SecurityEventKind::RoleChanged, role.id, &role.name);
    if let Some(required) = required {
        event = event
            .detail("requires_second_factor_was", !required)
            .detail("requires_second_factor_now", required);
        set_requires_factor(&mut tx, tenant, &mut role, required).await?;
    }
    audit.security_in(&mut tx, event).await?;
    tx.commit().await?;
    roles_changed(tenant);
    record_role(audit, tenant, "update", role.id, &role.name).await;
    Ok(role)
}

/// Make each role in `desired` hold exactly the permissions beside it among
/// `rendered`, and leave every other permission it holds as it is, as
/// [`Role::set_permissions_within`] does for the network's roles. The roles'
/// grants and their `role.permissions_changed` commit together.
///
/// # Errors
///
/// [`RoleRefused`], or a statement's failure; then no role changed.
pub async fn set_site_role_grants(
    pool: &PgPool,
    audit: &AuditTrail,
    tenant: Uuid,
    desired: &[(Uuid, Vec<String>)],
    rendered: &std::collections::HashSet<String>,
) -> Result<()> {
    let mut desired: Vec<&(Uuid, Vec<String>)> = desired.iter().collect();
    // Two saves lock the roles in one order.
    desired.sort_by_key(|(id, _)| *id);
    let mut tx = pool.begin().await?;
    let mut changes = Vec::new();
    for (id, wanted) in desired {
        let role = role_by_id_in(&mut tx, tenant, *id).await?;
        refuse_read_only(&role.machine_name)?;
        refuse_owner_grants(&role.machine_name)?;
        let current = Role::get_permissions(&mut *tx, role.id).await?;
        let (add, remove) = grants_within(&current, wanted, rendered);
        let add: Vec<&str> = add.iter().map(String::as_str).collect();
        let remove: Vec<&str> = remove.iter().map(String::as_str).collect();
        let diff = change_grants_in(&mut tx, audit, tenant, &role, &add, &remove).await?;
        changes.push((role, diff));
    }
    tx.commit().await?;
    if changes.iter().any(|(_, diff)| !diff.is_empty()) {
        roles_changed(tenant);
    }
    for (role, diff) in &changes {
        record_grants(audit, tenant, role.id, &role.name, diff).await;
    }
    Ok(())
}

/// What makes a role holding `current` hold exactly `wanted` among `within`:
/// the permissions to add and to remove, none of them outside `within`.
pub fn grants_within(
    current: &[String],
    wanted: &[String],
    within: &std::collections::HashSet<String>,
) -> (Vec<String>, Vec<String>) {
    let (mut add, mut remove) = crate::models::role::permission_diff(current, wanted);
    add.retain(|p| within.contains(p));
    remove.retain(|p| within.contains(p));
    (add, remove)
}

/// Delete the site's role `id`, one the site added, with its `role.deleted`:
/// its grants and every assignment of it go with it, and the accounts and
/// their other roles stay.
///
/// # Errors
///
/// [`RoleRefused`], or a statement's failure; then nothing is written.
pub async fn delete_site_role(
    pool: &PgPool,
    audit: &AuditTrail,
    tenant: Uuid,
    id: Uuid,
) -> Result<()> {
    let mut tx = pool.begin().await?;
    let role = role_by_id_in(&mut tx, tenant, id).await?;
    if let Some(why) = kept_role(&role.machine_name) {
        return Err(RoleRefused::Kept(kept_words(&role.name, why)).into());
    }
    delete_in(tx, audit, tenant, &role).await
}

/// The sentence that refuses deleting the role labelled `label`, for the
/// reason [`kept_role`] gives.
pub fn kept_words(label: &str, why: &str) -> String {
    format!("{label:?} cannot be deleted: {why}.")
}

/// The id of the site's own role named `name`, `None` when it has none. A
/// network role is never assigned on a site: it is the network's, assigned
/// network wide.
async fn role_on_site(pool: &PgPool, tenant: Uuid, name: &str) -> Result<Option<Uuid>> {
    sqlx::query_scalar("SELECT id FROM roles WHERE tenant_id = $1 AND machine_name = $2")
        .bind(tenant)
        .bind(name)
        .fetch_optional(pool)
        .await
        .context("failed to find the role")
}

/// Add the account named `username_or_email` (its exact username or email
/// address, either case) to the site `machine_name` as a member holding
/// `roles` there: one or more of the site's own roles.
///
/// The answer says nothing about whether such an account exists: an unknown
/// name and a known one both return `Ok(())`, and both run the same three
/// statements (the account is resolved once, and each write is conditional
/// on it, writing nothing for an unknown name), so neither the answer nor
/// its timing tells one from the other. An empty role list, an unknown role
/// or an unknown site is an error, before any account is looked at. The
/// anonymous account is never a member.
pub async fn add_member(
    pool: &PgPool,
    machine_name: &str,
    username_or_email: &str,
    roles: &[&str],
) -> Result<()> {
    if roles.is_empty() {
        bail!("a member holds at least one of the site's roles");
    }
    if let Some(role) = roles.iter().find(|r| is_implicit(r)) {
        bail!("{role:?} is held by everyone it names on the site and is assigned to nobody");
    }
    if roles.contains(&SYSTEM) {
        bail!("{SYSTEM:?} is what the site's background work holds and is assigned to nobody");
    }
    let tenant = find_site(pool, machine_name).await?;
    let mut role_ids = Vec::with_capacity(roles.len());
    for role in roles {
        role_ids.push(
            role_on_site(pool, tenant.id, role)
                .await?
                .with_context(|| format!("no role {role:?} on site {machine_name}"))?,
        );
    }
    let mut tx = pool.begin().await?;
    // One account at most: the exact username first, then the address. Both
    // writes use this one id, so a rename meanwhile cannot split them.
    let account: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM users \
         WHERE service_kind IS NULL AND tenant_id = $2 \
           AND (LOWER(name) = LOWER($1) OR (TRIM($1) <> '' AND LOWER(mail) = LOWER($1))) \
         ORDER BY (LOWER(name) = LOWER($1)) DESC LIMIT 1 FOR SHARE",
    )
    .bind(username_or_email)
    .bind(tenant.id)
    .fetch_optional(&mut *tx)
    .await
    .context("failed to look up the account")?;
    sqlx::query(
        "INSERT INTO user_tenant (user_id, tenant_id, is_active, created) \
         SELECT $1, $2, TRUE, EXTRACT(EPOCH FROM NOW())::BIGINT WHERE $1 IS NOT NULL \
         ON CONFLICT (user_id, tenant_id) DO UPDATE SET is_active = TRUE",
    )
    .bind(account)
    .bind(tenant.id)
    .execute(&mut *tx)
    .await
    .context("failed to add the member")?;
    sqlx::query(
        "INSERT INTO user_tenant_role (user_id, tenant_id, role_id) \
         SELECT $1, $2, role_id FROM UNNEST($3::uuid[]) role_id WHERE $1 IS NOT NULL \
         ON CONFLICT DO NOTHING",
    )
    .bind(account)
    .bind(tenant.id)
    .bind(&role_ids)
    .execute(&mut *tx)
    .await
    .context("failed to assign the member's roles")?;
    tx.commit().await?;
    bump_tenant(CacheKind::Permissions, tenant.id);
    // The domain directory holds the members of disabled sites only.
    if !tenant.status {
        bump(CacheKind::TenantDomains);
    }
    Ok(())
}

/// Remove `user_id` from the site `machine_name`: their membership and every
/// role they hold there. Whether they were a member is the answer.
pub async fn remove_member(pool: &PgPool, machine_name: &str, user_id: Uuid) -> Result<bool> {
    let tenant = find_site(pool, machine_name).await?;
    let removed = sqlx::query("DELETE FROM user_tenant WHERE user_id = $1 AND tenant_id = $2")
        .bind(user_id)
        .bind(tenant.id)
        .execute(pool)
        .await
        .context("failed to remove the member")?
        .rows_affected()
        > 0;
    bump_tenant(CacheKind::Permissions, tenant.id);
    if !tenant.status {
        bump(CacheKind::TenantDomains);
    }
    Ok(removed)
}

/// One member of a site, as [`list_members`] shows them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    /// The account.
    pub user_id: Uuid,
    /// Its username.
    pub name: String,
    /// Its email address: a member's own, shown to the site it joined.
    pub mail: String,
    /// The names of the roles it holds on the site.
    pub roles: Vec<String>,
}

/// The active members of the site `tenant` and their roles there, by name:
/// read from the site's `user_tenant` rows only, never from the network's
/// account list.
pub async fn list_members(pool: &PgPool, tenant: Uuid) -> Result<Vec<Member>> {
    let rows = sqlx::query_as::<_, (Uuid, String, String, Option<Vec<String>>)>(
        "SELECT u.id, u.name, u.mail, \
                ARRAY_AGG(r.machine_name ORDER BY r.machine_name) \
                    FILTER (WHERE r.id IS NOT NULL) \
         FROM user_tenant ut \
         JOIN users u ON u.id = ut.user_id \
         LEFT JOIN user_tenant_role utr ON utr.user_id = ut.user_id AND utr.tenant_id = ut.tenant_id \
         LEFT JOIN roles r ON r.id = utr.role_id \
         WHERE ut.tenant_id = $1 AND ut.is_active AND u.service_kind IS NULL \
         GROUP BY u.id, u.name, u.mail ORDER BY u.name",
    )
    .bind(tenant)
    .fetch_all(pool)
    .await
    .context("failed to list the site's members")?;
    Ok(rows
        .into_iter()
        .map(|(user_id, name, mail, roles)| Member {
            user_id,
            name,
            mail,
            roles: roles.unwrap_or_default(),
        })
        .collect())
}

/// The names of the site `tenant`'s own roles, by name. Another site's are
/// never listed.
pub async fn list_roles(pool: &PgPool, tenant: Uuid) -> Result<Vec<String>> {
    sqlx::query_scalar(
        "SELECT machine_name FROM roles WHERE tenant_id = $1 AND machine_name IS NOT NULL \
         ORDER BY machine_name",
    )
    .bind(tenant)
    .fetch_all(pool)
    .await
    .context("failed to list the site's roles")
}

/// The site's roles that may be given to an account of the site: every role
/// of the site but [`ANONYMOUS`] and [`AUTHENTICATED`], which are held by
/// everyone they name, and [`SYSTEM`], which is the background work's. Each
/// by its label ([`Role::name`]), as the People screens offer them.
///
/// # Errors
///
/// When the roles cannot be read.
pub async fn assignable_roles(pool: &PgPool, tenant: Uuid) -> Result<Vec<Role>> {
    sqlx::query_as::<_, Role>(
        "SELECT id, machine_name, COALESCE(local_name, machine_name) AS name, created, \
                is_admin, requires_second_factor, tenant_id \
         FROM roles WHERE tenant_id = $1 AND machine_name <> ALL($2) \
         ORDER BY COALESCE(local_name, machine_name)",
    )
    .bind(tenant)
    .bind([ANONYMOUS, AUTHENTICATED, SYSTEM].as_slice())
    .fetch_all(pool)
    .await
    .context("failed to list the roles the site may give")
}

/// The site's own roles each of `users` holds there, as `(account, role)`,
/// in one query: what an active membership assigns, as the permissions are
/// read ([`Role::site_assignments`]).
///
/// # Errors
///
/// When the assignments cannot be read.
pub async fn held_roles(pool: &PgPool, tenant: Uuid, users: &[Uuid]) -> Result<Vec<(Uuid, Uuid)>> {
    sqlx::query_as(
        "SELECT utr.user_id, utr.role_id FROM user_tenant_role utr \
         JOIN user_tenant ut \
           ON ut.user_id = utr.user_id AND ut.tenant_id = utr.tenant_id AND ut.is_active \
         JOIN roles r ON r.id = utr.role_id AND r.tenant_id = utr.tenant_id \
         WHERE utr.tenant_id = $1 AND utr.user_id = ANY($2)",
    )
    .bind(tenant)
    .bind(users)
    .fetch_all(pool)
    .await
    .context("failed to read the roles held on the site")
}

/// Give the site's own role `role` to `user`, an account of the site, on
/// `conn`, making them an active member if they are not one. Returns whether
/// this gave it (`false` when they already held it, or when the account or
/// the role is not the site's).
///
/// # Errors
///
/// When a statement fails; the caller's transaction must then roll back.
pub async fn give_role_in(
    conn: &mut sqlx::PgConnection,
    tenant: Uuid,
    user: Uuid,
    role: Uuid,
) -> Result<bool> {
    // An inactive membership grants nothing, so what it still lists is not
    // held, and must not come back with the one role given now.
    sqlx::query(
        "DELETE FROM user_tenant_role utr USING user_tenant ut \
         WHERE utr.user_id = $1 AND utr.tenant_id = $2 AND ut.user_id = utr.user_id \
           AND ut.tenant_id = utr.tenant_id AND ut.is_active IS NOT TRUE",
    )
    .bind(user)
    .bind(tenant)
    .execute(&mut *conn)
    .await
    .context("failed to clear an inactive member's roles")?;
    sqlx::query(
        "INSERT INTO user_tenant (user_id, tenant_id, is_active, created) \
         SELECT id, tenant_id, TRUE, EXTRACT(EPOCH FROM NOW())::BIGINT FROM users \
         WHERE id = $1 AND tenant_id = $2 AND service_kind IS NULL \
         ON CONFLICT (user_id, tenant_id) DO UPDATE SET is_active = TRUE",
    )
    .bind(user)
    .bind(tenant)
    .execute(&mut *conn)
    .await
    .context("failed to make the account a member")?;
    let given = sqlx::query(
        "INSERT INTO user_tenant_role (user_id, tenant_id, role_id) \
         SELECT ut.user_id, ut.tenant_id, r.id FROM user_tenant ut \
         JOIN roles r ON r.id = $3 AND r.tenant_id = ut.tenant_id \
           AND r.machine_name <> ALL($4) \
         WHERE ut.user_id = $1 AND ut.tenant_id = $2 \
         ON CONFLICT DO NOTHING",
    )
    .bind(user)
    .bind(tenant)
    .bind(role)
    .bind([ANONYMOUS, AUTHENTICATED, SYSTEM].as_slice())
    .execute(&mut *conn)
    .await
    .context("failed to give the role")?;
    Ok(given.rows_affected() > 0)
}

/// Take the site's own role `role` from `user` on `conn`. Returns whether
/// this took it. Refused with [`LastOwner`] when it would leave the site,
/// on its own host, without an active owner.
///
/// # Errors
///
/// When a statement fails, or [`LastOwner`]; the caller's transaction must
/// then roll back.
pub async fn take_role_in(
    conn: &mut sqlx::PgConnection,
    tenant: Uuid,
    user: Uuid,
    role: Uuid,
) -> Result<bool> {
    let guard = OwnerGuard::begin(&mut *conn).await?;
    let taken = sqlx::query(
        "DELETE FROM user_tenant_role WHERE user_id = $1 AND tenant_id = $2 AND role_id = $3",
    )
    .bind(user)
    .bind(tenant)
    .bind(role)
    .execute(&mut *conn)
    .await
    .context("failed to take the role")?
    .rows_affected()
        > 0;
    guard
        .finish(conn, "taking the owner role from this account")
        .await?;
    Ok(taken)
}

/// Refused by [`OwnerGuard`]: the change would have left the site with no
/// active account holding [`OWNER`]. An administrator's page shows the
/// reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LastOwner {
    /// What was being done, for the message: "blocking this account".
    pub action: &'static str,
}

impl std::fmt::Display for LastOwner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Refused: {} would leave this site with no active owner. Give the owner \
             role to another active account first.",
            self.action
        )
    }
}

impl std::error::Error for LastOwner {}

/// How many active accounts hold the site's [`OWNER`] role.
const ACTIVE_OWNER_COUNT: &str = "SELECT COUNT(DISTINCT u.id) FROM users u \
     JOIN user_tenant ut ON ut.user_id = u.id AND ut.tenant_id = u.tenant_id AND ut.is_active \
     JOIN user_tenant_role utr ON utr.user_id = u.id AND utr.tenant_id = u.tenant_id \
     JOIN roles r ON r.id = utr.role_id AND r.tenant_id = u.tenant_id \
     WHERE u.tenant_id = $1 AND r.machine_name = 'owner' AND u.status = 1 \
       AND u.service_kind IS NULL";

/// The last owner guard, held across one change in its transaction, as
/// [`crate::models::role::AdminGuard`] is for the network's administrators.
///
/// It guards what is done on a site's own host, where nobody present could
/// undo it. On the network host and from the command line, which can give a
/// site an owner again, it does nothing and costs no statement.
///
/// Taken before the account's row is locked and before `AdminGuard`, by
/// everyone, so two changes on one site wait for each other in one order.
#[derive(Debug)]
pub struct OwnerGuard {
    /// The site and how many active owners it had.
    before: Option<(Uuid, i64)>,
}

impl OwnerGuard {
    /// Lock and count, on the transaction that will make the change.
    ///
    /// # Errors
    ///
    /// When a statement fails.
    pub async fn begin(conn: &mut sqlx::PgConnection) -> Result<Self> {
        let Some(tenant) = crate::services::people::site() else {
            return Ok(Self { before: None });
        };
        sqlx::query("SELECT pg_advisory_xact_lock(9402, hashtext($1::text))")
            .bind(tenant)
            .execute(&mut *conn)
            .await
            .context("failed to lock the owner guard")?;
        let owners = Self::count(conn, tenant).await?;
        Ok(Self {
            before: Some((tenant, owners)),
        })
    }

    async fn count(conn: &mut sqlx::PgConnection, tenant: Uuid) -> Result<i64> {
        sqlx::query_scalar(ACTIVE_OWNER_COUNT)
            .bind(tenant)
            .fetch_one(&mut *conn)
            .await
            .context("failed to count the site's owners")
    }

    /// Refuse now, before anything is done, when removing `user` would take
    /// the last active owner away. For a deletion, which ends sessions and
    /// runs plugins before its row goes.
    ///
    /// # Errors
    ///
    /// [`LastOwner`], or a statement's failure.
    pub async fn refuse_losing(
        &self,
        conn: &mut sqlx::PgConnection,
        user: Uuid,
        action: &'static str,
    ) -> Result<()> {
        let Some((tenant, 1)) = self.before else {
            return Ok(());
        };
        let is_the_owner: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM users u \
             JOIN user_tenant_role utr ON utr.user_id = u.id AND utr.tenant_id = u.tenant_id \
             JOIN user_tenant ut ON ut.user_id = u.id AND ut.tenant_id = u.tenant_id \
               AND ut.is_active \
             JOIN roles r ON r.id = utr.role_id AND r.tenant_id = u.tenant_id \
             WHERE u.id = $1 AND u.tenant_id = $2 AND u.status = 1 \
               AND r.machine_name = 'owner')",
        )
        .bind(user)
        .bind(tenant)
        .fetch_one(&mut *conn)
        .await
        .context("failed to read whether the account is the site's owner")?;
        if is_the_owner {
            return Err(LastOwner { action }.into());
        }
        Ok(())
    }

    /// Count again after the change; refuse with `action` when it took the
    /// last active owner away. A site that had none is never refused. The
    /// caller rolls its transaction back on `Err` and may downcast the error
    /// to [`LastOwner`].
    ///
    /// # Errors
    ///
    /// [`LastOwner`], or a statement's failure.
    pub async fn finish(self, conn: &mut sqlx::PgConnection, action: &'static str) -> Result<()> {
        let Some((tenant, before)) = self.before else {
            return Ok(());
        };
        if before > 0 && Self::count(conn, tenant).await? == 0 {
            return Err(LastOwner { action }.into());
        }
        Ok(())
    }
}

/// Disable (`enabled = false`) or enable the site `machine_name`.
///
/// A disabled site answers `503` "not available" to everyone but its own
/// members (`crate::middleware::tenant::refuse_on_disabled_site`). The change
/// bumps the domain map's generation, which carries which sites are
/// disabled and who their members are, so every server applies it at once,
/// with no restart. Returns whether the site's state changed.
pub async fn set_enabled(pool: &PgPool, machine_name: &str, enabled: bool) -> Result<bool> {
    let tenant = find_site(pool, machine_name).await?;
    let changed = sqlx::query("UPDATE tenant SET status = $2 WHERE id = $1 AND status <> $2")
        .bind(tenant.id)
        .bind(enabled)
        .execute(pool)
        .await
        .context("failed to change the site's state")?
        .rows_affected()
        > 0;
    bump(CacheKind::TenantDomains);
    Ok(changed)
}

/// The tenant whose limits `trovato site limits <machine_name>` changes: a
/// site, or the network itself (its machine name `default`), which has a
/// cache share and no request or write budget (BG66c).
///
/// # Errors
///
/// When there is no such tenant, or `limits` gives the network a budget.
async fn limits_target(
    pool: &PgPool,
    machine_name: &str,
    limits: SiteRateLimits,
) -> Result<Tenant> {
    let tenant = Tenant::find_by_machine_name(pool, machine_name)
        .await?
        .with_context(|| format!("no such site: {machine_name}"))?;
    if tenant.id == DEFAULT_TENANT_ID && (limits.requests.is_some() || limits.writes.is_some()) {
        bail!(
            "the network has no request or write budget (its host is bounded per address); \
             only --cache-share applies to it"
        );
    }
    Ok(tenant)
}

/// Refuse a budget of 0 and a share outside 1 to 100.
fn check_limits(limits: SiteRateLimits) -> Result<()> {
    if limits.requests == Some(0) || limits.writes == Some(0) {
        bail!("a site's budget is at least 1 a minute; leave it out for the install default");
    }
    if limits
        .cache_share
        .is_some_and(|share| !(1..=100).contains(&share))
    {
        bail!("a cache share is a percentage from 1 to 100; leave it out for the install default");
    }
    Ok(())
}

/// A site's own rate limit budgets (BG66a) and cache share (BG66c), as
/// `trovato site limits` reports them: each `None` when the site has the
/// install wide default. `default` names the network, which has only a
/// share.
///
/// # Errors
///
/// When there is no such site, or the read fails.
pub async fn rate_limits(pool: &PgPool, machine_name: &str) -> Result<SiteRateLimits> {
    let tenant = limits_target(pool, machine_name, SiteRateLimits::default()).await?;
    let stored: Option<serde_json::Value> =
        sqlx::query_scalar("SELECT data -> 'rate_limit' FROM tenant WHERE id = $1")
            .bind(tenant.id)
            .fetch_one(pool)
            .await
            .context("failed to read the site's rate limits")?;
    Ok(stored
        .and_then(|value| serde_json::from_value(value).ok())
        .unwrap_or_default())
}

/// Set a site's own rate limit budgets (BG66a) and cache share (BG66c):
/// requests and writes a minute and a percentage, each `None` for the
/// install wide default (`rate_limit.site`, `rate_limit.site_writes`,
/// `rate_limit.site_cache_share`). All `None` removes the site's own. The
/// network (`default`) takes only a share.
/// Stored in `tenant.data`, read into every server's tenant directory on the
/// `TenantDomains` bump this sends, so it holds on every server within the
/// cache generation poll, and within the directory's refresh period on a
/// server that missed the bump.
///
/// # Errors
///
/// When there is no such site, a count is 0 (which would refuse every
/// request to the site, its operator's included), a share is outside 1 to
/// 100, the network is given a budget, or the write fails.
pub async fn set_rate_limits(
    pool: &PgPool,
    machine_name: &str,
    limits: SiteRateLimits,
) -> Result<()> {
    check_limits(limits)?;
    let tenant = limits_target(pool, machine_name, limits).await?;
    let stored = serde_json::to_value(limits).context("failed to encode the rate limits")?;
    sqlx::query(
        "UPDATE tenant SET data = CASE WHEN $2::jsonb = '{}'::jsonb \
             THEN COALESCE(data, '{}'::jsonb) - 'rate_limit' \
             ELSE jsonb_set(COALESCE(data, '{}'::jsonb), '{rate_limit}', $2::jsonb) END \
         WHERE id = $1",
    )
    .bind(tenant.id)
    .bind(stored)
    .execute(pool)
    .await
    .context("failed to store the site's rate limits")?;
    bump(CacheKind::TenantDomains);
    Ok(())
}

/// Change some of a site's own rate limit budgets (BG66a) and leave the
/// rest as stored: each `Some` in `change` is set, each `None` is kept. The
/// merge is one `UPDATE`, so two operators changing different budgets of one
/// site at once both keep their change, which a read, a merge here and a
/// whole write ([`set_rate_limits`]) would not. Returns the budgets stored
/// after the change.
///
/// # Errors
///
/// When there is no such site, a count is 0, a share is outside 1 to 100,
/// the network is given a budget, or the write fails.
pub async fn update_rate_limits(
    pool: &PgPool,
    machine_name: &str,
    change: SiteRateLimits,
) -> Result<SiteRateLimits> {
    check_limits(change)?;
    let tenant = limits_target(pool, machine_name, change).await?;
    // Only the fields being set: a `None` is not serialized, so `||` keeps
    // whatever the stored object has for it.
    let patch = serde_json::to_value(change).context("failed to encode the rate limits")?;
    let stored: Option<serde_json::Value> = sqlx::query_scalar(
        "UPDATE tenant SET data = jsonb_set(COALESCE(data, '{}'::jsonb), '{rate_limit}', \
             COALESCE(data -> 'rate_limit', '{}'::jsonb) || $2::jsonb) \
         WHERE id = $1 RETURNING data -> 'rate_limit'",
    )
    .bind(tenant.id)
    .bind(patch)
    .fetch_one(pool)
    .await
    .context("failed to store the site's rate limits")?;
    bump(CacheKind::TenantDomains);
    Ok(stored
        .and_then(|value| serde_json::from_value(value).ok())
        .unwrap_or_default())
}

/// The BG69 migration, which gave every site permission its current name.
#[cfg(test)]
pub(crate) const SITE_RENAME_MIGRATION: &str =
    include_str!("../../migrations/20261231003100_incompatible_site_replaces_blog.sql");

/// `sql` (an applied migration's text) with every permission name the BG69
/// migration renames ([`crate::models::role::RENAMED_SITE_PERMISSIONS`])
/// written as that migration leaves it, so a test can compare what an older
/// migration granted with what the code grants today. Whether the migration
/// renames exactly these is checked by
/// `the_rename_migration_renames_every_renamed_site_permission`, and what it
/// leaves in the database by `site_implicit_roles_test`.
#[cfg(test)]
pub(crate) fn with_site_permission_names(sql: &str) -> String {
    let mut out = sql.to_string();
    for current in crate::models::role::RENAMED_SITE_PERMISSIONS {
        if let Some(old) = old_permission_name(current) {
            out = out.replace(&format!("'{old}'"), &format!("'{current}'"));
        }
    }
    out
}

/// The name `current` had before the BG69 migration: the inverse of
/// [`crate::models::role::renamed_site_permission`].
#[cfg(test)]
fn old_permission_name(current: &str) -> Option<String> {
    let old = current.replacen("site", "blog", 1);
    (crate::models::role::renamed_site_permission(&old) == Some(current)).then_some(old)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::models::role::is_network_only;

    /// The BG69 migration renames exactly the permissions the code knows as
    /// renamed, each to its current name, which is a kernel permission.
    #[test]
    fn the_rename_migration_renames_every_renamed_site_permission() {
        use crate::models::role::{KERNEL_PERMISSIONS, RENAMED_SITE_PERMISSIONS};
        let pairs: Vec<&str> = SITE_RENAME_MIGRATION
            .lines()
            .map(str::trim)
            // A pair of the rename's table, not the implicit roles' list.
            .filter(|l| l.starts_with("('") && l.contains("', '") && !l.contains("::uuid"))
            .collect();
        assert_eq!(pairs.len(), RENAMED_SITE_PERMISSIONS.len(), "{pairs:?}");
        for current in RENAMED_SITE_PERMISSIONS {
            assert!(KERNEL_PERMISSIONS.contains(current), "{current}");
            let old = old_permission_name(current).expect("an old name");
            assert!(
                pairs
                    .iter()
                    .any(|l| l.starts_with(&format!("('{old}', '{current}')"))),
                "the migration renames {old:?} to {current:?}"
            );
        }
    }

    /// An old permission name is refused with its new name, and nothing
    /// else is.
    #[test]
    fn an_old_site_permission_name_is_refused_with_its_new_name() {
        for current in crate::models::role::RENAMED_SITE_PERMISSIONS {
            let old = old_permission_name(current).expect("an old name");
            let err = refuse_renamed(&[old.as_str()]).expect_err("the old name was accepted");
            assert!(err.to_string().contains(current), "{err}");
            assert!(refuse_renamed(&[current]).is_ok(), "{current}");
        }
        assert!(refuse_renamed(&["create blog content", "access content"]).is_ok());
    }

    #[test]
    fn no_seeded_role_holds_a_network_only_permission() {
        for (name, permissions) in SEEDED_ROLES {
            for p in *permissions {
                assert!(!is_network_only(p), "{name} holds network only {p}");
            }
        }
    }

    #[test]
    fn network_only_permissions_are_refused() {
        for p in [
            "administer site",
            "administer text formats",
            "use full_html",
            "use some_new_format",
            "administer users",
            "administer themes",
        ] {
            assert!(
                refuse_network_only(Uuid::nil(), &[p]).is_err(),
                "{p} was accepted"
            );
        }
        assert!(
            refuse_network_only(
                Uuid::nil(),
                &[
                    "edit any content",
                    "use filtered_html",
                    "use ai",
                    "configure ai",
                    "view ai usage",
                    "use stages",
                    "publish stages",
                    "administer site stages",
                ]
            )
            .is_ok()
        );
    }

    /// Sites that existed before site roles get them from the migration,
    /// which lists the seeded roles in SQL: the two lists must agree, or an
    /// existing site's owner holds something other than a new site's owner.
    #[test]
    fn the_migration_seeds_existing_sites_with_the_same_roles() {
        const STAGES: [&str; 3] = [
            crate::stage::ADMINISTER_SITE_STAGES,
            "use stages",
            "publish stages",
        ];
        const PART_NINE: [&str; 3] = [
            "administer site item types",
            "administer site gathers",
            "administer site text formats",
        ];
        let migration = with_site_permission_names(include_str!(
            "../../migrations/20261231000500_blog_roles.sql"
        ));
        let seeded: std::collections::BTreeSet<(String, String)> = migration
            .lines()
            .filter_map(|line| {
                let row = line.trim().strip_prefix("('")?;
                let row = row.trim_end_matches([',', ';']).strip_suffix("')")?;
                let (role, permission) = row.split_once("', '")?;
                Some((role.to_string(), permission.to_string()))
            })
            .collect();
        // `create content` was seeded then and is no permission now: a later
        // migration put `create {type} content` in its place, checked in
        // `create_content_migration_test`.
        let seeded: std::collections::BTreeSet<(String, String)> = seeded
            .into_iter()
            .filter(|(_, p)| p != crate::models::role::RETIRED_CREATE_CONTENT)
            .collect();
        let expected: std::collections::BTreeSet<(String, String)> = SEEDED_ROLES
            .iter()
            .flat_map(|(role, permissions)| {
                permissions
                    .iter()
                    // Granted to existing sites' owners by the part 9
                    // migration, checked below.
                    .filter(|p| !PART_NINE.contains(p))
                    // Granted to existing sites' owners by the part 10
                    // migration, checked in `plugin::site_plugins`.
                    .filter(|p| **p != crate::plugin::site_plugins::ADMINISTER_SITE_PLUGINS)
                    // Granted to existing sites' owners and authors by the
                    // files move, checked in `media_move_test`.
                    .filter(|p| !p.ends_with(" media") && **p != "access media overview")
                    // Granted to existing sites' owners by BG65's migration,
                    // checked below.
                    .filter(|p| **p != crate::models::role::ADMINISTER_SITE_GROUP_TYPES)
                    // Granted to existing sites' owners by BG146's migration,
                    // which `tests/site_settings_test.rs` runs.
                    .filter(|p| **p != crate::services::site_settings::ADMINISTER_SITE_SETTINGS)
                    // Granted to existing sites' owners by BG151's migration,
                    // which `tests/site_tiles_test.rs` runs.
                    .filter(|p| **p != crate::services::tile_edit::ADMINISTER_SITE_TILES)
                    // Granted to existing sites' owners by BG79's migration,
                    // which `tests/site_main_menu_test.rs` runs.
                    .filter(|p| **p != crate::services::site_menu::ADMINISTER_SITE_MENUS)
                    // Granted to existing sites' owners by BG57s26's migration,
                    // which `tests/site_audit_test.rs` runs.
                    .filter(|p| **p != crate::models::role::VIEW_SITE_AUDIT_TRAIL)
                    // Granted to existing sites' owners by BG57s9's migration,
                    // which `tests/site_stages_upgrade_test.rs` runs.
                    .filter(|p| !STAGES.contains(p))
                    .map(|p| ((*role).to_string(), (*p).to_string()))
            })
            .collect();
        assert_eq!(seeded, expected);
        let part_nine = with_site_permission_names(include_str!(
            "../../migrations/20261231001000_blog_item_type.sql"
        ));
        for p in PART_NINE {
            assert!(part_nine.contains(&format!("('{p}')")), "{p}");
            assert!(OWNER_PERMISSIONS.contains(&p));
        }
        assert!(
            migration.contains(&DEFAULT_TENANT_ID.to_string()),
            "the migration must skip the default tenant"
        );
        let group_types = include_str!("../../migrations/20261231003365_site_group_types.sql");
        assert!(group_types.contains(&format!(
            "'{}'",
            crate::models::role::ADMINISTER_SITE_GROUP_TYPES
        )));
        assert!(group_types.contains(&DEFAULT_TENANT_ID.to_string()));
        assert!(OWNER_PERMISSIONS.contains(&crate::models::role::ADMINISTER_SITE_GROUP_TYPES));
        for own in [
            crate::services::site_settings::ADMINISTER_SITE_SETTINGS,
            crate::services::tile_edit::ADMINISTER_SITE_TILES,
            crate::services::site_menu::ADMINISTER_SITE_MENUS,
            crate::models::role::VIEW_SITE_AUDIT_TRAIL,
            STAGES[0],
            STAGES[1],
            STAGES[2],
        ] {
            for (role, permissions) in SEEDED_ROLES {
                assert_eq!(permissions.contains(&own), *role == OWNER, "{role} {own}");
            }
        }
    }

    #[test]
    fn a_site_role_name_has_no_at_sign() {
        assert!(validate_role_name("editor").is_ok());
        assert!(validate_role_name("editor@x").is_err());
        assert!(validate_role_name("").is_err());
        assert!(validate_role_name(" editor").is_err());
    }
}
