//! The item access rule as one pure function (B401).
//!
//! [`decide_item_access`] is the only place Trovato decides whether a viewer
//! may view, update or delete an item. It reads nothing but its argument: no
//! database, no cache, no clock, no randomness, and no hash map whose order
//! could reach the answer. `ItemService::check_access` gathers the
//! [`AccessFacts`] (the stage row, the group standing, the plugins'
//! `tap_item_access` answers) and calls it; `GroupRules::decide` gathers
//! the group facts alone and calls [`group_decision`].
//!
//! The decision is a short sequence of named steps. Each step either decides
//! or passes to the next; the first that decides is the answer, and the
//! [`AccessStep`] in the [`AccessDecision`] names it:
//!
//! 1. [`step_bypass`]: the site administrator is allowed everything. The
//!    kernel's background principal, the `system` service account, is not: it
//!    is decided by the steps below like anyone else, from its role's grants.
//!    Then [`step_kind`]: an item of any kind but content (a comment, a
//!    category tag, a form submission, a profile) is decided by its kind's
//!    rule alone, and no step below ever sees it. A media item is decided by
//!    the media rule ([`super::media`], BG15 part 4), a comment item by the
//!    comment rule ([`super::comment`], BG11 part 8), a tag item by the tag
//!    rule ([`super::tag`], BG11 part 12), a menu link item by the menu link
//!    rule ([`super::menu_link`], BG15 part 18), a tile item by the tile rule
//!    ([`super::tile`], BG15 part 13) and a translation item by the
//!    translation rule ([`super::translation`], BG167); every other kind has no
//!    rule yet, so is denied, until its own part replaces the deny with its
//!    rule. The role grants that open content (`view any content`, `edit any
//!    content`, `{op} any {type}`) never reach another kind.
//! 2. [`step_stage`]: an item whose stage cannot be found is denied, and an
//!    item on an Internal stage is denied to the anonymous visitor.
//! 3. [`step_groups`]: an item a group type governs for the operation is
//!    decided by group rules alone ([`group_decision`]). An exemption from
//!    group rules (`bypass group access`; active membership of a group item,
//!    for the groups it is listed in) drops a group's Deny and keeps its
//!    Allow (B480).
//! 4. [`step_published`]: viewing a published item on a stage that is not
//!    Internal is allowed with `access content`. No plugin is asked (B411
//!    measured asking them for a Deny here and left it out; see
//!    [`step_published`]).
//! 5. [`step_plugins`]: a plugin's Deny denies; otherwise a plugin's grant
//!    allows. A plain Grant counts only on a published item, the explicit
//!    unpublished grant on any (B411). A grant of anything but `view` to a
//!    viewer who is not signed in counts for nothing (B378).
//! 6. [`step_roles`]: the site role permissions, from [`ROLE_GRANTS`];
//!    nothing granting is a deny. The anonymous visitor is nobody's author,
//!    so the "own" permissions never reach them (B378).
//!
//! A step reads only the facts it names, so a fact an earlier step makes
//! irrelevant need not be gathered: `check_access` reads the stage only
//! past step 1 and the Kind step, the group standing only past step 2,
//! and asks the plugins only past step 4, and only when a plugin answers
//! `tap_item_access` at all: never about an item of a kind but content.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::group::{RoleScope, normalize_operation};

/// The site permission that skips group rules.
pub const BYPASS_GROUP_ACCESS: &str = "bypass group access";

/// The site permission the published fast path reads.
pub const ACCESS_CONTENT: &str = "access content";

/// The site permission that shows a signed in author their own unpublished
/// items.
pub const VIEW_OWN_UNPUBLISHED: &str = "view own unpublished content";

/// The site role every anonymous visitor holds.
pub const ANONYMOUS_ROLE: &str = crate::models::role::well_known::ANONYMOUS_MACHINE_NAME;

/// The site role every signed in user holds.
pub const AUTHENTICATED_ROLE: &str = crate::models::role::well_known::AUTHENTICATED_MACHINE_NAME;

// ---------------------------------------------------------------------------
// Facts: the plain values the rule reads
// ---------------------------------------------------------------------------

/// Everything [`decide_item_access`] reads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessFacts {
    /// The operation asked for, as the caller named it (`view`, `update`,
    /// `edit`, `delete`, or one a plugin invents).
    pub operation: String,
    /// Who asks.
    pub viewer: ViewerFacts,
    /// What they ask about.
    pub item: ItemFacts,
    /// The item's stage.
    pub stage: StageFacts,
    /// The item's groups and the viewer's standing in them.
    pub groups: GroupAccessFacts,
    /// Each plugin's `tap_item_access` answer, in dispatch order. An answer
    /// that could not be read is left out. For a comment item, its
    /// `tap_comment_access` answers ([`super::comment`]), where an answer that
    /// could not be read is a Deny.
    pub plugins: Vec<PluginVerdict>,
}

/// The viewer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewerFacts {
    /// The account they act as. Names no account for the anonymous visitor: who
    /// is acting is [`ViewerFacts::authenticated`] and
    /// [`ViewerFacts::background`], never this id.
    pub id: Uuid,
    /// Signed in.
    pub authenticated: bool,
    /// The site administrator (a user holding a role with `is_admin`).
    pub admin: bool,
    /// The kernel's background principal, the `system` service account (cron and
    /// the queue worker). It bypasses nothing: it holds its role's grants, and it
    /// is never the author of anything ([`ViewerFacts::is_author`]).
    pub background: bool,
    /// The site permissions their roles grant.
    pub permissions: Vec<String>,
    /// The names of their site roles. The implied `anonymous user` or
    /// `authenticated user` counts whether listed or not.
    pub site_roles: Vec<String>,
}

/// The item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemFacts {
    /// Its id.
    pub id: Uuid,
    /// Its item type.
    pub item_type: String,
    /// Its author.
    pub author_id: Uuid,
    /// `status = 1`.
    pub published: bool,
    /// Its kind's code, as `item.kind` stores it: a row of the `item_kind`
    /// registry, copied onto the item by the database. Content is
    /// [`crate::content::kind::CONTENT_CODE`]; a fact file written before
    /// items had kinds leaves it out, and it reads as content.
    #[serde(default)]
    pub kind: i16,
    /// An item the viewer may view uses this one: a row of the item reference
    /// index names it as its target (BG15 part 4). Read for a media item
    /// alone, by the media rule's view; the caller fills it only when the
    /// rule gets that far. Absent from a fact file, and left out of one when
    /// false, so the facts of every other item read and write as before.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub used_by_viewable: bool,
    /// The viewer may view the item this comment is on, and no comment above
    /// it in the thread was deleted (BG11 part 8). Read for a comment item
    /// alone, by the comment rule's view. Absent from a fact file, and left
    /// out of one when false, as `used_by_viewable` is.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub host_viewable: bool,
    /// The tag's category is owned by a plugin's owner (BG11 part 12): its
    /// tags are decided with the owner's answer. Read for a tag item alone,
    /// by the tag rule. Absent from a fact file, and left out of one when
    /// false, as `used_by_viewable` is.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tag_owned: bool,
    /// The viewer holds the permission the declaration of the owner of the
    /// tag's category names (BG11 part 12); false when no loaded plugin
    /// declares that owner type. Read for a tag item of an owned category
    /// alone. Absent from a fact file, and left out of one when false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub owner_permission: bool,
    /// The permission that lets one change the menus of the site this menu link
    /// is on, asked where the request is
    /// ([`crate::services::site_menu::permission_here`]); `None` for a link of a
    /// site the request is not on (BG15 part 18). Read for a menu link item
    /// alone. Absent from a fact file, and left out of one when `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub menu_permission: Option<String>,
    /// The viewer may follow this menu link: they may view the item it names,
    /// or its path is not known to be closed to them (BG15 part 18). Read for a
    /// menu link item alone, by its rule's view. Absent from a fact file, and
    /// left out of one when false, as `used_by_viewable` is.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub target_viewable: bool,
    /// What the viewer may do with the item this translation is of (BG167);
    /// `None` when it could not be read, which denies. Read for a translation
    /// item alone, by its rule. Absent from a fact file, and left out of one when
    /// `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original: Option<OriginalFacts>,
    /// The permission that opens the tile screens of the site this tile item
    /// is on, asked where the request is
    /// ([`crate::services::tile_edit::permission_here`]); `None` for a tile of
    /// a site the request is not on (BG15 part 13). Read for a tile item alone.
    /// Absent from a fact file, and left out of one when `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tile_permission: Option<String>,
    /// The account this profile is of is active (BG11 part 14). Read for a
    /// profile item alone, by its rule's view; the caller fills it only when the
    /// rule gets that far. Absent from a fact file, and left out of one when
    /// false, as `used_by_viewable` is.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub account_active: bool,
}

/// What the translation rule ([`super::translation`]) reads of a translation's
/// original: the item check's own answers about it. The caller asks only what
/// the operation needs, and leaves the rest false.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OriginalFacts {
    /// It is content, so `translate content` reaches it.
    pub content: bool,
    /// The viewer may view it.
    pub viewable: bool,
    /// The viewer may edit it.
    pub editable: bool,
    /// The viewer may delete it.
    pub deletable: bool,
}

/// A stage's visibility.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StageVisibilityFact {
    /// Visible to every visitor (Live is always Public).
    Public,
    /// Reachable by its address, not listed.
    Accessible,
    /// Only for editors with stage access.
    Internal,
}

/// The item's stage, as read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StageFacts {
    /// The stage row could not be found or read.
    Missing,
    /// The stage is not one of the item's own site. Every rule reads it as
    /// [`Self::Missing`]: to this item it is no stage.
    OfAnotherSite,
    /// The stage row.
    Found {
        /// Its machine name.
        machine_name: String,
        /// Its visibility.
        visibility: StageVisibilityFact,
    },
}

/// One group role of a group type, as the rule reads it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupRoleFacts {
    /// Its machine name, unique within its type.
    pub name: String,
    /// Where it applies.
    pub scope: RoleScope,
    /// For an outsider or insider role, the site roles it is mapped from.
    pub site_roles: Vec<String>,
    /// Holds every group permission in its scope.
    pub admin: bool,
    /// The group permissions it grants.
    pub permissions: Vec<String>,
}

/// One group type, as the rule reads it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupTypeFacts {
    /// Its machine name, and the item type of its groups.
    pub machine_name: String,
    /// Private: outsiders get nothing.
    pub private: bool,
    /// The operations (normalized: `view`, `update`, `delete`) its rules
    /// decide.
    pub governs: Vec<String>,
    /// Its roles, in all three scopes.
    pub roles: Vec<GroupRoleFacts>,
}

impl From<&crate::group::GroupType> for GroupTypeFacts {
    fn from(t: &crate::group::GroupType) -> Self {
        Self {
            machine_name: t.machine_name.clone(),
            private: t.is_private(),
            governs: t.governs.clone(),
            roles: t
                .roles
                .iter()
                .map(|r| GroupRoleFacts {
                    name: r.name.clone(),
                    scope: r.scope,
                    site_roles: r.site_roles.clone(),
                    admin: r.admin,
                    permissions: r.permissions.clone(),
                })
                .collect(),
        }
    }
}

/// The viewer's membership of one group. Only an active membership counts:
/// a pending or invited member is an outsider, as is someone with no
/// membership. (The kernel's facts query reads active memberships alone, so
/// it reports the other two as `NotMember`.)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Membership {
    /// No membership at all.
    #[default]
    NotMember,
    /// Asked to join, not yet approved: still an outsider.
    Pending,
    /// Invited, not yet accepted: still an outsider.
    Invited,
    /// A member: insider and individual roles apply.
    Active,
}

/// The viewer's standing in one group.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Standing {
    /// Their membership.
    pub membership: Membership,
    /// The individual roles assigned to them there.
    pub roles: Vec<String>,
}

/// One group the item is in, with the viewer's standing there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupStanding {
    /// Its type.
    pub group_type: GroupTypeFacts,
    /// The viewer's standing in it.
    pub standing: Standing,
}

/// What groups have to say about the item, as read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GroupAccessFacts {
    /// The group types or the item's group facts could not be read: a
    /// governed answer cannot be given, so the item is denied to everyone
    /// who does not bypass group rules.
    Unreadable,
    /// The facts.
    Read {
        /// The item's own type, when it is a group type: the item is a
        /// group, decided by its own type's rules and, when listed as
        /// content, by the groups it is in as well.
        own_type: Option<GroupTypeFacts>,
        /// The viewer's standing in the item itself, when it is a group.
        own_standing: Standing,
        /// A group type governing the operation lists the item's type as
        /// content.
        listed_as_content: bool,
        /// The groups the item is in, of types the site knows.
        groups: Vec<GroupStanding>,
    },
}

impl GroupAccessFacts {
    /// No group says anything: the item is not a group and is in none.
    pub fn none() -> Self {
        Self::Read {
            own_type: None,
            own_standing: Standing::default(),
            listed_as_content: false,
            groups: Vec::new(),
        }
    }
}

/// One plugin's `tap_item_access` answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginVerdict {
    /// Allow a published item, unless another plugin denies. On an item
    /// that is not published it counts for nothing (B411).
    Grant,
    /// Allow the item whatever its status, unless another plugin denies
    /// (B411).
    GrantUnpublished,
    /// Deny, whatever any other plugin says.
    Deny,
    /// No opinion.
    Neutral,
}

// ---------------------------------------------------------------------------
// The answer
// ---------------------------------------------------------------------------

/// The step that decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccessStep {
    /// Step 1: the administrator.
    Bypass,
    /// The Kind step, right after step 1: an item of a kind other than
    /// content, media, comment, tag, menu link, tile, translation and profile,
    /// which no kind's rule allows yet.
    KindDeny,
    /// Step 2: the stage could not be found.
    StageMissing,
    /// Step 2: an Internal stage, and the viewer is anonymous.
    InternalStageAnonymous,
    /// Step 3: group facts could not be read.
    GroupUnreadable,
    /// Step 3: a governing group grants the operation.
    GroupAllow,
    /// Step 3: governed, and no governing group grants it.
    GroupDeny,
    /// Step 4: a published item on a stage that is not Internal, viewed with
    /// `access content`.
    PublishedFastPath,
    /// Step 5: a plugin denied.
    PluginDeny,
    /// Step 5: a plugin granted and none denied.
    PluginGrant,
    /// Step 6: a role permission for any author's items.
    RoleAny,
    /// Step 6: a role permission for the viewer's own items.
    RoleOwn,
    /// Step 6: `view own unpublished content` on the viewer's own
    /// unpublished item.
    RoleOwnUnpublished,
    /// Step 6: nothing granted it.
    NoGrant,
    /// The media rule: `administer media`.
    MediaAdminister,
    /// The media rule: a permission for every media item (`access media
    /// overview` or `edit any media` to view, `edit any media` to update,
    /// `delete any media` to delete).
    MediaAny,
    /// The media rule: the signed in author, viewing or holding the own
    /// permission for the operation.
    MediaOwn,
    /// The media rule: an item the viewer may view uses it.
    MediaUsedBy,
    /// The media rule: `create media`.
    MediaCreate,
    /// The media rule: nothing granted it.
    MediaDeny,
    /// The comment rule: a published comment on an item the viewer may view.
    CommentPublished,
    /// The comment rule: the signed in author, viewing or holding the own
    /// permission for the operation.
    CommentOwn,
    /// The comment rule: `administer comments`.
    CommentAdminister,
    /// The comment rule: `edit any comment` or `delete any comment`.
    CommentAny,
    /// The comment rule: `post comments`.
    CommentCreate,
    /// The comment rule: a plugin granted and none denied.
    CommentPluginGrant,
    /// The comment rule: a plugin denied.
    CommentPluginDeny,
    /// The comment rule: nothing granted it.
    CommentDeny,
    /// The tag rule: a tag of a site wide category, viewed.
    TagSiteWide,
    /// The tag rule: `administer categories`.
    TagAdminister,
    /// The tag rule: the operation's term permission, on a site wide
    /// category.
    TagTermPermission,
    /// The tag rule: the permission the category's owner declares.
    TagOwnerPermission,
    /// The tag rule: the owner's plugin granted it.
    TagOwnerGrant,
    /// The tag rule: the owner's plugin denied it.
    TagOwnerDeny,
    /// The tag rule: nothing granted it.
    TagDeny,
    /// The menu link rule: the permission that changes the site's menus.
    LinkAdminister,
    /// The menu link rule: an enabled link the viewer may follow.
    LinkFollow,
    /// The menu link rule: nothing granted it.
    LinkDeny,
    /// The tile rule: the permission that opens the site's tile screens here.
    TileAdminister,
    /// The tile rule: nothing granted it.
    TileDeny,
    /// The translation rule: a published translation of an item the viewer may
    /// view.
    TranslationPublished,
    /// The translation rule: the viewer may edit the original.
    TranslationEdit,
    /// The translation rule: `translate content`, for content the viewer may
    /// view.
    TranslationTranslate,
    /// The translation rule: the viewer may delete the original.
    TranslationDelete,
    /// The translation rule: nothing granted it.
    TranslationDeny,
    /// The profile rule: the person whose profile it is.
    ProfileOwn,
    /// The profile rule: `administer users`.
    ProfileAdminister,
    /// The profile rule: `access user profiles`, of an active account.
    ProfileView,
    /// The profile rule: nothing granted it.
    ProfileDeny,
}

/// The rule's answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessDecision {
    /// Allowed.
    pub allowed: bool,
    /// Which step decided.
    pub step: AccessStep,
}

impl AccessDecision {
    pub(crate) const fn allow(step: AccessStep) -> Self {
        Self {
            allowed: true,
            step,
        }
    }

    pub(crate) const fn deny(step: AccessStep) -> Self {
        Self {
            allowed: false,
            step,
        }
    }
}

/// What group rules say about one item, one operation and one viewer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GroupDecision {
    /// Groups have no say: site access decides.
    Ungoverned,
    /// A governing group grants the operation.
    Allow,
    /// Governed, and no governing group grants it.
    Deny,
}

// ---------------------------------------------------------------------------
// The rule
// ---------------------------------------------------------------------------

/// Whether `viewer` may perform `facts.operation` on `facts.item`.
pub fn decide_item_access(facts: &AccessFacts) -> AccessDecision {
    step_bypass(facts)
        .or_else(|| step_kind(facts))
        .or_else(|| step_stage(facts))
        .or_else(|| step_groups(facts))
        .or_else(|| step_published(facts))
        .or_else(|| step_plugins(facts))
        .unwrap_or_else(|| step_roles(facts))
}

/// Step 1: the administrator. The background principal is not allowed here: it
/// is decided by the later steps from its role's grants.
pub fn step_bypass(facts: &AccessFacts) -> Option<AccessDecision> {
    facts
        .viewer
        .admin
        .then_some(AccessDecision::allow(AccessStep::Bypass))
}

/// The Kind step, right after step 1: an item of any kind but content is
/// decided by its kind's rule alone, and the steps below (stage, groups, the
/// published fast path, `tap_item_access`, roles) never see it. A media item
/// ([`crate::content::kind::MEDIA_CODE`]) is decided by the media rule,
/// [`super::media::step_media`] (BG15 part 4), a comment item
/// ([`crate::content::kind::COMMENT_CODE`]) by the comment rule,
/// [`super::comment::step_comment`] (BG11 part 8), a tag item
/// ([`crate::content::kind::TAG_CODE`]) by the tag rule, [`super::tag::step_tag`]
/// (BG11 part 12), a menu link item
/// ([`crate::content::kind::MENU_LINK_CODE`]) by the menu link rule,
/// [`super::menu_link::step_link`] (BG15 part 18), a tile item
/// ([`crate::content::kind::TILE_CODE`]) by the tile rule,
/// [`super::tile::step_tile`] (BG15 part 13), a translation item
/// ([`crate::content::kind::TRANSLATION_CODE`]) by the translation rule,
/// [`super::translation::step_translation`] (BG167), and a profile item
/// ([`crate::content::kind::PROFILE_CODE`]) by the profile rule,
/// [`super::profile::step_profile`] (BG11 part 14). No other kind but content has
/// a rule yet, so each is denied, to every viewer the bypass does not admit,
/// the background principal included. Content is known by its code alone
/// ([`crate::content::kind::CONTENT_CODE`]); every other row of the
/// `item_kind` registry, and any code it does not hold, is denied alike.
pub fn step_kind(facts: &AccessFacts) -> Option<AccessDecision> {
    match facts.item.kind {
        crate::content::kind::CONTENT_CODE => None,
        crate::content::kind::MEDIA_CODE => Some(super::media::step_media(facts)),
        crate::content::kind::COMMENT_CODE => Some(super::comment::step_comment(facts)),
        crate::content::kind::TAG_CODE => Some(super::tag::step_tag(facts)),
        crate::content::kind::MENU_LINK_CODE => Some(super::menu_link::step_link(facts)),
        crate::content::kind::TILE_CODE => Some(super::tile::step_tile(facts)),
        crate::content::kind::TRANSLATION_CODE => Some(super::translation::step_translation(facts)),
        crate::content::kind::PROFILE_CODE => Some(super::profile::step_profile(facts)),
        _ => Some(AccessDecision::deny(AccessStep::KindDeny)),
    }
}

/// Step 2: a stage that cannot be found, or is another site's than the item's, must
/// not make an item public, and
/// an Internal stage is closed to the anonymous visitor.
pub fn step_stage(facts: &AccessFacts) -> Option<AccessDecision> {
    match &facts.stage {
        StageFacts::Missing | StageFacts::OfAnotherSite => {
            Some(AccessDecision::deny(AccessStep::StageMissing))
        }
        StageFacts::Found { visibility, .. } => (*visibility == StageVisibilityFact::Internal
            && !facts.viewer.authenticated)
            .then_some(AccessDecision::deny(AccessStep::InternalStageAnonymous)),
    }
}

/// Step 3: once an item is in a group whose type governs the operation (or
/// is a group of such a type), group rules decide it, before the published
/// fast path: a private group's published item is not public.
pub fn step_groups(facts: &AccessFacts) -> Option<AccessDecision> {
    if matches!(facts.groups, GroupAccessFacts::Unreadable) && !bypasses_groups(&facts.viewer) {
        return Some(AccessDecision::deny(AccessStep::GroupUnreadable));
    }
    match group_decision(facts) {
        GroupDecision::Ungoverned => None,
        GroupDecision::Allow => Some(AccessDecision::allow(AccessStep::GroupAllow)),
        GroupDecision::Deny => Some(AccessDecision::deny(AccessStep::GroupDeny)),
    }
}

/// Step 4: published content on a stage that is not Internal is viewable by
/// anyone with `access content`. Plugins are not asked, so a plugin cannot
/// deny such an item: to hide one, unpublish it.
///
/// B411 asked the plugins here when one answers `tap_item_access` and
/// honoured a Deny. With the stock plugins enabled that is a WASM call per
/// plugin for every published item a listing checks, and a gather over
/// 1,000 published items went from p50 5.38 ms, p95 6.24 ms to p50
/// 46.68 ms, p95 69.09 ms, so it was left out pending a ruling.
pub fn step_published(facts: &AccessFacts) -> Option<AccessDecision> {
    (facts.operation == "view"
        && !stage_is_internal(&facts.stage)
        && facts.item.published
        && has_permission(&facts.viewer, ACCESS_CONTENT))
    .then_some(AccessDecision::allow(AccessStep::PublishedFastPath))
}

/// Step 5: plugins. Deny wins, then a grant that counts; all Neutral
/// passes.
///
/// A plain Grant counts only on a published item; on one that is not
/// published it is Neutral, and only the explicit unpublished grant opens
/// it (B411). A plugin granting by type or audience thus never opens
/// drafts by accident.
///
/// A Grant of any operation but `view` to a viewer who is not signed in
/// counts as Neutral (B378): a visitor who is not signed in once matched as the
/// author of every config imported item (both carried the nil id), so a plugin rule such as "an author
/// may edit their own item" would otherwise hand every visitor write access
/// to all of them. A site that wants anonymous editing grants a role
/// permission instead (`edit {type} content` or `edit any content`).
pub fn step_plugins(facts: &AccessFacts) -> Option<AccessDecision> {
    if facts.plugins.contains(&PluginVerdict::Deny) {
        Some(AccessDecision::deny(AccessStep::PluginDeny))
    } else if facts.plugins.iter().any(|v| grant_reaches_item(facts, *v))
        && plugin_grant_counts(facts)
    {
        Some(AccessDecision::allow(AccessStep::PluginGrant))
    } else {
        None
    }
}

/// Whether `verdict` is a grant that reaches the item's status: the
/// explicit unpublished grant always, a plain Grant only on a published
/// item (B411).
pub fn grant_reaches_item(facts: &AccessFacts, verdict: PluginVerdict) -> bool {
    match verdict {
        PluginVerdict::GrantUnpublished => true,
        PluginVerdict::Grant => facts.item.published,
        PluginVerdict::Deny | PluginVerdict::Neutral => false,
    }
}

/// Whether a plugin's Grant counts for `facts.operation` and the viewer:
/// always for `view`, and for any other operation only to a signed in
/// viewer (B378).
pub fn plugin_grant_counts(facts: &AccessFacts) -> bool {
    facts.operation == "view" || facts.viewer.authenticated
}

/// Step 6: the site role permissions in [`ROLE_GRANTS`]; nothing granting
/// is a deny.
pub fn step_roles(facts: &AccessFacts) -> AccessDecision {
    let op = facts.operation.as_str();
    let item_type = facts.item.item_type.as_str();
    let held = |g: &RoleGrant| has_permission(&facts.viewer, &g.permission(op, item_type));
    if ROLE_GRANTS.iter().filter(|g| !g.own).any(&held) {
        return AccessDecision::allow(AccessStep::RoleAny);
    }
    // "own" grants apply to a signed in person acting as the stored author, and
    // to no one else: the anonymous visitor and the system account are nobody's
    // author, whatever `author_id` a migrated or imported item carries (B378).
    if facts.viewer.is_author(facts.item.author_id) {
        if ROLE_GRANTS.iter().filter(|g| g.own).any(held) {
            return AccessDecision::allow(AccessStep::RoleOwn);
        }
        // Only for a signed in author: the anonymous visitor is nobody's
        // author, whatever `author_id` a migrated item carries.
        if op == "view"
            && facts.viewer.authenticated
            && !facts.item.published
            && has_permission(&facts.viewer, VIEW_OWN_UNPUBLISHED)
        {
            return AccessDecision::allow(AccessStep::RoleOwnUnpublished);
        }
    }
    AccessDecision::deny(AccessStep::NoGrant)
}

/// The shape of one site role permission that grants an operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RolePattern {
    /// `{op} any content`.
    AnyContent,
    /// `{op} any {type}`.
    AnyType,
    /// `{op} {type} content` (the legacy form).
    TypeContent,
    /// `{op} own content`.
    OwnContent,
    /// `{op} own {type}`.
    OwnType,
}

/// One site role permission that grants an operation, and whether it
/// grants it only on the viewer's own items.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RoleGrant {
    /// The permission's shape.
    pub pattern: RolePattern,
    /// Only on the viewer's own items.
    pub own: bool,
}

impl RoleGrant {
    /// The permission name for `op` on an item of `item_type`.
    pub fn permission(&self, op: &str, item_type: &str) -> String {
        match self.pattern {
            RolePattern::AnyContent => format!("{op} any content"),
            RolePattern::AnyType => format!("{op} any {item_type}"),
            RolePattern::TypeContent => format!("{op} {item_type} content"),
            RolePattern::OwnContent => format!("{op} own content"),
            RolePattern::OwnType => format!("{op} own {item_type}"),
        }
    }
}

/// Which item types one held permission grants an operation on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GrantedTypes {
    /// Every item type (`{op} any content`, `{op} own content`).
    All,
    /// One item type.
    Type(String),
}

impl RoleGrant {
    /// The item types `permission` grants `op` on through this grant: the
    /// inverse of [`Self::permission`], so `self.permission(op, t)` is held
    /// exactly when `t` is among the types the viewer's permissions read
    /// back as. `None` when `permission` is not of this grant's shape.
    pub fn granted_types(&self, op: &str, permission: &str) -> Option<GrantedTypes> {
        let rest = permission.strip_prefix(op)?.strip_prefix(' ')?;
        match self.pattern {
            RolePattern::AnyContent => (rest == "any content").then_some(GrantedTypes::All),
            RolePattern::OwnContent => (rest == "own content").then_some(GrantedTypes::All),
            RolePattern::AnyType => rest
                .strip_prefix("any ")
                .map(|t| GrantedTypes::Type(t.to_string())),
            RolePattern::OwnType => rest
                .strip_prefix("own ")
                .map(|t| GrantedTypes::Type(t.to_string())),
            RolePattern::TypeContent => rest
                .strip_suffix(" content")
                .map(|t| GrantedTypes::Type(t.to_string())),
        }
    }
}

/// The site role permissions of step 6, in the order they are read.
pub const ROLE_GRANTS: [RoleGrant; 5] = [
    RoleGrant {
        pattern: RolePattern::AnyContent,
        own: false,
    },
    RoleGrant {
        pattern: RolePattern::AnyType,
        own: false,
    },
    RoleGrant {
        pattern: RolePattern::TypeContent,
        own: false,
    },
    RoleGrant {
        pattern: RolePattern::OwnContent,
        own: true,
    },
    RoleGrant {
        pattern: RolePattern::OwnType,
        own: true,
    },
];

// ---------------------------------------------------------------------------
// Groups
// ---------------------------------------------------------------------------

/// Whether `viewer` skips group rules.
pub fn bypasses_groups(viewer: &ViewerFacts) -> bool {
    viewer.admin || has_permission(viewer, BYPASS_GROUP_ACCESS)
}

/// What group rules say about the operation on the item for the viewer.
///
/// - Skipped entirely by the site administrator, whom step 1 has already allowed.
///   The background principal is governed like anyone else.
/// - For a holder of `bypass group access`, the answer any viewer would get
///   with its Deny dropped (`exempt`): the permission exempts them from
///   group rules but keeps what a group role grants them.
/// - Everyone else gets `governed_decision`.
pub fn group_decision(facts: &AccessFacts) -> GroupDecision {
    if facts.viewer.admin {
        return GroupDecision::Ungoverned;
    }
    exempt(
        has_permission(&facts.viewer, BYPASS_GROUP_ACCESS),
        governed_decision(facts),
    )
}

/// What group rules say for a viewer no exemption reaches.
///
/// - Unreadable facts deny.
/// - An operation group rules never govern (create, a plugin's own) and an
///   item no governing type claims are ungoverned.
/// - A group item is decided by its own type's group clauses
///   ([`own_decision`]) and, when a governing type lists it as content, by
///   the groups it is in as well ([`enclosing_decision`]), whose Deny an
///   active member of the item group itself is exempt from. Either Deny
///   denies ([`combine`]).
/// - Grouped content is governed by every governing type that holds it, and
///   allowed when any of those groups grants the operation.
fn governed_decision(facts: &AccessFacts) -> GroupDecision {
    let GroupAccessFacts::Read {
        own_type,
        own_standing,
        listed_as_content,
        groups,
    } = &facts.groups
    else {
        return GroupDecision::Deny;
    };
    let Some(op) = normalize_operation(&facts.operation) else {
        return GroupDecision::Ungoverned;
    };
    match own_type {
        Some(t) => {
            if !listed_as_content {
                return own_decision(facts, t, own_standing, op);
            }
            combine(
                own_decision(facts, t, own_standing, op),
                exempt(
                    own_standing.membership == Membership::Active,
                    enclosing_decision(facts, groups, op),
                ),
            )
        }
        None => {
            if !listed_as_content {
                return GroupDecision::Ungoverned;
            }
            enclosing_decision(facts, groups, op)
        }
    }
}

/// An exemption from group rules: when `exempted`, a Deny becomes
/// [`GroupDecision::Ungoverned`]; an Allow stays an Allow.
fn exempt(exempted: bool, d: GroupDecision) -> GroupDecision {
    if exempted && d == GroupDecision::Deny {
        GroupDecision::Ungoverned
    } else {
        d
    }
}

/// Two group answers about one item: any Deny denies; otherwise any Allow
/// allows; otherwise neither governs.
fn combine(a: GroupDecision, b: GroupDecision) -> GroupDecision {
    match (a, b) {
        (GroupDecision::Deny, _) | (_, GroupDecision::Deny) => GroupDecision::Deny,
        (GroupDecision::Allow, _) | (_, GroupDecision::Allow) => GroupDecision::Allow,
        (GroupDecision::Ungoverned, GroupDecision::Ungoverned) => GroupDecision::Ungoverned,
    }
}

/// What the groups an item is listed in say about `op` (normalized): Allow
/// when a governing one grants it, Deny when some govern and none grants,
/// Ungoverned when none governs.
fn enclosing_decision(facts: &AccessFacts, groups: &[GroupStanding], op: &str) -> GroupDecision {
    let mut governed = false;
    for g in groups.iter().filter(|g| governs(&g.group_type, op)) {
        governed = true;
        if allowed_by(facts, &g.group_type, &g.standing, content_clauses(op)) {
            return GroupDecision::Allow;
        }
    }
    if governed {
        GroupDecision::Deny
    } else {
        GroupDecision::Ungoverned
    }
}

/// What a group item's own type `t` says about `op` (normalized) for a viewer
/// with `own_standing` in it: Ungoverned when `t` does not govern `op`.
fn own_decision(
    facts: &AccessFacts,
    t: &GroupTypeFacts,
    own_standing: &Standing,
    op: &str,
) -> GroupDecision {
    if !governs(t, op) {
        return GroupDecision::Ungoverned;
    }
    verdict(allowed_by(facts, t, own_standing, group_clauses(op)))
}

fn verdict(allowed: bool) -> GroupDecision {
    if allowed {
        GroupDecision::Allow
    } else {
        GroupDecision::Deny
    }
}

/// Whether type `t` decides `op` (normalized).
pub fn governs(t: &GroupTypeFacts, op: &str) -> bool {
    t.governs.iter().any(|g| g == op)
}

/// Whether one of `clauses` allows the item to a viewer with `standing` in a
/// group of type `t`: every condition holds and the scope grants its
/// permission.
fn allowed_by(
    facts: &AccessFacts,
    t: &GroupTypeFacts,
    standing: &Standing,
    clauses: &[Clause],
) -> bool {
    clauses.iter().any(|c| {
        c.conds.iter().all(|cond| meets(facts, *cond))
            && scope_has(t, &facts.viewer, standing, c.permission)
    })
}

/// Whether the item meets `cond` for the viewer.
fn meets(facts: &AccessFacts, cond: Cond) -> bool {
    match cond {
        Cond::Published => facts.item.published,
        Cond::Unpublished => !facts.item.published,
        // The anonymous visitor is nobody's author.
        Cond::Own => facts.viewer.is_author(facts.item.author_id),
    }
}

/// The scope check: an active member holds what [`active_member_has`]
/// gives (the type's insider roles and its anonymous floor) and the
/// individual roles assigned to them; anyone else (anonymous, a pending or
/// invited member) holds what [`outsider_has`] gives (the outsider roles
/// mapped from their site roles and the anonymous floor), and nothing at all
/// in a private type. Whatever their standing, every viewer holds the type's
/// anonymous floor ([`anonymous_floor_has`]): nobody holds less than the
/// anonymous visitor (B485a).
pub fn scope_has(
    t: &GroupTypeFacts,
    viewer: &ViewerFacts,
    standing: &Standing,
    permission: &str,
) -> bool {
    if standing.membership != Membership::Active {
        return outsider_has(t, viewer, permission);
    }
    active_member_has(t, viewer, permission)
        || standing.roles.iter().any(|name| {
            t.roles
                .iter()
                .find(|r| r.name == *name)
                .is_some_and(|r| r.scope == RoleScope::Individual && role_grants(r, permission))
        })
}

/// The names of every role of type `t` that `viewer`, with `standing` in a
/// group of that type, holds there, in the order the type lists them.
///
/// The rule [`scope_has`] reads, spelled as names: everyone holds the type's
/// anonymous floor roles ([`anonymous_floor_has`]), none in a private type;
/// an outsider (not an active member) also holds the outsider roles mapped
/// from one of their site roles; an active member also holds the insider
/// roles mapped from their site roles and the individual roles assigned to
/// them. A role with `admin: true` is listed by name like any other: that it
/// grants every permission is the permission rule's business, not a name's.
pub fn roles_held(t: &GroupTypeFacts, viewer: &ViewerFacts, standing: &Standing) -> Vec<String> {
    let member = standing.membership == Membership::Active;
    let mapped = |r: &GroupRoleFacts| r.site_roles.iter().any(|s| holds_site_role(viewer, s));
    t.roles
        .iter()
        .filter(|r| match r.scope {
            RoleScope::Outsider => {
                !t.private
                    && (r.site_roles.iter().any(|s| s == ANONYMOUS_ROLE) || (!member && mapped(r)))
            }
            RoleScope::Insider => member && mapped(r),
            RoleScope::Individual => member && standing.roles.contains(&r.name),
        })
        .map(|r| r.name.clone())
        .collect()
}

/// The anonymous floor of type `t` (B485a): whether `t` is not private and
/// an outsider role of `t` mapped from `anonymous user` grants `permission`.
/// What the anonymous visitor holds as an outsider, every viewer holds,
/// signed in or not, member or not: signing in or joining never hides a
/// group or its content. A private type has none: its outsiders, the
/// anonymous visitor included, hold nothing.
pub fn anonymous_floor_has(t: &GroupTypeFacts, permission: &str) -> bool {
    !t.private
        && t.roles.iter().any(|r| {
            r.scope == RoleScope::Outsider
                && r.site_roles.iter().any(|s| s == ANONYMOUS_ROLE)
                && role_grants(r, permission)
        })
}

/// Whether `viewer`, as an outsider of a group of type `t`, holds
/// `permission` there: an outsider role mapped from one of their site roles
/// grants it, or the type's anonymous floor does. Nothing in a private type.
pub fn outsider_has(t: &GroupTypeFacts, viewer: &ViewerFacts, permission: &str) -> bool {
    !t.private
        && (mapped_has(t, viewer, RoleScope::Outsider, permission)
            || anonymous_floor_has(t, permission))
}

/// Whether `viewer`, as an active member of a group of type `t`, holds
/// `permission` through the type as a whole, before any individual role:
/// an insider role mapped from one of their site roles grants it, or the
/// type's anonymous floor does. The item decision and both listing paths
/// read this one predicate.
pub fn active_member_has(t: &GroupTypeFacts, viewer: &ViewerFacts, permission: &str) -> bool {
    insider_has(t, viewer, permission) || anonymous_floor_has(t, permission)
}

/// Whether `viewer`, as an active member of a group of type `t`, holds
/// `permission` through the type's insider roles.
pub fn insider_has(t: &GroupTypeFacts, viewer: &ViewerFacts, permission: &str) -> bool {
    mapped_has(t, viewer, RoleScope::Insider, permission)
}

/// Whether a role of `scope` in `t` mapped from one of the viewer's site
/// roles grants `permission`.
fn mapped_has(
    t: &GroupTypeFacts,
    viewer: &ViewerFacts,
    scope: RoleScope,
    permission: &str,
) -> bool {
    t.roles.iter().any(|r| {
        r.scope == scope
            && r.site_roles.iter().any(|s| holds_site_role(viewer, s))
            && role_grants(r, permission)
    })
}

/// Whether the role grants `permission`.
pub fn role_grants(role: &GroupRoleFacts, permission: &str) -> bool {
    role.admin || role.permissions.iter().any(|p| p == permission)
}

/// Whether the viewer holds the site role `name`, the implied one included.
/// A viewer who is not signed in holds `anonymous user` and nothing else,
/// whatever roles their facts list: the kernel never gives them another, and
/// the group rule's anonymous floor (B485a) is the anonymous visitor's
/// outsider grant only because of it.
pub fn holds_site_role(viewer: &ViewerFacts, name: &str) -> bool {
    name == implied_site_role(viewer)
        || (viewer.authenticated && viewer.site_roles.iter().any(|r| r == name))
}

/// The site role every viewer of this kind holds without it being listed.
pub fn implied_site_role(viewer: &ViewerFacts) -> &'static str {
    if viewer.authenticated {
        AUTHENTICATED_ROLE
    } else {
        ANONYMOUS_ROLE
    }
}

/// A condition on the item a group clause needs besides the permission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Cond {
    /// `status = 1`.
    Published,
    /// `status <> 1`.
    Unpublished,
    /// The signed in viewer authored it.
    Own,
}

/// One way a group allows an operation: every condition holds and the
/// viewer's scope grants the permission.
pub(crate) struct Clause {
    pub(crate) conds: &'static [Cond],
    pub(crate) permission: &'static str,
}

const fn clause(conds: &'static [Cond], permission: &'static str) -> Clause {
    Clause { conds, permission }
}

/// What allows `op` (normalized) on an item in a group.
pub(crate) fn content_clauses(op: &str) -> &'static [Clause] {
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

/// What allows `op` (normalized) on the group item itself.
pub(crate) fn group_clauses(op: &str) -> &'static [Clause] {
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
// Small readers
// ---------------------------------------------------------------------------

/// Whether the viewer's roles grant `permission` (the raw set test: the
/// administrator column is step 1's, not this one's).
pub fn has_permission(viewer: &ViewerFacts, permission: &str) -> bool {
    viewer.permissions.iter().any(|p| p == permission)
}

/// Whether the stage is Internal. A missing stage is decided by step 2
/// before this is read.
pub fn stage_is_internal(stage: &StageFacts) -> bool {
    matches!(
        stage,
        StageFacts::Found {
            visibility: StageVisibilityFact::Internal,
            ..
        }
    )
}

// ---------------------------------------------------------------------------
// Building facts from the kernel's own types
// ---------------------------------------------------------------------------

impl ViewerFacts {
    /// Whether the viewer is a signed in person: the only kind of viewer that is
    /// ever the author of a row. False for the anonymous visitor and for the
    /// background principal.
    pub fn signed_in_person(&self) -> bool {
        self.authenticated && !self.background
    }

    /// Whether the viewer is the author (or owner) named by `author`: the one
    /// ownership check, false for every viewer that is not a signed in person
    /// (B378).
    pub fn is_author(&self, author: Uuid) -> bool {
        self.signed_in_person() && self.id == author
    }
}

impl ViewerFacts {
    /// The viewer facts of `user`.
    pub fn of(user: &crate::tap::UserContext) -> Self {
        Self {
            id: user.id,
            authenticated: user.authenticated,
            admin: user.is_admin(),
            background: user.is_background(),
            permissions: user.permissions.clone(),
            site_roles: user.roles().to_vec(),
        }
    }

    /// Every site role the viewer holds, the implied one included, sorted
    /// and each once.
    pub fn effective_site_roles(&self) -> Vec<String> {
        let mut roles = self.site_roles.clone();
        roles.push(implied_site_role(self).to_string());
        roles.sort();
        roles.dedup();
        roles
    }
}

impl ItemFacts {
    /// The item facts of `item`.
    pub fn of(item: &crate::models::Item) -> Self {
        Self::stored(
            item.id,
            item.item_type.clone(),
            item.author_id,
            item.is_published(),
            item.kind,
        )
    }

    /// The item facts of a row that was read in part: those every item has.
    pub(crate) fn stored(
        id: Uuid,
        item_type: String,
        author_id: Uuid,
        published: bool,
        kind: i16,
    ) -> Self {
        Self {
            id,
            item_type,
            author_id,
            published,
            kind,
            used_by_viewable: false,
            host_viewable: false,
            tag_owned: false,
            owner_permission: false,
            menu_permission: None,
            target_viewable: false,
            original: None,
            tile_permission: None,
            account_active: false,
        }
    }
}

impl StageFacts {
    /// The Live stage: always Public.
    pub fn live() -> Self {
        Self::Found {
            machine_name: "live".to_string(),
            visibility: StageVisibilityFact::Public,
        }
    }

    /// Whether it is the Live stage, by its machine name, which no other stage has.
    pub fn is_live(&self) -> bool {
        self.machine_name() == Some("live")
    }

    /// Whether the item has no such stage: it cannot be found or read, or it is another
    /// site's.
    pub fn is_missing(&self) -> bool {
        matches!(self, Self::Missing | Self::OfAnotherSite)
    }

    /// The facts of a stage row.
    pub fn of(stage: &crate::models::stage::Stage) -> Self {
        Self::found(stage.machine_name.clone(), stage.visibility)
    }

    /// The facts of a stage of this name and visibility.
    pub fn found(machine_name: String, visibility: crate::models::stage::StageVisibility) -> Self {
        use crate::models::stage::StageVisibility;
        Self::Found {
            machine_name,
            visibility: match visibility {
                StageVisibility::Public => StageVisibilityFact::Public,
                StageVisibility::Accessible => StageVisibilityFact::Accessible,
                StageVisibility::Internal => StageVisibilityFact::Internal,
            },
        }
    }

    /// The machine name, when the stage was found.
    pub fn machine_name(&self) -> Option<&str> {
        match self {
            Self::Missing | Self::OfAnotherSite => None,
            Self::Found { machine_name, .. } => Some(machine_name),
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn viewer(authenticated: bool, perms: &[&str]) -> ViewerFacts {
        ViewerFacts {
            id: if authenticated {
                Uuid::from_u128(7)
            } else {
                Uuid::nil()
            },
            authenticated,
            admin: false,
            background: false,
            permissions: perms.iter().map(|s| s.to_string()).collect(),
            site_roles: Vec::new(),
        }
    }

    fn facts(viewer: ViewerFacts, published: bool, stage: StageFacts) -> AccessFacts {
        AccessFacts {
            operation: "view".to_string(),
            viewer,
            item: ItemFacts {
                id: Uuid::from_u128(1),
                item_type: "page".to_string(),
                author_id: Uuid::from_u128(9),
                published,
                kind: 0,
                used_by_viewable: false,
                host_viewable: false,
                tag_owned: false,
                owner_permission: false,
                menu_permission: None,
                target_viewable: false,
                original: None,
                tile_permission: None,
                account_active: false,
            },
            stage,
            groups: GroupAccessFacts::none(),
            plugins: Vec::new(),
        }
    }

    fn news_facts(op: &str, perms: &[&str], author: u128) -> AccessFacts {
        let mut f = facts(viewer(true, perms), false, StageFacts::live());
        f.operation = op.to_string();
        f.item.item_type = "news".to_string();
        f.item.author_id = Uuid::from_u128(author);
        f
    }

    /// A config only type has no plugin: its author reaches their own
    /// unpublished item through the derived own permissions (B597).
    #[test]
    fn an_author_reaches_their_own_unpublished_item_of_a_config_type() {
        for op in ["view", "edit", "delete"] {
            let own = format!("{op} own news");
            assert_eq!(
                decide_item_access(&news_facts(op, &[&own], 7)),
                AccessDecision::allow(AccessStep::RoleOwn),
                "{op}"
            );
            assert_eq!(
                decide_item_access(&news_facts(op, &[&own], 9)),
                AccessDecision::deny(AccessStep::NoGrant),
                "{op} on another author's item"
            );
        }
    }

    /// On an Accessible or Internal stage, a signed in author still reaches
    /// their own item through the own permissions, and another author does
    /// not.
    #[test]
    fn an_author_reaches_their_own_item_on_a_non_live_stage() {
        for visibility in [
            StageVisibilityFact::Accessible,
            StageVisibilityFact::Internal,
        ] {
            let stage = StageFacts::Found {
                machine_name: "review".to_string(),
                visibility,
            };
            for op in ["view", "edit", "delete"] {
                let own = format!("{op} own news");
                let mut mine = news_facts(op, &[&own], 7);
                mine.stage = stage.clone();
                assert_eq!(
                    decide_item_access(&mine),
                    AccessDecision::allow(AccessStep::RoleOwn),
                    "{op} on {visibility:?}"
                );
                let mut theirs = news_facts(op, &[&own], 9);
                theirs.stage = stage.clone();
                assert_eq!(
                    decide_item_access(&theirs),
                    AccessDecision::deny(AccessStep::NoGrant),
                    "{op} on {visibility:?}, another author"
                );
            }
        }
    }

    /// The `{op} {type} content` names grant on any author's item.
    #[test]
    fn the_derived_type_content_names_grant_as_they_say() {
        for op in ["view", "edit", "delete"] {
            let held = format!("{op} news content");
            assert_eq!(
                decide_item_access(&news_facts(op, &[&held], 9)),
                AccessDecision::allow(AccessStep::RoleAny),
                "{op}"
            );
        }
    }

    #[test]
    fn the_published_fast_path_ignores_a_plugin_deny() {
        let mut f = facts(viewer(false, &[ACCESS_CONTENT]), true, StageFacts::live());
        f.plugins = vec![PluginVerdict::Deny];
        assert_eq!(
            decide_item_access(&f),
            AccessDecision::allow(AccessStep::PublishedFastPath)
        );
    }

    #[test]
    fn a_plain_grant_counts_only_on_a_published_item() {
        let mut f = facts(viewer(true, &[]), false, StageFacts::live());
        f.plugins = vec![PluginVerdict::Grant];
        for op in ["view", "edit", "delete"] {
            f.operation = op.to_string();
            assert_eq!(
                decide_item_access(&f),
                AccessDecision::deny(AccessStep::NoGrant),
                "{op}"
            );
        }
        f.item.published = true;
        for op in ["view", "edit", "delete"] {
            f.operation = op.to_string();
            assert_eq!(
                decide_item_access(&f),
                AccessDecision::allow(AccessStep::PluginGrant),
                "{op}"
            );
        }
    }

    #[test]
    fn the_explicit_unpublished_grant_counts_on_any_item() {
        for published in [false, true] {
            let mut f = facts(viewer(true, &[]), published, StageFacts::live());
            f.operation = "edit".to_string();
            f.plugins = vec![PluginVerdict::GrantUnpublished];
            assert_eq!(
                decide_item_access(&f),
                AccessDecision::allow(AccessStep::PluginGrant),
                "published: {published}"
            );
            f.plugins.push(PluginVerdict::Deny);
            assert_eq!(
                decide_item_access(&f),
                AccessDecision::deny(AccessStep::PluginDeny),
                "published: {published}"
            );
        }
    }

    #[test]
    fn a_plugin_deny_beats_a_role_grant() {
        let mut f = facts(
            viewer(true, &["view any content"]),
            false,
            StageFacts::live(),
        );
        f.plugins = vec![PluginVerdict::Grant, PluginVerdict::Deny];
        assert_eq!(
            decide_item_access(&f),
            AccessDecision::deny(AccessStep::PluginDeny)
        );
    }

    #[test]
    fn steps_before_the_plugins_do_not_read_them() {
        let f = facts(viewer(false, &[ACCESS_CONTENT]), true, StageFacts::Missing);
        let mut g = f.clone();
        g.plugins = vec![PluginVerdict::Grant];
        assert_eq!(decide_item_access(&f), decide_item_access(&g));
        assert_eq!(decide_item_access(&f).step, AccessStep::StageMissing);
    }

    /// An item whose author is the nil UUID, as config import writes it.
    fn nil_authored(viewer: ViewerFacts, operation: &str) -> AccessFacts {
        let mut f = facts(viewer, true, StageFacts::live());
        f.operation = operation.to_string();
        f.item.author_id = Uuid::nil();
        f
    }

    #[test]
    fn a_plugin_write_grant_to_the_anonymous_visitor_is_ignored() {
        for op in ["edit", "update", "delete"] {
            let mut f = nil_authored(viewer(false, &[ACCESS_CONTENT]), op);
            f.plugins = vec![PluginVerdict::Grant];
            assert_eq!(
                decide_item_access(&f),
                AccessDecision::deny(AccessStep::NoGrant),
                "{op}"
            );
        }
    }

    #[test]
    fn a_plugin_write_grant_to_a_signed_in_user_stands() {
        let mut f = nil_authored(viewer(true, &[]), "edit");
        f.plugins = vec![PluginVerdict::Grant];
        assert_eq!(
            decide_item_access(&f),
            AccessDecision::allow(AccessStep::PluginGrant)
        );
    }

    #[test]
    fn a_plugin_view_grant_to_the_anonymous_visitor_stands() {
        let mut f = nil_authored(viewer(false, &[]), "view");
        f.item.published = false;
        f.plugins = vec![PluginVerdict::GrantUnpublished];
        assert_eq!(
            decide_item_access(&f),
            AccessDecision::allow(AccessStep::PluginGrant)
        );
        // A plain Grant does not reach the unpublished item (B411).
        f.plugins = vec![PluginVerdict::Grant];
        assert_eq!(
            decide_item_access(&f),
            AccessDecision::deny(AccessStep::NoGrant)
        );
    }

    #[test]
    fn a_plugin_deny_still_wins_for_the_anonymous_visitor() {
        let mut f = nil_authored(viewer(false, &["edit any content"]), "edit");
        f.plugins = vec![PluginVerdict::Grant, PluginVerdict::Deny];
        assert_eq!(
            decide_item_access(&f),
            AccessDecision::deny(AccessStep::PluginDeny)
        );
    }

    #[test]
    fn the_anonymous_visitor_owns_no_nil_authored_item() {
        for (op, perm) in [
            ("edit", "edit own content"),
            ("edit", "edit own page"),
            ("delete", "delete own content"),
        ] {
            let f = nil_authored(viewer(false, &[perm]), op);
            assert_eq!(
                decide_item_access(&f),
                AccessDecision::deny(AccessStep::NoGrant),
                "{perm}"
            );
        }
    }

    #[test]
    fn an_any_permission_on_the_anonymous_role_still_grants() {
        let f = nil_authored(viewer(false, &["edit any page"]), "edit");
        assert_eq!(
            decide_item_access(&f),
            AccessDecision::allow(AccessStep::RoleAny)
        );
    }

    /// A type whose only role is the outsider role `public`, mapped from
    /// `anonymous user`, granting `view group` and `view content` (B485a).
    fn trip_type(private: bool) -> GroupTypeFacts {
        GroupTypeFacts {
            machine_name: "trip".to_string(),
            private,
            governs: vec!["view".to_string()],
            roles: vec![GroupRoleFacts {
                name: "public".to_string(),
                scope: RoleScope::Outsider,
                site_roles: vec![ANONYMOUS_ROLE.to_string()],
                admin: false,
                permissions: vec!["view group".to_string(), "view content".to_string()],
            }],
        }
    }

    /// A view of a published trip (`own`) or a published item in one, by
    /// `viewer` with `membership` there.
    fn trip_facts(
        viewer: ViewerFacts,
        private: bool,
        own: bool,
        published: bool,
        membership: Membership,
    ) -> AccessFacts {
        let mut f = facts(viewer, published, StageFacts::live());
        let standing = Standing {
            membership,
            roles: Vec::new(),
        };
        f.groups = if own {
            f.item.item_type = "trip".to_string();
            GroupAccessFacts::Read {
                own_type: Some(trip_type(private)),
                own_standing: standing,
                listed_as_content: false,
                groups: Vec::new(),
            }
        } else {
            GroupAccessFacts::Read {
                own_type: None,
                own_standing: Standing::default(),
                listed_as_content: true,
                groups: vec![GroupStanding {
                    group_type: trip_type(private),
                    standing,
                }],
            }
        };
        f
    }

    #[test]
    fn nobody_sees_less_of_a_public_group_than_the_anonymous_visitor() {
        let editor = ViewerFacts {
            site_roles: vec!["editor".to_string()],
            ..viewer(true, &["access content"])
        };
        let cases = [
            (
                "anonymous",
                viewer(false, &["access content"]),
                Membership::NotMember,
            ),
            (
                "signed in non member",
                viewer(true, &["access content"]),
                Membership::NotMember,
            ),
            (
                "pending member",
                viewer(true, &["access content"]),
                Membership::Pending,
            ),
            (
                "invited member",
                viewer(true, &["access content"]),
                Membership::Invited,
            ),
            ("active member, no insider role", editor, Membership::Active),
        ];
        for (who, v, membership) in cases {
            for own in [true, false] {
                let what = if own { "the group" } else { "its content" };
                let open = trip_facts(v.clone(), false, own, true, membership);
                assert_eq!(group_decision(&open), GroupDecision::Allow, "{who}: {what}");
                assert_eq!(
                    decide_item_access(&open),
                    AccessDecision::allow(AccessStep::GroupAllow),
                    "{who}: {what}"
                );
                // A private type has no floor.
                let shut = trip_facts(v.clone(), true, own, true, membership);
                assert_eq!(
                    decide_item_access(&shut),
                    AccessDecision::deny(AccessStep::GroupDeny),
                    "{who}: {what} in a private type"
                );
            }
            // An unpublished group: the floor grants `view group` only.
            let draft = trip_facts(v.clone(), false, true, false, Membership::NotMember);
            assert_eq!(
                decide_item_access(&draft),
                AccessDecision::deny(AccessStep::GroupDeny),
                "{who}: an unpublished group"
            );
            for p in ["view group", "view content"] {
                assert!(
                    scope_has(
                        &trip_type(false),
                        &v,
                        &Standing {
                            membership,
                            roles: vec![]
                        },
                        p
                    ),
                    "{who}: {p}"
                );
                assert!(
                    !scope_has(
                        &trip_type(true),
                        &v,
                        &Standing {
                            membership,
                            roles: vec![]
                        },
                        p
                    ),
                    "{who}: {p} in a private type"
                );
            }
        }
    }

    #[test]
    fn a_viewer_not_signed_in_holds_only_the_anonymous_role() {
        // Facts listing another role for a viewer who is not signed in: an
        // outsider role mapped from it must not reach them, or they would
        // hold something a signed in non member without that role does not.
        let t = GroupTypeFacts {
            roles: vec![GroupRoleFacts {
                name: "editors".to_string(),
                scope: RoleScope::Outsider,
                site_roles: vec!["editor".to_string()],
                admin: false,
                permissions: vec!["view group".to_string()],
            }],
            ..trip_type(false)
        };
        let listed = ViewerFacts {
            site_roles: vec!["editor".to_string(), ANONYMOUS_ROLE.to_string()],
            ..viewer(false, &[])
        };
        assert!(holds_site_role(&listed, ANONYMOUS_ROLE));
        assert!(!holds_site_role(&listed, "editor"));
        let outsider = Standing::default();
        assert!(!scope_has(&t, &listed, &outsider, "view group"));
        assert!(!scope_has(&t, &viewer(true, &[]), &outsider, "view group"));
        // A signed in viewer listing the role holds it.
        let editor = ViewerFacts {
            site_roles: vec!["editor".to_string()],
            ..viewer(true, &[])
        };
        assert!(scope_has(&t, &editor, &outsider, "view group"));
    }
}

#[cfg(test)]
mod roles_held_tests {
    use super::*;

    fn role(
        name: &str,
        scope: RoleScope,
        site: &[&str],
        perms: &[&str],
        admin: bool,
    ) -> GroupRoleFacts {
        GroupRoleFacts {
            name: name.to_string(),
            scope,
            site_roles: site.iter().map(|s| s.to_string()).collect(),
            admin,
            permissions: perms.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn trip(private: bool) -> GroupTypeFacts {
        GroupTypeFacts {
            machine_name: "trip".to_string(),
            private,
            governs: vec!["view".to_string()],
            roles: vec![
                role(
                    "public",
                    RoleScope::Outsider,
                    &[ANONYMOUS_ROLE],
                    &["view content"],
                    false,
                ),
                role(
                    "guest",
                    RoleScope::Outsider,
                    &[AUTHENTICATED_ROLE],
                    &["view group"],
                    false,
                ),
                role("editor_out", RoleScope::Outsider, &["editor"], &[], false),
                role(
                    "insider",
                    RoleScope::Insider,
                    &[AUTHENTICATED_ROLE],
                    &["view group"],
                    false,
                ),
                role("staff", RoleScope::Insider, &["editor"], &[], false),
                role(
                    "family",
                    RoleScope::Individual,
                    &[],
                    &["view content"],
                    false,
                ),
                role("crew", RoleScope::Individual, &[], &[], true),
            ],
        }
    }

    fn viewer(authenticated: bool, site_roles: &[&str]) -> ViewerFacts {
        ViewerFacts {
            id: if authenticated {
                Uuid::from_u128(7)
            } else {
                Uuid::nil()
            },
            authenticated,
            admin: false,
            background: false,
            permissions: Vec::new(),
            site_roles: site_roles.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn standing(membership: Membership, roles: &[&str]) -> Standing {
        Standing {
            membership,
            roles: roles.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn anonymous_holds_only_the_floor() {
        let held = roles_held(&trip(false), &viewer(false, &[]), &Standing::default());
        assert_eq!(held, ["public"]);
    }

    #[test]
    fn a_signed_in_outsider_holds_the_floor_and_the_mapped_outsider_roles() {
        let held = roles_held(
            &trip(false),
            &viewer(true, &["editor"]),
            &Standing::default(),
        );
        assert_eq!(held, ["public", "guest", "editor_out"]);
        let held = roles_held(&trip(false), &viewer(true, &[]), &Standing::default());
        assert_eq!(held, ["public", "guest"]);
    }

    #[test]
    fn a_pending_or_invited_member_is_an_outsider_and_their_roles_do_not_count() {
        for m in [
            Membership::Pending,
            Membership::Invited,
            Membership::NotMember,
        ] {
            let held = roles_held(&trip(false), &viewer(true, &[]), &standing(m, &["family"]));
            assert_eq!(held, ["public", "guest"], "{m:?}");
        }
    }

    #[test]
    fn an_active_member_holds_the_floor_insider_and_individual_roles_not_outsider_ones() {
        let held = roles_held(
            &trip(false),
            &viewer(true, &["editor"]),
            &standing(Membership::Active, &["family", "crew", "nosuchrole"]),
        );
        assert_eq!(held, ["public", "insider", "staff", "family", "crew"]);
    }

    #[test]
    fn a_private_type_gives_outsiders_nothing_and_members_their_own_roles() {
        let t = trip(true);
        assert!(roles_held(&t, &viewer(false, &[]), &Standing::default()).is_empty());
        assert!(roles_held(&t, &viewer(true, &["editor"]), &Standing::default()).is_empty());
        let held = roles_held(
            &t,
            &viewer(true, &[]),
            &standing(Membership::Active, &["family"]),
        );
        assert_eq!(held, ["insider", "family"]);
    }

    /// The names say what `scope_has` says: a permission is held exactly when
    /// a role held grants it, in every scope, standing and type.
    #[test]
    fn the_roles_held_grant_what_scope_has_grants() {
        let perms = ["view group", "view content", "update any content"];
        for private in [false, true] {
            let t = trip(private);
            for v in [
                viewer(false, &[]),
                viewer(true, &[]),
                viewer(true, &["editor"]),
            ] {
                for m in [
                    Membership::NotMember,
                    Membership::Pending,
                    Membership::Active,
                ] {
                    for assigned in [
                        &[][..],
                        &["family"][..],
                        &["crew"][..],
                        &["family", "crew"][..],
                    ] {
                        let s = standing(m, assigned);
                        let held = roles_held(&t, &v, &s);
                        for p in perms {
                            let by_names = t
                                .roles
                                .iter()
                                .filter(|r| held.contains(&r.name))
                                .any(|r| role_grants(r, p));
                            assert_eq!(
                                by_names,
                                scope_has(&t, &v, &s, p),
                                "private {private} {m:?} {assigned:?} {p}"
                            );
                        }
                    }
                }
            }
        }
    }
}
