//! The group access rule (B298a): one rule source, two outputs.
//!
//! The same clause table (`content_clauses`, `group_clauses`) and the same
//! role resolution (`Viewer`) answer both questions:
//!
//! - the item check, [`GroupRules::decide`]: may this user view, update or
//!   delete this item, as far as groups are concerned;
//! - the SQL predicate, [`GroupRules::predicate`]: the same answer as a
//!   boolean expression over the `item` row, which every listing (Gather,
//!   search, the REST lists, the sitemap, the static search export) puts
//!   inside its query so grouped rows the viewer may not see are never
//!   fetched or counted (B298b).
//!
//! The rule itself:
//!
//! - An item in no group, or only in groups whose type does not govern the
//!   operation, is [`GroupDecision::Ungoverned`]: site access decides it, as
//!   before groups existed.
//! - Grouped content of a governing type is default deny: it is allowed when
//!   at least one governing group it is in grants the operation to the user
//!   in their scope there.
//! - The group item itself is decided by its own type's rules.
//! - A user's scope in one group: an active member holds the insider roles
//!   mapped from their site roles, plus the individual roles assigned to
//!   them in that group; anyone else (anonymous, a pending or invited
//!   member) holds the outsider roles mapped from their site roles, and
//!   nothing at all when the type is private.
//! - `bypass group access`, the site administrator and the kernel's
//!   background principal skip group rules entirely.
//!
//! Every list the predicate needs (governing types, the types whose outsider
//! or insider roles grant a permission, the individual roles that grant it)
//! comes from config and the viewer's site roles. Nothing per membership is
//! inlined, so its size depends on the site's configuration, not on how many
//! groups the viewer is in. A signed in viewer's lists are their
//! [`GroupGrants`], cached per user in the shared cache and narrowed to the
//! types and individual roles they hold (B298b).

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use anyhow::{Context, Result};
use sea_query::{Expr, PostgresQueryBuilder, Query, SimpleExpr, Value};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

use super::types::{GroupType, RoleScope, normalize_operation};
use crate::cache::CacheLayer;
use crate::models::Item;
use crate::models::role::well_known::{ANONYMOUS_ROLE_NAME, AUTHENTICATED_ROLE_NAME};
use crate::tap::UserContext;

/// The site permission that skips group rules.
pub const BYPASS_GROUP_ACCESS: &str = "bypass group access";

/// What group rules say about one item, one operation and one user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupDecision {
    /// Groups have no say: site access decides.
    Ungoverned,
    /// A governing group grants the operation.
    Allow,
    /// Governed, and no governing group grants it.
    Deny,
}

/// Whether `user` skips group rules.
pub fn bypasses(user: &UserContext) -> bool {
    user.is_admin() || user.is_background() || user.has_permission(BYPASS_GROUP_ACCESS)
}

// ---------------------------------------------------------------------------
// The clause table: the rule, written once
// ---------------------------------------------------------------------------

/// A condition on the item row a clause needs besides the permission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cond {
    /// `status = 1`.
    Published,
    /// `status <> 1`.
    Unpublished,
    /// The signed in viewer authored it.
    Own,
}

/// One way to be allowed: every condition holds and the scope grants the
/// permission.
struct Clause {
    conds: &'static [Cond],
    permission: &'static str,
}

const fn clause(conds: &'static [Cond], permission: &'static str) -> Clause {
    Clause { conds, permission }
}

/// What allows `op` on an item in a group.
fn content_clauses(op: &str) -> &'static [Clause] {
    use Cond::*;
    const VIEW: &[Clause] = &[
        clause(&[Published], "view content"),
        clause(&[Unpublished], "view unpublished content"),
        clause(&[Unpublished, Own], "view own unpublished content"),
    ];
    const UPDATE: &[Clause] = &[
        clause(&[], "update any content"),
        clause(&[Own], "update own content"),
    ];
    const DELETE: &[Clause] = &[
        clause(&[], "delete any content"),
        clause(&[Own], "delete own content"),
    ];
    match op {
        "view" => VIEW,
        "update" => UPDATE,
        "delete" => DELETE,
        _ => &[],
    }
}

/// What allows `op` on the group item itself.
fn group_clauses(op: &str) -> &'static [Clause] {
    use Cond::*;
    const VIEW: &[Clause] = &[
        clause(&[Published], "view group"),
        clause(&[Unpublished], "view unpublished group"),
    ];
    const UPDATE: &[Clause] = &[clause(&[], "update group")];
    const DELETE: &[Clause] = &[clause(&[], "delete group")];
    match op {
        "view" => VIEW,
        "update" => UPDATE,
        "delete" => DELETE,
        _ => &[],
    }
}

// ---------------------------------------------------------------------------
// Roles: the viewer's scope
// ---------------------------------------------------------------------------

/// The viewer as group roles see them: their id, whether signed in, and their
/// site role names (with the implied `anonymous user` or
/// `authenticated user`).
#[derive(Debug)]
struct Viewer {
    id: Uuid,
    authenticated: bool,
    site_roles: HashSet<String>,
}

impl Viewer {
    fn of(user: &UserContext) -> Self {
        let mut site_roles: HashSet<String> = user.roles().iter().cloned().collect();
        site_roles.insert(
            if user.authenticated {
                AUTHENTICATED_ROLE_NAME
            } else {
                ANONYMOUS_ROLE_NAME
            }
            .to_string(),
        );
        Self {
            id: user.id,
            authenticated: user.authenticated,
            site_roles,
        }
    }

    /// The roles of `scope` in `t` mapped from this viewer's site roles.
    fn mapped<'t>(
        &self,
        t: &'t GroupType,
        scope: RoleScope,
    ) -> impl Iterator<Item = &'t super::GroupRole> {
        t.roles.iter().filter(move |r| {
            r.scope == scope && r.site_roles.iter().any(|s| self.site_roles.contains(s))
        })
    }

    /// Whether this viewer, as an outsider of a group of type `t`, holds
    /// `permission` there.
    fn outsider_has(&self, t: &GroupType, permission: &str) -> bool {
        !t.is_private()
            && self
                .mapped(t, RoleScope::Outsider)
                .any(|r| r.grants(permission))
    }

    /// Whether this viewer, as an active member, holds `permission` through
    /// the type's insider roles.
    fn insider_has(&self, t: &GroupType, permission: &str) -> bool {
        self.mapped(t, RoleScope::Insider)
            .any(|r| r.grants(permission))
    }

    /// The scope check: `member` and `individual` are this viewer's standing
    /// in one group of type `t`.
    fn has(&self, t: &GroupType, member: bool, individual: &[String], permission: &str) -> bool {
        if !member {
            return self.outsider_has(t, permission);
        }
        self.insider_has(t, permission)
            || individual.iter().any(|name| {
                t.role(name)
                    .is_some_and(|r| r.scope == RoleScope::Individual && r.grants(permission))
            })
    }

    /// Whether `item` meets `cond` for this viewer.
    fn meets(&self, item: &Item, cond: Cond) -> bool {
        match cond {
            Cond::Published => item.is_published(),
            Cond::Unpublished => !item.is_published(),
            // The anonymous visitor is nobody's author, whatever `author_id`
            // a migrated item carries.
            Cond::Own => self.authenticated && item.author_id == self.id,
        }
    }
}

// ---------------------------------------------------------------------------
// The configured types
// ---------------------------------------------------------------------------

/// Every group type, as one server holds them.
#[derive(Debug, Default)]
pub struct GroupTypeSet {
    types: HashMap<String, GroupType>,
    /// Per operation, the item types a type governing it lists as content,
    /// sorted: worked out once per set, not once per row checked.
    content_by_op: HashMap<&'static str, Vec<String>>,
    /// A digest of every type's config: what a viewer's cached grants were
    /// computed from (B298b).
    fingerprint: String,
}

impl GroupTypeSet {
    /// Build from loaded types.
    pub fn new(types: impl IntoIterator<Item = GroupType>) -> Self {
        let types: HashMap<String, GroupType> = types
            .into_iter()
            .map(|t| (t.machine_name.clone(), t))
            .collect();
        let content_by_op = super::types::OPERATIONS
            .iter()
            .map(|op| {
                let mut v: Vec<String> = types
                    .values()
                    .filter(|t| t.governs(op))
                    .flat_map(|t| t.content_types.iter().map(|c| c.item_type.clone()))
                    .collect::<HashSet<_>>()
                    .into_iter()
                    .collect();
                v.sort();
                (*op, v)
            })
            .collect();
        let mut names: Vec<&String> = types.keys().collect();
        names.sort();
        let mut hasher = Sha256::new();
        for name in names {
            hasher.update(serde_json::to_string(&types[name]).unwrap_or_default());
            hasher.update(b"\n");
        }
        let fingerprint = hex::encode(hasher.finalize());
        Self {
            types,
            content_by_op,
            fingerprint,
        }
    }

    /// A digest of every type's config, which changes whenever a type, a
    /// role or a role mapping does.
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    /// The type named `name`.
    pub fn get(&self, name: &str) -> Option<&GroupType> {
        self.types.get(name)
    }

    /// Whether the site has no group types.
    pub fn is_empty(&self) -> bool {
        self.types.is_empty()
    }

    /// Every type, in no particular order.
    pub fn iter(&self) -> impl Iterator<Item = &GroupType> {
        self.types.values()
    }

    /// The types whose rules decide `op`, sorted by name so the SQL built
    /// from them is stable.
    fn governing(&self, op: &str) -> Vec<&GroupType> {
        let mut v: Vec<&GroupType> = self.types.values().filter(|t| t.governs(op)).collect();
        v.sort_by(|a, b| a.machine_name.cmp(&b.machine_name));
        v
    }

    /// The item types a type governing `op` lists as content, sorted.
    fn content_types(&self, op: &str) -> &[String] {
        self.content_by_op.get(op).map(Vec::as_slice).unwrap_or(&[])
    }

    /// Whether a type governing `op` lists `item_type` as content.
    fn governs_content(&self, op: &str, item_type: &str) -> bool {
        self.content_types(op)
            .binary_search_by(|t| t.as_str().cmp(item_type))
            .is_ok()
    }

    /// The SQL predicate for `op` and `user` over the `item` row from these
    /// types, or `None` when group rules cannot affect the result. What
    /// [`GroupRules::predicate`] returns for the server's current types.
    pub fn predicate_for(
        &self,
        op: &str,
        user: &UserContext,
        item_types: Option<&[String]>,
    ) -> Option<String> {
        self.predicate_expr_for(op, user, item_types)
            .map(|p| p.to_sql())
    }

    /// [`Self::predicate_for`] with its values bound, for a query builder.
    pub fn predicate_expr_for(
        &self,
        op: &str,
        user: &UserContext,
        item_types: Option<&[String]>,
    ) -> Option<GroupPredicate> {
        let op = normalize_operation(op)?;
        if bypasses(user) {
            return None;
        }
        predicate_sql(self, op, &Viewer::of(user), item_types, None)
    }

    /// Whether group rules can affect a listing of `item_types` (`None`
    /// meaning every type) for `op` (normalized): some type governs `op`,
    /// and governs one of the queried types or their content. When not, no
    /// predicate is built and no grants are read.
    fn predicate_applies(&self, op: &str, item_types: Option<&[String]>) -> bool {
        let governing = self.governing(op);
        if governing.is_empty() {
            return false;
        }
        let content_types = self.content_types(op);
        item_types.is_none_or(|queried| {
            queried.iter().any(|t| {
                governing.iter().any(|g| g.machine_name == *t) || content_types.contains(t)
            })
        })
    }

    /// Whether group rules may decide `op` on an item of `item_type`: it is a
    /// governing group type, or a governing type lists it as content.
    pub fn may_govern(&self, item_type: &str, op: &str) -> bool {
        self.types.get(item_type).is_some_and(|t| t.governs(op))
            || self.governs_content(op, item_type)
    }
}

// ---------------------------------------------------------------------------
// Facts: what the database says about the items and the viewer
// ---------------------------------------------------------------------------

/// One group an item is in (or, `is_self`, the group the item is), with the
/// viewer's standing there.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct GroupFact {
    /// The item asked about.
    pub item_id: Uuid,
    /// The group's type.
    pub group_type: String,
    /// The fact is about the group item itself, not a group it is in.
    pub is_self: bool,
    /// The viewer is an active member of that group.
    pub member: bool,
    /// The individual roles the viewer holds there.
    pub roles: Vec<String>,
}

/// The facts for a batch of items, fetched in one query for one viewer and
/// one operation. They answer only for that viewer, that operation and the
/// items asked about: [`GroupRules::decide_with`] denies a governed item
/// they were not fetched for rather than read another viewer's standing or
/// mistake a missing item for an ungrouped one.
#[derive(Debug)]
pub struct GroupFacts {
    op: &'static str,
    viewer: Viewer,
    asked: HashSet<Uuid>,
    by_item: HashMap<Uuid, Vec<GroupFact>>,
}

impl GroupFacts {
    fn new(op: &'static str, user: &UserContext) -> Self {
        Self {
            op,
            viewer: Viewer::of(user),
            asked: HashSet::new(),
            by_item: HashMap::new(),
        }
    }

    fn for_item(&self, id: Uuid) -> &[GroupFact] {
        self.by_item.get(&id).map(Vec::as_slice).unwrap_or(&[])
    }

    /// Whether these facts answer for `item`, `op` and `user`.
    fn answer_for(&self, item: &Item, op: &str, user: &UserContext) -> bool {
        self.op == op
            && self.viewer.id == user.id
            && self.viewer.authenticated == user.authenticated
            && self.asked.contains(&item.id)
    }
}

/// The rule, applied in Rust to one item with its facts.
fn evaluate(
    set: &GroupTypeSet,
    item: &Item,
    op: &str,
    viewer: &Viewer,
    facts: &[GroupFact],
) -> GroupDecision {
    let allowed_by = |t: &GroupType, fact: &GroupFact, clauses: &[Clause]| {
        clauses.iter().any(|c| {
            c.conds.iter().all(|cond| viewer.meets(item, *cond))
                && viewer.has(t, fact.member, &fact.roles, c.permission)
        })
    };

    // The group item: its own type decides.
    if let Some(t) = set.get(&item.item_type) {
        if !t.governs(op) {
            return GroupDecision::Ungoverned;
        }
        let standing = facts.iter().find(|f| f.is_self);
        let allowed = match standing {
            Some(f) => allowed_by(t, f, group_clauses(op)),
            None => allowed_by(
                t,
                &GroupFact {
                    item_id: item.id,
                    group_type: t.machine_name.clone(),
                    is_self: true,
                    member: false,
                    roles: Vec::new(),
                },
                group_clauses(op),
            ),
        };
        return if allowed {
            GroupDecision::Allow
        } else {
            GroupDecision::Deny
        };
    }

    // Grouped content: governed by every governing type that lists its item
    // type and holds it; allowed when any of them allows.
    if !set.governs_content(op, &item.item_type) {
        return GroupDecision::Ungoverned;
    }
    let mut governed = false;
    for fact in facts.iter().filter(|f| !f.is_self) {
        let Some(t) = set.get(&fact.group_type).filter(|t| t.governs(op)) else {
            continue;
        };
        governed = true;
        if allowed_by(t, fact, content_clauses(op)) {
            return GroupDecision::Allow;
        }
    }
    if governed {
        GroupDecision::Deny
    } else {
        GroupDecision::Ungoverned
    }
}

// ---------------------------------------------------------------------------
// SQL
// ---------------------------------------------------------------------------

/// The predicate as SQL over the `item` row, its values bound (`$1`, `$2`,
/// ...) rather than written into the text: every type and role name and the
/// viewer's id are values.
#[derive(Debug, Clone, PartialEq)]
pub struct GroupPredicate {
    template: String,
    values: Vec<Value>,
    unpublished: bool,
    /// Whether the row is governed at all: in a group whose type governs
    /// the operation, or a group item of such a type. Its own values.
    governed_template: String,
    governed_values: Vec<Value>,
}

impl GroupPredicate {
    /// A predicate that admits no row: what a listing uses when the group
    /// rules cannot be read.
    pub fn nothing() -> Self {
        Self {
            template: "FALSE".to_string(),
            values: Vec::new(),
            unpublished: false,
            governed_template: "TRUE".to_string(),
            governed_values: Vec::new(),
        }
    }

    /// Whether the predicate can admit an unpublished item: some group
    /// grants this viewer a way to see one. A query that otherwise narrows
    /// an anonymous viewer to published rows must not then, or it would
    /// hide what the item check allows.
    pub fn may_allow_unpublished(&self) -> bool {
        self.unpublished
    }

    /// The expression Gather adds to its query.
    pub fn expr(&self) -> SimpleExpr {
        Expr::cust_with_values(self.template.clone(), self.values.clone())
    }

    /// The expression rendered as one SQL string, its values inlined and
    /// escaped by the query builder, for a caller that runs plain SQL.
    pub fn to_sql(&self) -> String {
        render(Expr::cust_with_values(
            self.template.clone(),
            self.values.clone(),
        ))
    }

    /// Whether the `item` row is governed by group rules for this operation,
    /// rendered as [`Self::to_sql`] is: true exactly for the rows on which
    /// the predicate is the whole answer. A listing that also applies its
    /// own status rule (search narrows to published rows) combines the two
    /// with [`Self::with_site_rule`].
    pub fn governed_sql(&self) -> String {
        render(Expr::cust_with_values(
            self.governed_template.clone(),
            self.governed_values.clone(),
        ))
    }

    /// `site_rule` (the listing's own condition for an ungrouped row, such
    /// as `status = 1`) combined with this predicate the way the item check
    /// combines them: a governed row is decided by the group rule alone, an
    /// ungoverned one by `site_rule` alone. When no group grants this viewer
    /// an unpublished item, `site_rule AND predicate` already says that, and
    /// is what is returned.
    pub fn with_site_rule(&self, site_rule: &str) -> String {
        if self.unpublished {
            format!(
                "(({}) AND (({site_rule}) OR {}))",
                self.to_sql(),
                self.governed_sql()
            )
        } else {
            format!("(({site_rule}) AND {})", self.to_sql())
        }
    }
}

/// One expression as SQL text, its values inlined and escaped.
fn render(expr: SimpleExpr) -> String {
    let rendered = Query::select().expr(expr).to_string(PostgresQueryBuilder);
    rendered
        .strip_prefix("SELECT ")
        .unwrap_or(&rendered)
        .to_string()
}

/// The values a predicate binds, in order.
#[derive(Default)]
struct Params {
    values: Vec<Value>,
}

impl Params {
    fn bind(&mut self, value: impl Into<Value>) -> String {
        self.values.push(value.into());
        format!("${}", self.values.len())
    }

    /// A parenthesized list of bound names, for `IN` and `NOT IN`. (The
    /// query builder does not bind a placeholder inside `ARRAY[...]`.)
    fn list(&mut self, names: &[String]) -> String {
        let placeholders: Vec<String> = names.iter().map(|n| self.bind(n.clone())).collect();
        format!("({})", placeholders.join(", "))
    }
}

/// What every fragment needs: the viewer, and the placeholder of their id.
struct Sql<'a> {
    viewer: &'a Viewer,
    uid: String,
    params: Params,
    /// A clause that needs an unpublished item was kept.
    unpublished: bool,
    /// The operation the predicate is for.
    op: &'a str,
    /// The viewer's computed grants, when known: the type lists then come
    /// from them, narrowed to the types and roles the viewer holds.
    grants: Option<&'a GroupGrants>,
}

impl Sql<'_> {
    /// The membership join: `gm` is the viewer's active membership of the
    /// group `group_col` names, or NULL.
    fn member_join(&self, group_col: &str) -> String {
        format!(
            "LEFT JOIN group_relationship gm ON gm.group_id = {group_col} AND gm.kind = 'member' \
             AND gm.target_type = 'user' AND gm.target_id = {}::uuid AND gm.state = 'active'",
            self.uid
        )
    }

    /// The scope check over the group `g` and the membership `gm`, for the
    /// types in `types`: [`Viewer::has`] as a predicate. `None` when no type
    /// grants `permission` in any scope.
    fn has(&mut self, types: &[&GroupType], permission: &str) -> Option<String> {
        let (outsider, insider, individual) =
            match self.grants.and_then(|g| g.lists_for(self.op, permission)) {
                Some(l) => (l.outsider.clone(), l.insider.clone(), l.individual.clone()),
                None => scope_lists(self.viewer, types, permission, None),
            };

        let mut parts = Vec::new();
        if !outsider.is_empty() {
            let list = self.params.list(&outsider);
            parts.push(format!("(gm.id IS NULL AND g.type IN {list})"));
        }
        if !insider.is_empty() {
            let list = self.params.list(&insider);
            parts.push(format!("(gm.id IS NOT NULL AND g.type IN {list})"));
        }
        if !individual.is_empty() {
            let list = self.params.list(&individual);
            parts.push(format!(
                "(gm.id IS NOT NULL AND EXISTS (SELECT 1 FROM group_membership_role r \
                 WHERE r.relationship_id = gm.id AND (g.type || '/' || r.role) IN {list}))"
            ));
        }
        (!parts.is_empty()).then(|| format!("({})", parts.join(" OR ")))
    }

    /// The clauses: [`evaluate`]'s `allowed_by` as a predicate.
    fn clauses(&mut self, clauses: &[Clause], types: &[&GroupType]) -> String {
        let mut parts = Vec::new();
        for c in clauses {
            let mut terms = Vec::new();
            let mut possible = true;
            for cond in c.conds {
                match cond {
                    Cond::Published => terms.push("item.status = 1".to_string()),
                    Cond::Unpublished => terms.push("item.status <> 1".to_string()),
                    Cond::Own if self.viewer.authenticated => {
                        terms.push(format!("item.author_id = {}::uuid", self.uid));
                    }
                    Cond::Own => possible = false,
                }
            }
            if !possible {
                continue;
            }
            let Some(has) = self.has(types, c.permission) else {
                continue;
            };
            self.unpublished |= c.conds.contains(&Cond::Unpublished);
            terms.push(has);
            parts.push(format!("({})", terms.join(" AND ")));
        }
        if parts.is_empty() {
            "FALSE".to_string()
        } else {
            format!("({})", parts.join(" OR "))
        }
    }
}

/// The predicate for `op` (normalized) and `viewer` over the `item` row, or
/// `None` when no group type governs `op`, or none governs `item_types`.
fn predicate_sql(
    set: &GroupTypeSet,
    op: &str,
    viewer: &Viewer,
    item_types: Option<&[String]>,
    grants: Option<&GroupGrants>,
) -> Option<GroupPredicate> {
    if !set.predicate_applies(op, item_types) {
        return None;
    }
    let governing = set.governing(op);
    let group_types: Vec<String> = governing.iter().map(|t| t.machine_name.clone()).collect();
    let content_types = set.content_types(op).to_vec();

    let mut params = Params::default();
    let uid = params.bind(viewer.id);
    let mut sql = Sql {
        viewer,
        uid,
        params,
        unpublished: false,
        op,
        grants,
    };
    let mut parts = Vec::new();
    if !content_types.is_empty() {
        let listed = sql.params.list(&content_types);
        let governing_list = sql.params.list(&group_types);
        let in_group = format!(
            "FROM group_relationship gc JOIN item g ON g.id = gc.group_id {{join}}\
             WHERE gc.kind = 'content' AND gc.target_type = 'item' AND gc.target_id = item.id \
             AND g.type IN {governing_list}"
        );
        let ungoverned = format!("NOT EXISTS (SELECT 1 {})", in_group.replace("{join}", ""));
        let join = format!("{} ", sql.member_join("gc.group_id"));
        let allowed_by = sql.clauses(content_clauses(op), &governing);
        let allowed = format!(
            "EXISTS (SELECT 1 {} AND {allowed_by})",
            in_group.replace("{join}", &join)
        );
        parts.push(format!(
            "(item.type NOT IN {listed} OR {ungoverned} OR {allowed})"
        ));
    }
    let governing_list = sql.params.list(&group_types);
    let join = sql.member_join("g.id");
    let allowed_by = sql.clauses(group_clauses(op), &governing);
    parts.push(format!(
        "(item.type NOT IN {governing_list} OR EXISTS (SELECT 1 FROM item g {join} \
         WHERE g.id = item.id AND {allowed_by}))"
    ));
    // Whether the row is governed: the same membership tests as above,
    // without the viewer.
    let mut gparams = Params::default();
    let mut governed = Vec::new();
    if !content_types.is_empty() {
        let listed = gparams.list(&content_types);
        let governing_list = gparams.list(&group_types);
        governed.push(format!(
            "(item.type IN {listed} AND EXISTS (SELECT 1 FROM group_relationship gc \
             JOIN item g ON g.id = gc.group_id WHERE gc.kind = 'content' \
             AND gc.target_type = 'item' AND gc.target_id = item.id \
             AND g.type IN {governing_list}))"
        ));
    }
    let governing_list = gparams.list(&group_types);
    governed.push(format!("item.type IN {governing_list}"));
    Some(GroupPredicate {
        template: format!("({})", parts.join(" AND ")),
        values: sql.params.values,
        unpublished: sql.unpublished,
        governed_template: format!("({})", governed.join(" OR ")),
        governed_values: gparams.values,
    })
}

/// The types (outsider, insider) and `type/role` names (individual) that
/// grant `permission` to `viewer` among `types`: [`Viewer::has`] split by
/// scope. With `held`, the insider types are narrowed to the types the
/// viewer is an active member of, and the individual roles to the ones they
/// hold somewhere; without, every type and role that could grant it.
fn scope_lists(
    viewer: &Viewer,
    types: &[&GroupType],
    permission: &str,
    held: Option<(&HashSet<String>, &HashSet<String>)>,
) -> (Vec<String>, Vec<String>, Vec<String>) {
    let outsider: Vec<String> = types
        .iter()
        .filter(|t| viewer.outsider_has(t, permission))
        .map(|t| t.machine_name.clone())
        .collect();
    let insider: Vec<String> = types
        .iter()
        .filter(|t| viewer.insider_has(t, permission))
        .filter(|t| held.is_none_or(|(member_types, _)| member_types.contains(&t.machine_name)))
        .map(|t| t.machine_name.clone())
        .collect();
    let individual: Vec<String> = types
        .iter()
        .flat_map(|t| {
            t.roles
                .iter()
                .filter(|r| r.scope == RoleScope::Individual && r.grants(permission))
                .map(|r| format!("{}/{}", t.machine_name, r.name))
        })
        .filter(|name| held.is_none_or(|(_, roles)| roles.contains(name)))
        .collect();
    (outsider, insider, individual)
}

// ---------------------------------------------------------------------------
// Grants: the computed lists, cached per user (B298b)
// ---------------------------------------------------------------------------

/// How long a viewer's cached grants live when nothing invalidates them.
/// Every change that alters them invalidates them, so this only bounds how
/// long an entry for a user who stopped visiting stays in Redis.
const GRANTS_TTL_SECS: u64 = 3600;

/// The cache tag of one user's grants: a change to their memberships or
/// individual roles invalidates it.
pub fn user_grants_tag(user_id: Uuid) -> String {
    format!("group_grants_user:{user_id}")
}

/// The cache tag of every grant computed with group type `name`: a change
/// to its roles or their mappings invalidates it.
pub fn type_grants_tag(name: &str) -> String {
    format!("group_grants_type:{name}")
}

/// The lists one permission resolves to for one operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionLists {
    /// The operation.
    pub op: String,
    /// The group permission.
    pub permission: String,
    /// Types whose outsider roles grant it to the viewer.
    pub outsider: Vec<String>,
    /// Types whose insider roles grant it, among those the viewer is an
    /// active member of.
    pub insider: Vec<String>,
    /// `type/role` individual roles that grant it, among those the viewer
    /// holds.
    pub individual: Vec<String>,
}

/// A viewer's group grants: every list the predicate needs, computed from
/// the group types, the viewer's site roles and their active memberships,
/// so a listing does not work them out again. Nothing per membership reaches
/// the SQL: only type and role names, as before.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupGrants {
    /// Digest of what the lists were computed from besides the memberships:
    /// the group types' config and the viewer's site roles. Part of the
    /// cache key, so a change to either is never answered from the cache.
    pub grants_hash: String,
    /// Digest of the viewer's active member group ids.
    pub members_digest: String,
    /// The group types the viewer is an active member of a group of.
    pub member_types: Vec<String>,
    /// The groups in which the viewer holds individual roles, with them.
    pub individual_groups: Vec<(Uuid, Vec<String>)>,
    /// Per operation and permission, the lists.
    pub lists: Vec<PermissionLists>,
}

impl GroupGrants {
    fn lists_for(&self, op: &str, permission: &str) -> Option<&PermissionLists> {
        self.lists
            .iter()
            .find(|l| l.op == op && l.permission == permission)
    }

    /// Compute the grants of `viewer` from `set` and their active
    /// memberships: `(group id, group type, individual roles)`.
    fn compute(
        set: &GroupTypeSet,
        viewer: &Viewer,
        memberships: &[(Uuid, String, Vec<String>)],
    ) -> Self {
        let member_types: HashSet<String> = memberships.iter().map(|(_, t, _)| t.clone()).collect();
        let held_roles: HashSet<String> = memberships
            .iter()
            .flat_map(|(_, t, roles)| roles.iter().map(move |r| format!("{t}/{r}")))
            .collect();
        let mut lists = Vec::new();
        for op in super::types::OPERATIONS {
            let governing = set.governing(op);
            if governing.is_empty() {
                continue;
            }
            let mut permissions: Vec<&'static str> = content_clauses(op)
                .iter()
                .chain(group_clauses(op))
                .map(|c| c.permission)
                .collect();
            permissions.sort_unstable();
            permissions.dedup();
            for permission in permissions {
                let (outsider, insider, individual) = scope_lists(
                    viewer,
                    &governing,
                    permission,
                    Some((&member_types, &held_roles)),
                );
                lists.push(PermissionLists {
                    op: (*op).to_string(),
                    permission: permission.to_string(),
                    outsider,
                    insider,
                    individual,
                });
            }
        }
        let mut digest = Sha256::new();
        for (id, _, _) in memberships {
            digest.update(id.as_bytes());
        }
        let mut member_types: Vec<String> = member_types.into_iter().collect();
        member_types.sort();
        Self {
            grants_hash: grants_hash(set, viewer),
            members_digest: hex::encode(digest.finalize()),
            member_types,
            individual_groups: memberships
                .iter()
                .filter(|(_, _, roles)| !roles.is_empty())
                .map(|(id, _, roles)| (*id, roles.clone()))
                .collect(),
            lists,
        }
    }
}

/// The digest of the group types and the viewer's site roles.
fn grants_hash(set: &GroupTypeSet, viewer: &Viewer) -> String {
    let mut roles: Vec<&String> = viewer.site_roles.iter().collect();
    roles.sort();
    let mut hasher = Sha256::new();
    hasher.update(set.fingerprint().as_bytes());
    hasher.update([u8::from(viewer.authenticated)]);
    for role in roles {
        hasher.update(b"\n");
        hasher.update(role.as_bytes());
    }
    hex::encode(hasher.finalize())
}

/// The cache key of `user_id`'s grants computed under `grants_hash`.
fn grants_key(user_id: Uuid, grants_hash: &str) -> String {
    format!("group:grants:{user_id}:{grants_hash}")
}

// ---------------------------------------------------------------------------
// The service face: cached types, decide, predicate
// ---------------------------------------------------------------------------

/// The group rule source, with this server's copy of the group types.
///
/// Shared by [`crate::content::ItemService`] (the item check) and
/// [`super::GroupService`] (writes, which clear the copy).
#[derive(Clone)]
pub struct GroupRules {
    inner: Arc<Inner>,
}

struct Inner {
    pool: PgPool,
    /// This server's copy, with the epoch of the load that read it (or of
    /// the clear that dropped it).
    cached: RwLock<(Option<Arc<GroupTypeSet>>, u64)>,
    /// Counts loads and clears: a load's epoch is newer than every load
    /// begun before it, so what it reads is at least as fresh as theirs.
    epoch: AtomicU64,
    /// The shared cache the viewers' grants are kept in (B298b), bound once
    /// the application state has built it. Unbound, grants are not cached
    /// and the predicate is built from the types alone, as in B298a.
    cache: std::sync::OnceLock<CacheLayer>,
}

impl GroupRules {
    /// A rule source reading types from `pool`.
    pub fn new(pool: PgPool) -> Self {
        Self {
            inner: Arc::new(Inner {
                pool,
                cached: RwLock::new((None, 0)),
                epoch: AtomicU64::new(0),
                cache: std::sync::OnceLock::new(),
            }),
        }
    }

    /// Keep the viewers' grants in `cache`. Bound once; a second call is
    /// ignored.
    pub fn set_cache(&self, cache: CacheLayer) {
        let _ = self.inner.cache.set(cache);
    }

    /// `user`'s grants: from the cache when an entry computed under the
    /// current types and their site roles is there, else computed from one
    /// query for their active memberships and cached, tagged with the user
    /// and every group type. The anonymous visitor is nobody's member, so
    /// theirs cost no query and are not cached. `None` when no cache is
    /// bound.
    async fn grants(&self, set: &GroupTypeSet, user: &UserContext) -> Result<Option<GroupGrants>> {
        let viewer = Viewer::of(user);
        if !user.authenticated {
            return Ok(Some(GroupGrants::compute(set, &viewer, &[])));
        }
        let Some(cache) = self.inner.cache.get() else {
            return Ok(None);
        };
        let hash = grants_hash(set, &viewer);
        let key = grants_key(user.id, &hash);
        if let Some(raw) = cache.get(&key).await
            && let Ok(grants) = serde_json::from_str::<GroupGrants>(&raw)
            && grants.grants_hash == hash
        {
            return Ok(Some(grants));
        }
        let memberships = load_memberships(&self.inner.pool, user.id).await?;
        let grants = GroupGrants::compute(set, &viewer, &memberships);
        if let Ok(json) = serde_json::to_string(&grants) {
            let mut tags = vec![user_grants_tag(user.id)];
            tags.extend(set.iter().map(|t| type_grants_tag(&t.machine_name)));
            let tags: Vec<&str> = tags.iter().map(String::as_str).collect();
            cache.set(&key, &json, GRANTS_TTL_SECS, &tags).await;
        }
        Ok(Some(grants))
    }

    /// The grants cached for `user` under the current types, without
    /// computing them: what the next listing would read. For tests.
    #[doc(hidden)]
    pub async fn cached_grants(&self, user: &UserContext) -> Option<GroupGrants> {
        let cache = self.inner.cache.get()?;
        let set = self.types().await.ok()?;
        let hash = grants_hash(&set, &Viewer::of(user));
        let raw = cache.get(&grants_key(user.id, &hash)).await?;
        serde_json::from_str(&raw).ok()
    }

    /// Drop `user_id`'s cached grants: their memberships or individual roles
    /// changed. No other user's are touched.
    pub async fn forget_user(&self, user_id: Uuid) {
        if let Some(cache) = self.inner.cache.get() {
            cache.invalidate_tag(&user_grants_tag(user_id)).await;
        }
    }

    /// Drop every grant computed with group type `name`: its roles, their
    /// mappings or its groups changed. Grants that never saw it (it is new)
    /// are not reached, and need not be: the types are part of their key.
    pub async fn forget_type(&self, name: &str) {
        if let Some(cache) = self.inner.cache.get() {
            cache.invalidate_tag(&type_grants_tag(name)).await;
        }
    }

    /// Read the group types from the database into this server's copy: at
    /// startup, on a `GroupTypes` cache bump, after this server's own writes,
    /// and periodically, so the request path never asks the database for
    /// them. Once it returns, the copy is at least as fresh as what it read.
    pub async fn reload(&self) -> Result<Arc<GroupTypeSet>> {
        let epoch = self.begin_load();
        let set = Arc::new(GroupTypeSet::new(load_types(&self.inner.pool).await?));
        self.store(epoch, set.clone());
        Ok(set)
    }

    /// Start a load (or a clear): its epoch, newer than every one before it.
    fn begin_load(&self) -> u64 {
        self.inner.epoch.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// Keep `set`, read by the load that began at `epoch`, unless the copy
    /// held comes from a newer load or a newer clear. An older load that
    /// finishes late never puts a staler copy back, and a load never leaves
    /// a copy older than its own behind.
    fn store(&self, epoch: u64, set: Arc<GroupTypeSet>) {
        if let Ok(mut c) = self.inner.cached.write()
            && epoch > c.1
        {
            *c = (Some(set), epoch);
        }
    }

    /// Forget this server's copy, so the next read loads it: what a failed
    /// reload falls back to. A load begun before the clear does not bring
    /// its copy back.
    pub fn clear(&self) {
        if let Ok(mut c) = self.inner.cached.write() {
            *c = (None, self.begin_load());
        }
    }

    /// Every group type: this server's copy, loaded once if there is none.
    pub async fn types(&self) -> Result<Arc<GroupTypeSet>> {
        if let Ok(c) = self.inner.cached.read()
            && let Some(set) = c.0.as_ref()
        {
            return Ok(set.clone());
        }
        self.reload().await
    }

    /// What group rules say about `op` on `item` for `user`.
    pub async fn decide(&self, item: &Item, op: &str, user: &UserContext) -> Result<GroupDecision> {
        let Some(op) = normalize_operation(op) else {
            return Ok(GroupDecision::Ungoverned);
        };
        if bypasses(user) {
            return Ok(GroupDecision::Ungoverned);
        }
        let set = self.types().await?;
        if !set.may_govern(&item.item_type, op) {
            return Ok(GroupDecision::Ungoverned);
        }
        let facts = self
            .facts(&self.inner.pool, &set, &[item], op, user)
            .await?;
        Ok(self.decide_with(&set, item, op, user, &facts))
    }

    /// [`Self::decide`] with the facts already fetched by [`Self::facts`] for
    /// a batch the item is in, so a page of rows costs one query.
    pub fn decide_with(
        &self,
        set: &GroupTypeSet,
        item: &Item,
        op: &str,
        user: &UserContext,
        facts: &GroupFacts,
    ) -> GroupDecision {
        decide_from(set, item, op, user, facts)
    }

    /// The facts for every item in `items` group rules may govern for `op`,
    /// in one query (none when no item needs any), read through `db`: the
    /// caller's own connection when it holds one, so a check made inside a
    /// transaction never waits on the pool for a second connection.
    pub async fn facts<'e, E>(
        &self,
        db: E,
        set: &GroupTypeSet,
        items: &[&Item],
        op: &str,
        user: &UserContext,
    ) -> Result<GroupFacts>
    where
        E: sqlx::PgExecutor<'e>,
    {
        let Some(op) = normalize_operation(op) else {
            return Ok(GroupFacts::new("", user));
        };
        let mut facts = GroupFacts::new(op, user);
        let mut content_ids = Vec::new();
        let mut group_ids = Vec::new();
        for item in items {
            if !set.may_govern(&item.item_type, op) {
                continue;
            }
            facts.asked.insert(item.id);
            if set.get(&item.item_type).is_some() {
                group_ids.push(item.id);
            } else {
                content_ids.push(item.id);
            }
        }
        if content_ids.is_empty() && group_ids.is_empty() {
            return Ok(facts);
        }
        let rows: Vec<GroupFact> = sqlx::query_as(
            "SELECT gc.target_id AS item_id, g.type AS group_type, FALSE AS is_self, \
                    gm.id IS NOT NULL AS member, \
                    ARRAY(SELECT r.role::text FROM group_membership_role r \
                          WHERE r.relationship_id = gm.id) AS roles \
             FROM group_relationship gc \
             JOIN item g ON g.id = gc.group_id \
             LEFT JOIN group_relationship gm ON gm.group_id = gc.group_id \
                  AND gm.kind = 'member' AND gm.target_type = 'user' \
                  AND gm.target_id = $3 AND gm.state = 'active' \
             WHERE gc.kind = 'content' AND gc.target_type = 'item' AND gc.target_id = ANY($1) \
             UNION ALL \
             SELECT g.id, g.type, TRUE, gm.id IS NOT NULL, \
                    ARRAY(SELECT r.role::text FROM group_membership_role r \
                          WHERE r.relationship_id = gm.id) \
             FROM item g \
             LEFT JOIN group_relationship gm ON gm.group_id = g.id \
                  AND gm.kind = 'member' AND gm.target_type = 'user' \
                  AND gm.target_id = $3 AND gm.state = 'active' \
             WHERE g.id = ANY($2)",
        )
        .bind(&content_ids)
        .bind(&group_ids)
        .bind(user.id)
        .fetch_all(db)
        .await
        .context("load group access facts")?;
        for row in rows {
            facts.by_item.entry(row.item_id).or_default().push(row);
        }
        Ok(facts)
    }

    /// The SQL predicate for `op` and `user` over the `item` row, or `None`
    /// when group rules cannot affect the result: the user bypasses them, no
    /// group type governs `op`, or none governs any of `item_types` (`None`
    /// meaning every type).
    pub async fn predicate(
        &self,
        op: &str,
        user: &UserContext,
        item_types: Option<&[String]>,
    ) -> Result<Option<String>> {
        Ok(self
            .predicate_expr(op, user, item_types)
            .await?
            .map(|p| p.to_sql()))
    }

    /// [`Self::predicate`] with its values bound: what Gather adds.
    pub async fn predicate_expr(
        &self,
        op: &str,
        user: &UserContext,
        item_types: Option<&[String]>,
    ) -> Result<Option<GroupPredicate>> {
        let Some(op) = normalize_operation(op) else {
            return Ok(None);
        };
        if bypasses(user) {
            return Ok(None);
        }
        let set = self.types().await?;
        // No group type governs what is listed: no predicate, and no grants
        // read, so such a listing costs what it did before groups.
        if !set.predicate_applies(op, item_types) {
            return Ok(None);
        }
        let grants = self.grants(&set, user).await?;
        Ok(predicate_sql(
            &set,
            op,
            &Viewer::of(user),
            item_types,
            grants.as_ref(),
        ))
    }
}

/// [`GroupRules::decide_with`]: the rule applied to one item with facts
/// fetched for a batch.
fn decide_from(
    set: &GroupTypeSet,
    item: &Item,
    op: &str,
    user: &UserContext,
    facts: &GroupFacts,
) -> GroupDecision {
    let Some(op) = normalize_operation(op) else {
        return GroupDecision::Ungoverned;
    };
    if bypasses(user) || !set.may_govern(&item.item_type, op) {
        return GroupDecision::Ungoverned;
    }
    if !facts.answer_for(item, op, user) {
        tracing::warn!(
            item_id = %item.id,
            "group facts were fetched for another item, viewer or operation; denying"
        );
        return GroupDecision::Deny;
    }
    evaluate(set, item, op, &facts.viewer, facts.for_item(item.id))
}

/// `user_id`'s active memberships: the group, its type and the individual
/// roles held there.
async fn load_memberships(
    pool: &PgPool,
    user_id: Uuid,
) -> Result<Vec<(Uuid, String, Vec<String>)>> {
    sqlx::query_as(
        "SELECT gm.group_id, g.type, \
                ARRAY(SELECT r.role::text FROM group_membership_role r \
                      WHERE r.relationship_id = gm.id ORDER BY r.role) \
         FROM group_relationship gm JOIN item g ON g.id = gm.group_id \
         WHERE gm.kind = 'member' AND gm.target_type = 'user' \
           AND gm.target_id = $1 AND gm.state = 'active' \
         ORDER BY gm.group_id",
    )
    .bind(user_id)
    .fetch_all(pool)
    .await
    .context("load the viewer's group memberships")
}

/// Read every group type.
pub(crate) async fn load_types(pool: &PgPool) -> Result<Vec<GroupType>> {
    let rows: Vec<(String, String, serde_json::Value)> =
        sqlx::query_as("SELECT machine_name, label, config FROM group_type")
            .fetch_all(pool)
            .await
            .context("load group types")?;
    rows.into_iter()
        .map(|(machine_name, label, config)| parse_type(machine_name, label, config))
        .collect()
}

/// One stored group type. A type that cannot be read must not open its
/// groups: it fails the load, and with it every governed decision (which
/// denies).
pub(crate) fn parse_type(
    machine_name: String,
    label: String,
    mut config: serde_json::Value,
) -> Result<GroupType> {
    if let Some(obj) = config.as_object_mut() {
        obj.insert("machine_name".into(), machine_name.clone().into());
        obj.insert("label".into(), label.into());
    }
    serde_json::from_value::<GroupType>(config)
        .map_err(|e| anyhow::anyhow!("group type '{machine_name}' has unreadable config: {e}"))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::group::{GroupRole, GroupVisibility};

    fn role(name: &str, scope: RoleScope, site: &[&str], perms: &[&str]) -> GroupRole {
        GroupRole {
            name: name.into(),
            label: name.into(),
            scope,
            site_roles: site.iter().map(|s| s.to_string()).collect(),
            admin: false,
            permissions: perms.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn set() -> GroupTypeSet {
        let mut t = GroupType::new("team", "Team", GroupVisibility::Private);
        t.content_types.push(crate::group::GroupContentType {
            item_type: "page".into(),
            cardinality: 1,
        });
        t.roles = vec![
            role(
                "visitor",
                RoleScope::Outsider,
                &[AUTHENTICATED_ROLE_NAME],
                &["view content"],
            ),
            role(
                "member",
                RoleScope::Insider,
                &[AUTHENTICATED_ROLE_NAME],
                &["view content"],
            ),
        ];
        GroupTypeSet::new([t])
    }

    fn page(id: Uuid) -> Item {
        Item {
            id,
            current_revision_id: None,
            item_type: "page".to_string(),
            title: String::new(),
            author_id: Uuid::nil(),
            status: 1,
            created: 0,
            changed: 0,
            promote: 0,
            sticky: 0,
            fields: serde_json::Value::Null,
            stage_id: crate::models::stage::LIVE_STAGE_ID,
            language: "en".to_string(),
            item_group_id: id,
            retention_days: None,
            comment_mode: None,
        }
    }

    #[test]
    fn facts_answer_only_for_their_viewer_operation_and_items() {
        let set = set();
        let member = UserContext::authenticated(Uuid::now_v7(), vec![])
            .with_roles(vec![AUTHENTICATED_ROLE_NAME.into()]);
        let other = UserContext::authenticated(Uuid::now_v7(), vec![])
            .with_roles(vec![AUTHENTICATED_ROLE_NAME.into()]);
        let asked = page(Uuid::now_v7());
        let missing = page(Uuid::now_v7());
        let mut facts = GroupFacts::new("view", &member);
        facts.asked.insert(asked.id);
        facts.by_item.insert(
            asked.id,
            vec![GroupFact {
                item_id: asked.id,
                group_type: "team".into(),
                is_self: false,
                member: true,
                roles: vec![],
            }],
        );
        assert_eq!(
            decide_from(&set, &asked, "view", &member, &facts),
            GroupDecision::Allow
        );
        // Another viewer cannot borrow the member's standing.
        assert_eq!(
            decide_from(&set, &asked, "view", &other, &facts),
            GroupDecision::Deny
        );
        // An item the facts were not fetched for is not taken as ungrouped.
        assert_eq!(
            decide_from(&set, &missing, "view", &member, &facts),
            GroupDecision::Deny
        );
        // Nor do view facts answer an update.
        assert_eq!(
            decide_from(&set, &asked, "update", &member, &facts),
            GroupDecision::Deny
        );
    }

    #[test]
    fn no_group_types_means_no_predicate() {
        let viewer = Viewer::of(&UserContext::anonymous());
        assert!(predicate_sql(&GroupTypeSet::default(), "view", &viewer, None, None).is_none());
    }

    #[test]
    fn ungoverned_item_types_mean_no_predicate() {
        let viewer = Viewer::of(&UserContext::anonymous());
        let other = vec!["article".to_string()];
        assert!(predicate_sql(&set(), "view", &viewer, Some(&other), None).is_none());
        let page = vec!["page".to_string()];
        assert!(predicate_sql(&set(), "view", &viewer, Some(&page), None).is_some());
    }

    #[test]
    fn private_outsider_roles_never_reach_the_predicate() {
        let user = UserContext::authenticated(Uuid::nil(), vec![]);
        let sql = predicate_sql(&set(), "view", &Viewer::of(&user), None, None)
            .unwrap()
            .to_sql();
        assert!(!sql.contains("gm.id IS NULL AND"), "{sql}");
        assert!(
            sql.contains("gm.id IS NOT NULL AND g.type IN ('team')"),
            "{sql}"
        );
    }

    #[test]
    fn names_are_bound_values_not_sql() {
        let mut t = GroupType::new("team", "Team", GroupVisibility::Public);
        t.content_types.push(crate::group::GroupContentType {
            item_type: "a'b".into(),
            cardinality: 1,
        });
        let set = GroupTypeSet::new([t]);
        let p = predicate_sql(
            &set,
            "view",
            &Viewer::of(&UserContext::anonymous()),
            None,
            None,
        )
        .unwrap();
        assert!(!p.template.contains("a'b"), "{}", p.template);
        assert!(p.values.contains(&Value::from("a'b".to_string())));
        assert!(
            p.to_sql().contains("a''b") || p.to_sql().contains("a\\'b"),
            "{}",
            p.to_sql()
        );
    }

    /// Grants narrow the insider and individual lists to what the viewer
    /// holds, and never inline a group id (B298b).
    #[test]
    fn grants_narrow_the_lists_to_what_the_viewer_holds() {
        let set = set();
        let user = UserContext::authenticated(Uuid::now_v7(), vec![])
            .with_roles(vec![AUTHENTICATED_ROLE_NAME.into()]);
        let viewer = Viewer::of(&user);
        let unnarrowed = predicate_sql(&set, "view", &viewer, None, None).unwrap();
        let nobody = GroupGrants::compute(&set, &viewer, &[]);
        let narrowed = predicate_sql(&set, "view", &viewer, None, Some(&nobody)).unwrap();
        assert!(unnarrowed.to_sql().contains("gm.id IS NOT NULL"));
        assert!(
            !narrowed.to_sql().contains("gm.id IS NOT NULL"),
            "{}",
            narrowed.to_sql()
        );
        let group = Uuid::now_v7();
        let member = GroupGrants::compute(&set, &viewer, &[(group, "team".into(), vec![])]);
        let sql = predicate_sql(&set, "view", &viewer, None, Some(&member))
            .unwrap()
            .to_sql();
        assert_eq!(sql, unnarrowed.to_sql());
        assert!(!sql.contains(&group.to_string()));
        assert_eq!(member.member_types, vec!["team".to_string()]);
        assert_ne!(member.members_digest, nobody.members_digest);
        // The grants' key moves with the types and the site roles.
        let other = Viewer::of(&user.clone().with_roles(vec!["editor".into()]));
        assert_ne!(grants_hash(&set, &viewer), grants_hash(&set, &other));
        assert_ne!(
            grants_hash(&set, &viewer),
            grants_hash(&GroupTypeSet::default(), &viewer)
        );
    }

    /// A listing with its own status rule keeps it for ungoverned rows only
    /// when a group can grant an unpublished one.
    #[test]
    fn a_site_rule_applies_to_ungoverned_rows() {
        let user = UserContext::authenticated(Uuid::nil(), vec![])
            .with_roles(vec![AUTHENTICATED_ROLE_NAME.into()]);
        let p = predicate_sql(&set(), "view", &Viewer::of(&user), None, None).unwrap();
        assert!(!p.may_allow_unpublished());
        assert_eq!(
            p.with_site_rule("status = 1"),
            format!("((status = 1) AND {})", p.to_sql())
        );
        assert!(
            p.governed_sql().contains("item.type IN ('team')"),
            "{}",
            p.governed_sql()
        );
        assert!(
            p.governed_sql().contains("item.type IN ('page')"),
            "{}",
            p.governed_sql()
        );

        let mut t = set().get("team").unwrap().clone();
        t.roles[1]
            .permissions
            .push("view unpublished content".into());
        let set = GroupTypeSet::new([t]);
        let p = predicate_sql(&set, "view", &Viewer::of(&user), None, None).unwrap();
        assert!(p.may_allow_unpublished());
        assert_eq!(
            p.with_site_rule("status = 1"),
            format!(
                "(({}) AND ((status = 1) OR {}))",
                p.to_sql(),
                p.governed_sql()
            )
        );
    }

    #[tokio::test]
    async fn a_load_that_started_first_never_overwrites_a_later_one() {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://localhost/unused")
            .unwrap();
        let rules = GroupRules::new(pool);
        let first = rules.begin_load();
        let second = rules.begin_load();
        // The later load finishes first, then the earlier, staler one.
        rules.store(second, Arc::new(set()));
        rules.store(first, Arc::new(GroupTypeSet::default()));
        let kept = rules.types().await.unwrap();
        assert!(
            kept.get("team").is_some(),
            "the older load overwrote the newer"
        );
        // A load that finishes before a newer one stores its copy rather
        // than leave an older one in place until the newer one finishes.
        let fourth = rules.begin_load();
        let _fifth = rules.begin_load();
        rules.store(fourth, Arc::new(GroupTypeSet::default()));
        assert!(
            rules.types().await.unwrap().is_empty(),
            "the finished load was dropped"
        );
        // A clear after a load began wins over that load.
        let third = rules.begin_load();
        rules.clear();
        rules.store(third, Arc::new(set()));
        assert!(rules.inner.cached.read().unwrap().0.is_none());
    }
}
