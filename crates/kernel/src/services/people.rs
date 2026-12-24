//! Who may manage which accounts, and what of each (BG138).
//!
//! The People screens (`routes::admin_user`) and the account tools
//! (`tools::user_ops`) serve two kinds of administrator with one set of rules:
//!
//! - on the network host and a single site, a holder of `administer users`,
//!   over the network's accounts and roles;
//! - on a site's own host, a holder of `administer site members`, over that
//!   site's accounts and that site's own roles, and nothing else.
//!
//! Which accounts there are follows from the request's scope: every account
//! read is the tenant's, so an account of another site or of the network is
//! no account at all here. What may be done to one follows from
//! [`Authority`]: a non-administrator acts only within the permissions they
//! hold themselves.

use std::collections::HashSet;

use crate::models::{Role, User};
use crate::state::AppState;
use crate::tap::UserContext;

/// The permission that manages the accounts of the network or a single site.
/// Network only: no site role may hold it.
pub const ADMINISTER_USERS: &str = "administer users";
/// The permission that manages a site's own accounts, on the site's own host.
pub const ADMINISTER_SITE_MEMBERS: &str = "administer site members";

/// The site whose own host this request is on, `None` on the network host,
/// on a single site and outside a request.
pub fn site() -> Option<uuid::Uuid> {
    crate::tenant_scope::site_host_tenant()
        .filter(|tenant| *tenant != crate::models::tenant::DEFAULT_TENANT_ID)
}

/// The permission that opens the People screens here.
///
/// Not an entry of [`crate::models::role::SITE_COUNTERPARTS`], which answers
/// for every gate that names `administer users`, a plugin's included: only
/// the kernel's own account screens are scoped to a site.
pub fn permission_here() -> &'static str {
    if site().is_some() {
        ADMINISTER_SITE_MEMBERS
    } else {
        ADMINISTER_USERS
    }
}

/// What an actor may hand out, take away, or act on through these screens.
///
/// `administer users` and `administer site members` are grantable
/// permissions, and everything these screens write is made of permissions: a
/// role carries them, an account holds them, the grid assigns them. So one
/// rule covers all of it: a non-administrator may act only within the
/// permissions they already hold, and can hand out what they have and no
/// more. An administrator is unrestricted, as they are everywhere else.
///
/// The rule is applied to a role's membership, to a role's deletion, to each
/// box on the permission grid, and to an account
/// ([`Authority::may_act_on`]). It lives here, in [`Authority::covers`], so
/// the four cannot drift apart.
pub enum Authority {
    /// An administrator: the network's, or on a site's own host a holder of
    /// the site's own role with the every permission setting.
    Unrestricted,
    /// Anyone else: exactly the permissions they hold.
    Holds(HashSet<String>),
}

impl Authority {
    /// The actor's authority, loaded once per request.
    ///
    /// # Errors
    ///
    /// When the actor's permissions cannot be read: an error rather than an
    /// empty set, so that every caller has to decide, visibly, to refuse.
    pub async fn of(state: &AppState, actor: &User) -> anyhow::Result<Self> {
        if state.permissions().is_administrator(actor).await {
            return Ok(Self::Unrestricted);
        }
        let access = state.permissions().user_access(actor).await?;
        // A site's own administrator role is every permission on that site,
        // where every account and role in reach is the site's.
        if access.is_admin && access.site_admin && actor.credential_grant.is_none() {
            return Ok(Self::Unrestricted);
        }
        Ok(Self::Holds(access.permissions))
    }

    /// The authority of a context whose permissions are already loaded and
    /// already narrowed by its credential: a tool call's.
    pub fn of_context(user: &UserContext) -> Self {
        if user.is_admin() {
            Self::Unrestricted
        } else {
            Self::Holds(user.permissions.iter().cloned().collect())
        }
    }

    /// Whether this authority may grant, revoke or delete `role`: a role with
    /// the every permission setting only an administrator may, whatever its
    /// listed permissions; any other role by the permissions it lists.
    pub fn covers_role(&self, role: &Role, permissions: &[String]) -> bool {
        match self {
            Self::Unrestricted => true,
            Self::Holds(_) => !role.is_admin && self.covers(permissions),
        }
    }

    /// Whether every one of `permissions` is within this authority.
    pub fn covers<'a>(&self, permissions: impl IntoIterator<Item = &'a String>) -> bool {
        match self {
            Self::Unrestricted => true,
            Self::Holds(held) => permissions.into_iter().all(|p| held.contains(p)),
        }
    }

    /// Whether this authority may edit, reset, unlock, block or delete
    /// `target`: an administrator may act on anyone; nobody else may act on
    /// an administrator, whose authority is not a set of permissions at all;
    /// otherwise the actor must hold every permission the target holds.
    /// Without this, the permission to manage accounts would reach every
    /// account through the password and email fields, administrators included.
    ///
    /// Fails closed: a permission set that cannot be loaded is a refusal.
    pub async fn may_act_on(&self, state: &AppState, target: &User) -> bool {
        if matches!(self, Self::Unrestricted) {
            return true;
        }
        // The target's roles, whoever is asking: a token's narrowing is the
        // actor's and does not apply.
        match state.permissions().user_access(target).await {
            Ok(access) => !access.is_admin && self.covers(&access.permissions),
            Err(e) => {
                tracing::error!(error = %e, target = %target.id, "failed to load the target's permissions");
                false
            }
        }
    }
}

/// Whether `actor` may edit, reset, unlock, block or delete `target`
/// ([`Authority::may_act_on`]). Fails closed.
pub async fn may_act_on(state: &AppState, actor: &User, target: &User) -> bool {
    match Authority::of(state, actor).await {
        Ok(authority) => authority.may_act_on(state, target).await,
        Err(e) => {
            tracing::error!(error = %e, actor = %actor.id, "failed to load the actor's permissions");
            false
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::tenant_scope::{Scope, scope};
    use uuid::Uuid;

    fn held(names: &[&str]) -> Authority {
        Authority::Holds(names.iter().map(|n| (*n).to_string()).collect())
    }

    fn set(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| (*n).to_string()).collect()
    }

    #[test]
    fn an_administrator_covers_anything() {
        assert!(Authority::Unrestricted.covers(&set(&["administer site", "anything"])));
    }

    #[test]
    fn a_delegate_covers_only_what_they_hold() {
        let authority = held(&["administer users", "access content"]);
        assert!(authority.covers(&set(&["access content"])));
        assert!(authority.covers(&set(&["administer users", "access content"])));
        assert!(!authority.covers(&set(&["access content", "administer site"])));
    }

    #[test]
    fn nothing_is_covered_by_anyone() {
        assert!(held(&[]).covers(&set(&[])));
    }

    #[tokio::test]
    async fn the_site_permission_opens_people_on_a_sites_own_host_only() {
        assert_eq!(permission_here(), ADMINISTER_USERS);
        let network = crate::models::tenant::DEFAULT_TENANT_ID;
        for (tenant, network_host, expected) in [
            (network, true, ADMINISTER_USERS),
            (network, false, ADMINISTER_USERS),
            (Uuid::now_v7(), false, ADMINISTER_SITE_MEMBERS),
        ] {
            let here = scope(
                Scope {
                    tenant,
                    network_host,
                },
                async { permission_here() },
            )
            .await;
            assert_eq!(here, expected);
        }
    }
}
