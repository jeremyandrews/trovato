//! Blog roles, membership and disabling a blog (hosted tenancy part 8).
//!
//! A blog role is an ordinary Trovato role (`roles`, `role_permissions`)
//! that belongs to one blog (`roles.tenant_id`), assigned to that blog's
//! members on that blog only (`user_tenant_role`). A user's effective roles
//! on a request are their network wide roles plus what they are assigned on
//! the request's blog ([`crate::permissions::PermissionService`] reads
//! both), so every permission check, group role mapping and `bypass group
//! access` read them with no change of their own. See
//! `docs/design/hosted-tenancy.md`, "Roles".
//!
//! Every blog starts with [`OWNER`], [`AUTHOR`] and [`MODERATOR`] (seeded by
//! [`crate::services::tenant_service::create_blog`]) and may add its own
//! with [`add_role`]. It also starts with its own [`ANONYMOUS`] and
//! [`AUTHENTICATED`] roles, which nobody is assigned: on the blog's own host
//! every visitor holds the first and every signed in account the second, in
//! place of the network's roles of those names (BG52b). They are seeded
//! holding what the network's roles grant that a blog role may hold, so a
//! new blog lets everyone do what they could before until a grant is taken
//! away with [`remove_permissions`]. No blog role holds a network only permission
//! ([`crate::models::role::is_network_only`]): refused here when granted,
//! and dropped again when read.
//!
//! These functions take a pool, not the server's state, so `trovato blog`
//! calls the same ones the admin screens will. Each bumps the generations it
//! affects; a caller holding a [`crate::permissions::PermissionService`]
//! clears its own copy at once with `invalidate_all`.

use anyhow::{Context, Result, bail};
use sqlx::PgPool;
use uuid::Uuid;

use crate::cache::generation::{CacheKind, bump};
use crate::models::role::is_network_only;
use crate::models::role::well_known::{
    ANONYMOUS_ROLE_ID, ANONYMOUS_ROLE_NAME, AUTHENTICATED_ROLE_ID, AUTHENTICATED_ROLE_NAME,
};
use crate::models::tenant::{DEFAULT_TENANT_ID, Tenant};

/// The blog role every blog's creator holds: everything on the blog's
/// content, its members and its groups.
pub const OWNER: &str = "owner";
/// The blog role that writes: their own content and comments on it.
pub const AUTHOR: &str = "author";
/// The blog role that moderates comments.
pub const MODERATOR: &str = "moderator";

/// What [`OWNER`] holds on its blog.
pub const OWNER_PERMISSIONS: &[&str] = &[
    "access content",
    "search content",
    "create content",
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
    "administer comments",
    "post comments",
    "edit own comments",
    "delete own comments",
    "skip comment approval",
    "administer redirects",
    "administer groups",
    "bypass group access",
    "view own blog mail",
    "administer blog members",
    "administer blog item types",
    "administer blog gathers",
    "administer blog text formats",
    "administer blog plugins",
    "use filtered_html",
    "use page builder",
];

/// What [`AUTHOR`] holds on its blog.
pub const AUTHOR_PERMISSIONS: &[&str] = &[
    "access content",
    "search content",
    "create content",
    "edit own content",
    "delete own content",
    "publish content",
    "view own unpublished content",
    "access content overview",
    "access files",
    "post comments",
    "edit own comments",
    "delete own comments",
    "use filtered_html",
    "use page builder",
];

/// What [`MODERATOR`] holds on its blog.
pub const MODERATOR_PERMISSIONS: &[&str] = &[
    "access content",
    "administer comments",
    "post comments",
    "skip comment approval",
];

/// The blog role every visitor holds on the blog's own host, signed in or
/// not; in place of the network's `anonymous user` there.
pub const ANONYMOUS: &str = ANONYMOUS_ROLE_NAME;
/// The blog role every signed in account holds on the blog's own host, in
/// place of the network's `authenticated user` there.
pub const AUTHENTICATED: &str = AUTHENTICATED_ROLE_NAME;

/// A blog's two implicit roles, each with the network role it is seeded
/// from: held by everyone the network role is held by, on the blog's own
/// host, and assigned to nobody.
pub const IMPLICIT_ROLES: [(&str, Uuid); 2] = [
    (ANONYMOUS, ANONYMOUS_ROLE_ID),
    (AUTHENTICATED, AUTHENTICATED_ROLE_ID),
];

/// Whether `name` is one of a blog's [`IMPLICIT_ROLES`], which nobody is
/// assigned.
pub fn is_implicit(name: &str) -> bool {
    IMPLICIT_ROLES.iter().any(|(implicit, _)| *implicit == name)
}

/// The roles every blog is created with, and what each holds.
pub const SEEDED_ROLES: &[(&str, &[&str])] = &[
    (OWNER, OWNER_PERMISSIONS),
    (AUTHOR, AUTHOR_PERMISSIONS),
    (MODERATOR, MODERATOR_PERMISSIONS),
];

/// A blog role's storage key in `roles.name`, which is unique network wide
/// (every plugin migration's `ON CONFLICT (name)` names that key): the role's
/// name on its blog, then `@` and the blog's id. The name the role is known
/// by, on its blog and to group types, is `roles.local_name`.
fn storage_name(tenant: Uuid, name: &str) -> String {
    format!("{name}@{tenant}")
}

/// A role name a blog may use: what a role name is anywhere (not empty, no
/// longer than the column), and no `@`, which the storage key reserves.
fn validate_role_name(name: &str) -> Result<()> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed != name {
        bail!("a role name may not be empty or start or end with a space");
    }
    if name.len() > 200 || name.contains('@') {
        bail!("a blog role name is at most 200 bytes and has no `@`");
    }
    Ok(())
}

/// Refuse every network only permission in `permissions`.
fn refuse_network_only(tenant: Uuid, permissions: &[&str]) -> Result<()> {
    // `use <format>` for a format the blog owns is its own, not the network's.
    if let Some(p) = permissions
        .iter()
        .find(|p| is_network_only(p) && !crate::models::role::is_blog_format_permission(tenant, p))
    {
        bail!("{p:?} is a network permission and no blog role may hold it");
    }
    Ok(())
}

/// The blog `machine_name` names. Never the default tenant: that is the
/// network itself, whose roles are the network's (`trovato user role-add`).
pub async fn find_blog(pool: &PgPool, machine_name: &str) -> Result<Tenant> {
    let tenant = Tenant::find_by_machine_name(pool, machine_name)
        .await?
        .with_context(|| format!("no such blog: {machine_name}"))?;
    if tenant.id == DEFAULT_TENANT_ID {
        bail!("the default tenant is the network itself; its roles are the network's");
    }
    Ok(tenant)
}

/// Create `name` on `tenant` holding `permissions`, on `conn`. Returns the
/// role's id. Used by blog creation (in its transaction) and [`add_role`].
pub async fn create_role_in(
    conn: &mut sqlx::PgConnection,
    tenant: Uuid,
    name: &str,
    permissions: &[&str],
) -> Result<Uuid> {
    validate_role_name(name)?;
    refuse_network_only(tenant, permissions)?;
    // An existing row of the storage name is this blog's role only when it
    // belongs to this blog: a network role that happens to hold the name is
    // never updated, so it can never be given the blog role's permissions.
    let id: Option<Uuid> = sqlx::query_scalar(
        "INSERT INTO roles (id, name, tenant_id, local_name) VALUES ($1, $2, $3, $4) \
         ON CONFLICT (name) DO UPDATE SET name = EXCLUDED.name \
         WHERE roles.tenant_id = EXCLUDED.tenant_id RETURNING id",
    )
    .bind(Uuid::now_v7())
    .bind(storage_name(tenant, name))
    .bind(tenant)
    .bind(name)
    .fetch_optional(&mut *conn)
    .await
    .context("failed to create the blog role")?;
    let id = id.with_context(|| {
        format!("the role name {name:?} is taken by a network role on this install")
    })?;
    for permission in permissions {
        crate::models::Role::add_permission(&mut *conn, id, permission).await?;
    }
    Ok(id)
}

/// Seed [`SEEDED_ROLES`] on a new blog and make `owner` a member holding
/// [`OWNER`], on the blog creation's own transaction. The blog's
/// [`IMPLICIT_ROLES`] are seeded too, each holding what the network's role of
/// that name grants now that a blog role may hold (never a network only
/// permission, which the network's role keeps granting on the blog).
pub async fn seed_blog_in(conn: &mut sqlx::PgConnection, tenant: Uuid, owner: Uuid) -> Result<()> {
    let mut owner_role = None;
    for (name, permissions) in SEEDED_ROLES {
        let id = create_role_in(conn, tenant, name, permissions).await?;
        if *name == OWNER {
            owner_role = Some(id);
        }
    }
    seed_implicit_roles_in(conn, tenant).await?;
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

/// Seed the blog `tenant`'s [`IMPLICIT_ROLES`] on `conn`, each holding what
/// the network's role of that name grants now that a blog role may hold, as
/// well as anything it already holds. Part of [`seed_blog_in`]; called alone
/// for a blog made some other way.
pub async fn seed_implicit_roles_in(conn: &mut sqlx::PgConnection, tenant: Uuid) -> Result<()> {
    for (name, network_role) in IMPLICIT_ROLES {
        let grants: Vec<String> = crate::models::Role::get_permissions(&mut *conn, network_role)
            .await?
            .into_iter()
            .filter(|p| !is_network_only(p))
            .collect();
        let grants: Vec<&str> = grants.iter().map(String::as_str).collect();
        create_role_in(conn, tenant, name, &grants).await?;
    }
    Ok(())
}

/// Add a role of the blog's own, or add permissions to one it has: `name`
/// on the blog `machine_name`, holding `permissions` as well as what it
/// already holds. A network only permission is refused, and nothing is
/// written. The role is the blog's alone: it grants nothing on any other
/// blog, and no other blog sees it.
pub async fn add_role(
    pool: &PgPool,
    machine_name: &str,
    name: &str,
    permissions: &[&str],
) -> Result<Uuid> {
    let tenant = find_blog(pool, machine_name).await?;
    let mut tx = pool.begin().await?;
    let id = create_role_in(&mut tx, tenant.id, name, permissions).await?;
    tx.commit().await?;
    bump(CacheKind::Permissions);
    Ok(id)
}

/// Take `permissions` from the blog `machine_name`'s own role `name`. Returns
/// how many it held. Only the blog's own role is touched: a network role of
/// the name is never changed here. Taking `access content` from the blog's
/// [`ANONYMOUS`] role closes the blog's published items to visitors who are
/// not signed in; taking it from [`AUTHENTICATED`] as well closes them to
/// every account that holds no role granting it there.
pub async fn remove_permissions(
    pool: &PgPool,
    machine_name: &str,
    name: &str,
    permissions: &[&str],
) -> Result<u64> {
    let tenant = find_blog(pool, machine_name).await?;
    let role = role_on_blog(pool, tenant.id, name)
        .await?
        .with_context(|| format!("no role {name:?} on blog {machine_name}"))?;
    let removed =
        sqlx::query("DELETE FROM role_permissions WHERE role_id = $1 AND permission = ANY($2)")
            .bind(role)
            .bind(permissions)
            .execute(pool)
            .await
            .context("failed to remove the role's permissions")?
            .rows_affected();
    bump(CacheKind::Permissions);
    Ok(removed)
}

/// The id of the blog's own role named `name`, `None` when it has none. A
/// network role is never assigned on a blog: it is the network's, assigned
/// network wide.
async fn role_on_blog(pool: &PgPool, tenant: Uuid, name: &str) -> Result<Option<Uuid>> {
    sqlx::query_scalar("SELECT id FROM roles WHERE tenant_id = $1 AND local_name = $2")
        .bind(tenant)
        .bind(name)
        .fetch_optional(pool)
        .await
        .context("failed to find the role")
}

/// Add the account named `username_or_email` (its exact username or email
/// address, either case) to the blog `machine_name` as a member holding
/// `roles` there: one or more of the blog's own roles.
///
/// The answer says nothing about whether such an account exists: an unknown
/// name and a known one both return `Ok(())`, and both run the same three
/// statements (the account is resolved once, and each write is conditional
/// on it, writing nothing for an unknown name), so neither the answer nor
/// its timing tells one from the other. An empty role list, an unknown role
/// or an unknown blog is an error, before any account is looked at. The
/// anonymous account is never a member.
pub async fn add_member(
    pool: &PgPool,
    machine_name: &str,
    username_or_email: &str,
    roles: &[&str],
) -> Result<()> {
    if roles.is_empty() {
        bail!("a member holds at least one of the blog's roles");
    }
    if let Some(role) = roles.iter().find(|r| is_implicit(r)) {
        bail!("{role:?} is held by everyone it names on the blog and is assigned to nobody");
    }
    let tenant = find_blog(pool, machine_name).await?;
    let mut role_ids = Vec::with_capacity(roles.len());
    for role in roles {
        role_ids.push(
            role_on_blog(pool, tenant.id, role)
                .await?
                .with_context(|| format!("no role {role:?} on blog {machine_name}"))?,
        );
    }
    let mut tx = pool.begin().await?;
    // One account at most: the exact username first, then the address. Both
    // writes use this one id, so a rename meanwhile cannot split them.
    let account: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM users \
         WHERE id <> '00000000-0000-0000-0000-000000000000' \
           AND (LOWER(name) = LOWER($1) OR (TRIM($1) <> '' AND LOWER(mail) = LOWER($1))) \
         ORDER BY (LOWER(name) = LOWER($1)) DESC LIMIT 1 FOR SHARE",
    )
    .bind(username_or_email)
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
    bump(CacheKind::Permissions);
    // The domain directory holds the members of disabled blogs only.
    if !tenant.status {
        bump(CacheKind::TenantDomains);
    }
    Ok(())
}

/// Remove `user_id` from the blog `machine_name`: their membership and every
/// role they hold there. Whether they were a member is the answer.
pub async fn remove_member(pool: &PgPool, machine_name: &str, user_id: Uuid) -> Result<bool> {
    let tenant = find_blog(pool, machine_name).await?;
    let removed = sqlx::query("DELETE FROM user_tenant WHERE user_id = $1 AND tenant_id = $2")
        .bind(user_id)
        .bind(tenant.id)
        .execute(pool)
        .await
        .context("failed to remove the member")?
        .rows_affected()
        > 0;
    bump(CacheKind::Permissions);
    if !tenant.status {
        bump(CacheKind::TenantDomains);
    }
    Ok(removed)
}

/// One member of a blog, as [`list_members`] shows them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    /// The account.
    pub user_id: Uuid,
    /// Its username.
    pub name: String,
    /// Its email address: a member's own, shown to the blog it joined.
    pub mail: String,
    /// The names of the roles it holds on the blog.
    pub roles: Vec<String>,
}

/// The active members of the blog `tenant` and their roles there, by name:
/// read from the blog's `user_tenant` rows only, never from the network's
/// account list.
pub async fn list_members(pool: &PgPool, tenant: Uuid) -> Result<Vec<Member>> {
    let rows = sqlx::query_as::<_, (Uuid, String, String, Option<Vec<String>>)>(
        "SELECT u.id, u.name, u.mail, \
                ARRAY_AGG(COALESCE(r.local_name, r.name) ORDER BY COALESCE(r.local_name, r.name)) \
                    FILTER (WHERE r.id IS NOT NULL) \
         FROM user_tenant ut \
         JOIN users u ON u.id = ut.user_id \
         LEFT JOIN user_tenant_role utr ON utr.user_id = ut.user_id AND utr.tenant_id = ut.tenant_id \
         LEFT JOIN roles r ON r.id = utr.role_id \
         WHERE ut.tenant_id = $1 AND ut.is_active \
         GROUP BY u.id, u.name, u.mail ORDER BY u.name",
    )
    .bind(tenant)
    .fetch_all(pool)
    .await
    .context("failed to list the blog's members")?;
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

/// The names of the blog `tenant`'s own roles, by name. Another blog's are
/// never listed.
pub async fn list_roles(pool: &PgPool, tenant: Uuid) -> Result<Vec<String>> {
    sqlx::query_scalar(
        "SELECT local_name FROM roles WHERE tenant_id = $1 AND local_name IS NOT NULL \
         ORDER BY local_name",
    )
    .bind(tenant)
    .fetch_all(pool)
    .await
    .context("failed to list the blog's roles")
}

/// Disable (`enabled = false`) or enable the blog `machine_name`.
///
/// A disabled blog answers `503` "not available" to everyone but its own
/// members (`crate::middleware::tenant::refuse_on_disabled_blog`). The change
/// bumps the domain map's generation, which carries which blogs are
/// disabled and who their members are, so every server applies it at once,
/// with no restart. Returns whether the blog's state changed.
pub async fn set_enabled(pool: &PgPool, machine_name: &str, enabled: bool) -> Result<bool> {
    let tenant = find_blog(pool, machine_name).await?;
    let changed = sqlx::query("UPDATE tenant SET status = $2 WHERE id = $1 AND status <> $2")
        .bind(tenant.id)
        .bind(enabled)
        .execute(pool)
        .await
        .context("failed to change the blog's state")?
        .rows_affected()
        > 0;
    bump(CacheKind::TenantDomains);
    Ok(changed)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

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
            "use stages",
            "use ai",
        ] {
            assert!(
                refuse_network_only(Uuid::nil(), &[p]).is_err(),
                "{p} was accepted"
            );
        }
        assert!(
            refuse_network_only(Uuid::nil(), &["edit any content", "use filtered_html"]).is_ok()
        );
    }

    /// Blogs that existed before blog roles get them from the migration,
    /// which lists the seeded roles in SQL: the two lists must agree, or an
    /// existing blog's owner holds something other than a new blog's owner.
    #[test]
    fn the_migration_seeds_existing_blogs_with_the_same_roles() {
        const PART_NINE: [&str; 3] = [
            "administer blog item types",
            "administer blog gathers",
            "administer blog text formats",
        ];
        let migration = include_str!("../../migrations/20261231000500_blog_roles.sql");
        let seeded: std::collections::BTreeSet<(String, String)> = migration
            .lines()
            .filter_map(|line| {
                let row = line.trim().strip_prefix("('")?;
                let row = row.trim_end_matches([',', ';']).strip_suffix("')")?;
                let (role, permission) = row.split_once("', '")?;
                Some((role.to_string(), permission.to_string()))
            })
            .collect();
        let expected: std::collections::BTreeSet<(String, String)> = SEEDED_ROLES
            .iter()
            .flat_map(|(role, permissions)| {
                permissions
                    .iter()
                    // Granted to existing blogs' owners by the part 9
                    // migration, checked below.
                    .filter(|p| !PART_NINE.contains(p))
                    // Granted to existing blogs' owners by the part 10
                    // migration, checked in `plugin::blog_plugins`.
                    .filter(|p| **p != crate::plugin::blog_plugins::ADMINISTER_BLOG_PLUGINS)
                    .map(|p| ((*role).to_string(), (*p).to_string()))
            })
            .collect();
        assert_eq!(seeded, expected);
        let part_nine = include_str!("../../migrations/20261231001000_blog_item_type.sql");
        for p in PART_NINE {
            assert!(part_nine.contains(&format!("('{p}')")), "{p}");
            assert!(OWNER_PERMISSIONS.contains(&p));
        }
        assert!(
            migration.contains(&DEFAULT_TENANT_ID.to_string()),
            "the migration must skip the default tenant"
        );
    }

    /// The migration seeding existing blogs' implicit roles filters the
    /// network's grants with the network only lists as they stood when it
    /// was written. A permission made network only later is dropped when a
    /// blog role is read, so a copy it made is never held; list such a
    /// permission in `ADDED_SINCE` rather than editing the migration.
    #[test]
    fn the_implicit_roles_migration_skips_every_network_only_permission() {
        const ADDED_SINCE: [&str; 0] = [];
        let migration = include_str!("../../migrations/20261231002100_blog_implicit_roles.sql");
        let listed = |table: &str| -> std::collections::BTreeSet<String> {
            let start = migration
                .find(&format!("INSERT INTO {table} (permission) VALUES"))
                .expect("the list");
            migration[start..]
                .lines()
                .skip(1)
                .map_while(|line| {
                    let row = line.trim().strip_prefix("('")?;
                    Some(row.split_once("')")?.0.to_string())
                })
                .collect()
        };
        let network_only: std::collections::BTreeSet<String> =
            crate::models::role::NETWORK_ONLY_PERMISSIONS
                .iter()
                .filter(|p| !ADDED_SINCE.contains(p))
                .map(|p| (*p).to_string())
                .collect();
        assert_eq!(listed("blog_implicit_network_only"), network_only);
        let usable: std::collections::BTreeSet<String> =
            crate::models::role::BLOG_USABLE_FORMAT_PERMISSIONS
                .iter()
                .map(|p| (*p).to_string())
                .collect();
        assert_eq!(listed("blog_implicit_usable_format"), usable);
        assert!(migration.contains(&DEFAULT_TENANT_ID.to_string()));
        for (name, id) in IMPLICIT_ROLES {
            assert!(migration.contains(&format!("'{name}'")), "{name}");
            assert!(migration.contains(&format!("'{id}'")), "{id}");
        }
    }

    #[test]
    fn a_blog_role_name_has_no_at_sign() {
        assert!(validate_role_name("editor").is_ok());
        assert!(validate_role_name("editor@x").is_err());
        assert!(validate_role_name("").is_err());
        assert!(validate_role_name(" editor").is_err());
    }
}
