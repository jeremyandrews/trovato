#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Properties of the pure item access rule (B401), over generated facts.
//!
//! The facts are drawn from small pools (two item types, three user ids,
//! the permissions the rule reads, public and private group types with
//! every kind of standing) so that the interesting combinations come up
//! often. Run with `PROPTEST_CASES=10000` for the full check.
//!
//! 1. The anonymous visitor never sees an item on an Internal stage.
//! 2. An unpublished item is visible only to the administrator (or the
//!    background principal), to a holder of a permission for any author's
//!    items (`view any content`, `view any {type}`, `view {type} content`),
//!    to its signed in author with an own permission, or through the two
//!    other documented routes: a plugin's explicit unpublished grant or a
//!    group that grants it. With neither of those in the facts, only the
//!    first three remain, and a plain plugin Grant never opens it (B411).
//! 3. A plugin Deny wins over every role grant; only the administrator
//!    bypass, a group's grant and the published fast path decide before
//!    plugins are read.
//! 4. An item in a private group (or a private group itself, or a group
//!    listed in a private group) is never visible to an outsider or a
//!    pending or invited member who does not hold `bypass group access`.
//! 5. A step that decides does not read the facts of the steps after it:
//!    changing the plugins' answers never changes a decision taken before
//!    step 5.
//! 6. An item of any kind without a rule of its own (all but content,
//!    comment, tag, media, menu link, tile, translation and profile) is denied at the
//!    Kind step to every viewer but the administrator, whatever they hold: no role grant for
//!    content (`view any content`, `edit any content`, `{op} any {type}`),
//!    no plugin, no group and no stage reaches it. Properties 1 to 5 are
//!    about content, the kind `item()` draws.
//! 10. A tag item (kind 2) is decided by the tag rule alone (BG11 part 12):
//!     no content grant reaches it; and (11.) an owner's Deny and the
//!     anonymous visitor write no owned tag.
//! 7. A media item (kind 5) is decided by the media rule alone (BG15 part
//!    4): every grant that opens content, every plugin grant and group
//!    standing together open no media item to a viewer who is not the
//!    administrator, not its author, holds no media permission and sees no
//!    item using it.
//! 10. A menu link (kind 7) is decided by the menu link rule alone (BG15
//!     part 18), but the view of an enabled link the viewer may follow.
//! 11. A tile item (kind 6) is decided by the tile rule alone (BG15 part
//!     13): every grant that opens content, every plugin grant, group
//!     standing and authorship together open no tile item to a viewer who is
//!     not the administrator and holds neither `administer site tiles` nor
//!     `administer site`.
//!
//! 13. A profile (kind 4) is decided by the profile rule alone (BG11 part 14):
//!     by whose it is, by `administer users` and, of an active account, by
//!     `access user profiles`.
//!
//! Properties 8 to 11 say the same of a comment, a menu link and a
//! translation, each at its test.
//!
//! Written before any fix to the SQL predicates, and not edited by the steps
//! that make them agree.

use proptest::prelude::*;
use trovato_kernel::access::{
    AccessFacts, AccessStep, GroupAccessFacts, GroupRoleFacts, GroupStanding, GroupTypeFacts,
    ItemFacts, Membership, OriginalFacts, PluginVerdict, StageFacts, StageVisibilityFact, Standing,
    ViewerFacts, decide_item_access,
};
use trovato_kernel::content::kind::{
    COMMENT_CODE, CONTENT_CODE, MEDIA_CODE, MENU_LINK_CODE, PROFILE_CODE, TAG_CODE, TILE_CODE,
    TRANSLATION_CODE,
};
use trovato_kernel::group::RoleScope;
use uuid::Uuid;

const ME: Uuid = Uuid::from_u128(7);
const OTHER: Uuid = Uuid::from_u128(9);

const TYPES: [&str; 2] = ["page", "article"];

/// The site permissions the rule reads, for both item types.
const SITE_PERMISSIONS: [&str; 14] = [
    "access content",
    "view any content",
    "view own content",
    "view own unpublished content",
    "view any page",
    "view own page",
    "view article content",
    "update any content",
    "update own content",
    "update own article",
    "delete any page",
    "bypass group access",
    "use stages",
    "administer site",
];

const GROUP_PERMISSIONS: [&str; 7] = [
    "view content",
    "view unpublished content",
    "view own unpublished content",
    "view group",
    "view unpublished group",
    "update any content",
    "update group",
];

fn subset(pool: &'static [&'static str]) -> impl Strategy<Value = Vec<String>> {
    proptest::sample::subsequence(pool.to_vec(), 0..=pool.len())
        .prop_map(|v| v.into_iter().map(str::to_string).collect())
}

fn viewer() -> impl Strategy<Value = ViewerFacts> {
    (
        prop_oneof![Just(ME), Just(OTHER), Just(Uuid::nil())],
        any::<bool>(),
        prop::bool::weighted(0.05),
        prop::bool::weighted(0.03),
        subset(&SITE_PERMISSIONS),
        subset(&["editor", "authenticated", "anonymous"]),
    )
        .prop_map(
            |(id, authenticated, admin, background, permissions, site_roles)| ViewerFacts {
                id,
                authenticated,
                admin,
                background,
                permissions,
                site_roles,
            },
        )
}

fn item() -> impl Strategy<Value = ItemFacts> {
    (
        prop::sample::select(TYPES.to_vec()),
        prop_oneof![Just(ME), Just(OTHER), Just(Uuid::nil())],
        any::<bool>(),
    )
        .prop_map(|(t, author_id, published)| ItemFacts {
            id: Uuid::from_u128(1),
            item_type: t.to_string(),
            author_id,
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
        })
}

fn stage() -> impl Strategy<Value = StageFacts> {
    prop_oneof![
        1 => Just(StageFacts::Missing),
        1 => Just(StageFacts::OfAnotherSite),
        4 => prop_oneof![
            Just(StageVisibilityFact::Public),
            Just(StageVisibilityFact::Accessible),
            Just(StageVisibilityFact::Internal),
        ]
        .prop_map(|visibility| StageFacts::Found {
            machine_name: "s".to_string(),
            visibility,
        }),
    ]
}

fn role() -> impl Strategy<Value = GroupRoleFacts> {
    (
        prop_oneof![
            Just("a".to_string()),
            Just("b".to_string()),
            Just("c".to_string())
        ],
        prop_oneof![
            Just(RoleScope::Outsider),
            Just(RoleScope::Insider),
            Just(RoleScope::Individual)
        ],
        subset(&["editor", "authenticated", "anonymous"]),
        prop::bool::weighted(0.1),
        subset(&GROUP_PERMISSIONS),
    )
        .prop_map(
            |(name, scope, site_roles, admin, permissions)| GroupRoleFacts {
                name,
                scope,
                site_roles,
                admin,
                permissions,
            },
        )
}

fn group_type() -> impl Strategy<Value = GroupTypeFacts> {
    (
        any::<bool>(),
        subset(&["view", "update", "delete"]),
        prop::collection::vec(role(), 0..4),
    )
        .prop_map(|(private, governs, roles)| GroupTypeFacts {
            machine_name: if private { "team" } else { "club" }.to_string(),
            private,
            governs,
            roles,
        })
}

fn standing() -> impl Strategy<Value = Standing> {
    (
        prop_oneof![
            Just(Membership::NotMember),
            Just(Membership::Pending),
            Just(Membership::Invited),
            Just(Membership::Active)
        ],
        subset(&["a", "b", "c"]),
    )
        .prop_map(|(membership, roles)| Standing { membership, roles })
}

fn groups() -> impl Strategy<Value = GroupAccessFacts> {
    prop_oneof![
        1 => Just(GroupAccessFacts::Unreadable),
        2 => Just(GroupAccessFacts::none()),
        3 => (
            prop::option::weighted(0.3, group_type()),
            standing(),
            any::<bool>(),
            prop::collection::vec((group_type(), standing()), 0..3),
        )
            .prop_map(|(own_type, own_standing, listed_as_content, gs)| {
                GroupAccessFacts::Read {
                    own_type,
                    own_standing,
                    listed_as_content,
                    groups: gs
                        .into_iter()
                        .map(|(group_type, standing)| GroupStanding {
                            group_type,
                            standing,
                        })
                        .collect(),
                }
            }),
    ]
}

fn plugins() -> impl Strategy<Value = Vec<PluginVerdict>> {
    prop::collection::vec(
        prop_oneof![
            Just(PluginVerdict::Grant),
            Just(PluginVerdict::GrantUnpublished),
            Just(PluginVerdict::Deny),
            Just(PluginVerdict::Neutral)
        ],
        0..3,
    )
}

fn operation() -> impl Strategy<Value = String> {
    prop_oneof![
        6 => Just("view".to_string()),
        1 => Just("update".to_string()),
        1 => Just("edit".to_string()),
        1 => Just("delete".to_string()),
        1 => Just("create".to_string()),
    ]
}

fn facts() -> impl Strategy<Value = AccessFacts> {
    (operation(), viewer(), item(), stage(), groups(), plugins()).prop_map(
        |(operation, viewer, item, stage, groups, plugins)| AccessFacts {
            operation,
            viewer,
            item,
            stage,
            groups,
            plugins,
        },
    )
}

fn has(f: &AccessFacts, permission: &str) -> bool {
    f.viewer.permissions.iter().any(|p| p == permission)
}

fn bypasses_everything(f: &AccessFacts) -> bool {
    f.viewer.admin || f.viewer.background
}

fn is_internal(f: &AccessFacts) -> bool {
    matches!(
        f.stage,
        StageFacts::Found {
            visibility: StageVisibilityFact::Internal,
            ..
        }
    )
}

/// Whether the viewer holds a permission for any author's items of this
/// type, for viewing.
fn holds_view_any(f: &AccessFacts) -> bool {
    let t = &f.item.item_type;
    has(f, "view any content")
        || has(f, &format!("view any {t}"))
        || has(f, &format!("view {t} content"))
}

/// Whether the viewer is the item's author and holds an own permission for
/// viewing it.
fn author_with_own(f: &AccessFacts) -> bool {
    let t = &f.item.item_type;
    f.viewer.id == f.item.author_id
        && (has(f, "view own content")
            || has(f, &format!("view own {t}"))
            || (f.viewer.authenticated && has(f, "view own unpublished content")))
}

/// Whether some group the item is in (or the item, as a group) is of a
/// private type governing view.
fn in_private_governing_group(f: &AccessFacts) -> bool {
    match &f.groups {
        GroupAccessFacts::Unreadable => false,
        GroupAccessFacts::Read {
            own_type, groups, ..
        } => {
            own_type
                .as_ref()
                .is_some_and(|t| t.private && t.governs.iter().any(|g| g == "view"))
                || groups.iter().any(|g| {
                    g.group_type.private && g.group_type.governs.iter().any(|o| o == "view")
                })
        }
    }
}

/// The kinds the Kind step decides by a rule of their own, or passes on.
const KINDS_WITH_A_RULE: [i16; 8] = [
    CONTENT_CODE,
    COMMENT_CODE,
    TAG_CODE,
    MEDIA_CODE,
    MENU_LINK_CODE,
    TILE_CODE,
    TRANSLATION_CODE,
    PROFILE_CODE,
];

/// A kind the Kind step has no rule for. Three draws in four are from the small
/// codes, where the registry's next kinds are, so that a kind that gains a rule
/// and is missing from [`KINDS_WITH_A_RULE`] fails at once and not one run in
/// hundreds.
fn kind_without_a_rule() -> impl Strategy<Value = i16> {
    prop_oneof![3 => 0_i16..=31, 1 => any::<i16>()]
        .prop_filter("a kind with a rule of its own", |kind| {
            !KINDS_WITH_A_RULE.contains(kind)
        })
}

proptest! {
    /// 1. The anonymous visitor never sees an Internal stage item.
    #[test]
    fn anonymous_never_sees_an_internal_stage_item(mut f in facts()) {
        f.operation = "view".to_string();
        f.viewer.authenticated = false;
        f.viewer.admin = false;
        f.viewer.background = false;
        f.stage = StageFacts::Found {
            machine_name: "draft".to_string(),
            visibility: StageVisibilityFact::Internal,
        };
        let d = decide_item_access(&f);
        prop_assert!(!d.allowed, "{f:?} -> {d:?}");
        prop_assert_eq!(d.step, AccessStep::InternalStageAnonymous);
    }

    /// 2. Who sees an unpublished item.
    #[test]
    fn an_unpublished_item_is_seen_only_by_the_documented_viewers(mut f in facts()) {
        f.operation = "view".to_string();
        f.item.published = false;
        let d = decide_item_access(&f);
        if d.allowed {
            let by_role = bypasses_everything(&f) || holds_view_any(&f) || author_with_own(&f);
            let by_other_route = matches!(d.step, AccessStep::PluginGrant | AccessStep::GroupAllow);
            prop_assert!(by_role || by_other_route, "{f:?} -> {d:?}");
        }
        // A plain Grant does not reach an unpublished item (B411): turning
        // every one into Neutral changes nothing.
        let mut neutral = f.clone();
        for p in &mut neutral.plugins {
            if *p == PluginVerdict::Grant {
                *p = PluginVerdict::Neutral;
            }
        }
        prop_assert_eq!(d, decide_item_access(&neutral), "{:?}", f);
        // With no plugin granting and no group facts, only the roles remain.
        f.plugins
            .retain(|p| !matches!(p, PluginVerdict::Grant | PluginVerdict::GrantUnpublished));
        f.groups = GroupAccessFacts::none();
        let d = decide_item_access(&f);
        if d.allowed {
            prop_assert!(
                bypasses_everything(&f) || holds_view_any(&f) || author_with_own(&f),
                "{f:?} -> {d:?}"
            );
        }
        // The published fast path never opens an unpublished item.
        prop_assert_ne!(d.step, AccessStep::PublishedFastPath);
    }

    /// 3. A plugin Deny wins over role grants, except where a step before
    ///    the plugins decides: the bypass, groups, the published fast path.
    #[test]
    fn a_plugin_deny_wins_except_on_the_documented_fast_path(mut f in facts()) {
        f.plugins.push(PluginVerdict::Deny);
        let d = decide_item_access(&f);
        if d.allowed {
            prop_assert!(
                matches!(d.step, AccessStep::Bypass | AccessStep::GroupAllow | AccessStep::PublishedFastPath),
                "{f:?} -> {d:?}"
            );
        }
        if d.step == AccessStep::PublishedFastPath {
            prop_assert!(
                f.operation == "view" && f.item.published && !is_internal(&f) && has(&f, "access content")
            );
        }
    }

    /// 4. A private group shuts out outsiders and pending or invited members.
    #[test]
    fn a_private_group_shuts_out_outsiders(
        mut f in facts(),
        group in group_type(),
        membership in prop_oneof![
            Just(Membership::NotMember),
            Just(Membership::Pending),
            Just(Membership::Invited)
        ],
        roles in subset(&["a", "b", "c"]),
        as_group in any::<bool>(),
        nested in any::<bool>(),
        own in group_type(),
    ) {
        f.operation = "view".to_string();
        f.viewer.admin = false;
        f.viewer.background = false;
        f.viewer.permissions.retain(|p| p != "bypass group access");
        let mut group = group;
        group.private = true;
        if !group.governs.iter().any(|g| g == "view") {
            group.governs.push("view".to_string());
        }
        let standing = Standing { membership, roles };
        f.groups = if as_group && nested {
            // A group item listed in the private group, the viewer no
            // active member of either (B480).
            GroupAccessFacts::Read {
                own_type: Some(own),
                own_standing: Standing { membership, roles: Vec::new() },
                listed_as_content: true,
                groups: vec![GroupStanding {
                    group_type: group,
                    standing,
                }],
            }
        } else if as_group {
            GroupAccessFacts::Read {
                own_type: Some(group),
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
                    group_type: group,
                    standing,
                }],
            }
        };
        prop_assert!(in_private_governing_group(&f));
        let d = decide_item_access(&f);
        prop_assert!(!d.allowed, "{f:?} -> {d:?}");
    }

    /// 5. Plugins are read only when no step before them decides.
    #[test]
    fn steps_before_the_plugins_never_read_them(f in facts(), other in plugins()) {
        let d = decide_item_access(&f);
        let mut g = f.clone();
        g.plugins = other;
        let e = decide_item_access(&g);
        if !matches!(d.step, AccessStep::PluginDeny | AccessStep::PluginGrant | AccessStep::RoleAny
            | AccessStep::RoleOwn | AccessStep::RoleOwnUnpublished | AccessStep::NoGrant)
        {
            prop_assert_eq!(d, e);
        }
    }

    /// 6. Every kind but content, comment, tag, media, menu link, tile,
    ///    translation and profile is denied at the Kind step, unless the administrator
    ///    asks. The background principal is no exception.
    #[test]
    fn every_kind_but_content_is_denied_at_the_kind_step(
        mut f in facts(),
        kind in kind_without_a_rule(),
        every_grant in any::<bool>(),
    ) {
        f.item.kind = kind;
        f.viewer.admin = false;
        if every_grant {
            // Every grant that opens content, for every operation.
            for op in ["view", "update", "edit", "delete", "create"] {
                for p in [
                    format!("{op} any content"),
                    format!("{op} any {}", f.item.item_type),
                    format!("{op} {} content", f.item.item_type),
                    format!("{op} own content"),
                    format!("{op} own {}", f.item.item_type),
                ] {
                    f.viewer.permissions.push(p);
                }
            }
            f.viewer.permissions.push("access content".to_string());
            f.viewer.permissions.push("view own unpublished content".to_string());
            f.viewer.permissions.push("bypass group access".to_string());
            f.plugins.push(PluginVerdict::GrantUnpublished);
        }
        let d = decide_item_access(&f);
        prop_assert!(!d.allowed, "{f:?} -> {d:?}");
        prop_assert_eq!(d.step, AccessStep::KindDeny);
        // The administrator is still allowed, by the bypass.
        f.viewer.admin = true;
        let d = decide_item_access(&f);
        prop_assert!(d.allowed);
        prop_assert_eq!(d.step, AccessStep::Bypass);
    }

    /// 7. A media item is decided by the media rule alone: every content
    ///    grant, plugin grant and group standing together open nothing to a
    ///    viewer who is not its author, holds no media permission and sees no
    ///    item using it.
    #[test]
    fn no_content_grant_reaches_a_media_item(mut f in facts(), op in prop::sample::select(vec!["view", "update", "edit", "delete", "create"])) {
        f.item.kind = 5;
        f.item.used_by_viewable = false;
        f.viewer.admin = false;
        f.operation = op.to_string();
        if f.viewer.is_author(f.item.author_id) {
            f.item.author_id = Uuid::from_u128(0xdead);
        }
        for op in ["view", "update", "edit", "delete", "create"] {
            for p in [
                format!("{op} any content"),
                format!("{op} any {}", f.item.item_type),
                format!("{op} {} content", f.item.item_type),
                format!("{op} own content"),
                format!("{op} own {}", f.item.item_type),
            ] {
                f.viewer.permissions.push(p);
            }
        }
        f.viewer.permissions.push("access content".to_string());
        f.viewer.permissions.push("view own unpublished content".to_string());
        f.viewer.permissions.push("bypass group access".to_string());
        f.plugins.push(PluginVerdict::GrantUnpublished);
        let d = decide_item_access(&f);
        prop_assert!(!d.allowed, "{f:?} -> {d:?}");
        prop_assert_eq!(d.step, AccessStep::MediaDeny);
    }

    /// 8. A comment is decided by the comment rule alone: every content grant
    ///    and group standing together open nothing to a viewer who is not its
    ///    author, holds no comment permission and whom no plugin grants, but the
    ///    view of a published comment on an item they may view.
    #[test]
    fn no_content_grant_reaches_a_comment(
        mut f in facts(),
        op in prop::sample::select(vec!["view", "update", "edit", "delete", "create"]),
        host_viewable in any::<bool>(),
    ) {
        f.item.kind = 1;
        f.item.host_viewable = host_viewable;
        f.viewer.admin = false;
        f.operation = op.to_string();
        if f.viewer.is_author(f.item.author_id) {
            f.item.author_id = Uuid::from_u128(0xdead);
        }
        for op in ["view", "update", "edit", "delete", "create"] {
            for p in [
                format!("{op} any content"),
                format!("{op} any {}", f.item.item_type),
                format!("{op} {} content", f.item.item_type),
                format!("{op} own content"),
                format!("{op} own {}", f.item.item_type),
            ] {
                f.viewer.permissions.push(p);
            }
        }
        f.viewer.permissions.push("access content".to_string());
        f.viewer.permissions.push("view own unpublished content".to_string());
        f.viewer.permissions.push("bypass group access".to_string());
        f.plugins.retain(|v| *v != PluginVerdict::Grant);
        f.plugins.push(PluginVerdict::GrantUnpublished);
        let d = decide_item_access(&f);
        if d.allowed {
            prop_assert_eq!(d.step, AccessStep::CommentPublished);
            prop_assert!(op == "view" && host_viewable && f.item.published, "{f:?} -> {d:?}");
        } else {
            prop_assert!(
                matches!(d.step, AccessStep::CommentDeny | AccessStep::CommentPluginDeny),
                "{f:?} -> {d:?}"
            );
        }
    }

    /// 9. A comment is hidden with the item it is on, from everybody but the
    ///    administrator, whatever they hold and whatever a plugin answers; and
    ///    a plugin's Deny denies every operation on it but the view.
    #[test]
    fn a_comment_is_hidden_with_its_host_and_closed_by_a_plugin_deny(
        mut f in facts(),
        op in prop::sample::select(vec!["update", "edit", "delete", "create", "publish"]),
    ) {
        f.item.kind = 1;
        f.viewer.admin = false;
        for p in [
            "administer comments",
            "post comments",
            "edit own comments",
            "delete own comments",
            "edit any comment",
            "delete any comment",
        ] {
            f.viewer.permissions.push(p.to_string());
        }
        f.operation = "view".to_string();
        f.item.host_viewable = false;
        let d = decide_item_access(&f);
        prop_assert!(!d.allowed, "{f:?} -> {d:?}");
        prop_assert_eq!(d.step, AccessStep::CommentDeny);

        f.operation = op.to_string();
        f.item.host_viewable = true;
        f.plugins.push(PluginVerdict::Deny);
        let d = decide_item_access(&f);
        prop_assert!(!d.allowed, "{f:?} -> {d:?}");
    }

    /// 10. A tag is decided by the tag rule alone (BG11 part 12): every
    ///     content grant, `tap_item_access` grant and group standing together
    ///     open nothing to a viewer who holds no category permission, not the
    ///     owner's and has no owner grant, but the view of a published tag of a
    ///     site wide category, which anyone sees.
    #[test]
    fn no_content_grant_reaches_a_tag(
        mut f in facts(),
        op in prop::sample::select(vec!["view", "update", "edit", "delete", "create", "publish"]),
        owned in any::<bool>(),
    ) {
        f.item.kind = 2;
        f.item.tag_owned = owned;
        f.item.owner_permission = false;
        f.viewer.admin = false;
        f.operation = op.to_string();
        for op in ["view", "update", "edit", "delete", "create"] {
            for p in [
                format!("{op} any content"),
                format!("{op} any {}", f.item.item_type),
                format!("{op} {} content", f.item.item_type),
                format!("{op} own content"),
                format!("{op} own {}", f.item.item_type),
            ] {
                f.viewer.permissions.push(p);
            }
        }
        f.viewer.permissions.push("access content".to_string());
        f.viewer.permissions.push("bypass group access".to_string());
        f.plugins.retain(|v| *v != PluginVerdict::Grant);
        f.plugins.push(PluginVerdict::GrantUnpublished);
        let d = decide_item_access(&f);
        if d.allowed {
            prop_assert_eq!(d.step, AccessStep::TagSiteWide);
            prop_assert!(op == "view" && !owned && f.item.published, "{f:?} -> {d:?}");
        } else {
            prop_assert!(
                matches!(d.step, AccessStep::TagDeny | AccessStep::TagOwnerDeny),
                "{f:?} -> {d:?}"
            );
        }
    }

    /// 11. The owner plugin's Deny closes every write of an owned tag to a
    ///     viewer without `administer categories`, the owner's permission
    ///     and the term permissions included; and nobody who is not signed in
    ///     writes one, whatever the owner grants.
    #[test]
    fn an_owner_deny_and_the_anonymous_visitor_write_no_owned_tag(
        mut f in facts(),
        op in prop::sample::select(vec!["update", "edit", "delete", "create"]),
    ) {
        f.item.kind = 2;
        f.item.tag_owned = true;
        f.item.owner_permission = true;
        f.viewer.admin = false;
        f.operation = op.to_string();
        f.viewer.permissions.retain(|p| p != "administer categories");
        for p in ["create category terms", "edit category terms", "delete category terms"] {
            f.viewer.permissions.push(p.to_string());
        }
        f.plugins.push(PluginVerdict::Deny);
        let d = decide_item_access(&f);
        prop_assert!(!d.allowed, "{f:?} -> {d:?}");

        f.plugins = vec![PluginVerdict::Grant];
        f.viewer.authenticated = false;
        let d = decide_item_access(&f);
        prop_assert!(!d.allowed, "{f:?} -> {d:?}");
    }

    /// 12. A menu link is decided by the menu link rule alone: every content
    ///     grant, plugin grant and group standing together open nothing to a
    ///     viewer without the permission it names, its author among them, but
    ///     the view of an enabled link they may follow.
    #[test]
    fn no_content_grant_reaches_a_menu_link(
        mut f in facts(),
        op in prop::sample::select(vec!["view", "update", "edit", "delete", "create"]),
        target_viewable in any::<bool>(),
        here in any::<bool>(),
    ) {
        f.item.kind = 7;
        f.item.target_viewable = target_viewable;
        f.item.menu_permission = here.then(|| "administer site menus".to_string());
        f.viewer.admin = false;
        f.operation = op.to_string();
        for op in ["view", "update", "edit", "delete", "create"] {
            for p in [
                format!("{op} any content"),
                format!("{op} any {}", f.item.item_type),
                format!("{op} {} content", f.item.item_type),
                format!("{op} own content"),
                format!("{op} own {}", f.item.item_type),
            ] {
                f.viewer.permissions.push(p);
            }
        }
        for p in ["access content", "view own unpublished content", "bypass group access",
                  "administer content", "administer menus"] {
            f.viewer.permissions.push(p.to_string());
        }
        f.plugins.push(PluginVerdict::GrantUnpublished);
        let d = decide_item_access(&f);
        if d.allowed {
            prop_assert_eq!(d.step, AccessStep::LinkFollow);
            prop_assert!(
                op == "view" && here && target_viewable && f.item.published
                    && f.stage.machine_name() == Some("live"),
                "{f:?} -> {d:?}"
            );
        } else {
            prop_assert_eq!(d.step, AccessStep::LinkDeny);
        }
    }

    /// 11. A translation follows its original alone: with every content grant,
    ///     every plugin grant and group standing, and as its author, a viewer
    ///     does to it only what they may do to the original. `translate content`
    ///     opens a view and the writes, of content they may view.
    #[test]
    fn a_translation_follows_its_original_alone(
        mut f in facts(),
        op in prop::sample::select(vec!["view", "update", "edit", "delete", "create", "publish"]),
        original in prop::option::weighted(0.9, any::<[bool; 4]>()),
        translator in any::<bool>(),
    ) {
        f.item.kind = TRANSLATION_CODE;
        f.item.original = original.map(|[content, viewable, editable, deletable]| {
            OriginalFacts { content, viewable, editable, deletable }
        });
        f.viewer.admin = false;
        f.operation = op.to_string();
        for op in ["view", "update", "edit", "delete", "create"] {
            for p in [
                format!("{op} any content"),
                format!("{op} any {}", f.item.item_type),
                format!("{op} {} content", f.item.item_type),
                format!("{op} own content"),
                format!("{op} own {}", f.item.item_type),
            ] {
                f.viewer.permissions.push(p);
            }
        }
        for p in ["access content", "view own unpublished content", "bypass group access",
                  "administer content", "administer comments", "administer media"] {
            f.viewer.permissions.push(p.to_string());
        }
        if translator {
            f.viewer.permissions.push("translate content".to_string());
        }
        f.plugins.push(PluginVerdict::GrantUnpublished);
        let d = decide_item_access(&f);
        let closed = f.stage.is_missing()
            || (is_internal(&f) && !f.viewer.authenticated);
        let expected = match f.item.original {
            Some(o) if !closed => {
                let translates = o.editable || (o.content && o.viewable && translator);
                match op {
                    "view" => (f.item.published && o.viewable) || translates,
                    "create" | "edit" | "update" => translates,
                    "delete" => o.deletable,
                    _ => false,
                }
            }
            _ => false,
        };
        prop_assert_eq!(d.allowed, expected, "{:?} -> {:?}", f, d);
        prop_assert_eq!(d.allowed, d.step != AccessStep::TranslationDeny);
        // Nor does being its author, a group or a plugin's answer change it.
        f.item.author_id = f.viewer.id;
        f.groups = GroupAccessFacts::none();
        f.plugins = vec![PluginVerdict::Deny];
        prop_assert_eq!(d, decide_item_access(&f));
    }

    /// 13. A profile is decided by the profile rule alone: every content grant,
    ///     plugin grant and group standing together open nothing to a viewer who
    ///     is not the person it is of, administers no accounts and, of an active
    ///     account, reads no profiles; and nobody creates one.
    #[test]
    fn a_profile_is_decided_by_the_profile_rule_alone(
        mut f in facts(),
        op in prop::sample::select(vec!["view", "update", "edit", "delete", "create", "publish"]),
        [own, active, reads, administers] in any::<[bool; 4]>(),
    ) {
        f.item.kind = PROFILE_CODE;
        f.item.account_active = active;
        f.item.author_id = if own { f.viewer.id } else { Uuid::from_u128(0xF0E) };
        f.viewer.admin = false;
        f.operation = op.to_string();
        f.viewer.permissions.retain(|p| p != "access user profiles" && p != "administer users");
        for op in ["view", "update", "edit", "delete", "create"] {
            for p in [
                format!("{op} any content"),
                format!("{op} any {}", f.item.item_type),
                format!("{op} {} content", f.item.item_type),
                format!("{op} own content"),
                format!("{op} own {}", f.item.item_type),
            ] {
                f.viewer.permissions.push(p);
            }
        }
        for p in ["access content", "view own unpublished content", "bypass group access",
                  "administer content", "administer comments", "administer media"] {
            f.viewer.permissions.push(p.to_string());
        }
        for (held, p) in [(reads, "access user profiles"), (administers, "administer users")] {
            if held {
                f.viewer.permissions.push(p.to_string());
            }
        }
        f.plugins.push(PluginVerdict::GrantUnpublished);
        let d = decide_item_access(&f);
        let closed = f.stage.is_missing()
            || (is_internal(&f) && !f.viewer.authenticated);
        let person = own && f.viewer.authenticated && !f.viewer.background;
        let expected = !closed
            && match op {
                "view" => person || administers || (active && reads),
                "update" | "edit" | "delete" => person || administers,
                _ => false,
            };
        prop_assert_eq!(d.allowed, expected, "{:?} -> {:?}", f, d);
        prop_assert_eq!(d.allowed, d.step != AccessStep::ProfileDeny);
        // Nor does its status, a group or a plugin's answer change it.
        f.item.published = !f.item.published;
        f.groups = GroupAccessFacts::none();
        f.plugins = vec![PluginVerdict::Deny];
        prop_assert_eq!(d, decide_item_access(&f));
    }

    /// 12. A tile item is decided by the tile rule alone: every content
    ///    grant, plugin grant, group standing and authorship together open
    ///    nothing to a viewer who holds neither `administer site tiles` nor
    ///    `administer site`; the one of those the facts name as opening the tile
    ///    screens here opens it on a stage they may see, and the other does not.
    #[test]
    fn no_content_grant_reaches_a_tile_item(mut f in facts(), op in prop::sample::select(vec!["view", "update", "edit", "delete", "create"])) {
        f.item.kind = 6;
        f.viewer.admin = false;
        f.operation = op.to_string();
        f.viewer.permissions.retain(|p| p != "administer site tiles" && p != "administer site");
        for op in ["view", "update", "edit", "delete", "create"] {
            for p in [
                format!("{op} any content"),
                format!("{op} any {}", f.item.item_type),
                format!("{op} {} content", f.item.item_type),
                format!("{op} own content"),
                format!("{op} own {}", f.item.item_type),
            ] {
                f.viewer.permissions.push(p);
            }
        }
        f.viewer.permissions.push("access content".to_string());
        f.viewer.permissions.push("bypass group access".to_string());
        f.viewer.permissions.push("administer content".to_string());
        f.plugins.push(PluginVerdict::GrantUnpublished);
        f.plugins.push(PluginVerdict::Grant);
        let d = decide_item_access(&f);
        prop_assert!(!d.allowed, "{f:?} -> {d:?}");
        prop_assert_eq!(d.step, AccessStep::TileDeny);

        f.viewer.permissions.push("administer site tiles".to_string());
        f.stage = StageFacts::Found {
            machine_name: "live".to_string(),
            visibility: StageVisibilityFact::Public,
        };
        // Where `administer site` opens the tile screens, the other does not.
        f.item.tile_permission = Some("administer site".to_string());
        let d = decide_item_access(&f);
        prop_assert!(!d.allowed, "{f:?} -> {d:?}");
        f.item.tile_permission = Some("administer site tiles".to_string());
        let d = decide_item_access(&f);
        prop_assert!(d.allowed, "{f:?} -> {d:?}");
        prop_assert_eq!(d.step, AccessStep::TileAdminister);
    }

    /// The rule is total and deterministic: the same facts, the same answer.
    #[test]
    fn the_rule_is_deterministic(f in facts()) {
        prop_assert_eq!(decide_item_access(&f), decide_item_access(&f.clone()));
    }
}
