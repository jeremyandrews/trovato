//! The site rule as SQL (B401): what [`super::decide_item_access`] answers
//! for an item no group governs and no plugin has an opinion on, as a
//! boolean expression over the `item` row.
//!
//! Built from the same pieces the pure rule reads: the Kind step (content,
//! the literal `item.kind = 0`, media, `item.kind = 5`, by the media rule
//! of [`super::media`], tiles, `item.kind = 6`, by the tile rule of
//! [`super::tile`], and, apart, menu links, `item.kind = 7`, by the rule of
//! [`super::menu_link`], and profiles, `item.kind = 4`, by the rule of
//! [`super::profile`]), step 2's Internal stage rule, step
//! 4's published fast path and step 6's [`ROLE_GRANTS`], each
//! grant read back from the viewer's permissions with
//! [`super::decide::RoleGrant::granted_types`]. The agreement test
//! (`tests/access_agreement_test.rs`) holds the two to the same answers.
//!
//! What it leaves to its caller: group rules (a governed row is decided by
//! the group predicate alone, [`crate::group::GroupPredicate`]), plugins
//! (a plugin's answer cannot be known in SQL; [`plugin_region_sql`] names
//! the rows one may decide, so a caller can ask the plugins about those),
//! and the administrator bypass (an administrator needs no predicate).

use sea_query::{Expr, PostgresQueryBuilder, Query, Value};
use uuid::Uuid;

use super::decide::{
    ACCESS_CONTENT, GrantedTypes, ROLE_GRANTS, VIEW_OWN_UNPUBLISHED, ViewerFacts, has_permission,
};

/// The Kind step as SQL: the row is content. Every allowing branch of the
/// site rule and the plugin region carries it, so no row of another kind is
/// ever admitted to a viewer the bypass does not admit, as
/// [`super::decide::step_kind`] decides.
const CONTENT: &str = crate::content::kind::listable_predicate_qualified();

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
        // The "own" grants reach only a signed in viewer, as in step 6
        // (B378): the anonymous visitor is nobody's author.
        for grant in ROLE_GRANTS
            .iter()
            .filter(|g| !g.own || viewer.signed_in_person())
        {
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

    fn is_empty(&self) -> bool {
        !self.any_all && !self.own_all && self.any_types.is_empty() && self.own_types.is_empty()
    }
}

/// Whether step 6 can allow `viewer` `op` on any item at all: a role grant
/// of some kind, or `view own unpublished content` for a signed in viewer.
/// When it cannot, a viewer reaches an unpublished item only through a group
/// or a plugin, so a listing that knows neither may narrow them to
/// published rows.
pub fn roles_may_grant(viewer: &ViewerFacts, op: &str) -> bool {
    !Grants::of(viewer, op).is_empty()
        || (op == "view"
            && viewer.signed_in_person()
            && has_permission(viewer, VIEW_OWN_UNPUBLISHED))
}

/// A parenthesized `IN` list of `values`, each inlined and escaped by the
/// query builder. (The query builder does not bind a placeholder inside
/// `ARRAY[...]`.)
fn list<T: Clone + Into<Value>>(values: &[T]) -> String {
    let placeholders: Vec<String> = (1..=values.len()).map(|n| format!("${n}")).collect();
    let template = format!("({})", placeholders.join(", "));
    render(&template, values.iter().cloned().map(Into::into).collect())
}

/// A parenthesized `IN` list of item ids, each inlined and escaped by the
/// query builder, for a caller that adds the plugins' answers on named rows
/// to a rule (B437). `ids` must not be empty.
pub(crate) fn id_list(ids: &[Uuid]) -> String {
    list(ids)
}

/// `text` as a SQL literal, escaped by the query builder, for a statement whose
/// placeholders are numbered already.
pub(crate) fn text_literal(text: &str) -> String {
    render("$1", vec![text.into()])
}

/// The Live stage's id as a SQL literal.
pub(super) fn live_stage() -> String {
    render("$1", vec![crate::models::stage::LIVE_STAGE_ID.into()])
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

/// The site rule for one viewer, as [`site_rule_sql`] builds it: a SQL
/// expression over the `item` row whose only parameter is the viewer's id,
/// at the placeholder its caller chose. Only this file makes one, so the
/// text in it is always the query builder's escaped output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiteRule {
    sql: String,
    content: String,
    media: Option<String>,
    tile: Option<String>,
    link: Option<(String, bool)>,
    profile: Option<(String, bool)>,
    reads_author: bool,
    content_reads_author: bool,
}

impl SiteRule {
    /// The expression: the content rule, and the media rule beside it when
    /// it admits anything.
    pub fn as_sql(&self) -> &str {
        &self.sql
    }

    /// The content part alone: what the rule admits of content rows. A
    /// listing whose rows are content only (search) may read this instead.
    pub fn content_sql(&self) -> &str {
        &self.content
    }

    /// The media part alone: what the rule admits of media rows, `None` when
    /// it admits none. A listing that decides content rows with more than
    /// this rule (a gather's group predicate, which governs content alone)
    /// decides media rows by this part alone, as the item check does.
    pub fn media_sql(&self) -> Option<&str> {
        self.media.as_deref()
    }

    /// The tile part alone (BG15 part 13): what the rule admits of tile rows,
    /// `None` when it admits none. Like the media part, it is decided apart
    /// from any group predicate, which governs content alone.
    pub fn tile_sql(&self) -> Option<&str> {
        self.tile.as_deref()
    }

    /// The menu link part, which [`Self::as_sql`] leaves out: what the rule
    /// admits of menu link rows (BG15 part 18), with whether it reads the author
    /// placeholder; `None` when it admits none. For a listing that asks for menu
    /// links, so that no other listing's statement carries it.
    ///
    /// Exact for a viewer who may change the site's menus. For anyone else it
    /// admits the enabled links to a content item of the site on Live, in no
    /// group, that the content rule admits; a link to a path, to an item of
    /// another kind, or to one a group or a plugin opens, is left to the item
    /// check, so it never admits a row the check refuses. The caller filters the
    /// site, as on every statement over `item`: the permission is the one of
    /// where the statement runs.
    pub fn link_sql(&self) -> Option<(&str, bool)> {
        self.link
            .as_ref()
            .map(|(sql, reads)| (sql.as_str(), *reads))
    }

    /// The profile part, which [`Self::as_sql`] leaves out: what the rule
    /// admits of profile rows (BG11 part 14), with whether it reads the author
    /// placeholder; `None` when it admits none. For a listing that asks for
    /// profiles, so that no other listing's statement carries it. Exact for
    /// every viewer.
    pub fn profile_sql(&self) -> Option<(&str, bool)> {
        self.profile
            .as_ref()
            .map(|(sql, reads)| (sql.as_str(), *reads))
    }

    /// Whether the expression reads the author placeholder, so its caller
    /// must bind the viewer's id there.
    pub fn reads_author(&self) -> bool {
        self.reads_author
    }

    /// Whether [`Self::content_sql`] reads the author placeholder: the
    /// content rule admits some of the viewer's own unpublished items. Search,
    /// whose rows are content alone, reads this, not [`Self::reads_author`],
    /// which the media part sets for every signed in viewer.
    pub fn content_reads_author(&self) -> bool {
        self.content_reads_author
    }

    /// Whether the content part is "published" and nothing else: what a
    /// viewer whose only grant is `access content` gets on stages none of
    /// which is Internal, and the status rule listings used before B401. For
    /// a listing of content rows alone, or for the content part of the rule
    /// a listing combines with another content predicate: it says nothing of
    /// the media part, which may admit unpublished media rows.
    pub fn is_published_only(&self) -> bool {
        self.content == PUBLISHED_ONLY
    }
}

/// What [`site_rule_sql`] gives a viewer whose only grant is `access
/// content`, on stages none of which is Internal, for content rows:
/// published items, the status rule listings used before B401.
pub const PUBLISHED_ONLY: &str = "(item.kind = 0 AND item.status = 1)";

/// The site rule for `viewer` and `op` over the `item` row. Type names and
/// stage ids are inlined and escaped by the query builder; the viewer's id
/// is the placeholder `author_param` (such as `$3`), which the caller binds,
/// so two viewers with the same permissions share one statement text.
/// `internal_stages` names every Internal stage the rows may be on.
///
/// For a row whose stage exists, no group governs and no plugin answers, it
/// is true exactly when [`super::decide_item_access`] allows:
///
/// - the Kind step: a row of any kind but content, media and tile is refused
///   (every allowing branch carries `item.kind = 0`, `item.kind = 5` or
///   `item.kind = 6`), a menu link is admitted by [`SiteRule::link_sql`]
///   alone, and a profile by [`SiteRule::profile_sql`] alone;
/// - step 2: an anonymous viewer is refused every Internal stage;
/// - step 4: viewing a published item on a stage that is not Internal, with
///   `access content`;
/// - step 6: a role grant for any author's items of the type, for the
///   signed in viewer's own items of the type, or `view own unpublished
///   content` on their own unpublished item when signed in;
/// - the media rule ([`super::media::step_media`]), for a media row: its
///   permissions, its signed in author, or, to view, an item using it the
///   viewer may view. That last is [`used_by_viewable_sql`], which counts a
///   source on Live in no group, by the content rule: a source the item
///   check reaches only through a group or a stage other than Live is left
///   to the item check, so the SQL never admits a media row the check
///   refuses, and a gather listing media reads its page by the access scan
///   for a viewer who does not see every media item
///   (`gather::access::PagePath`).
/// - the tile rule ([`super::tile::step_tile`]), for a tile row: every one
///   to a holder of `administer site tiles` or `administer site`.
pub fn site_rule_sql(
    viewer: &ViewerFacts,
    op: &str,
    internal_stages: &[Uuid],
    author_param: &str,
) -> SiteRule {
    let (content, content_reads_author) = content_rule(
        viewer,
        op,
        not_internal(internal_stages).as_deref(),
        author_param,
        "item",
    );
    let (media, media_reads_author) = match media_rule(viewer, op, author_param) {
        // Step 2 holds for media too: no Internal stage for the anonymous.
        Some((m, reads)) => match (not_internal(internal_stages), viewer.authenticated) {
            (Some(n), false) => (Some(format!("({n} AND {m})")), reads),
            _ => (Some(m), reads),
        },
        None => (None, false),
    };
    let link = link_rule(viewer, op, author_param).map(|(l, reads)| {
        match (not_internal(internal_stages), viewer.authenticated) {
            (Some(n), false) => (format!("({n} AND {l})"), reads),
            _ => (l, reads),
        }
    });
    let profile = profile_rule(viewer, op, author_param).map(|(p, reads)| {
        match (not_internal(internal_stages), viewer.authenticated) {
            (Some(n), false) => (format!("({n} AND {p})"), reads),
            _ => (p, reads),
        }
    });
    // The tile rule (BG15 part 13), with step 2 as for media.
    let tile = tile_rule(viewer, op).map(|t| {
        match (not_internal(internal_stages), viewer.authenticated) {
            (Some(n), false) => format!("({n} AND {t})"),
            _ => t,
        }
    });
    let parts: Vec<&str> = std::iter::once(content.as_str())
        .filter(|c| *c != "FALSE")
        .chain(media.as_deref())
        .chain(tile.as_deref())
        .collect();
    let sql = match parts.as_slice() {
        [] => content.clone(),
        [one] => (*one).to_string(),
        many => format!("({})", many.join(" OR ")),
    };
    SiteRule {
        sql,
        content,
        media,
        tile,
        link,
        profile,
        reads_author: content_reads_author || media_reads_author,
        content_reads_author,
    }
}

/// The content rule over the row named `alias` (`item`, or a subquery's own
/// name for the row): the Kind step for content, step 2, step 4 and step 6.
/// `not_internal` is the condition that the row's stage is not an Internal one,
/// `None` when no row can be on one.
/// Returns the expression and whether it reads the author placeholder.
pub(super) fn content_rule(
    viewer: &ViewerFacts,
    op: &str,
    not_internal: Option<&str>,
    author_param: &str,
    alias: &str,
) -> (String, bool) {
    let mut reads_author = false;

    let mut allowed = Vec::new();
    if let Some(fast) = fast_path_on(viewer, op, not_internal, alias) {
        allowed.push(fast);
    }
    let grants = Grants::of(viewer, op);
    if grants.any_all {
        allowed.push("TRUE".to_string());
    }
    if !grants.any_types.is_empty() {
        allowed.push(format!("{alias}.type IN {}", list(&grants.any_types)));
    }
    // "own" compares the stored author with the viewer's id, as step 6
    // does; `Grants::of` leaves them out for a viewer who is not signed in.
    if grants.own_all {
        reads_author = true;
        allowed.push(format!("{alias}.author_id = {author_param}"));
    } else if !grants.own_types.is_empty() {
        reads_author = true;
        allowed.push(format!(
            "({alias}.author_id = {author_param} AND {alias}.type IN {})",
            list(&grants.own_types)
        ));
    }
    if op == "view" && viewer.signed_in_person() && has_permission(viewer, VIEW_OWN_UNPUBLISHED) {
        reads_author = true;
        allowed.push(format!(
            "({alias}.author_id = {author_param} AND {alias}.status <> 1)"
        ));
    }

    // The Kind step: every allowing branch holds for content alone, as the
    // literal `kind = 0` (never a bound parameter, so a generic plan can
    // still prove a partial index on `kind`). No role grant reaches an item
    // of another kind.
    let content = crate::content::kind::listable_predicate_on(alias);
    let allowed = match allowed.as_slice() {
        [] => "FALSE".to_string(),
        [one] => format!("({content} AND {one})"),
        many => format!("({content} AND ({}))", many.join(" OR ")),
    };
    let sql = match (not_internal, viewer.authenticated) {
        (Some(n), false) => format!("({n} AND {allowed})"),
        _ => allowed,
    };
    (sql, reads_author)
}

/// The tile rule ([`super::tile::step_tile`]) over the `item` row, for tile
/// rows alone (the literal `item.kind = 6`): every tile row for a viewer who
/// holds the permission that opens the tile screens here
/// ([`crate::services::tile_edit::permission_here`]), for view, create, update
/// and delete. `None` when it admits no row. It never reads the author placeholder.
fn tile_rule(viewer: &ViewerFacts, op: &str) -> Option<String> {
    (super::tile::TILE_OPERATIONS.contains(&op) && super::tile::manages_tiles_here(viewer))
        .then(|| crate::content::kind::tile_predicate_qualified().to_string())
}

/// The media rule ([`super::media::step_media`]) over the `item` row, for
/// media rows alone (the literal `item.kind = 5`), with whether it reads the
/// author placeholder. `None` when it admits no row.
fn media_rule(viewer: &ViewerFacts, op: &str, author_param: &str) -> Option<(String, bool)> {
    use super::media::{
        ADMINISTER_MEDIA, CREATE_MEDIA, DELETE_ANY_MEDIA, DELETE_OWN_MEDIA, EDIT_ANY_MEDIA,
        EDIT_OWN_MEDIA, sees_all_media,
    };
    let media = crate::content::kind::media_predicate_qualified();
    let held = |p: &str| has_permission(viewer, p);
    let own = format!("item.author_id = {author_param}");
    let (any, own_permission) = match op {
        "view" => {
            if sees_all_media(viewer) {
                return Some((media.to_string(), false));
            }
            let mut branches = Vec::new();
            let mut reads_author = false;
            if viewer.signed_in_person() {
                branches.push(own);
                reads_author = true;
            }
            if let Some((used, reads)) = used_by_viewable_sql(viewer, author_param) {
                branches.push(used);
                reads_author |= reads;
            }
            return match branches.as_slice() {
                [] => None,
                [one] => Some((format!("({media} AND {one})"), reads_author)),
                many => Some((
                    format!("({media} AND ({}))", many.join(" OR ")),
                    reads_author,
                )),
            };
        }
        "create" => {
            return (held(ADMINISTER_MEDIA) || held(CREATE_MEDIA))
                .then(|| (media.to_string(), false));
        }
        "update" | "edit" => (EDIT_ANY_MEDIA, EDIT_OWN_MEDIA),
        "delete" => (DELETE_ANY_MEDIA, DELETE_OWN_MEDIA),
        _ => return None,
    };
    if held(ADMINISTER_MEDIA) || held(any) {
        Some((media.to_string(), false))
    } else if viewer.signed_in_person() && held(own_permission) {
        Some((format!("({media} AND {own})"), true))
    } else {
        None
    }
}

/// The menu link rule ([`super::menu_link::step_link`]) over the `item` row, for
/// menu link rows alone (the literal `item.kind = 7`), with whether it reads the
/// author placeholder: [`SiteRule::link_sql`]. `None` when it admits no row.
fn link_rule(viewer: &ViewerFacts, op: &str, author_param: &str) -> Option<(String, bool)> {
    let links = crate::content::kind::menu_link_predicate_qualified();
    let view = op == "view";
    if !view && !super::menu_link::LINK_WRITES.contains(&op) {
        return None;
    }
    if has_permission(viewer, crate::services::site_menu::permission_here()) {
        return Some((links.to_string(), false));
    }
    if !view {
        return None;
    }
    // Live is always Public, so the target's rule needs no Internal stage.
    let (target_rule, reads_author) = content_rule(viewer, "view", None, author_param, "target");
    if target_rule == "FALSE" {
        return None;
    }
    let live = live_stage();
    let field = crate::content::menu_link_kind::LINK;
    Some((
        format!(
            "({links} AND item.status = 1 AND EXISTS (SELECT 1 FROM item_reference r \
             JOIN item target ON target.id = r.target_id \
             WHERE r.source_id = item.id AND r.field = '{field}' AND r.stage_id = {live} \
             AND r.tenant_id = item.tenant_id AND target.tenant_id = item.tenant_id \
             AND target.stage_id = {live} \
             AND NOT EXISTS (SELECT 1 FROM group_type gt WHERE gt.machine_name = target.type) \
             AND NOT EXISTS (SELECT 1 FROM group_relationship gc WHERE gc.target_type = 'item' \
             AND gc.target_id = target.id AND gc.kind = 'content') \
             AND {target_rule}))"
        ),
        reads_author,
    ))
}

/// The profile rule ([`super::profile::step_profile`]) over the `item` row, for
/// profile rows alone (the literal `item.kind = 4`), with whether it reads the
/// author placeholder: [`SiteRule::profile_sql`]. `None` when it admits no row.
fn profile_rule(viewer: &ViewerFacts, op: &str, author_param: &str) -> Option<(String, bool)> {
    use super::profile::{ACCESS_USER_PROFILES, ADMINISTER_USERS, PROFILE_WRITES};
    let view = op == "view";
    if !view && !PROFILE_WRITES.contains(&op) {
        return None;
    }
    let profiles = crate::content::kind::profile_predicate_qualified();
    if has_permission(viewer, ADMINISTER_USERS) {
        return Some((profiles.to_string(), false));
    }
    let own = viewer
        .signed_in_person()
        .then(|| format!("item.author_id = {author_param}"));
    let read = (view && has_permission(viewer, ACCESS_USER_PROFILES)).then(|| {
        "EXISTS (SELECT 1 FROM users account WHERE account.id = item.author_id \
         AND account.tenant_id = item.tenant_id AND account.status = 1)"
            .to_string()
    });
    let reads_author = own.is_some();
    match (own, read) {
        (None, None) => None,
        (Some(own), Some(read)) => {
            Some((format!("({profiles} AND ({own} OR {read}))"), reads_author))
        }
        (Some(one), None) | (None, Some(one)) => {
            Some((format!("({profiles} AND {one})"), reads_author))
        }
    }
}

/// "Used by an item the viewer may view" over the `item` row (a media row):
/// a content item of the row's own site, on Live and in no group, whose Live
/// values use it (an `item_reference` row, not by a `Link`) and which the content rule admits
/// to the viewer. `None` when the content rule admits no source. The item
/// check also counts a source a group or a stage other than Live opens to the
/// viewer ([`super::ItemFacts::used_by_viewable`]); this one leaves those to
/// it, so it never admits a row the check refuses.
pub fn used_by_viewable_sql(viewer: &ViewerFacts, author_param: &str) -> Option<(String, bool)> {
    // Live is always Public, so the source's rule needs no Internal stage.
    let (source_rule, reads_author) = content_rule(viewer, "view", None, author_param, "src");
    if source_rule == "FALSE" {
        return None;
    }
    let live = live_stage();
    Some((
        format!(
            "EXISTS (SELECT 1 FROM item_reference r JOIN item src ON src.id = r.source_id \
             WHERE r.target_id = item.id AND r.tenant_id = item.tenant_id \
             AND src.tenant_id = item.tenant_id AND r.stage_id = {live} \
             AND src.stage_id = {live} \
             AND NOT EXISTS (SELECT 1 FROM group_type gt WHERE gt.machine_name = src.type) \
             AND NOT EXISTS (SELECT 1 FROM group_relationship gc WHERE gc.target_type = 'item' \
             AND gc.target_id = src.id AND gc.kind = 'content') \
             AND {by_value} AND {source_rule})",
            by_value = crate::content::references::not_by_link("src", "r"),
        ),
        reads_author,
    ))
}

/// The rows of an ungoverned item a plugin may decide for `viewer` and `op`:
/// those the steps before the plugins leave open. Every row the stage step
/// refuses must already be left out by the caller's stage list (an Internal
/// stage for the anonymous visitor, a stage that does not exist); what is
/// left is a row the published fast path does not allow. Asking the plugins
/// about these rows alone, and the site rule about the rest, answers what
/// [`super::decide_item_access`] answers for every ungoverned row.
pub fn plugin_region_sql(viewer: &ViewerFacts, op: &str, internal_stages: &[Uuid]) -> String {
    let not_internal = not_internal(internal_stages);
    // No plugin is asked about an item of a kind but content: the Kind step
    // decides it before the plugins.
    match fast_path(viewer, op, not_internal.as_deref()) {
        Some(fast) => format!("({CONTENT} AND NOT ({fast}))"),
        None => CONTENT.to_string(),
    }
}

/// The item fields `tap_item_access` plugins declared they read (B411), as
/// one SQL expression over a row: for a row whose type (`type_expr`) some
/// plugin declared fields for, a JSON object of those declared keys of
/// `fields_expr` that the row has; for any other row, NULL. Type and field
/// names are inlined and escaped by the query builder. `None` when nothing
/// is declared, so a caller selects nothing new.
///
/// A listing that rebuilds its rows without their fields selects this
/// instead of the whole `fields` document: it reads only what a plugin will
/// be sent, from the same expression the row shows (a stage's pending
/// revision included), so each row, a repeated one too, carries its own.
pub fn declared_fields_sql(
    type_expr: &str,
    fields_expr: &str,
    declared: &std::collections::BTreeMap<String, std::collections::BTreeSet<String>>,
) -> Option<String> {
    let arms: Vec<String> = declared
        .iter()
        .filter(|(_, names)| !names.is_empty())
        .map(|(item_type, names)| {
            let names: Vec<String> = names.iter().cloned().collect();
            format!(
                "WHEN {} THEN (SELECT jsonb_object_agg(e.key, e.value) \
                 FROM jsonb_each({fields_expr}) e WHERE e.key IN {})",
                render("$1", vec![item_type.clone().into()]),
                list(&names)
            )
        })
        .collect();
    (!arms.is_empty()).then(|| format!("(CASE {type_expr} {} END)", arms.join(" ")))
}

/// `item.stage_id NOT IN (...)` over `internal_stages`, when there are any.
fn not_internal(internal_stages: &[Uuid]) -> Option<String> {
    (!internal_stages.is_empty()).then(|| format!("item.stage_id NOT IN {}", list(internal_stages)))
}

/// Step 4 as SQL: viewing a published item on a stage that is not Internal,
/// with `access content`. `None` when the step never allows this viewer.
fn fast_path(viewer: &ViewerFacts, op: &str, not_internal: Option<&str>) -> Option<String> {
    fast_path_on(viewer, op, not_internal, "item")
}

/// [`fast_path`] over the row named `alias`.
pub(super) fn fast_path_on(
    viewer: &ViewerFacts,
    op: &str,
    not_internal: Option<&str>,
    alias: &str,
) -> Option<String> {
    (op == "view" && has_permission(viewer, ACCESS_CONTENT)).then(|| match not_internal {
        Some(n) => format!("({alias}.status = 1 AND {n})"),
        None => format!("{alias}.status = 1"),
    })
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
        let rule = site_rule_sql(&viewer(false, &["access content"]), "view", &[], "$3");
        assert_eq!(rule.content_sql(), PUBLISHED_ONLY);
        assert!(rule.is_published_only());
        assert!(!rule.reads_author());
    }

    #[test]
    fn nothing_granted_admits_nothing() {
        assert_eq!(
            site_rule_sql(&viewer(true, &[]), "view", &[], "$3").content_sql(),
            "FALSE"
        );
    }

    #[test]
    fn type_names_are_values_not_sql() {
        let rule = site_rule_sql(
            &viewer(true, &["view any x') OR TRUE --"]),
            "view",
            &[],
            "$3",
        );
        assert_eq!(
            rule.content_sql(),
            r"(item.kind = 0 AND item.type IN (E'x\') OR TRUE --'))"
        );
    }

    /// The viewer's id is a placeholder, never part of the text: two
    /// viewers holding the same grants share one statement.
    #[test]
    fn the_viewer_id_is_bound_not_inlined() {
        let perms = ["view own article", VIEW_OWN_UNPUBLISHED];
        let one = site_rule_sql(&viewer(true, &perms), "view", &[], "$3");
        let mut other_viewer = viewer(true, &perms);
        other_viewer.id = Uuid::from_u128(8);
        let other = site_rule_sql(&other_viewer, "view", &[], "$3");
        assert_eq!(one, other);
        assert!(one.reads_author());
        assert!(one.as_sql().contains("item.author_id = $3"), "{one:?}");
        assert!(!one.as_sql().contains(&Uuid::from_u128(7).to_string()));
    }

    #[test]
    fn an_internal_stage_skips_the_fast_path_and_shuts_out_the_anonymous() {
        let stage = Uuid::from_u128(3);
        let signed_in = site_rule_sql(&viewer(true, &["access content"]), "view", &[stage], "$3");
        assert!(
            signed_in.as_sql().contains("item.stage_id NOT IN"),
            "{signed_in:?}"
        );
        let anonymous = site_rule_sql(
            &viewer(false, &["access content", "view any content"]),
            "view",
            &[stage],
            "$3",
        );
        assert!(
            anonymous.content_sql().starts_with("(item.stage_id NOT IN"),
            "{anonymous:?}"
        );
    }

    /// The "own" grants put no author clause in an anonymous viewer's rule
    /// (B378): its nil id would match every config imported item.
    #[test]
    fn own_grants_give_the_anonymous_viewer_no_author_clause() {
        let perms = ["edit own content", "edit own article"];
        let anonymous = site_rule_sql(&viewer(false, &perms), "edit", &[], "$3");
        assert!(!anonymous.reads_author(), "{anonymous:?}");
        assert!(!anonymous.as_sql().contains("author_id"), "{anonymous:?}");
        let article = site_rule_sql(&viewer(false, &["edit own article"]), "edit", &[], "$3");
        assert_eq!(article.as_sql(), "FALSE");
        let signed_in = site_rule_sql(&viewer(true, &perms), "edit", &[], "$3");
        assert!(signed_in.reads_author(), "{signed_in:?}");
    }

    #[test]
    fn the_plugin_region_is_what_the_fast_path_leaves() {
        assert_eq!(
            plugin_region_sql(&viewer(false, &["access content"]), "view", &[]),
            "(item.kind = 0 AND NOT (item.status = 1))"
        );
        assert_eq!(
            plugin_region_sql(&viewer(true, &["access content"]), "edit", &[]),
            "item.kind = 0"
        );
        assert_eq!(
            plugin_region_sql(&viewer(true, &[]), "view", &[]),
            "item.kind = 0"
        );
    }

    /// The Kind step in SQL: every rule that admits anything admits content
    /// alone, through the literal `item.kind = 0` and never a bound
    /// parameter; whatever grants for content the viewer holds.
    #[test]
    fn every_admitting_rule_is_for_content_alone() {
        let stage = Uuid::from_u128(3);
        let perms = [
            "access content",
            "view any content",
            "view any article",
            "view article content",
            "view own content",
            "view own article",
            VIEW_OWN_UNPUBLISHED,
            "edit any content",
            "edit own content",
            "delete any article",
        ];
        for authenticated in [false, true] {
            for op in ["view", "edit", "update", "delete"] {
                for stages in [&[][..], &[stage][..]] {
                    let rule = site_rule_sql(&viewer(authenticated, &perms), op, stages, "$3");
                    let sql = rule.content_sql();
                    if sql != "FALSE" && !sql.ends_with("AND FALSE)") {
                        assert!(sql.contains("(item.kind = 0 AND "), "{op}: {sql}");
                    }
                    assert!(!sql.contains("kind = $"), "{sql}");
                    let region = plugin_region_sql(&viewer(authenticated, &perms), op, stages);
                    assert!(
                        region.starts_with("(item.kind = 0 AND ") || region == "item.kind = 0",
                        "{region}"
                    );
                }
            }
        }
        assert_eq!(
            site_rule_sql(&viewer(false, &["access content"]), "view", &[], "$3").content_sql(),
            "(item.kind = 0 AND item.status = 1)"
        );
    }

    /// The tile rule beside the others (BG15 part 13): every tile row for a
    /// holder of the permission that opens the tile screens here, for view,
    /// create, update and delete, never for anyone else, and never on an
    /// Internal stage for the anonymous visitor. On the network host that is
    /// `administer site`; on a hosted site's own host, `administer site tiles`.
    #[tokio::test]
    async fn the_tile_rule_on_a_sites_own_host_asks_for_administer_site_tiles() {
        let site = crate::tenant_scope::Scope {
            tenant: Uuid::from_u128(5),
            network_host: false,
        };
        crate::tenant_scope::scope(site, async {
            for op in ["view", "create", "update", "edit", "delete"] {
                let rule = site_rule_sql(&viewer(true, &["administer site tiles"]), op, &[], "$3");
                assert_eq!(rule.tile_sql(), Some("item.kind = 6"), "{op}");
                let rule = site_rule_sql(&viewer(true, &["administer site"]), op, &[], "$3");
                assert_eq!(rule.tile_sql(), None, "administer site {op}");
            }
        })
        .await;
    }

    /// The profile rule is apart from the others, as the menu link rule is: no
    /// other listing's statement has it, and no content grant opens a profile.
    #[test]
    fn the_profile_rule_is_apart_and_opened_by_no_content_grant() {
        let part = |authenticated, perms: &[&str], op| {
            let rule = site_rule_sql(&viewer(authenticated, perms), op, &[], "$3");
            assert!(!rule.as_sql().contains("kind = 4"), "{rule:?}");
            rule.profile_sql()
                .map(|(sql, reads)| (sql.to_string(), reads))
        };
        let content = ["access content", "view any content", "edit any content"];
        for op in ["view", "update", "edit", "delete"] {
            assert_eq!(part(false, &content, op), None, "{op}");
            assert_eq!(
                part(true, &content, op),
                Some(("(item.kind = 4 AND item.author_id = $3)".to_string(), true)),
                "{op}"
            );
            assert_eq!(
                part(true, &["administer users"], op),
                Some(("item.kind = 4".to_string(), false)),
                "{op}"
            );
        }
        for op in ["create", "publish"] {
            assert_eq!(part(true, &["administer users"], op), None, "{op}");
        }
        let (sql, reads) = part(false, &["access user profiles"], "view").unwrap_or_default();
        assert!(sql.contains("account.status = 1") && !reads, "{sql}");
        assert_eq!(part(false, &["access user profiles"], "edit"), None);
    }

    #[test]
    fn the_tile_rule_sits_beside_the_content_rule() {
        // The network host: no scope.
        for p in ["administer site"] {
            for op in ["view", "create", "update", "edit", "delete"] {
                let rule = site_rule_sql(&viewer(true, &[p]), op, &[], "$3");
                assert_eq!(rule.tile_sql(), Some("item.kind = 6"), "{p} {op}");
                assert!(
                    rule.as_sql().contains("item.kind = 6"),
                    "{p} {op}: {rule:?}"
                );
            }
            let rule = site_rule_sql(&viewer(true, &[p]), "publish", &[], "$3");
            assert_eq!(rule.tile_sql(), None, "{p}");
        }
        for perms in [
            vec!["access content", "view any content"],
            vec![
                "administer content",
                "edit any content",
                "delete any content",
            ],
            vec!["administer media", "administer site tiles x"],
            // A hosted site's own tile screens' permission, on the network host.
            vec!["administer site tiles"],
        ] {
            for op in ["view", "update", "delete"] {
                let rule = site_rule_sql(&viewer(true, &perms), op, &[], "$3");
                assert_eq!(rule.tile_sql(), None, "{perms:?} {op}");
                assert!(!rule.as_sql().contains("kind = 6"), "{perms:?} {op}");
            }
        }
        // The anonymous visitor holding it is kept off an Internal stage.
        let stage = Uuid::from_u128(77);
        let rule = site_rule_sql(&viewer(false, &["administer site"]), "view", &[stage], "$3");
        let tile = rule.tile_sql().unwrap_or_default();
        assert!(tile.ends_with(" AND item.kind = 6)"), "{tile}");
        assert!(tile.contains("item.stage_id"), "{tile}");
    }

    /// The media rule beside the content rule (BG15 part 4): its own
    /// permissions, the signed in author, and the used by subquery; no
    /// content grant adds a media branch.
    #[test]
    fn the_media_rule_sits_beside_the_content_rule() {
        for p in [
            "access media overview",
            "edit any media",
            "administer media",
        ] {
            let rule = site_rule_sql(&viewer(true, &[p]), "view", &[], "$3");
            assert_eq!(rule.as_sql(), "item.kind = 5", "{p}");
            assert_eq!(rule.content_sql(), "FALSE", "{p}");
        }
        // Signed in with nothing: their own media, and no source to see.
        let own = site_rule_sql(&viewer(true, &[]), "view", &[], "$3");
        assert_eq!(own.as_sql(), "(item.kind = 5 AND item.author_id = $3)");
        assert!(own.reads_author());
        // The anonymous reader: published content, and media a visible
        // source on Live in no group uses.
        let reader = site_rule_sql(&viewer(false, &["access content"]), "view", &[], "$3");
        assert!(
            reader
                .as_sql()
                .starts_with("((item.kind = 0 AND item.status = 1) OR (item.kind = 5 AND EXISTS ("),
            "{reader:?}"
        );
        assert!(reader.as_sql().contains("src.status = 1"), "{reader:?}");
        assert!(reader.as_sql().contains("r.tenant_id = item.tenant_id"));
        assert!(!reader.reads_author(), "{reader:?}");
        // No content grant reaches a media row.
        for (op, p) in [
            ("edit", "edit any content"),
            ("update", "update own content"),
            ("delete", "delete any image"),
            ("create", "create content"),
        ] {
            let rule = site_rule_sql(&viewer(true, &[p]), op, &[], "$3");
            assert_eq!(rule.as_sql(), rule.content_sql(), "{op} with {p}");
        }
        // The media permissions for each operation. `edit any media` and
        // `delete any media` also read as the `{op} any {type}` grants of a
        // content type a site names `media`, so they open its content rows too.
        for (op, any, own_perm) in [
            ("edit", "edit any media", "edit own media"),
            ("update", "edit any media", "edit own media"),
            ("delete", "delete any media", "delete own media"),
        ] {
            let rule = site_rule_sql(&viewer(true, &[any]), op, &[], "$3");
            let sql = rule.as_sql();
            assert!(
                sql == "item.kind = 5" || sql.ends_with(" OR item.kind = 5)"),
                "{op} with {any}: {sql}"
            );
            let rule = site_rule_sql(&viewer(true, &[own_perm]), op, &[], "$3");
            let sql = rule.as_sql();
            assert!(
                sql == "(item.kind = 5 AND item.author_id = $3)"
                    || sql.ends_with(" OR (item.kind = 5 AND item.author_id = $3))"),
                "{op} with {own_perm}: {sql}"
            );
            assert_eq!(
                site_rule_sql(&viewer(false, &[own_perm]), op, &[], "$3").as_sql(),
                "FALSE",
                "the anonymous visitor is nobody's author"
            );
        }
        assert_eq!(
            site_rule_sql(&viewer(true, &["create media"]), "create", &[], "$3").as_sql(),
            "item.kind = 5"
        );
    }

    #[test]
    fn declared_fields_read_only_declared_types_and_keys() {
        use std::collections::{BTreeMap, BTreeSet};
        assert_eq!(
            declared_fields_sql("item.type", "item.fields", &BTreeMap::new()),
            None
        );
        let declared = BTreeMap::from([(
            "trip".to_string(),
            BTreeSet::from(["field_audience".to_string(), "x') OR TRUE --".to_string()]),
        )]);
        assert_eq!(
            declared_fields_sql("item.type", "item.fields", &declared).as_deref(),
            Some(
                "(CASE item.type WHEN 'trip' THEN (SELECT jsonb_object_agg(e.key, e.value) \
             FROM jsonb_each(item.fields) e WHERE e.key IN ('field_audience', E'x\\') OR TRUE --')) END)"
            )
        );
    }

    /// A type grant under its older name (`view article content`) lets the
    /// roles step allow an unpublished item as much as `view any article`.
    #[test]
    fn every_role_grant_counts_for_unpublished_items() {
        assert!(!roles_may_grant(
            &viewer(false, &["access content"]),
            "view"
        ));
        for perm in [
            "view article content",
            "view any article",
            "view any content",
        ] {
            assert!(roles_may_grant(&viewer(false, &[perm]), "view"), "{perm}");
        }
        // The "own" grants reach a signed in viewer only (B378): the
        // anonymous visitor is nobody's author.
        for perm in ["view own content", "view own article"] {
            assert!(roles_may_grant(&viewer(true, &[perm]), "view"), "{perm}");
        }
        assert!(!roles_may_grant(
            &viewer(false, &["view own article"]),
            "view"
        ));
        assert!(roles_may_grant(
            &viewer(true, &[VIEW_OWN_UNPUBLISHED]),
            "view"
        ));
    }
}
