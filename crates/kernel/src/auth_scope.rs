//! What a credential may do: the user's permissions intersected with the
//! credential's grant (B419c).
//!
//! One table says which scope a permission needs ([`required_scope`]); one
//! function ([`effective_rights`]) applies a token's grant to a user's
//! permissions. The tool invoker and the web helpers
//! (`routes::helpers`) both call it, so a token has the same rights on the JSON
//! API, on an admin page, and over MCP. There is no second copy of the table.
//!
//! The grant is read again on every request: the middleware and the invoker
//! load the token row (revoked, expired, owner blocked) and the user's roles
//! each time; nothing here is cached.
//!
//! # The scope table
//!
//! | Scope           | Grants                                                        |
//! |-----------------|---------------------------------------------------------------|
//! | `content:read`  | viewing content, files, profiles and search                   |
//! | `content:write` | all of `content:read`, plus creating, editing and deleting content and comments, and the built in text formats |
//! | `full`          | everything the user can do, administration included           |
//!
//! A permission the table does not list needs `full`: every plugin permission,
//! every `use ai` permission, `access administration pages`, `access metrics`.

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use crate::tap::UserContext;

/// The session key under which the token middleware leaves the request's
/// grant, in the ephemeral session it builds for a token request. A cookie
/// session never holds it: nothing else writes it.
pub const SESSION_TOKEN_GRANT: &str = "api_token_grant";

/// Most tool names or patterns one token may list.
pub const MAX_ALLOWED_TOOLS: usize = 32;

/// Longest tool name or pattern a token may list.
pub const MAX_TOOL_NAME_LEN: usize = 64;

/// The longest a token may live from the day it is issued.
pub const MAX_TOKEN_LIFETIME_DAYS: i64 = 365;

/// A scope a token may carry. Ordered: each includes the one before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Scope {
    /// View content, files, profiles and search.
    #[serde(rename = "content:read")]
    ContentRead,
    /// Read, and create, edit and delete content and comments.
    #[serde(rename = "content:write")]
    ContentWrite,
    /// Everything the user can do.
    #[serde(rename = "full")]
    Full,
}

impl Scope {
    /// The scope's name as a token stores and a client sends it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ContentRead => "content:read",
            Self::ContentWrite => "content:write",
            Self::Full => "full",
        }
    }

    /// The scope named `name`, if there is one.
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "content:read" => Some(Self::ContentRead),
            "content:write" => Some(Self::ContentWrite),
            "full" => Some(Self::Full),
            _ => None,
        }
    }
}

/// Permissions `content:read` grants, by exact name.
pub const READ_PERMISSIONS: &[&str] = &[
    "access content",
    "access files",
    "access user profiles",
    "search content",
    "view own unpublished content",
    "view latest version",
    "view revisions",
    "view post access counter",
];

/// Permissions `content:write` adds, by exact name.
pub const WRITE_PERMISSIONS: &[&str] = &[
    "edit own content",
    "edit any content",
    "delete own content",
    "delete any content",
    "publish content",
    "post comments",
    "edit own comments",
    "edit any comment",
    "delete own comments",
    "delete any comment",
    "use filtered_html",
    "use full_html",
];

/// The narrowest scope that grants `permission`.
///
/// Per type permissions, in the shapes `access::decide::RoleGrant` names
/// (`create <type> content`, `edit any <type>`, `delete own <type>`,
/// `view <type> content`), follow the site wide ones. Anything not named here, a plugin's permission and every `use ai`
/// permission included, needs [`Scope::Full`].
pub fn required_scope(permission: &str) -> Scope {
    if READ_PERMISSIONS.contains(&permission) {
        return Scope::ContentRead;
    }
    if WRITE_PERMISSIONS.contains(&permission) {
        return Scope::ContentWrite;
    }
    // A per content type permission, in the shapes `access::decide::RoleGrant`
    // names: `{op} {type} content`, `{op} any {type}`, `{op} own {type}`, with
    // `{type}` one machine name word. An operation outside the lists below, or
    // a name of any other shape, needs `full`.
    let word = |s: &str| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
    };
    let (op, rest) = permission.split_once(' ').unwrap_or(("", ""));
    let scope = match op {
        "view" => Scope::ContentRead,
        "create" | "edit" | "update" | "delete" => Scope::ContentWrite,
        _ => return Scope::Full,
    };
    let shaped = match rest.split_once(' ') {
        // `{op} any {type}` and `{op} own {type}`; `create` has neither.
        Some(("any" | "own", name)) => op != "create" && word(name),
        // `{op} {type} content`.
        Some((name, "content")) => word(name),
        _ => false,
    };
    if shaped { scope } else { Scope::Full }
}

/// Whether holding `ceiling` as the widest scope grants `permission`.
pub fn scope_grants(ceiling: Scope, permission: &str) -> bool {
    required_scope(permission) <= ceiling
}

/// What an API token is allowed, beyond who its user is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenGrant {
    /// The scopes, at least one.
    pub scopes: Vec<Scope>,
    /// Tool names the token may call: exact names or `<owner>_*`. Empty: every
    /// tool its rights allow.
    pub tools: Vec<String>,
    /// Whether a write runs directly on the JSON API instead of becoming a
    /// proposal. Never honoured on MCP or an AI channel.
    pub apply: bool,
    /// When the token stops working.
    pub expires_at: DateTime<Utc>,
}

impl TokenGrant {
    /// A grant of `scopes`, no allowlist, no `apply`, expiring in a year.
    pub fn new(scopes: &[Scope]) -> Self {
        Self {
            scopes: scopes.to_vec(),
            tools: Vec::new(),
            apply: false,
            expires_at: Utc::now() + Duration::days(MAX_TOKEN_LIFETIME_DAYS),
        }
    }

    /// `full`, for a year.
    pub fn full() -> Self {
        Self::new(&[Scope::Full])
    }

    /// This grant with `apply` set.
    #[must_use]
    pub fn apply(mut self, apply: bool) -> Self {
        self.apply = apply;
        self
    }

    /// This grant limited to the tools in `allow`.
    #[must_use]
    pub fn tools(mut self, allow: &[&str]) -> Self {
        self.tools = allow.iter().map(|t| (*t).to_string()).collect();
        self
    }

    /// This grant expiring at `at`.
    #[must_use]
    pub fn expires_at(mut self, at: DateTime<Utc>) -> Self {
        self.expires_at = at;
        self
    }

    /// The widest scope held, or `None` for a grant with no scope (which
    /// grants nothing).
    pub fn ceiling(&self) -> Option<Scope> {
        self.scopes.iter().copied().max()
    }

    /// Whether the grant carries `full`.
    pub fn is_full(&self) -> bool {
        self.ceiling() == Some(Scope::Full)
    }

    /// Whether the allowlist admits tool `name`.
    pub fn allows_tool(&self, name: &str) -> bool {
        self.tools.is_empty()
            || self
                .tools
                .iter()
                .any(|allowed| match allowed.strip_suffix("_*") {
                    // `<owner>_*`: the owner, then the underscore boundary.
                    Some(owner) => name
                        .strip_prefix(owner)
                        .is_some_and(|rest| rest.starts_with('_') && rest.len() > 1),
                    None => allowed == name,
                })
    }

    /// Why this grant cannot be issued at `now`, if it cannot: the form field it
    /// concerns (`scope`, `expires_in_days` or `tools`) and the message.
    pub fn problem(&self, now: DateTime<Utc>) -> Option<(&'static str, String)> {
        if self.scopes.is_empty() {
            return Some(("scope", "A token needs at least one scope.".to_string()));
        }
        if self.expires_at <= now {
            return Some((
                "expires_in_days",
                "The expiry must be in the future.".to_string(),
            ));
        }
        // A minute of slack for the clock between the form and the check.
        if self.expires_at > now + Duration::days(MAX_TOKEN_LIFETIME_DAYS) + Duration::minutes(1) {
            return Some((
                "expires_in_days",
                "A token may last at most one year.".to_string(),
            ));
        }
        if self.tools.len() > MAX_ALLOWED_TOOLS {
            return Some((
                "tools",
                format!("A token may name at most {MAX_ALLOWED_TOOLS} tools or patterns."),
            ));
        }
        for tool in &self.tools {
            let word = |s: &str| {
                !s.is_empty()
                    && s.len() <= MAX_TOOL_NAME_LEN
                    && s.chars()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
            };
            let ok = match tool.strip_suffix("_*") {
                Some(owner) => word(owner),
                None => word(tool),
            };
            if !ok {
                return Some((
                    "tools",
                    format!("`{tool}` is not a tool name or an `<owner>_*` pattern."),
                ));
            }
        }
        None
    }
}

/// What `user` may do through a credential granting `grant`: the user's own
/// permissions intersected with the grant. `None` is a credential with no
/// grant of its own (a browser session): the user as they are.
///
/// The one place the intersection is computed. A grant without `full` drops the
/// administrator flag, keeps the permissions the scope grants, and for an
/// administrator lets `can` answer for what the scope grants.
pub fn effective_rights(mut user: UserContext, grant: Option<&TokenGrant>) -> UserContext {
    let Some(grant) = grant else {
        return user;
    };
    let ceiling = grant.ceiling();
    if ceiling == Some(Scope::Full) {
        return user;
    }
    user.permissions
        .retain(|p| ceiling.is_some_and(|c| scope_grants(c, p)));
    user.limited_to(ceiling)
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn the_read_scope_is_content_viewing_only() {
        for p in [
            "access content",
            "access files",
            "search content",
            "view revisions",
        ] {
            assert_eq!(required_scope(p), Scope::ContentRead, "{p}");
        }
        for p in [
            "access administration pages",
            "access metrics",
            "view audit log",
            "view pii",
        ] {
            assert_eq!(required_scope(p), Scope::Full, "{p}");
        }
    }

    #[test]
    fn the_write_scope_adds_content_and_comments_and_formats() {
        for p in [
            "create page content",
            "create article content",
            "edit any page",
            "edit page content",
            "delete own content",
            "post comments",
            "use filtered_html",
        ] {
            assert_eq!(required_scope(p), Scope::ContentWrite, "{p}");
        }
    }

    #[test]
    fn an_unlisted_permission_needs_full() {
        for p in [
            "administer site",
            "use ai",
            "use ai chat",
            "use stages",
            "create API token",
            "my_plugin: do things",
            "edit anything",
            "use my_custom_format",
        ] {
            assert_eq!(required_scope(p), Scope::Full, "{p}");
        }
    }

    #[test]
    fn a_scope_includes_the_narrower_ones() {
        assert!(scope_grants(Scope::ContentWrite, "access content"));
        assert!(!scope_grants(Scope::ContentRead, "create page content"));
        assert!(scope_grants(Scope::Full, "anything at all"));
    }

    fn user(admin: bool) -> UserContext {
        let perms = [
            "access content",
            "create page content",
            "administer site",
            "use ai",
        ]
        .map(String::from)
        .to_vec();
        if admin {
            UserContext::administrator(Uuid::now_v7(), perms)
        } else {
            UserContext::authenticated(Uuid::now_v7(), perms)
        }
    }

    #[test]
    fn only_a_token_narrower_than_full_limits_the_scope() {
        let read = effective_rights(user(false), Some(&TokenGrant::new(&[Scope::ContentRead])));
        assert!(read.is_scope_limited());
        assert!(
            effective_rights(user(true), Some(&TokenGrant::new(&[Scope::ContentRead])))
                .is_scope_limited()
        );
        assert!(!effective_rights(user(false), Some(&TokenGrant::full())).is_scope_limited());
        assert!(!effective_rights(user(false), None).is_scope_limited());
    }

    #[test]
    fn rights_are_the_intersection() {
        let read = effective_rights(user(false), Some(&TokenGrant::new(&[Scope::ContentRead])));
        assert!(read.can("access content"));
        assert!(!read.can("create page content"));
        let write = effective_rights(user(false), Some(&TokenGrant::new(&[Scope::ContentWrite])));
        assert!(write.can("create page content"));
        assert!(!write.can("administer site"));
        assert!(!write.can("use ai"));
        let full = effective_rights(user(false), Some(&TokenGrant::full()));
        assert!(full.can("administer site"));
        assert!(effective_rights(user(false), None).can("use ai"));
    }

    #[test]
    fn a_narrow_token_never_carries_the_administrator_flag() {
        let write = effective_rights(user(true), Some(&TokenGrant::new(&[Scope::ContentWrite])));
        assert!(!write.is_admin());
        assert!(
            write.can("create article content"),
            "an administrator writes content"
        );
        assert!(!write.can("administer site"));
        assert!(!write.can("access administration pages"));
        let full = effective_rights(user(true), Some(&TokenGrant::full()));
        assert!(full.is_admin());
        let none = effective_rights(
            user(true),
            Some(&TokenGrant {
                scopes: vec![],
                ..TokenGrant::full()
            }),
        );
        assert!(!none.can("access content"));
    }

    #[test]
    fn the_tool_allowlist_takes_names_and_owner_patterns() {
        let g = TokenGrant::new(&[Scope::ContentRead]).tools(&["item_get", "search_*"]);
        assert!(g.allows_tool("item_get"));
        assert!(g.allows_tool("search_query"));
        assert!(!g.allows_tool("item_list"));
        assert!(TokenGrant::full().allows_tool("anything"));
    }

    #[test]
    fn a_grant_needs_a_scope_and_a_bounded_expiry() {
        let now = Utc::now();
        assert!(TokenGrant::full().problem(now).is_none());
        assert!(
            TokenGrant {
                scopes: vec![],
                ..TokenGrant::full()
            }
            .problem(now)
            .is_some()
        );
        assert!(
            TokenGrant::full()
                .expires_at(now - Duration::days(1))
                .problem(now)
                .is_some()
        );
        assert!(
            TokenGrant::full()
                .expires_at(now + Duration::days(400))
                .problem(now)
                .is_some()
        );
        assert!(
            TokenGrant::full()
                .tools(&["Bad Name"])
                .problem(now)
                .is_some()
        );
    }

    #[test]
    fn the_per_type_shapes_the_access_layer_names_are_content_permissions() {
        for p in [
            "edit own article",
            "edit any article",
            "delete own article",
            "delete any page",
            "create article content",
        ] {
            assert_eq!(required_scope(p), Scope::ContentWrite, "{p}");
        }
        for p in ["view any article", "view article content"] {
            assert_eq!(required_scope(p), Scope::ContentRead, "{p}");
        }
        // Names that only resemble a content permission need `full`.
        for p in [
            "create any article",
            "edit own site mail",
            "delete revisions",
            "edit  content",
            "edit Article content",
            "view own site mail",
            "publish article content now",
            "administer article content",
        ] {
            assert_eq!(required_scope(p), Scope::Full, "{p}");
        }
    }

    #[test]
    fn an_allowlist_takes_exact_names_and_owner_patterns_only() {
        let now = Utc::now();
        let tools = |list: &[&str]| TokenGrant::full().tools(list).problem(now);
        assert!(tools(&["item_get", "search_*"]).is_none());
        for bad in ["*", "item*", "_*", "", " ", "Item_*", "item_get*", "a b"] {
            let (field, _) = tools(&[bad]).unwrap_or_else(|| panic!("`{bad}` was accepted"));
            assert_eq!(field, "tools");
        }
        assert!(
            tools(&["item_get", ""]).is_some(),
            "a blank entry is an error"
        );
        let long = "a".repeat(MAX_TOOL_NAME_LEN + 1);
        assert!(tools(&[long.as_str()]).is_some());
        let many: Vec<String> = (0..=MAX_ALLOWED_TOOLS)
            .map(|i| format!("tool_{i}"))
            .collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        assert!(tools(&many).is_some());
        // A pattern stops at the owner boundary.
        let g = TokenGrant::full().tools(&["item_*"]);
        assert!(g.allows_tool("item_get"));
        assert!(!g.allows_tool("items_get"));
        assert!(!g.allows_tool("item_"));
        assert!(!g.allows_tool("item"));
    }
}
