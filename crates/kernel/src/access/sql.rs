//! The site rule as SQL (B401): what [`super::decide_item_access`] answers
//! for an item no group governs and no plugin has an opinion on, as a
//! boolean expression over the `item` row.
//!
//! Built from the same pieces the pure rule reads: step 2's Internal stage
//! rule, step 4's published fast path and step 6's [`ROLE_GRANTS`], each
//! grant read back from the viewer's permissions with
//! [`super::decide::RoleGrant::granted_types`]. The agreement test
//! (`tests/access_agreement_test.rs`) holds the two to the same answers.
//!
//! What it leaves to its caller: group rules (a governed row is decided by
//! the group predicate alone, [`crate::group::GroupPredicate`]), plugins
//! (a plugin's Grant cannot be known in SQL, so a row only a plugin opens is
//! left out), and the administrator bypass (an administrator needs no
//! predicate).

use sea_query::{Expr, PostgresQueryBuilder, Query, Value};
use uuid::Uuid;

use super::decide::{
    ACCESS_CONTENT, GrantedTypes, ROLE_GRANTS, VIEW_OWN_UNPUBLISHED, ViewerFacts, has_permission,
};

/// What the viewer's role permissions grant `op` on, as SQL needs it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct Grants {
    /// Every item, whoever wrote it.
    any_all: bool,
    /// Every item of these types, whoever wrote it.
    any_types: Vec<String>,
    /// Every item the viewer wrote.
    own_all: bool,
    /// The items of these types the viewer wrote.
    own_types: Vec<String>,
}

impl Grants {
    fn of(viewer: &ViewerFacts, op: &str) -> Self {
        let mut grants = Self::default();
        for grant in &ROLE_GRANTS {
            for permission in &viewer.permissions {
                match (grant.granted_types(op, permission), grant.own) {
                    (Some(GrantedTypes::All), false) => grants.any_all = true,
                    (Some(GrantedTypes::All), true) => grants.own_all = true,
                    (Some(GrantedTypes::Type(t)), false) => grants.any_types.push(t),
                    (Some(GrantedTypes::Type(t)), true) => grants.own_types.push(t),
                    (None, _) => {}
                }
            }
        }
        for list in [&mut grants.any_types, &mut grants.own_types] {
            list.sort();
            list.dedup();
        }
        grants
    }
}

/// The values one expression binds, in order.
#[derive(Default)]
struct Params {
    values: Vec<Value>,
}

impl Params {
    fn bind(&mut self, value: impl Into<Value>) -> String {
        self.values.push(value.into());
        format!("${}", self.values.len())
    }

    /// A parenthesized list for `IN`. (The query builder does not bind a
    /// placeholder inside `ARRAY[...]`.)
    fn list<T: Clone + Into<Value>>(&mut self, values: &[T]) -> String {
        let placeholders: Vec<String> = values.iter().map(|v| self.bind(v.clone())).collect();
        format!("({})", placeholders.join(", "))
    }
}

/// What [`site_rule_sql`] gives a viewer whose only grant is `access
/// content`, on stages none of which is Internal: published items, the
/// status rule listings used before B401.
pub const PUBLISHED_ONLY: &str = "(item.status = 1)";

/// The site rule for `viewer` and `op` over the `item` row, rendered as one
/// SQL expression with its values inlined and escaped by the query builder.
/// `internal_stages` names every Internal stage the rows may be on.
///
/// For a row whose stage exists, no group governs and no plugin answers, it
/// is true exactly when [`super::decide_item_access`] allows:
///
/// - step 2: an anonymous viewer is refused every Internal stage;
/// - step 4: viewing a published item on a stage that is not Internal, with
///   `access content`;
/// - step 6: a role grant for any author's items of the type, for the
///   viewer's own items of the type, or `view own unpublished content` on
///   their own unpublished item when signed in.
pub fn site_rule_sql(viewer: &ViewerFacts, op: &str, internal_stages: &[Uuid]) -> String {
    let mut params = Params::default();
    let internal = (!internal_stages.is_empty()).then(|| params.list(internal_stages));
    let not_internal = internal
        .as_ref()
        .map(|list| format!("item.stage_id NOT IN {list}"));

    let mut allowed = Vec::new();
    if op == "view" && has_permission(viewer, ACCESS_CONTENT) {
        allowed.push(match &not_internal {
            Some(n) => format!("(item.status = 1 AND {n})"),
            None => "item.status = 1".to_string(),
        });
    }
    let grants = Grants::of(viewer, op);
    if grants.any_all {
        allowed.push("TRUE".to_string());
    }
    if !grants.any_types.is_empty() {
        let list = params.list(&grants.any_types);
        allowed.push(format!("item.type IN {list}"));
    }
    // "own" compares the stored author with the viewer's id, as step 6
    // does, signed in or not.
    if grants.own_all || !grants.own_types.is_empty() {
        let uid = params.bind(viewer.id);
        if grants.own_all {
            allowed.push(format!("item.author_id = {uid}::uuid"));
        } else {
            let list = params.list(&grants.own_types);
            allowed.push(format!(
                "(item.author_id = {uid}::uuid AND item.type IN {list})"
            ));
        }
    }
    if op == "view" && viewer.authenticated && has_permission(viewer, VIEW_OWN_UNPUBLISHED) {
        let uid = params.bind(viewer.id);
        allowed.push(format!(
            "(item.author_id = {uid}::uuid AND item.status <> 1)"
        ));
    }

    let allowed = if allowed.is_empty() {
        "FALSE".to_string()
    } else {
        format!("({})", allowed.join(" OR "))
    };
    let template = match (&not_internal, viewer.authenticated) {
        (Some(n), false) => format!("({n} AND {allowed})"),
        _ => allowed,
    };
    render(&template, params.values)
}

/// One expression as SQL text, its values inlined and escaped.
fn render(template: &str, values: Vec<Value>) -> String {
    let rendered = Query::select()
        .expr(Expr::cust_with_values(template, values))
        .to_string(PostgresQueryBuilder);
    rendered
        .strip_prefix("SELECT ")
        .unwrap_or(&rendered)
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn viewer(authenticated: bool, perms: &[&str]) -> ViewerFacts {
        ViewerFacts {
            id: Uuid::from_u128(7),
            authenticated,
            admin: false,
            background: false,
            permissions: perms.iter().map(|s| s.to_string()).collect(),
            site_roles: Vec::new(),
        }
    }

    #[test]
    fn access_content_alone_is_the_published_rule() {
        assert_eq!(
            site_rule_sql(&viewer(false, &["access content"]), "view", &[]),
            PUBLISHED_ONLY
        );
    }

    #[test]
    fn nothing_granted_admits_nothing() {
        assert_eq!(site_rule_sql(&viewer(true, &[]), "view", &[]), "FALSE");
    }

    #[test]
    fn type_names_are_values_not_sql() {
        let sql = site_rule_sql(&viewer(true, &["view any x') OR TRUE --"]), "view", &[]);
        assert_eq!(sql, r"(item.type IN (E'x\') OR TRUE --'))");
    }

    #[test]
    fn an_internal_stage_skips_the_fast_path_and_shuts_out_the_anonymous() {
        let stage = Uuid::from_u128(3);
        let signed_in = site_rule_sql(&viewer(true, &["access content"]), "view", &[stage]);
        assert!(signed_in.contains("item.stage_id NOT IN"), "{signed_in}");
        let anonymous = site_rule_sql(
            &viewer(false, &["access content", "view any content"]),
            "view",
            &[stage],
        );
        assert!(
            anonymous.starts_with("(item.stage_id NOT IN"),
            "{anonymous}"
        );
    }
}
