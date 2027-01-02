//! The group access rule (B298a): one rule source, two outputs.
//!
//! The same clause table (`content_clauses`, `group_clauses`) and the same
//! role resolution, both in [`crate::access::decide`], answer both questions:
//!
//! - the item check: this module gathers the group facts
//!   ([`GroupAccessFacts`]) and [`crate::access::decide_item_access`]
//!   decides; [`GroupRules::decide`] asks the same rule for the group step
//!   alone;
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
//! - The group item itself is decided by its own type's rules and, when a
//!   governing type lists its type as content (which `save_type` refuses, so
//!   only a write past it gives one), by the groups it is in as well: either
//!   Deny denies, and its own active members are exempt from the enclosing
//!   groups' Deny (B480).
//! - A user's scope in one group: an active member holds the insider roles
//!   mapped from their site roles, plus the individual roles assigned to
//!   them in that group; anyone else (anonymous, a pending or invited
//!   member) holds the outsider roles mapped from their site roles, and
//!   nothing at all when the type is private.
//! - The site administrator and the kernel's background principal skip group
//!   rules entirely. `bypass group access` drops a group's Deny and keeps its
//!   Allow (B480): its holder is refused by no group, and allowed by one that
//!   grants them the operation.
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
use std::sync::{Arc, LazyLock, RwLock};

use anyhow::{Context, Result};
use sea_query::{Expr, PostgresQueryBuilder, Query, SimpleExpr, Value};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

use super::types::{GroupType, RoleScope, normalize_operation};
use crate::cache::CacheLayer;
use crate::content::item_service::{FieldAccessGroup, FieldAccessItem};
use crate::models::Item;
use crate::models::tenant::DEFAULT_TENANT_ID;
// The unit tests below name the implied site roles.
#[cfg(test)]
use crate::models::role::well_known::AUTHENTICATED_MACHINE_NAME;
use crate::tap::UserContext;

use crate::access::decide::{
    self as rule, Clause, Cond, GroupAccessFacts, GroupStanding, GroupTypeFacts, Membership,
    Standing, ViewerFacts, content_clauses, group_clauses,
};
pub use crate::access::decide::{BYPASS_GROUP_ACCESS, GroupDecision};

/// Whether `user` skips group rules: [`rule::bypasses_groups`] read straight
/// from the context. Group management (memberships, roles) reads it; the
/// item check does not skip group facts for it, since `bypass group access`
/// keeps what a group grants ([`skips_group_facts`]).
pub fn bypasses(user: &UserContext) -> bool {
    user.is_admin() || user.has_permission(BYPASS_GROUP_ACCESS)
}

/// The most groups of a page for which every way to be a member of some of them is tried
/// ([`GroupTypeSet::whoever_is_a_member`]), which doubles with each.
const MOST_UNKNOWN: usize = 4;

/// Whether group facts cannot change the item check for `user`: the site
/// administrator, whom its first step allows, so a caller can skip gathering
/// them. A holder of `bypass group access`
/// is not one: a group may still allow them what site rules do not.
pub fn skips_group_facts(user: &UserContext) -> bool {
    user.is_admin()
}

/// The viewer as group roles see them.
type Viewer = ViewerFacts;

// ---------------------------------------------------------------------------
// The configured types
// ---------------------------------------------------------------------------

/// The group types of one site, as one server holds them: its own and no
/// other's (hosted tenancy part S10).
#[derive(Debug, Default)]
pub struct GroupTypeSet {
    /// The site this set is for, `None` for the main site (a single site, the
    /// network host, and work outside any site).
    site: Option<Uuid>,
    types: HashMap<String, GroupType>,
    /// Each type as the access rule reads it, converted once per set.
    facts: HashMap<String, GroupTypeFacts>,
    /// Per operation, the item types a type governing it lists as content,
    /// sorted: worked out once per set, not once per row checked.
    content_by_op: HashMap<&'static str, Vec<String>>,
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
        let facts = types
            .iter()
            .map(|(name, t)| (name.clone(), GroupTypeFacts::from(t)))
            .collect();
        Self {
            site: None,
            types,
            facts,
            content_by_op,
        }
    }

    /// Build the set of `site` (`None` for the main site) from every stored
    /// type and the site that owns it.
    pub fn for_site(site: Option<Uuid>, rows: &[(Option<Uuid>, GroupType)]) -> Self {
        let own = rows.iter().filter(|(owner, _)| *owner == site);
        let mut set = Self::new(own.map(|(_, t)| t.clone()));
        set.site = site;
        set
    }

    /// The site this set is for, `None` for the main site.
    pub fn site(&self) -> Option<Uuid> {
        self.site
    }

    /// The field access block for an item whose group facts are `facts`: one
    /// entry per group of a known type, ordered by group id then relation,
    /// each with the roles `viewer` holds there.
    pub(super) fn field_block(
        &self,
        facts: &[FieldGroupFact],
        viewer: &ViewerFacts,
    ) -> FieldAccessItem {
        let mut groups: Vec<FieldAccessGroup> = facts
            .iter()
            .filter_map(|f| {
                let t = self.type_facts(&f.group_type)?;
                let standing = Standing {
                    membership: if f.member {
                        Membership::Active
                    } else {
                        Membership::NotMember
                    },
                    roles: f.roles.clone(),
                };
                Some(FieldAccessGroup {
                    group_id: f.group_id,
                    group_type: f.group_type.clone(),
                    relation: if f.is_self { "group" } else { "content" }.to_string(),
                    member: f.member,
                    roles: rule::roles_held(t, viewer, &standing),
                })
            })
            .collect();
        groups.sort_by(|a, b| (a.group_id, &a.relation).cmp(&(b.group_id, &b.relation)));
        FieldAccessItem { groups }
    }

    /// The type named `name` as the access rule reads it.
    fn type_facts(&self, name: &str) -> Option<&GroupTypeFacts> {
        self.facts.get(name)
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

    /// Whether an item of `item_type` may be a group or the content of one.
    pub(crate) fn may_hold(&self, item_type: &str) -> bool {
        self.types.contains_key(item_type)
            || self
                .types
                .values()
                .flat_map(|t| &t.content_types)
                .any(|content| content.item_type == item_type)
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
        // `bypass group access` gets a predicate that refuses no row: a
        // caller that only filters needs none.
        if user.has_permission(BYPASS_GROUP_ACCESS) {
            return None;
        }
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
        if skips_group_facts(user) {
            return None;
        }
        let governing = self.predicate_applies(op, item_types)?;
        predicate_sql(self, op, &ViewerFacts::of(user), &governing, None)
    }

    /// Whether group rules can affect a listing of `item_types` (`None`
    /// meaning every type) for `op` (normalized): some type governs `op`,
    /// and governs one of the queried types or their content. When not, no
    /// predicate is built and no grants are read.
    fn predicate_applies(
        &self,
        op: &str,
        item_types: Option<&[String]>,
    ) -> Option<Vec<&GroupType>> {
        let governing = self.governing(op);
        if governing.is_empty() {
            return None;
        }
        let content_types = self.content_types(op);
        item_types
            .is_none_or(|queried| {
                queried.iter().any(|t| {
                    governing.iter().any(|g| g.machine_name == *t) || content_types.contains(t)
                })
            })
            .then_some(governing)
    }

    /// Whether group rules may decide `op` on an item of `item_type`: it is a
    /// governing group type, or a governing type lists it as content.
    pub fn may_govern(&self, item_type: &str, op: &str) -> bool {
        self.types.get(item_type).is_some_and(|t| t.governs(op))
            || self.governs_content(op, item_type)
    }

    /// The group facts an item of `item_type` in groups of the types `in_groups` has for
    /// `op`, one for each way a viewer can be a member of some of them and not of others:
    /// for a caller that does not know which. Somebody who is not signed in is a member of
    /// none. Of a member no role is given that was assigned to them alone; such a role
    /// only ever adds a permission, so what the rule grants without one it grants.
    ///
    /// `None` when there are more than [`MOST_UNKNOWN`] groups to be a member of.
    pub(crate) fn whoever_is_a_member(
        &self,
        item_type: &str,
        op: &str,
        in_groups: &[String],
        signed_in: bool,
    ) -> Option<Vec<GroupAccessFacts>> {
        let op = normalize_operation(op)?;
        if !self.may_govern(item_type, op) {
            return Some(vec![GroupAccessFacts::none()]);
        }
        let is_group = self.type_facts(item_type).is_some();
        let groups: Vec<(&str, bool)> = is_group
            .then_some((item_type, true))
            .into_iter()
            .chain(in_groups.iter().map(|group| (group.as_str(), false)))
            .collect();
        let unknown = if signed_in { groups.len() } else { 0 };
        if unknown > MOST_UNKNOWN {
            return None;
        }
        Some(
            (0..1u32 << unknown)
                .map(|members| {
                    let facts: Vec<GroupFact> = groups
                        .iter()
                        .enumerate()
                        .map(|(at, (group_type, is_self))| GroupFact {
                            item_id: Uuid::nil(),
                            group_type: (*group_type).to_string(),
                            is_self: *is_self,
                            member: members >> at & 1 == 1,
                            roles: Vec::new(),
                        })
                        .collect();
                    self.access_facts(item_type, op, &facts)
                })
                .collect(),
        )
    }

    /// The group facts of an item of `item_type` for `op` (normalized) from its rows in a
    /// facts query: the item's own type when it is a group, the viewer's
    /// standing in it, and the groups of known types it is in.
    fn access_facts(&self, item_type: &str, op: &str, facts: &[GroupFact]) -> GroupAccessFacts {
        let own_type = self.type_facts(item_type).cloned();
        let own_standing = facts
            .iter()
            .find(|f| f.is_self)
            .map(GroupFact::standing)
            .unwrap_or_default();
        let groups = facts
            .iter()
            .filter(|f| !f.is_self)
            .filter_map(|f| {
                self.type_facts(&f.group_type).map(|t| GroupStanding {
                    group_type: t.clone(),
                    standing: f.standing(),
                })
            })
            .collect();
        GroupAccessFacts::Read {
            own_type,
            own_standing,
            listed_as_content: self.governs_content(op, item_type),
            groups,
        }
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

impl GroupFact {
    /// The viewer's standing in this group, as the rule reads it. The facts
    /// query reads active memberships only: a pending or invited member is
    /// reported as no member, which the rule treats alike.
    fn standing(&self) -> Standing {
        Standing {
            membership: if self.member {
                Membership::Active
            } else {
                Membership::NotMember
            },
            roles: self.roles.clone(),
        }
    }
}

/// One group holding an item (or, `is_self`, the item being the group), with
/// the viewer's standing there, as the field access block reads it.
#[derive(Debug, Clone, sqlx::FromRow)]
pub(super) struct FieldGroupFact {
    pub(super) item_id: Uuid,
    pub(super) group_id: Uuid,
    pub(super) group_type: String,
    pub(super) is_self: bool,
    pub(super) member: bool,
    pub(super) roles: Vec<String>,
}

/// The facts for a batch of items, fetched in one query for one viewer and
/// one operation. They answer only for that viewer, that operation and the
/// items asked about: [`GroupFacts::access_facts`] reports a governed item
/// they were not fetched for as unreadable (which denies) rather than read
/// another viewer's standing or mistake a missing item for an ungrouped one.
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
            viewer: ViewerFacts::of(user),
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

    /// The group facts of `item` for `op` and `user`, as the rule reads
    /// them, from these facts and `set`.
    pub fn access_facts(
        &self,
        set: &GroupTypeSet,
        item: &Item,
        op: &str,
        user: &UserContext,
    ) -> GroupAccessFacts {
        let Some(op) = normalize_operation(op) else {
            return GroupAccessFacts::none();
        };
        if skips_group_facts(user) || !set.may_govern(&item.item_type, op) {
            return GroupAccessFacts::none();
        }
        if !self.answer_for(item, op, user) {
            tracing::warn!(
                item_id = %item.id,
                "group facts were fetched for another item, viewer or operation; denying"
            );
            return GroupAccessFacts::Unreadable;
        }
        set.access_facts(&item.item_type, op, self.for_item(item.id))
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
    /// The placeholder the rendered text reads the viewer's id at, `None`
    /// for the id itself ([`Self::reading_viewer_at`]).
    viewer_at: Option<&'static str>,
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
            viewer_at: None,
        }
    }

    /// `predicate` (or no group rule), built from the main site's types,
    /// narrowed to the rows whose own site rules them as the main site would:
    /// what a listing that crosses sites adds. Each site has types of its own
    /// (hosted tenancy part S10), so the main site's could show a row its site
    /// closed; such rows fail closed ([`AS_ON_THE_MAIN_SITE`]).
    pub fn ruled_as_on_the_main_site(predicate: Option<Self>) -> Self {
        let agree = AS_ON_THE_MAIN_SITE.as_str();
        match predicate {
            Some(p) => Self {
                template: format!("({} AND {agree})", p.template),
                governed_template: format!("({} OR NOT {agree})", p.governed_template),
                ..p
            },
            None => Self {
                template: agree.to_string(),
                values: Vec::new(),
                unpublished: false,
                governed_template: format!("(NOT {agree})"),
                governed_values: Vec::new(),
                viewer_at: None,
            },
        }
    }

    /// Whether the predicate can admit an unpublished item: some group
    /// grants this viewer a way to see one. A query that otherwise narrows
    /// an anonymous viewer to published rows must not then, or it would
    /// hide what the item check allows.
    pub fn may_allow_unpublished(&self) -> bool {
        self.unpublished
    }

    /// The predicate whose rendered text ([`Self::to_sql`],
    /// [`Self::governed_sql`]) reads the viewer's id at the placeholder
    /// `param`, where the statement it goes into binds it: viewers who hold the
    /// same roles then run one statement.
    pub(crate) fn reading_viewer_at(mut self, param: &'static str) -> Self {
        self.viewer_at = Some(param);
        self
    }

    /// `template` over `values` as SQL text.
    fn rendered(&self, template: &str, values: &[Value]) -> String {
        let sql = render(Expr::cust_with_values(
            template.to_string(),
            values.to_vec(),
        ));
        let Some(param) = self.viewer_at else {
            return sql;
        };
        // The one uuid a predicate binds is the viewer's, and no name is one.
        match values.iter().find(|v| matches!(v, Value::Uuid(_))) {
            Some(id) => sql.replace(&render(Expr::val(id.clone()).into()), param),
            None => sql,
        }
    }

    /// The expression Gather adds to its query.
    pub fn expr(&self) -> SimpleExpr {
        Expr::cust_with_values(self.template.clone(), self.values.clone())
    }

    /// The expression rendered as one SQL string, its values inlined and
    /// escaped by the query builder, for a caller that runs plain SQL.
    pub fn to_sql(&self) -> String {
        self.rendered(&self.template, &self.values)
    }

    /// Whether the `item` row is governed by group rules for this operation,
    /// rendered as [`Self::to_sql`] is: true exactly for the rows on which
    /// the predicate is the whole answer. A listing that also applies its
    /// own status rule (search narrows to published rows) combines the two
    /// with [`Self::with_site_rule`].
    pub fn governed_sql(&self) -> String {
        self.rendered(&self.governed_template, &self.governed_values)
    }

    /// `site_rule` (the listing's own condition for an ungrouped row, such
    /// as `status = 1`) combined with this predicate the way the item check
    /// combines them: a governed row is decided by the group rule alone, an
    /// ungoverned one by `site_rule` alone. When no group grants this viewer
    /// an unpublished item, `site_rule AND predicate` already says that, and
    /// is what is returned.
    pub fn with_site_rule(&self, site_rule: &str) -> String {
        if !self.unpublished {
            return format!("(({site_rule}) AND {})", self.to_sql());
        }
        self.deciding_governed_rows(site_rule)
    }

    /// `site_rule` for an ungoverned row and this predicate for a governed
    /// one, whatever either admits: the item check's own split (B401). Use
    /// it when `site_rule` can refuse a published row a group grants (an
    /// Internal stage, a viewer without `access content`), where
    /// [`Self::with_site_rule`]'s shorter form would lose that row.
    pub fn deciding_governed_rows(&self, site_rule: &str) -> String {
        format!(
            "(({}) AND (({site_rule}) OR {}))",
            self.to_sql(),
            self.governed_sql()
        )
    }
}

/// True for an `item` row the main site's group types say of what its own site's
/// do. The main site's rows are; on another site, the item is no group, or one
/// of a type with the same rules on both, and each group it is in is of a type
/// with the same rules on both, which lists the item's type. Two types have the
/// same rules when their settings are equal but for those no access decision
/// reads. Constant SQL, no values: each probe starts from the row itself and
/// reads the types by their keys.
static AS_ON_THE_MAIN_SITE: LazyLock<String> = LazyLock::new(|| {
    // What a type has besides its rules.
    const BESIDES: &str = "ARRAY['join_policy', 'creator_membership', 'creator_roles', \
         'max_members', 'invite_expiry_days', 'path_key']";
    let same_rules = |row: &str, and: &str| {
        format!(
            "EXISTS (SELECT 1 FROM group_type mt JOIN group_type st \
                 ON st.machine_name = mt.machine_name AND st.tenant_id = {row}.tenant_id \
             WHERE mt.tenant_id IS NULL AND mt.machine_name = {row}.type \
               AND mt.config - {BESIDES} = st.config - {BESIDES}{and})"
        )
    };
    format!(
        "(item.tenant_id = '{DEFAULT_TENANT_ID}' OR ( \
             (NOT EXISTS (SELECT 1 FROM group_type at WHERE at.machine_name = item.type \
                 AND (at.tenant_id IS NULL OR at.tenant_id = item.tenant_id)) OR {own}) \
             AND NOT EXISTS (SELECT 1 FROM group_relationship gc JOIN item g ON g.id = gc.group_id \
                 WHERE gc.target_type = 'item' AND gc.target_id = item.id AND gc.kind = 'content' \
                 AND NOT {around})))",
        own = same_rules("item", ""),
        around = same_rules(
            "g",
            " AND st.config -> 'content_types' \
             @> jsonb_build_array(jsonb_build_object('item_type', item.type))",
        ),
    )
});

/// One expression as SQL text, its values inlined and escaped.
pub(crate) fn render(expr: SimpleExpr) -> String {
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
    /// The types, as the access rule reads them.
    set: &'a GroupTypeSet,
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
    /// types in `types`: [`rule::scope_has`] as a predicate. `None` when no type
    /// grants `permission` in any scope.
    fn has(&mut self, types: &[&GroupType], permission: &str) -> Option<String> {
        let (outsider, insider, individual) = self
            .grants
            .and_then(|g| g.lists(types, self.op, permission))
            .unwrap_or_else(|| scope_lists(self.viewer, self.set, types, permission));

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

    /// Whether a group of a type in `governing_list` (bound names) the `item`
    /// row is listed in grants the operation: the rule's
    /// `enclosing_decision` allowing.
    fn enclosing_allowed(&mut self, governing_list: &str, governing: &[&GroupType]) -> String {
        let join = format!("{} ", self.member_join("gc.group_id"));
        let allowed_by = self.clauses(content_clauses(self.op), governing);
        format!(
            "EXISTS (SELECT 1 {} AND {allowed_by})",
            in_group(governing_list, &join)
        )
    }

    /// Whether the `item` row is a group of one of `types` the viewer is an
    /// active member of: the exemption from its enclosing groups' Deny.
    fn self_active(&mut self, types: &[String]) -> String {
        let list = self.params.list(types);
        format!(
            "(item.type IN {list} AND EXISTS (SELECT 1 FROM group_relationship sm \
             WHERE sm.group_id = item.id AND sm.kind = 'member' AND sm.target_type = 'user' \
             AND sm.target_id = {}::uuid AND sm.state = 'active'))",
            self.uid
        )
    }

    /// The clauses: the rule's `allowed_by` as a predicate.
    fn clauses(&mut self, clauses: &[Clause], types: &[&GroupType]) -> String {
        let mut parts = Vec::new();
        for c in clauses {
            let mut terms = Vec::new();
            let mut possible = true;
            for cond in c.conds {
                match cond {
                    Cond::Published => terms.push("item.status = 1".to_string()),
                    Cond::Unpublished => terms.push("item.status <> 1".to_string()),
                    // The one ownership rule: a signed in person, never the
                    // anonymous visitor or the `system` account.
                    Cond::Own if self.viewer.signed_in_person() => {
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

/// The predicate for `op` (normalized) and `viewer` over the `item` row,
/// given the types governing `op` ([`GroupTypeSet::predicate_applies`]):
/// [`rule::group_decision`] as SQL. The predicate is false exactly on the
/// rows it denies, and the governed expression true exactly on the rows it
/// allows or denies. A row of any kind but content is neither: the
/// Kind step decides it first, so the predicate is false on it and it is
/// never governed.
fn predicate_sql(
    set: &GroupTypeSet,
    op: &str,
    viewer: &Viewer,
    governing: &[&GroupType],
    grants: Option<&GroupGrants>,
) -> Option<GroupPredicate> {
    let group_types: Vec<String> = governing.iter().map(|t| t.machine_name.clone()).collect();
    let content_types = set.content_types(op).to_vec();
    // The group types a governing type lists as content: a group of one of
    // these is decided by its own type and by the groups it is in, whose
    // Deny its own active members are exempt from.
    let mut nested: Vec<String> = content_types
        .iter()
        .filter(|t| set.get(t).is_some())
        .cloned()
        .collect();
    nested.sort();

    let mut params = Params::default();
    let uid = params.bind(viewer.id);
    let mut sql = Sql {
        viewer,
        uid,
        params,
        unpublished: false,
        op,
        set,
        grants,
    };
    let mut parts = Vec::new();
    if !content_types.is_empty() {
        let listed = sql.params.list(&content_types);
        let governing_list = sql.params.list(&group_types);
        let ungoverned = format!("NOT EXISTS (SELECT 1 {})", in_group(&governing_list, ""));
        let allowed = sql.enclosing_allowed(&governing_list, governing);
        let exempt = if nested.is_empty() {
            String::new()
        } else {
            format!(" OR {}", sql.self_active(&nested))
        };
        parts.push(format!(
            "(item.type NOT IN {listed} OR {ungoverned} OR {allowed}{exempt})"
        ));
    }
    let governing_list = sql.params.list(&group_types);
    let join = sql.member_join("g.id");
    let allowed_by = sql.clauses(group_clauses(op), governing);
    parts.push(format!(
        "(item.type NOT IN {governing_list} OR EXISTS (SELECT 1 FROM item g {join} \
         WHERE g.id = item.id AND {allowed_by}))"
    ));
    // The Kind step decides an item of any kind but content before group
    // rules (BG11 part 6): such a row is neither admitted by the predicate
    // nor governed, whatever a group grants. The literal `item.kind = 0`,
    // never a bound parameter, so no placeholder shifts.
    let content = crate::content::kind::listable_predicate_qualified();
    let template = format!("({content} AND {})", parts.join(" AND "));
    let values = sql.params.values;
    let unpublished = sql.unpublished;

    // Whether the row is governed: in a group whose type governs the
    // operation, or a group item of such a type. The viewer is read only
    // for a group listed as content, whose enclosing groups' Deny does not
    // reach its own active members.
    let mut g = Sql {
        viewer,
        uid: String::new(),
        params: Params::default(),
        unpublished: false,
        op,
        set,
        grants,
    };
    let mut governed = Vec::new();
    if !content_types.is_empty() {
        let listed = g.params.list(&content_types);
        let governing_list = g.params.list(&group_types);
        let enclosed = format!("EXISTS (SELECT 1 {})", in_group(&governing_list, ""));
        let not_exempt = if nested.is_empty() {
            String::new()
        } else {
            g.uid = g.params.bind(viewer.id);
            let self_active = g.self_active(&nested);
            let allowed = g.enclosing_allowed(&governing_list, governing);
            format!(" AND (NOT {self_active} OR {allowed})")
        };
        governed.push(format!(
            "(item.type IN {listed} AND {enclosed}{not_exempt})"
        ));
    }
    let governing_list = g.params.list(&group_types);
    governed.push(format!("item.type IN {governing_list}"));
    let governed_template = format!("({content} AND ({}))", governed.join(" OR "));
    let governed_values = g.params.values;

    if viewer.admin || !rule::has_permission(viewer, BYPASS_GROUP_ACCESS) {
        return Some(GroupPredicate {
            template,
            values,
            unpublished,
            governed_template,
            governed_values,
            viewer_at: None,
        });
    }
    // `bypass group access` drops a group's Deny and keeps its Allow: no row
    // is refused, and only the rows a group allows are governed.
    let shifted = shift_placeholders(&template, governed_values.len());
    let mut both = governed_values;
    both.extend(values);
    Some(GroupPredicate {
        template: "TRUE".to_string(),
        values: Vec::new(),
        unpublished,
        governed_template: format!("({governed_template} AND {shifted})"),
        governed_values: both,
        viewer_at: None,
    })
}

/// The `FROM ... WHERE` of a subquery over the groups of a type in
/// `governing_list` (bound names) the `item` row is listed in as content,
/// `g` each group and `gc` the listing, with `join` after the group.
fn in_group(governing_list: &str, join: &str) -> String {
    format!(
        "FROM group_relationship gc JOIN item g ON g.id = gc.group_id {join}\
         WHERE gc.kind = 'content' AND gc.target_type = 'item' AND gc.target_id = item.id \
         AND g.type IN {governing_list}"
    )
}

/// `template` with every placeholder `$n` renumbered `$n + by`, so it can
/// follow `by` other values. The templates here hold no `$` but their
/// placeholders: every name is bound.
fn shift_placeholders(template: &str, by: usize) -> String {
    let mut out = String::with_capacity(template.len());
    let mut chars = template.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '$' || !chars.peek().is_some_and(char::is_ascii_digit) {
            out.push(c);
            continue;
        }
        let mut n = 0usize;
        while let Some(d) = chars.peek().and_then(|d| d.to_digit(10)) {
            n = n * 10 + d as usize;
            chars.next();
        }
        out.push('$');
        out.push_str(&(n + by).to_string());
    }
    out
}

/// The types (outsider, insider) and `type/role` names (individual) that
/// could grant `permission` to `viewer` among `types`: [`rule::scope_has`] split
/// by scope, before narrowing to what the viewer holds.
fn scope_lists(
    viewer: &Viewer,
    set: &GroupTypeSet,
    types: &[&GroupType],
    permission: &str,
) -> (Vec<String>, Vec<String>, Vec<String>) {
    let facts: Vec<&GroupTypeFacts> = types
        .iter()
        .filter_map(|t| set.type_facts(&t.machine_name))
        .collect();
    let outsider: Vec<String> = facts
        .iter()
        .filter(|t| rule::outsider_has(t, viewer, permission))
        .map(|t| t.machine_name.clone())
        .collect();
    // An active member holds the anonymous floor as well as the insider
    // roles (B485a); a non member gets it through `outsider_has`.
    let insider: Vec<String> = facts
        .iter()
        .filter(|t| rule::active_member_has(t, viewer, permission))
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
        .collect();
    (outsider, insider, individual)
}

// ---------------------------------------------------------------------------
// Grants: the computed lists, cached per user and group type (B298b)
// ---------------------------------------------------------------------------

/// How long one cached entry lives when nothing replaces it. Every change
/// that alters it moves it to a new key, so this only bounds how long an
/// entry nobody reads any more stays in Redis.
const GRANTS_TTL_SECS: u64 = 3600;

/// How long an epoch lives: longer than any entry keyed by it, so an entry
/// can never be read again under an epoch that expired and came back as
/// the default.
const EPOCH_TTL_SECS: u64 = 7 * 24 * 3600;

/// What one permission resolves to in one group type for one operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionLists {
    /// The operation.
    pub op: String,
    /// The group permission.
    pub permission: String,
    /// The type's outsider roles, or its anonymous floor, grant it to the
    /// viewer.
    pub outsider: bool,
    /// The type's insider roles or its anonymous floor grant it, and the
    /// viewer is an active member of a group of the type.
    pub insider: bool,
    /// The `type/role` individual roles that grant it, among those the
    /// viewer holds in a group of the type.
    pub individual: Vec<String>,
}

/// A viewer's grants in one group type: what the predicate needs from that
/// type, computed from its config, the viewer's site roles and their active
/// memberships of its groups. One cache entry each, so a change to one type
/// leaves the entries of every other type where they were.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TypeGrants {
    /// The group type.
    pub group_type: String,
    /// The viewer is an active member of a group of this type.
    pub member: bool,
    /// The individual roles the viewer holds in groups of this type, each
    /// once, however many groups they hold it in.
    pub held_roles: Vec<String>,
    /// Digest of the viewer's active memberships of this type's groups and
    /// the individual roles held in them.
    pub members_digest: String,
    /// Per operation and permission, the lists.
    pub lists: Vec<PermissionLists>,
}

impl TypeGrants {
    /// Compute for `viewer` in `t`, for `ops`, from their standing there.
    fn compute(
        t: &GroupType,
        viewer: &Viewer,
        ops: &[&'static str],
        member: bool,
        held_roles: Vec<String>,
        members_digest: String,
    ) -> Self {
        let held: HashSet<&String> = held_roles.iter().collect();
        // The type as the rule reads it, converted once for every operation
        // and permission below.
        let facts = GroupTypeFacts::from(t);
        let mut lists = Vec::new();
        for op in ops.iter().copied().filter(|op| t.governs(op)) {
            let mut permissions: Vec<&'static str> = content_clauses(op)
                .iter()
                .chain(group_clauses(op))
                .map(|c| c.permission)
                .collect();
            permissions.sort_unstable();
            permissions.dedup();
            for permission in permissions {
                lists.push(PermissionLists {
                    op: op.to_string(),
                    permission: permission.to_string(),
                    outsider: rule::outsider_has(&facts, viewer, permission),
                    insider: member && rule::active_member_has(&facts, viewer, permission),
                    individual: t
                        .roles
                        .iter()
                        .filter(|r| {
                            r.scope == RoleScope::Individual
                                && r.grants(permission)
                                && held.contains(&r.name)
                        })
                        .map(|r| format!("{}/{}", t.machine_name, r.name))
                        .collect(),
                });
            }
        }
        Self {
            group_type: t.machine_name.clone(),
            member,
            held_roles,
            members_digest,
            lists,
        }
    }
}

/// A viewer's grants in every type a predicate needs, by type name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GroupGrants {
    by_type: HashMap<String, TypeGrants>,
}

impl GroupGrants {
    /// The grants in group type `name`, if computed.
    pub fn for_type(&self, name: &str) -> Option<&TypeGrants> {
        self.by_type.get(name)
    }

    /// The three lists [`scope_lists`] would give for `permission` over
    /// `types`, narrowed to what the viewer holds. `None` when a type's
    /// grants are missing: the caller then builds them unnarrowed.
    fn lists(
        &self,
        types: &[&GroupType],
        op: &str,
        permission: &str,
    ) -> Option<(Vec<String>, Vec<String>, Vec<String>)> {
        let (mut outsider, mut insider, mut individual) = (Vec::new(), Vec::new(), Vec::new());
        for t in types {
            let g = self.by_type.get(&t.machine_name)?;
            let Some(l) = g
                .lists
                .iter()
                .find(|l| l.op == op && l.permission == permission)
            else {
                continue;
            };
            if l.outsider {
                outsider.push(t.machine_name.clone());
            }
            if l.insider {
                insider.push(t.machine_name.clone());
            }
            individual.extend(l.individual.iter().cloned());
        }
        Some((outsider, insider, individual))
    }

    /// The anonymous visitor's grants for `op`: nobody's member, so they
    /// cost no query, and only `op` is worked out.
    fn anonymous(types: &[&GroupType], viewer: &Viewer, op: &'static str) -> Self {
        Self {
            by_type: types
                .iter()
                .map(|t| {
                    (
                        t.machine_name.clone(),
                        TypeGrants::compute(t, viewer, &[op], false, Vec::new(), String::new()),
                    )
                })
                .collect(),
        }
    }
}

/// The revision of the rule that computes a viewer's grants, part of every
/// entry's hash: a release that changes what the grants mean (B485a's
/// anonymous floor) or the epochs they are kept under (each site's types have
/// their own) moves every entry to a new key, so none computed by the old rule
/// is read by the new one.
const GRANTS_RULE_REVISION: &[u8] = b"BG57s10 types per site";

/// The digest of one type's config, the viewer's site roles and the rule's
/// revision: part of the key of their grants in that type, so a change to
/// any of them is never answered from an old entry.
fn type_hash(t: &GroupType, viewer: &Viewer) -> String {
    let roles = viewer.effective_site_roles();
    let mut hasher = Sha256::new();
    hasher.update(GRANTS_RULE_REVISION);
    hasher.update(serde_json::to_string(t).unwrap_or_default());
    hasher.update([u8::from(viewer.authenticated)]);
    for role in roles {
        hasher.update(b"\n");
        hasher.update(role.as_bytes());
    }
    hex::encode(hasher.finalize())
}

/// The epoch key of a user's grants: replaced when their memberships or
/// individual roles change.
fn user_epoch_key(user_id: Uuid) -> String {
    format!("group:grants:epoch:user:{user_id}")
}

/// The epoch key of a group type's grants: replaced when the type is saved
/// or deleted, or one of its groups is deleted. It names the type's site
/// (`owner`), so two sites' types of one name never share an epoch; a type of
/// the main site (every type of a single site) keeps the key it always had.
fn type_epoch_key(name: &str, owner: Option<Uuid>) -> String {
    match owner {
        Some(site) => format!("group:grants:epoch:site:{site}:type:{name}"),
        None => format!("group:grants:epoch:type:{name}"),
    }
}

/// The key of one user's grants in one type, as the site `site` sees it.
/// Every input is in it: the site (whose groups their memberships were read
/// from), the type's config and the user's site roles (through the hash)
/// and both epochs. A fill that read memberships before a change writes
/// under the epoch it began with, which no later read asks for. Outside a
/// site (a single site, the network host) the key is the one it always was.
fn entry_key(
    site: Option<Uuid>,
    user_id: Uuid,
    t: &str,
    hash: &str,
    user_epoch: &str,
    type_epoch: &str,
) -> String {
    match site {
        Some(site) => {
            format!("group:grants:site:{site}:{user_id}:{t}:{hash}:{user_epoch}:{type_epoch}")
        }
        None => format!("group:grants:{user_id}:{t}:{hash}:{user_epoch}:{type_epoch}"),
    }
}

// ---------------------------------------------------------------------------
// The service face: cached types, decide, predicate
// ---------------------------------------------------------------------------

/// The site whose group types a read sees and a write stores: the one the
/// current request is scoped to, `None` for the main site (on the network host,
/// outside a `host` mode request and on a single site).
pub(crate) fn scope_site() -> Option<Uuid> {
    owner_of(crate::tenant_scope::write_tenant())
}

/// Whom the types of the site `tenant` are stored for: `None` for the main
/// site's, whose rows name no site.
pub(crate) fn owner_of(tenant: Uuid) -> Option<Uuid> {
    Some(tenant).filter(|t| *t != DEFAULT_TENANT_ID)
}

/// Every stored group type with its owner, and each site's set, built from
/// them the first time that site asks.
struct StoredTypes {
    rows: Vec<(Option<Uuid>, GroupType)>,
    /// The main site's, built at once: a single site's only one.
    main: Arc<GroupTypeSet>,
    /// Every other site's.
    sites: RwLock<HashMap<Uuid, Arc<GroupTypeSet>>>,
}

impl StoredTypes {
    fn new(rows: Vec<(Option<Uuid>, GroupType)>) -> Self {
        let main = Arc::new(GroupTypeSet::for_site(None, &rows));
        Self {
            rows,
            main,
            sites: RwLock::new(HashMap::new()),
        }
    }

    /// Every type of `set`, as the main site's.
    #[cfg(test)]
    fn of_set(set: &GroupTypeSet) -> Self {
        Self::new(set.iter().map(|t| (None, t.clone())).collect())
    }

    /// The set of `site`.
    fn view(&self, site: Option<Uuid>) -> Arc<GroupTypeSet> {
        let Some(site) = site else {
            return self.main.clone();
        };
        if let Ok(views) = self.sites.read()
            && let Some(set) = views.get(&site)
        {
            return set.clone();
        }
        let set = Arc::new(GroupTypeSet::for_site(Some(site), &self.rows));
        if let Ok(mut views) = self.sites.write() {
            views.insert(site, set.clone());
        }
        set
    }
}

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
    cached: RwLock<(Option<Arc<StoredTypes>>, u64)>,
    /// Counts loads and clears: a load's epoch is newer than every load
    /// begun before it, so what it reads is at least as fresh as theirs.
    epoch: AtomicU64,
    /// The shared cache the viewers' grants are kept in (B298b), bound once
    /// the application state has built it. Unbound, grants are not cached
    /// and the predicate is built from the types alone, as in B298a.
    cache: std::sync::OnceLock<CacheLayer>,
    /// Sees every membership event with the tenant scope it ran in; set only
    /// by tests. Here because both services that send events share it.
    probe: std::sync::OnceLock<super::EventProbe>,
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
                probe: std::sync::OnceLock::new(),
            }),
        }
    }

    /// Keep the viewers' grants in `cache`. Bound once; a second call is
    /// ignored.
    pub fn set_cache(&self, cache: CacheLayer) {
        let _ = self.inner.cache.set(cache);
    }

    /// The current epochs: `user_id`'s, and each of `types`'. A missing
    /// epoch reads as `0`.
    async fn epochs(
        cache: &CacheLayer,
        set: &GroupTypeSet,
        user_id: Uuid,
        types: &[&GroupType],
    ) -> (String, Vec<String>) {
        let mut keys = vec![user_epoch_key(user_id)];
        keys.extend(
            types
                .iter()
                .map(|t| type_epoch_key(&t.machine_name, set.site())),
        );
        let mut values = cache
            .get_many_plain(&keys)
            .await
            .into_iter()
            .map(|v| v.unwrap_or_else(|| "0".to_string()));
        let user = values.next().unwrap_or_else(|| "0".to_string());
        (user, values.collect())
    }

    /// `user`'s grants in every type governing `op`. A signed in viewer's
    /// come from the cache, one entry per type in one round trip after the
    /// epochs' round trip; the types missing are computed from one query
    /// for their memberships of those types' groups and stored. The
    /// anonymous visitor is nobody's member: theirs cost no query, cover
    /// `op` alone and are not cached. `None` when no cache is bound.
    async fn grants(
        &self,
        set: &GroupTypeSet,
        op: &'static str,
        user: &UserContext,
    ) -> Result<Option<GroupGrants>> {
        self.grants_with(set, op, user, None).await
    }

    async fn grants_with(
        &self,
        set: &GroupTypeSet,
        op: &'static str,
        user: &UserContext,
        pause: Option<std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>>>,
    ) -> Result<Option<GroupGrants>> {
        let viewer = ViewerFacts::of(user);
        let types = set.governing(op);
        if !user.authenticated {
            return Ok(Some(GroupGrants::anonymous(&types, &viewer, op)));
        }
        let Some(cache) = self.inner.cache.get() else {
            return Ok(None);
        };
        // The epochs first: what is computed below is stored under these,
        // so a change that lands while it is computed is never hidden by it.
        let (user_epoch, type_epochs) = Self::epochs(cache, set, user.id, &types).await;
        let keys: Vec<String> = types
            .iter()
            .zip(&type_epochs)
            .map(|(t, e)| {
                entry_key(
                    set.site(),
                    user.id,
                    &t.machine_name,
                    &type_hash(t, &viewer),
                    &user_epoch,
                    e,
                )
            })
            .collect();
        let found = cache.get_many(&keys).await;
        let mut grants = GroupGrants::default();
        let mut missing = Vec::new();
        for ((t, key), raw) in types.iter().zip(&keys).zip(found) {
            match raw.and_then(|r| serde_json::from_str::<TypeGrants>(&r).ok()) {
                Some(g) if g.group_type == t.machine_name => {
                    grants.by_type.insert(g.group_type.clone(), g);
                }
                _ => missing.push((*t, key)),
            }
        }
        if missing.is_empty() {
            return Ok(Some(grants));
        }
        let names: Vec<String> = missing
            .iter()
            .map(|(t, _)| t.machine_name.clone())
            .collect();
        let standing = load_standing(&self.inner.pool, set.site(), user.id, &names).await?;
        if let Some(pause) = pause {
            pause.await;
        }
        for (t, key) in missing {
            let (member, held, digest) = standing
                .get(&t.machine_name)
                .cloned()
                .map(|(digest, roles)| (true, roles, digest))
                .unwrap_or_default();
            let g =
                TypeGrants::compute(t, &viewer, &super::types::OPERATIONS, member, held, digest);
            if let Ok(json) = serde_json::to_string(&g) {
                cache.set(key, &json, GRANTS_TTL_SECS, &[]).await;
            }
            grants.by_type.insert(g.group_type.clone(), g);
        }
        Ok(Some(grants))
    }

    /// Fill `user`'s grants for `op` as a listing would, awaiting `pause`
    /// after their memberships are read and before anything is stored: a
    /// change made there must not be hidden by the fill. For tests.
    #[doc(hidden)]
    pub async fn fill_grants_paused(
        &self,
        op: &str,
        user: &UserContext,
        pause: impl std::future::Future<Output = ()> + Send,
    ) -> Result<()> {
        let Some(op) = normalize_operation(op) else {
            return Ok(());
        };
        let set = self.types().await?;
        self.grants_with(&set, op, user, Some(Box::pin(pause)))
            .await?;
        Ok(())
    }

    /// The grants cached for `user` in `group_type` under the current
    /// types and epochs, without computing them: what the next listing
    /// would read. For tests.
    #[doc(hidden)]
    pub async fn cached_grants(&self, user: &UserContext, group_type: &str) -> Option<TypeGrants> {
        let cache = self.inner.cache.get()?;
        let set = self.types().await.ok()?;
        let t = set.get(group_type)?;
        let (user_epoch, type_epochs) = Self::epochs(cache, &set, user.id, &[t]).await;
        let key = entry_key(
            set.site(),
            user.id,
            group_type,
            &type_hash(t, &ViewerFacts::of(user)),
            &user_epoch,
            type_epochs.first()?,
        );
        serde_json::from_str(&cache.get(&key).await?).ok()
    }

    /// Watch every membership event: what
    /// [`super::GroupService::set_event_probe`] sets.
    pub(super) fn set_event_probe(&self, probe: super::EventProbe) {
        let _ = self.inner.probe.set(probe);
    }

    /// Show a membership event to the probe, when a test set one.
    pub(super) fn probe_event(&self, json: &str) {
        if let Some(probe) = self.inner.probe.get() {
            probe(json, crate::tenant_scope::tenant());
        }
    }

    /// Retire `user_id`'s cached grants: their memberships or individual
    /// roles changed. A new epoch, so every entry of theirs is keyed afresh;
    /// no other user's are touched.
    pub async fn forget_user(&self, user_id: Uuid) {
        if let Some(cache) = self.inner.cache.get() {
            let epoch = Uuid::now_v7().simple().to_string();
            cache
                .set_plain(&user_epoch_key(user_id), &epoch, EPOCH_TTL_SECS, &[])
                .await;
        }
    }

    /// Retire every user's grants in group type `name` owned by `owner`
    /// (`None` for the main site): its roles, their mappings or its groups
    /// changed. Their grants in every other type, and in another site's type
    /// of the same name, stay.
    pub async fn forget_type(&self, name: &str, owner: Option<Uuid>) {
        if let Some(cache) = self.inner.cache.get() {
            let epoch = Uuid::now_v7().simple().to_string();
            cache
                .set_plain(&type_epoch_key(name, owner), &epoch, EPOCH_TTL_SECS, &[])
                .await;
        }
    }

    /// [`Self::forget_type`] for the type `item_type` of a deleted item, whose
    /// memberships went with it: the scope's site's, or that of every site
    /// with a type of the name when the delete runs outside any site (the
    /// CLI). Nothing for a type that is no group type. Read from this server's
    /// copy.
    pub async fn forget_type_of_deleted(&self, item_type: &str) {
        let Ok(stored) = self.stored().await else {
            return;
        };
        let scoped = crate::tenant_scope::current().is_some();
        let site = scope_site();
        for (owner, t) in &stored.rows {
            if t.machine_name == item_type && (!scoped || *owner == site) {
                self.forget_type(item_type, *owner).await;
            }
        }
    }

    /// Read the group types from the database into this server's copy: at
    /// startup, on a `GroupTypes` cache bump, after this server's own writes,
    /// and periodically, so the request path never asks the database for
    /// them. Once it returns, the copy is at least as fresh as what it read.
    pub async fn reload(&self) -> Result<Arc<GroupTypeSet>> {
        Ok(self.reload_all().await?.view(scope_site()))
    }

    async fn reload_all(&self) -> Result<Arc<StoredTypes>> {
        let epoch = self.begin_load();
        let stored = Arc::new(StoredTypes::new(load_types(&self.inner.pool).await?));
        self.store(epoch, stored.clone());
        Ok(stored)
    }

    /// Start a load (or a clear): its epoch, newer than every one before it.
    fn begin_load(&self) -> u64 {
        self.inner.epoch.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// Keep `set`, read by the load that began at `epoch`, unless the copy
    /// held comes from a newer load or a newer clear. An older load that
    /// finishes late never puts a staler copy back, and a load never leaves
    /// a copy older than its own behind.
    fn store(&self, epoch: u64, set: Arc<StoredTypes>) {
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

    /// The group types of the current request's site (the main site's on the
    /// network host, outside a `host` mode request and on a single site): this
    /// server's copy, loaded once if there is none.
    pub async fn types(&self) -> Result<Arc<GroupTypeSet>> {
        self.types_for_site(scope_site()).await
    }

    /// The group types of the site `tenant`, whatever the
    /// current scope: what a write reads for a group it has locked, which
    /// names its own site.
    pub async fn types_for(&self, tenant: Uuid) -> Result<Arc<GroupTypeSet>> {
        self.types_for_site(owner_of(tenant)).await
    }

    async fn types_for_site(&self, site: Option<Uuid>) -> Result<Arc<GroupTypeSet>> {
        Ok(self.stored().await?.view(site))
    }

    /// This server's copy of every site's types, loaded once if there is none.
    async fn stored(&self) -> Result<Arc<StoredTypes>> {
        let held = self
            .inner
            .cached
            .read()
            .ok()
            .and_then(|c| c.0.as_ref().cloned());
        match held {
            Some(stored) => Ok(stored),
            None => self.reload_all().await,
        }
    }

    /// What group rules say about `op` on `item` for `user`: which group
    /// step, if any, [`crate::access::decide_item_access`] decides by over
    /// the facts [`Self::access_facts`] gathers.
    pub async fn decide(&self, item: &Item, op: &str, user: &UserContext) -> Result<GroupDecision> {
        let groups = self.access_facts(item, op, user).await?;
        Ok(group_step(item, op, user, groups))
    }

    /// The group facts of `item` for `op` and `user`: none read when group
    /// rules cannot govern it (an operation they never decide, a viewer who
    /// bypasses them, an item type no governing type claims).
    pub async fn access_facts(
        &self,
        item: &Item,
        op: &str,
        user: &UserContext,
    ) -> Result<GroupAccessFacts> {
        let Some(op) = normalize_operation(op) else {
            return Ok(GroupAccessFacts::none());
        };
        if skips_group_facts(user) {
            return Ok(GroupAccessFacts::none());
        }
        let set = self.types().await?;
        if !set.may_govern(&item.item_type, op) {
            return Ok(GroupAccessFacts::none());
        }
        let facts = self
            .facts(&self.inner.pool, &set, &[item], op, user)
            .await?;
        Ok(facts.access_facts(&set, item, op, user))
    }

    /// The field access block of each of `ids` for `user` (B485b): the groups
    /// holding the item, and the item itself when it is a group, with the
    /// viewer's membership and the roles they hold there ([`rule::roles_held`]).
    ///
    /// Read for every item, governed by group rules or not: a field tier keys
    /// on the roles a viewer holds in a group whatever the group's rules say
    /// about viewing. One query for the whole batch, none when the site has no
    /// group types. Every id asked about has an entry.
    pub async fn field_blocks<'e, E>(
        &self,
        db: E,
        ids: &[Uuid],
        user: &UserContext,
    ) -> Result<HashMap<Uuid, FieldAccessItem>>
    where
        E: sqlx::PgExecutor<'e>,
    {
        let set = self.types().await?;
        let mut blocks: HashMap<Uuid, FieldAccessItem> = ids
            .iter()
            .map(|id| (*id, FieldAccessItem { groups: Vec::new() }))
            .collect();
        if set.is_empty() || ids.is_empty() {
            return Ok(blocks);
        }
        let group_types: Vec<String> = set.iter().map(|t| t.machine_name.clone()).collect();
        let rows: Vec<FieldGroupFact> = sqlx::query_as(
            "SELECT gc.target_id AS item_id, g.id AS group_id, g.type AS group_type, \
                    FALSE AS is_self, gm.id IS NOT NULL AS member, \
                    ARRAY(SELECT r.role::text FROM group_membership_role r \
                          WHERE r.relationship_id = gm.id) AS roles \
             FROM group_relationship gc \
             JOIN item g ON g.id = gc.group_id \
             LEFT JOIN group_relationship gm ON gm.group_id = gc.group_id \
                  AND gm.kind = 'member' AND gm.target_type = 'user' \
                  AND gm.target_id = $3 AND gm.state = 'active' \
             WHERE gc.kind = 'content' AND gc.target_type = 'item' AND gc.target_id = ANY($1) \
             UNION ALL \
             SELECT g.id, g.id, g.type, TRUE, gm.id IS NOT NULL, \
                    ARRAY(SELECT r.role::text FROM group_membership_role r \
                          WHERE r.relationship_id = gm.id) \
             FROM item g \
             LEFT JOIN group_relationship gm ON gm.group_id = g.id \
                  AND gm.kind = 'member' AND gm.target_type = 'user' \
                  AND gm.target_id = $3 AND gm.state = 'active' \
             WHERE g.id = ANY($1) AND g.type = ANY($2)",
        )
        .bind(ids)
        .bind(&group_types)
        .bind(user.id)
        .fetch_all(db)
        .await
        .context("load field access group facts")?;
        let viewer = ViewerFacts::of(user);
        let mut by_item: HashMap<Uuid, Vec<FieldGroupFact>> = HashMap::new();
        for row in rows {
            by_item.entry(row.item_id).or_default().push(row);
        }
        for (id, facts) in by_item {
            blocks.insert(id, set.field_block(&facts, &viewer));
        }
        Ok(blocks)
    }

    /// The field access block of a new item that is content of `group_id`
    /// (B485b): that one group, with the viewer's standing in it.
    pub async fn field_block_of_new_content<'e, E>(
        &self,
        db: E,
        group_id: Uuid,
        user: &UserContext,
    ) -> Result<FieldAccessItem>
    where
        E: sqlx::PgExecutor<'e>,
    {
        let set = self.types().await?;
        let rows: Vec<FieldGroupFact> = sqlx::query_as(
            "SELECT g.id AS item_id, g.id AS group_id, g.type AS group_type, \
                    FALSE AS is_self, gm.id IS NOT NULL AS member, \
                    ARRAY(SELECT r.role::text FROM group_membership_role r \
                          WHERE r.relationship_id = gm.id) AS roles \
             FROM item g \
             LEFT JOIN group_relationship gm ON gm.group_id = g.id \
                  AND gm.kind = 'member' AND gm.target_type = 'user' \
                  AND gm.target_id = $2 AND gm.state = 'active' \
             WHERE g.id = $1",
        )
        .bind(group_id)
        .bind(user.id)
        .fetch_all(db)
        .await
        .context("load field access group facts of a group")?;
        Ok(set.field_block(&rows, &ViewerFacts::of(user)))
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
            }
            // A group listed as content is also decided by the groups it
            // is in.
            if set.governs_content(op, &item.item_type) {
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
    /// when it would refuse no row: the user is the administrator or the
    /// background principal, or holds `bypass group access` (which no group
    /// refuses), no group type governs `op`, or none governs any of
    /// `item_types` (`None` meaning every type).
    pub async fn predicate(
        &self,
        op: &str,
        user: &UserContext,
        item_types: Option<&[String]>,
    ) -> Result<Option<String>> {
        // `bypass group access` gets a predicate that refuses no row: a
        // caller that only filters needs none, and no grants are read for it.
        if user.has_permission(BYPASS_GROUP_ACCESS) {
            return Ok(None);
        }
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
        if skips_group_facts(user) {
            return Ok(None);
        }
        unless_exempt(user, self.build_predicate(op, user, item_types).await)
    }

    /// [`Self::predicate_expr`] over every item type with no statement of its
    /// own: what the viewer holds in each group is read by the statement the
    /// predicate goes into, not computed beforehand. For a statement over a few
    /// rows, where reading the grants first would cost one more.
    pub async fn predicate_in_sql(
        &self,
        op: &str,
        user: &UserContext,
    ) -> Result<Option<GroupPredicate>> {
        if skips_group_facts(user) {
            return Ok(None);
        }
        let built = self
            .types()
            .await
            .map(|set| set.predicate_expr_for(op, user, None));
        unless_exempt(user, built)
    }

    async fn build_predicate(
        &self,
        op: &'static str,
        user: &UserContext,
        item_types: Option<&[String]>,
    ) -> Result<Option<GroupPredicate>> {
        let set = self.types().await?;
        // No group type governs what is listed: no predicate, and no grants
        // read, so such a listing costs what it did before groups.
        let Some(governing) = set.predicate_applies(op, item_types) else {
            return Ok(None);
        };
        let grants = self.grants(&set, op, user).await?;
        Ok(predicate_sql(
            &set,
            op,
            &ViewerFacts::of(user),
            &governing,
            grants.as_ref(),
        ))
    }
}

/// A predicate that could not be built, for `user`: an error as for anyone,
/// except that a holder of `bypass group access` is refused nothing by an
/// unreadable rule source, as the item check refuses them nothing on
/// unreadable group facts ([`rule::group_decision`]), so they get no
/// predicate and the site rules decide.
fn unless_exempt(
    user: &UserContext,
    built: Result<Option<GroupPredicate>>,
) -> Result<Option<GroupPredicate>> {
    match built {
        Err(e) if user.has_permission(BYPASS_GROUP_ACCESS) => {
            tracing::warn!(error = %e, "group rules could not be read; bypass group access lists by site rules");
            Ok(None)
        }
        other => other,
    }
}

/// [`GroupRules::decide`] for one item over facts fetched for a batch.
#[cfg(test)]
fn decide_from(
    set: &GroupTypeSet,
    item: &Item,
    op: &str,
    user: &UserContext,
    facts: &GroupFacts,
) -> GroupDecision {
    group_step(item, op, user, facts.access_facts(set, item, op, user))
}

/// What [`crate::access::decide_item_access`] decides `op` on `item` for
/// `user` by, over `groups` on a stage that refuses no one: a group step,
/// or none.
fn group_step(
    item: &Item,
    op: &str,
    user: &UserContext,
    groups: GroupAccessFacts,
) -> GroupDecision {
    let decision = crate::access::decide_item_access(&crate::access::AccessFacts {
        operation: op.to_string(),
        viewer: ViewerFacts::of(user),
        item: crate::access::ItemFacts::of(item),
        stage: crate::access::StageFacts::live(),
        groups,
        plugins: Vec::new(),
    });
    match decision.step {
        crate::access::AccessStep::GroupAllow => GroupDecision::Allow,
        crate::access::AccessStep::GroupDeny | crate::access::AccessStep::GroupUnreadable => {
            GroupDecision::Deny
        }
        _ => GroupDecision::Ungoverned,
    }
}

/// `user_id`'s standing in each of `types` where they are an active member
/// of a group: a digest of those memberships and the individual roles held
/// in them, and the distinct roles. One row per type, however many groups.
///
/// Only groups on `site` (the main site when `None`) are
/// read, so a membership on one site never shapes the grants another site
/// is answered from. A single site's groups are all the default tenant's.
async fn load_standing(
    pool: &PgPool,
    site: Option<Uuid>,
    user_id: Uuid,
    types: &[String],
) -> Result<HashMap<String, (String, Vec<String>)>> {
    let rows: Vec<(String, String, Vec<String>)> = sqlx::query_as(
        "SELECT g.type, \
                md5(string_agg(DISTINCT gm.group_id::text || ':' || COALESCE(r.role, ''), ',' \
                               ORDER BY gm.group_id::text || ':' || COALESCE(r.role, ''))), \
                COALESCE(array_agg(DISTINCT r.role::text) FILTER (WHERE r.role IS NOT NULL), '{}') \
         FROM group_relationship gm JOIN item g ON g.id = gm.group_id \
         LEFT JOIN group_membership_role r ON r.relationship_id = gm.id \
         WHERE gm.kind = 'member' AND gm.target_type = 'user' \
           AND gm.target_id = $1 AND gm.state = 'active' AND g.type = ANY($2) \
           AND gm.tenant_id = $3 \
         GROUP BY g.type",
    )
    .bind(user_id)
    .bind(types)
    .bind(site.unwrap_or(crate::models::tenant::DEFAULT_TENANT_ID))
    .fetch_all(pool)
    .await
    .context("load the viewer's group memberships")?;
    Ok(rows
        .into_iter()
        .map(|(t, digest, roles)| (t, (digest, roles)))
        .collect())
}

/// Read every site's group types, each with the site that owns it (`None` for
/// the main site).
async fn load_types(pool: &PgPool) -> Result<Vec<(Option<Uuid>, GroupType)>> {
    let rows: Vec<(Option<Uuid>, String, String, serde_json::Value)> =
        sqlx::query_as("SELECT tenant_id, machine_name, label, config FROM group_type")
            .fetch_all(pool)
            .await
            .context("load group types")?;
    rows.into_iter()
        .map(|(owner, machine_name, label, config)| {
            parse_type(machine_name, label, config).map(|t| (owner, t))
        })
        .collect()
}

/// Read the group types of the site `owner` (`None` for the main site), in no
/// particular order.
pub(crate) async fn load_types_of(pool: &PgPool, owner: Option<Uuid>) -> Result<Vec<GroupType>> {
    let rows: Vec<(String, String, serde_json::Value)> =
        sqlx::query_as("SELECT machine_name, label, config FROM group_types_of($1)")
            .bind(owner)
            .fetch_all(pool)
            .await
            .context("load a site's group types")?;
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

    const OPERATIONS_FOR_TEST: &[&str] = &super::super::types::OPERATIONS;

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
                &[AUTHENTICATED_MACHINE_NAME],
                &["view content"],
            ),
            role(
                "member",
                RoleScope::Insider,
                &[AUTHENTICATED_MACHINE_NAME],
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
            kind: 0,
        }
    }

    /// Whose memberships are not known is asked about as every kind of viewer they may
    /// be: a page that only members of its group see is closed to one of them, a page of
    /// an open group to none.
    #[test]
    fn a_viewer_of_unknown_membership_is_every_viewer_they_may_be() {
        let mut club = GroupType::new("club", "Club", GroupVisibility::Public);
        club.content_types = vec![crate::group::GroupContentType {
            item_type: "page".into(),
            cardinality: 1,
        }];
        let team = set().get("team").cloned().unwrap();
        club.roles.clone_from(&team.roles);
        let set = GroupTypeSet::new([team, club]);
        let sees = |groups: &[&str], signed_in: bool| -> Option<Vec<bool>> {
            let groups: Vec<String> = groups.iter().map(|g| (*g).to_string()).collect();
            let user = if signed_in {
                UserContext::authenticated(Uuid::from_u128(1), vec!["access content".into()])
            } else {
                let mut user = UserContext::anonymous();
                user.permissions = vec!["access content".into()];
                user
            };
            let standings = set.whoever_is_a_member("page", "view", &groups, signed_in)?;
            let allowed = |groups| {
                crate::access::decide_item_access(&crate::access::AccessFacts {
                    operation: "view".to_string(),
                    viewer: ViewerFacts::of(&user),
                    item: crate::access::ItemFacts::of(&page(Uuid::from_u128(2))),
                    stage: crate::access::StageFacts::live(),
                    groups,
                    plugins: Vec::new(),
                })
                .allowed
            };
            Some(standings.into_iter().map(allowed).collect())
        };
        assert_eq!(sees(&[], true), Some(vec![true]), "in no group");
        assert_eq!(sees(&["team"], true), Some(vec![false, true]));
        assert_eq!(sees(&["team"], false), Some(vec![false]));
        assert_eq!(sees(&["club"], true), Some(vec![true, true]));
        assert_eq!(
            sees(&["club"], false),
            Some(vec![false]),
            "no role for them"
        );
        assert_eq!(
            sees(&["gone"], true),
            Some(vec![true, true]),
            "no such type"
        );
        assert_eq!(sees(&["club"; 4], true).map(|all| all.len()), Some(16));
        assert_eq!(sees(&["club"; 5], true), None, "too many to try");
        assert_eq!(sees(&["club"; 5], false), Some(vec![false]));
    }

    #[test]
    fn facts_answer_only_for_their_viewer_operation_and_items() {
        let set = set();
        let member = UserContext::authenticated(Uuid::now_v7(), vec![])
            .with_roles(vec![AUTHENTICATED_MACHINE_NAME.into()]);
        let other = UserContext::authenticated(Uuid::now_v7(), vec![])
            .with_roles(vec![AUTHENTICATED_MACHINE_NAME.into()]);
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
        assert!(
            GroupTypeSet::default()
                .predicate_applies("view", None)
                .is_none()
        );
    }

    #[test]
    fn ungoverned_item_types_mean_no_predicate() {
        let other = vec!["article".to_string()];
        assert!(set().predicate_applies("view", Some(&other)).is_none());
        let page = vec!["page".to_string()];
        assert!(set().predicate_applies("view", Some(&page)).is_some());
    }

    #[test]
    fn private_outsider_roles_never_reach_the_predicate() {
        let user = UserContext::authenticated(Uuid::nil(), vec![]);
        let sql = set()
            .predicate_expr_for("view", &user, None)
            .unwrap()
            .to_sql();
        assert!(!sql.contains("gm.id IS NULL AND"), "{sql}");
        assert!(
            sql.contains("gm.id IS NOT NULL AND g.type IN ('team')"),
            "{sql}"
        );
    }

    /// Read at a placeholder of the caller's statement, the viewer's id is in
    /// neither text, so members of the same groups run one statement.
    #[test]
    fn a_predicate_reads_the_viewer_at_the_callers_placeholder() {
        // A group type that lists its own type as content reads the viewer in
        // the governed rule too.
        let mut t = set().get("team").unwrap().clone();
        t.content_types.push(crate::group::GroupContentType {
            item_type: "team".into(),
            cardinality: 1,
        });
        let set = GroupTypeSet::new([t]);
        let texts = |id: u128| {
            let user = UserContext::authenticated(Uuid::from_u128(id), vec![])
                .with_roles(vec![AUTHENTICATED_MACHINE_NAME.into()]);
            let p = set.predicate_expr_for("view", &user, None).unwrap();
            assert!(p.to_sql().contains(&user.id.to_string()));
            assert!(p.governed_sql().contains(&user.id.to_string()));
            let p = p.reading_viewer_at("$2");
            [p.to_sql(), p.governed_sql()]
        };
        let one = texts(7);
        assert_eq!(one, texts(8));
        for sql in &one {
            assert!(sql.contains("gm.target_id = $2::uuid"), "{sql}");
            assert!(!sql.contains(&Uuid::from_u128(7).to_string()), "{sql}");
        }
    }

    #[test]
    fn names_are_bound_values_not_sql() {
        let mut t = GroupType::new("team", "Team", GroupVisibility::Public);
        t.content_types.push(crate::group::GroupContentType {
            item_type: "a'b".into(),
            cardinality: 1,
        });
        let set = GroupTypeSet::new([t]);
        let p = set
            .predicate_expr_for("view", &UserContext::anonymous(), None)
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
        let governing = set.governing("view");
        let user = UserContext::authenticated(Uuid::now_v7(), vec![])
            .with_roles(vec![AUTHENTICATED_MACHINE_NAME.into()]);
        let viewer = Viewer::of(&user);
        let grants = |member: bool| GroupGrants {
            by_type: governing
                .iter()
                .map(|t| {
                    (
                        t.machine_name.clone(),
                        TypeGrants::compute(
                            t,
                            &viewer,
                            OPERATIONS_FOR_TEST,
                            member,
                            Vec::new(),
                            String::new(),
                        ),
                    )
                })
                .collect(),
        };
        let unnarrowed = predicate_sql(&set, "view", &viewer, &governing, None)
            .unwrap()
            .to_sql();
        let nobody = predicate_sql(&set, "view", &viewer, &governing, Some(&grants(false)))
            .unwrap()
            .to_sql();
        assert!(unnarrowed.contains("gm.id IS NOT NULL"));
        assert!(!nobody.contains("gm.id IS NOT NULL"), "{nobody}");
        let member = predicate_sql(&set, "view", &viewer, &governing, Some(&grants(true)))
            .unwrap()
            .to_sql();
        assert_eq!(member, unnarrowed);
        // The key moves with the type's config and the site roles.
        let t = set.get("team").unwrap();
        let other = Viewer::of(&user.clone().with_roles(vec!["editor".into()]));
        assert_ne!(type_hash(t, &viewer), type_hash(t, &other));
        let mut changed = t.clone();
        changed.roles[0].permissions.push("view group".into());
        assert_ne!(type_hash(t, &viewer), type_hash(&changed, &viewer));
    }

    /// The anonymous visitor's grants cover the operation asked for alone.
    #[test]
    fn anonymous_grants_cover_one_operation() {
        let set = set();
        let governing = set.governing("view");
        let g = GroupGrants::anonymous(&governing, &Viewer::of(&UserContext::anonymous()), "view");
        let t = g.for_type("team").unwrap();
        assert!(!t.lists.is_empty());
        assert!(t.lists.iter().all(|l| l.op == "view"));
        assert!(!t.member);
    }

    /// A listing with its own status rule keeps it for ungoverned rows only
    /// when a group can grant an unpublished one.
    #[test]
    fn a_site_rule_applies_to_ungoverned_rows() {
        let user = UserContext::authenticated(Uuid::nil(), vec![])
            .with_roles(vec![AUTHENTICATED_MACHINE_NAME.into()]);
        let p = set().predicate_expr_for("view", &user, None).unwrap();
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
        let p = set.predicate_expr_for("view", &user, None).unwrap();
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
        rules.store(second, Arc::new(StoredTypes::of_set(&set())));
        rules.store(first, Arc::new(StoredTypes::new(Vec::new())));
        let kept = rules.types().await.unwrap();
        assert!(
            kept.get("team").is_some(),
            "the older load overwrote the newer"
        );
        // A load that finishes before a newer one stores its copy rather
        // than leave an older one in place until the newer one finishes.
        let fourth = rules.begin_load();
        let _fifth = rules.begin_load();
        rules.store(fourth, Arc::new(StoredTypes::new(Vec::new())));
        assert!(
            rules.types().await.unwrap().is_empty(),
            "the finished load was dropped"
        );
        // A clear after a load began wins over that load.
        let third = rules.begin_load();
        rules.clear();
        rules.store(third, Arc::new(StoredTypes::of_set(&set())));
        assert!(rules.inner.cached.read().unwrap().0.is_none());
    }

    /// A holder of `bypass group access` is refused nothing by group rules
    /// that cannot be read, as the item check refuses them nothing on
    /// unreadable group facts; anyone else's listing still fails.
    #[test]
    fn an_unreadable_rule_source_refuses_a_bypass_holder_nothing() {
        let bypass = UserContext::authenticated(
            Uuid::now_v7(),
            vec!["access content".into(), BYPASS_GROUP_ACCESS.into()],
        );
        let plain = UserContext::authenticated(Uuid::now_v7(), vec!["access content".into()]);
        let failed = || Err(anyhow::anyhow!("group types could not be read"));
        assert_eq!(unless_exempt(&bypass, failed()).unwrap(), None);
        assert!(unless_exempt(&plain, failed()).is_err());
        let built = Ok(Some(GroupPredicate::nothing()));
        assert_eq!(
            unless_exempt(&bypass, built).unwrap(),
            Some(GroupPredicate::nothing())
        );
    }

    /// A filter-only caller gets no predicate for a holder of `bypass group
    /// access`, whose predicate refuses no row; the expression form still
    /// says which rows a group allows them.
    #[test]
    fn a_bypass_holder_needs_no_filter() {
        let set = set();
        let bypass = UserContext::authenticated(
            Uuid::now_v7(),
            vec!["access content".into(), BYPASS_GROUP_ACCESS.into()],
        )
        .with_roles(vec![AUTHENTICATED_MACHINE_NAME.to_string()]);
        assert_eq!(set.predicate_for("view", &bypass, None), None);
        let expr = set.predicate_expr_for("view", &bypass, None).unwrap();
        assert_eq!(expr.to_sql(), "TRUE");
        assert_ne!(expr.governed_sql(), "TRUE");
    }
}
