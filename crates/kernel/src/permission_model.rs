//! The permission model: one pure function says whether a principal holds a
//! permission (B402).
//!
//! The rule is the same for every principal, anonymous included: nothing is
//! allowed unless the site configured it. A principal holds the permissions
//! its roles grant, intersected with its token's scope when it acts through a
//! token. Two principals bypass the role table: an administrator (the
//! `users.is_admin` column, dropped by a token that lacks `full`) and the
//! kernel's background principal. Background is never built from a request.
//!
//! Everything here is pure: no database, no cache, no clock. The loaders
//! (`PermissionService`) fetch role grants and hand them in; the request
//! paths (`UserContext::can`, `PermissionService::user_has_permission`) build a
//! [`Principal`] and ask [`Principal::allows`]. The scope table is
//! [`crate::auth_scope::required_scope`]; this module does not copy it.
//!
//! # Write permissions
//!
//! [`WRITE_PERMISSION_MARKERS`] and [`is_write_permission`] classify which
//! permissions let a principal change state. The classification is plain data
//! so a proof tool can mirror it. It is used by the property tests and the
//! route walk, not by any decision: a decision never depends on the class.

use std::collections::{BTreeMap, BTreeSet};

use uuid::Uuid;

use crate::auth_scope::{Scope, scope_grants};
use crate::models::role::well_known;

/// A role's id.
pub type RoleId = Uuid;

/// Every role's grants: role id to the permission names it grants.
pub type RoleGrants = BTreeMap<RoleId, BTreeSet<String>>;

/// Words that make a permission name a write, matched as whole words.
///
/// `use editorial transition` is matched as the phrase. A plugin that declares
/// further write permissions passes them to [`is_write_permission`].
pub const WRITE_PERMISSION_MARKERS: &[&str] = &[
    "create",
    "edit",
    "delete",
    "post",
    "administer",
    "use editorial transition",
];

/// Whether `permission` is a write: its name carries a word of
/// [`WRITE_PERMISSION_MARKERS`], or a plugin declared it as one.
pub fn is_write_permission(permission: &str, plugin_declared: &BTreeSet<String>) -> bool {
    if plugin_declared.contains(permission) {
        return true;
    }
    let padded = format!(" {permission} ");
    WRITE_PERMISSION_MARKERS
        .iter()
        .any(|marker| padded.contains(&format!(" {marker} ")))
}

/// Who is asking, as far as permissions go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    /// A visitor with no session: holds the anonymous role and nothing else.
    Anonymous,
    /// A signed in user: the roles assigned to them plus the implicit
    /// `authenticated user` role.
    User {
        /// The assigned roles (the implicit one is added by the model).
        roles: BTreeSet<RoleId>,
    },
    /// A signed in user carrying the `users.is_admin` column. The roles still
    /// matter for [`Principal::effective_permissions`]; only the bypass looks
    /// past them.
    Admin {
        /// The assigned roles.
        roles: BTreeSet<RoleId>,
    },
    /// The kernel's own cron and queue principal. Holds no permission; its
    /// authority is [`Principal::bypasses_access`], read by the checks that
    /// name it. Never built from a request.
    Background,
}

/// A principal and, when it acts through a token, the token's scopes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Principal {
    /// Who.
    pub kind: Kind,
    /// The scopes of the token the request carries, `None` for a session.
    /// `Some(empty)` is a token with no scope: it grants nothing.
    pub token: Option<BTreeSet<Scope>>,
}

impl Principal {
    /// The anonymous visitor.
    pub fn anonymous() -> Self {
        Self {
            kind: Kind::Anonymous,
            token: None,
        }
    }

    /// A signed in user holding `roles`.
    pub fn user(roles: impl IntoIterator<Item = RoleId>) -> Self {
        Self {
            kind: Kind::User {
                roles: roles.into_iter().collect(),
            },
            token: None,
        }
    }

    /// A site administrator holding `roles`.
    pub fn admin(roles: impl IntoIterator<Item = RoleId>) -> Self {
        Self {
            kind: Kind::Admin {
                roles: roles.into_iter().collect(),
            },
            token: None,
        }
    }

    /// The kernel's background principal.
    pub fn background() -> Self {
        Self {
            kind: Kind::Background,
            token: None,
        }
    }

    /// This principal acting through a token of `scopes`.
    #[must_use]
    pub fn with_token(mut self, scopes: impl IntoIterator<Item = Scope>) -> Self {
        self.token = Some(scopes.into_iter().collect());
        self
    }

    /// The widest scope of the token, `None` when there is no token or it has
    /// no scope.
    pub fn ceiling(&self) -> Option<Scope> {
        self.token.as_ref().and_then(|s| s.iter().copied().max())
    }

    /// Whether the token (if any) grants everything: no token, or `full`.
    fn unrestricted(&self) -> bool {
        self.token.is_none() || self.ceiling() == Some(Scope::Full)
    }

    /// Whether `permission` is inside the token's scope. Always true without a
    /// token.
    pub fn in_scope(&self, permission: &str) -> bool {
        match &self.token {
            None => true,
            Some(_) => self.ceiling().is_some_and(|c| scope_grants(c, permission)),
        }
    }

    /// The roles whose grants this principal holds, the implicit ones included.
    pub fn roles(&self) -> BTreeSet<RoleId> {
        match &self.kind {
            Kind::Anonymous => BTreeSet::from([well_known::ANONYMOUS_ROLE_ID]),
            Kind::User { roles } | Kind::Admin { roles } => {
                let mut all = roles.clone();
                all.insert(well_known::AUTHENTICATED_ROLE_ID);
                // The anonymous role is only ever the visitor's own.
                all.remove(&well_known::ANONYMOUS_ROLE_ID);
                all
            }
            Kind::Background => BTreeSet::new(),
        }
    }

    /// Whether this principal is an administrator whose bypass is in force: the
    /// column, and a token that is absent or `full`.
    pub fn is_admin(&self) -> bool {
        matches!(self.kind, Kind::Admin { .. }) && self.unrestricted()
    }

    /// Whether this is the background principal.
    pub fn is_background(&self) -> bool {
        self.kind == Kind::Background
    }

    /// The two bypasses of the model: an administrator whose token (if any) is
    /// `full`, and the background principal.
    pub fn bypasses_access(&self) -> bool {
        self.is_admin() || self.is_background()
    }

    /// The permissions the roles grant this principal, narrowed by the token.
    /// The administrator's bypass is not part of the set, as with
    /// `UserContext::has_permission`.
    pub fn effective_permissions(&self, role_grants: &RoleGrants) -> BTreeSet<String> {
        let mut held = BTreeSet::new();
        for role in self.roles() {
            if let Some(grants) = role_grants.get(&role) {
                held.extend(grants.iter().cloned());
            }
        }
        held.retain(|p| self.in_scope(p));
        held
    }

    /// Whether this principal may do what `permission` names, given a test of
    /// what its roles grant (`granted`).
    ///
    /// The one decision. `granted` is the principal's own role set, already
    /// loaded; the token narrows it, an administrator's flag adds the bypass
    /// (limited to the token's scope when the token lacks `full`), and nothing
    /// else adds anything. The background principal holds no permission.
    pub fn allows(&self, granted: impl Fn(&str) -> bool, permission: &str) -> bool {
        if self.is_admin() {
            return true;
        }
        if !self.in_scope(permission) {
            return false;
        }
        match &self.kind {
            Kind::Background => false,
            // An administrator through a narrower token holds what the scope
            // grants of everything.
            Kind::Admin { .. } => true,
            Kind::Anonymous | Kind::User { .. } => granted(permission),
        }
    }
}

/// What `principal` holds of `role_grants`: the set form of [`may`].
pub fn effective_permissions(principal: &Principal, role_grants: &RoleGrants) -> BTreeSet<String> {
    principal.effective_permissions(role_grants)
}

/// Whether `principal` may do what `permission` names under `role_grants`.
pub fn may(principal: &Principal, role_grants: &RoleGrants, permission: &str) -> bool {
    let held = principal.effective_permissions(role_grants);
    principal.allows(|p| held.contains(p), permission)
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    /// Permission names the generators draw from: reads, writes of every
    /// marker, per type and plugin shapes, and unlisted names.
    const POOL: &[&str] = &[
        "access content",
        "access files",
        "search content",
        "create content",
        "create article content",
        "edit any content",
        "edit own content",
        "edit any page",
        "delete own content",
        "delete any article",
        "post comments",
        "administer site",
        "administer users",
        "use editorial transition",
        "use filtered_html",
        "publish content",
        "view article content",
        "access administration pages",
        "plugin_x write thing",
        "plugin_x view thing",
        "use ai",
    ];

    fn plugin_declared() -> BTreeSet<String> {
        BTreeSet::from(["plugin_x write thing".to_string()])
    }

    fn perm_set() -> impl Strategy<Value = BTreeSet<String>> {
        proptest::sample::subsequence(POOL.to_vec(), 0..=POOL.len())
            .prop_map(|v| v.into_iter().map(str::to_string).collect())
    }

    fn role_ids() -> Vec<RoleId> {
        let mut ids = vec![
            well_known::ANONYMOUS_ROLE_ID,
            well_known::AUTHENTICATED_ROLE_ID,
        ];
        ids.extend((10u128..14).map(Uuid::from_u128));
        ids
    }

    fn grants() -> impl Strategy<Value = RoleGrants> {
        proptest::collection::vec(perm_set(), 6).prop_map(|sets| {
            role_ids()
                .into_iter()
                .zip(sets)
                .collect::<RoleGrants>()
        })
    }

    fn assigned() -> impl Strategy<Value = BTreeSet<RoleId>> {
        proptest::sample::subsequence(role_ids(), 0..=6)
            .prop_map(|v| v.into_iter().collect())
    }

    fn scopes() -> impl Strategy<Value = BTreeSet<Scope>> {
        proptest::sample::subsequence(
            vec![Scope::ContentRead, Scope::ContentWrite, Scope::Full],
            0..=3,
        )
        .prop_map(|v| v.into_iter().collect())
    }

    fn token() -> impl Strategy<Value = Option<BTreeSet<Scope>>> {
        proptest::option::of(scopes())
    }

    fn principal() -> impl Strategy<Value = Principal> {
        (0u8..4, assigned(), token()).prop_map(|(k, roles, token)| {
            let kind = match k {
                0 => Kind::Anonymous,
                1 => Kind::User { roles },
                2 => Kind::Admin { roles },
                _ => Kind::Background,
            };
            Principal { kind, token }
        })
    }

    fn union_of_roles(p: &Principal, g: &RoleGrants) -> BTreeSet<String> {
        p.roles()
            .iter()
            .filter_map(|r| g.get(r))
            .flatten()
            .cloned()
            .collect()
    }

    proptest! {
        #[test]
        fn effective_is_within_role_grants_and_token_scope(
            p in principal(), g in grants()
        ) {
            let eff = effective_permissions(&p, &g);
            let union = union_of_roles(&p, &g);
            prop_assert!(eff.is_subset(&union));
            if p.token.is_some() {
                for perm in &eff {
                    prop_assert!(p.in_scope(perm), "{perm} outside the token's scope");
                }
            }
        }

        #[test]
        fn a_principal_never_holds_a_permission_nothing_grants_unless_admin(
            p in principal(), g in grants(), idx in 0..POOL.len()
        ) {
            let perm = POOL[idx];
            if may(&p, &g, perm) && !p.is_admin() {
                prop_assert!(p.in_scope(perm));
                // An administrator through a narrower token holds the scope
                // itself (the flag survives as a ceiling); anyone else, only
                // what a role grants.
                if !matches!(p.kind, Kind::Admin { .. }) {
                    prop_assert!(union_of_roles(&p, &g).contains(perm));
                }
            }
        }

        #[test]
        fn adding_a_role_never_removes_a_permission(
            roles in assigned(), extra in 0usize..6, g in grants(), tok in token()
        ) {
            let before = Principal { kind: Kind::User { roles: roles.clone() }, token: tok.clone() };
            let mut more = roles;
            more.insert(role_ids()[extra]);
            let after = Principal { kind: Kind::User { roles: more }, token: tok };
            prop_assert!(
                effective_permissions(&before, &g).is_subset(&effective_permissions(&after, &g))
            );
        }

        #[test]
        fn narrowing_a_scope_never_adds_a_permission(
            p in principal(), g in grants(), narrower in scopes(), idx in 0..POOL.len()
        ) {
            // `narrower` is a subset of the original token's scopes.
            let Some(wide) = p.token.clone() else { return Ok(()); };
            let narrow: BTreeSet<Scope> =
                wide.iter().copied().filter(|s| narrower.contains(s)).collect();
            let narrowed = Principal { kind: p.kind.clone(), token: Some(narrow) };
            prop_assert!(
                effective_permissions(&narrowed, &g).is_subset(&effective_permissions(&p, &g))
            );
            let perm = POOL[idx];
            if may(&narrowed, &g, perm) {
                prop_assert!(may(&p, &g, perm));
            }
        }

        #[test]
        fn anonymous_writes_come_only_from_the_anonymous_role(
            g in grants(), tok in token()
        ) {
            let anon = Principal { kind: Kind::Anonymous, token: tok };
            let declared = plugin_declared();
            let own = g.get(&well_known::ANONYMOUS_ROLE_ID).cloned().unwrap_or_default();
            for perm in POOL {
                if is_write_permission(perm, &declared) && may(&anon, &g, perm) {
                    prop_assert!(own.contains(*perm), "{perm} reached another way");
                }
            }
            let mut none = g.clone();
            none.insert(
                well_known::ANONYMOUS_ROLE_ID,
                own.into_iter().filter(|p| !is_write_permission(p, &declared)).collect(),
            );
            for perm in POOL {
                if is_write_permission(perm, &declared) {
                    prop_assert!(!may(&anon, &none, perm), "{perm} held with no write on the role");
                }
            }
        }

        #[test]
        fn only_admin_and_background_bypass(p in principal(), g in grants()) {
            prop_assert_eq!(
                p.bypasses_access(),
                (matches!(p.kind, Kind::Admin { .. }) && (p.token.is_none() || p.ceiling() == Some(Scope::Full)))
                    || p.kind == Kind::Background
            );
            // Without a bypass, `may` is exactly the effective set.
            if !p.bypasses_access() && !matches!(p.kind, Kind::Admin { .. }) {
                let eff = effective_permissions(&p, &g);
                for perm in POOL {
                    prop_assert_eq!(may(&p, &g, perm), eff.contains(*perm));
                }
            }
            // The background principal holds no permission as such.
            if p.is_background() {
                prop_assert!(POOL.iter().all(|perm| !may(&p, &g, perm)));
            }
        }

        #[test]
        fn an_admin_through_a_narrow_token_holds_the_scope_and_no_more(
            g in grants(), scope in scopes(), idx in 0..POOL.len()
        ) {
            let p = Principal::admin([]).with_token(scope);
            let perm = POOL[idx];
            prop_assert_eq!(may(&p, &g, perm), p.is_admin() || p.in_scope(perm));
        }
    }

    #[test]
    fn the_write_classification_is_whole_word() {
        let declared = plugin_declared();
        for p in [
            "create content",
            "edit any page",
            "delete own content",
            "post comments",
            "administer site",
            "use editorial transition",
            "plugin_x write thing",
        ] {
            assert!(is_write_permission(p, &declared), "{p}");
        }
        for p in ["access content", "view article content", "search content", "postal"] {
            assert!(!is_write_permission(p, &declared), "{p}");
        }
    }
}
