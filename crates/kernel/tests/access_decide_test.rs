#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The pure item access rule (B401): hand written cases and the JSON shape
//! of its facts.
//!
//! `tests/fixtures/access_cases.json` holds 140 cases (two added by B411, five
//! by the Kind step, fifteen by the media rule, twenty by the comment rule,
//! fifteen by the tag rule, fourteen by the menu link rule, nine by the tile
//! rule, ten by the translation rule, twelve by the profile rule, eleven by the
//! stages of each site),
//! each a set of [`AccessFacts`] and the [`AccessDecision`] the rule must
//! give, with a line saying why. A later model of the rule in a proof
//! assistant reads the same file, so the facts' JSON is part of the
//! contract: every fact round trips through JSON unchanged.
//!
//! Written before any fix to the SQL predicates, and not edited by the steps
//! that make them agree.

use serde::Deserialize;
use trovato_kernel::access::{
    AccessDecision, AccessFacts, AccessStep, GroupAccessFacts, GroupRoleFacts, GroupStanding,
    GroupTypeFacts, ItemFacts, Membership, OriginalFacts, PluginVerdict, StageFacts,
    StageVisibilityFact, Standing, ViewerFacts, decide_item_access,
};
use trovato_kernel::group::RoleScope;
use uuid::Uuid;

#[derive(Debug, Deserialize)]
struct Case {
    name: String,
    why: String,
    facts: AccessFacts,
    expected: AccessDecision,
}

fn cases() -> (serde_json::Value, Vec<Case>) {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/access_cases.json"
    );
    let text = std::fs::read_to_string(path).expect("read the access cases");
    let raw: serde_json::Value = serde_json::from_str(&text).expect("the cases are JSON");
    let cases: Vec<Case> = serde_json::from_value(raw.clone()).expect("the cases parse");
    (raw, cases)
}

#[test]
fn every_hand_written_case_gets_its_expected_answer() {
    let (_, cases) = cases();
    assert_eq!(cases.len(), 140, "the fixture holds 140 cases");
    let mut names = std::collections::BTreeSet::new();
    let mut wrong = Vec::new();
    for case in &cases {
        assert!(
            names.insert(case.name.clone()),
            "case {} is listed twice",
            case.name
        );
        assert!(!case.why.is_empty(), "case {} says why", case.name);
        let got = decide_item_access(&case.facts);
        if got != case.expected {
            wrong.push(format!(
                "{}: expected {:?}, got {:?} ({})",
                case.name, case.expected, got, case.why
            ));
        }
    }
    assert!(
        wrong.is_empty(),
        "cases decided wrongly:\n{}",
        wrong.join("\n")
    );
}

#[test]
fn the_cases_reach_every_step_but_none() {
    let (_, cases) = cases();
    let reached: std::collections::BTreeSet<String> = cases
        .iter()
        .map(|c| format!("{:?}", c.expected.step))
        .collect();
    for step in [
        AccessStep::Bypass,
        AccessStep::KindDeny,
        AccessStep::StageMissing,
        AccessStep::InternalStageAnonymous,
        AccessStep::GroupAllow,
        AccessStep::GroupDeny,
        AccessStep::PublishedFastPath,
        AccessStep::PluginDeny,
        AccessStep::PluginGrant,
        AccessStep::RoleAny,
        AccessStep::RoleOwn,
        AccessStep::RoleOwnUnpublished,
        AccessStep::NoGrant,
        AccessStep::MediaAdminister,
        AccessStep::MediaAny,
        AccessStep::MediaOwn,
        AccessStep::MediaUsedBy,
        AccessStep::MediaCreate,
        AccessStep::MediaDeny,
        AccessStep::CommentPublished,
        AccessStep::CommentOwn,
        AccessStep::CommentAdminister,
        AccessStep::CommentAny,
        AccessStep::CommentCreate,
        AccessStep::CommentPluginGrant,
        AccessStep::CommentPluginDeny,
        AccessStep::CommentDeny,
        AccessStep::LinkAdminister,
        AccessStep::LinkFollow,
        AccessStep::LinkDeny,
        AccessStep::TileAdminister,
        AccessStep::TileDeny,
        AccessStep::TranslationPublished,
        AccessStep::TranslationEdit,
        AccessStep::TranslationTranslate,
        AccessStep::TranslationDelete,
        AccessStep::TranslationDeny,
        AccessStep::ProfileOwn,
        AccessStep::ProfileAdminister,
        AccessStep::ProfileView,
        AccessStep::ProfileDeny,
    ] {
        assert!(
            reached.contains(&format!("{step:?}")),
            "no case is decided by {step:?}"
        );
    }
}

#[test]
fn every_case_round_trips_through_json_unchanged() {
    let (raw, cases) = cases();
    let raw_cases = raw.as_array().expect("an array");
    for (case, raw_case) in cases.iter().zip(raw_cases) {
        let value = serde_json::to_value(&case.facts).expect("facts serialize");
        assert_eq!(
            &value, &raw_case["facts"],
            "case {}: the facts serialize to the JSON they were read from",
            case.name
        );
        let back: AccessFacts = serde_json::from_value(value).expect("facts deserialize");
        assert_eq!(back, case.facts, "case {}: facts round trip", case.name);

        let decision = serde_json::to_value(case.expected).expect("decision serializes");
        assert_eq!(
            &decision, &raw_case["expected"],
            "case {}: decision JSON",
            case.name
        );
        let back: AccessDecision = serde_json::from_value(decision).expect("decision parses");
        assert_eq!(back, case.expected);
    }
}

/// Facts using every variant of every enum, so a renamed variant or field
/// shows up here even when no fixture case uses it.
#[test]
fn every_variant_round_trips_through_json() {
    let role = |scope| GroupRoleFacts {
        name: "r".to_string(),
        scope,
        site_roles: vec!["authenticated".to_string()],
        admin: false,
        permissions: vec!["view content".to_string()],
    };
    let group_type = GroupTypeFacts {
        machine_name: "team".to_string(),
        private: true,
        governs: vec!["view".to_string()],
        roles: vec![
            role(RoleScope::Outsider),
            role(RoleScope::Insider),
            role(RoleScope::Individual),
        ],
    };
    let standing = |membership| Standing {
        membership,
        roles: vec!["r".to_string()],
    };
    let mut all = Vec::new();
    for (stage, groups) in [
        (StageFacts::Missing, GroupAccessFacts::Unreadable),
        (StageFacts::OfAnotherSite, GroupAccessFacts::none()),
        (
            StageFacts::Found {
                machine_name: "draft".to_string(),
                visibility: StageVisibilityFact::Internal,
            },
            GroupAccessFacts::Read {
                own_type: Some(group_type.clone()),
                own_standing: standing(Membership::Invited),
                listed_as_content: false,
                groups: Vec::new(),
            },
        ),
        (
            StageFacts::Found {
                machine_name: "preview".to_string(),
                visibility: StageVisibilityFact::Accessible,
            },
            GroupAccessFacts::Read {
                own_type: None,
                own_standing: standing(Membership::NotMember),
                listed_as_content: true,
                groups: vec![
                    GroupStanding {
                        group_type: group_type.clone(),
                        standing: standing(Membership::Active),
                    },
                    GroupStanding {
                        group_type: group_type.clone(),
                        standing: standing(Membership::Pending),
                    },
                ],
            },
        ),
        (StageFacts::live(), GroupAccessFacts::none()),
    ] {
        all.push(AccessFacts {
            operation: "view".to_string(),
            viewer: ViewerFacts {
                id: Uuid::from_u128(7),
                authenticated: true,
                admin: false,
                background: false,
                permissions: vec!["access content".to_string()],
                site_roles: vec!["editor".to_string()],
            },
            item: ItemFacts {
                id: Uuid::from_u128(1),
                item_type: "page".to_string(),
                author_id: Uuid::from_u128(7),
                published: false,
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
            groups,
            plugins: vec![
                PluginVerdict::Grant,
                PluginVerdict::Deny,
                PluginVerdict::Neutral,
            ],
        });
    }
    for facts in all {
        let text = serde_json::to_string(&facts).expect("serialize");
        let back: AccessFacts = serde_json::from_str(&text).expect("deserialize");
        assert_eq!(back, facts);
        // The same facts decide the same way after the trip.
        assert_eq!(decide_item_access(&back), decide_item_access(&facts));
    }
}

/// Every fact is required: a fact file missing the stage does not parse
/// into some default.
#[test]
fn a_fact_left_out_does_not_parse() {
    let (raw, _) = cases();
    let mut facts = raw[0]["facts"].clone();
    facts.as_object_mut().unwrap().remove("stage");
    assert!(serde_json::from_value::<AccessFacts>(facts).is_err());
}

/// A fact file written before items had kinds still parses: an item without
/// `kind` is content (code 0), and is decided as it was.
#[test]
fn an_item_without_a_kind_is_content() {
    let (raw, cases) = cases();
    let mut facts = raw[0]["facts"].clone();
    facts["item"].as_object_mut().unwrap().remove("kind");
    let parsed: AccessFacts = serde_json::from_value(facts).expect("parses without kind");
    assert_eq!(parsed.item.kind, 0);
    assert_eq!(parsed, cases[0].facts);
}

/// Every kind but content, media, comment, tag, menu link, tile, translation
/// and profile is denied at the Kind step, whatever the viewer holds, unless
/// the administrator asks; content is decided as before. Media (kind 5),
/// comments (kind 1), tags (kind 2), menu links (kind 7), tiles (kind 6),
/// translations (kind 8) and profiles (kind 4) have their own rules, below.
#[test]
fn the_kind_step_closes_every_kind_without_a_rule() {
    let (_, cases) = cases();
    for case in &cases {
        for kind in [3_i16, 42] {
            let mut facts = case.facts.clone();
            facts.item.kind = kind;
            let got = decide_item_access(&facts);
            let expected = if facts.viewer.admin {
                AccessDecision {
                    allowed: true,
                    step: AccessStep::Bypass,
                }
            } else {
                AccessDecision {
                    allowed: false,
                    step: AccessStep::KindDeny,
                }
            };
            assert_eq!(got, expected, "{} as kind {kind}", case.name);
        }
    }
}

/// A tag item (kind 2) is decided by the tag rule alone (BG11 part 12): every
/// case's facts, as a tag of a site wide category and of an owned one, get
/// what today's category rule answers, read off the viewer's category
/// permissions, the owner's answer and the stage alone; no content grant,
/// group or `tap_item_access` answer reaches it.
#[test]
fn a_tag_item_is_decided_by_the_tag_rule_alone() {
    let (_, cases) = cases();
    for case in cases.iter().filter(|c| c.facts.item.kind != 2) {
        for owned in [false, true] {
            let mut facts = case.facts.clone();
            facts.item.kind = 2;
            facts.item.tag_owned = owned;
            let got = decide_item_access(&facts);
            let held = |p: &str| facts.viewer.permissions.iter().any(|h| h == p);
            let stage_closed = facts.stage.is_missing()
                || (matches!(
                    facts.stage,
                    StageFacts::Found {
                        visibility: StageVisibilityFact::Internal,
                        ..
                    }
                ) && !facts.viewer.authenticated);
            let administer = held("administer categories");
            let term = match facts.operation.as_str() {
                "create" => Some("create category terms"),
                "update" | "edit" => Some("edit category terms"),
                "delete" => Some("delete category terms"),
                _ => None,
            };
            let grant = facts.plugins.contains(&PluginVerdict::Grant);
            let deny = facts.plugins.contains(&PluginVerdict::Deny);
            let step = if facts.viewer.admin {
                AccessStep::Bypass
            } else if stage_closed {
                AccessStep::TagDeny
            } else if facts.operation == "view" {
                if !facts.item.published {
                    if administer {
                        AccessStep::TagAdminister
                    } else {
                        AccessStep::TagDeny
                    }
                } else if !owned {
                    AccessStep::TagSiteWide
                } else if administer {
                    AccessStep::TagAdminister
                } else if grant {
                    AccessStep::TagOwnerGrant
                } else {
                    AccessStep::TagDeny
                }
            } else if let Some(term) = term {
                if administer {
                    AccessStep::TagAdminister
                } else if !owned {
                    if held(term) {
                        AccessStep::TagTermPermission
                    } else {
                        AccessStep::TagDeny
                    }
                } else if !facts.viewer.authenticated {
                    AccessStep::TagDeny
                } else if deny {
                    AccessStep::TagOwnerDeny
                } else if grant {
                    AccessStep::TagOwnerGrant
                } else {
                    AccessStep::TagDeny
                }
            } else {
                AccessStep::TagDeny
            };
            let allowed = !matches!(step, AccessStep::TagDeny | AccessStep::TagOwnerDeny);
            assert_eq!(
                got,
                AccessDecision { allowed, step },
                "{} as a tag item, owned {owned}",
                case.name
            );
        }
    }
}

/// A media item (kind 5) is decided by the media rule alone: every case's
/// facts, as a media item nothing visible uses, with none of the media
/// permissions, are allowed only to the administrator and, to view, to the
/// signed in author; no content grant, group or plugin answer reaches it. The
/// stage step holds for it as for content.
#[test]
fn a_media_item_is_decided_by_the_media_rule_alone() {
    let (_, cases) = cases();
    for case in cases.iter().filter(|c| c.facts.item.kind != 5) {
        let mut facts = case.facts.clone();
        facts.item.kind = 5;
        facts.item.used_by_viewable = false;
        let got = decide_item_access(&facts);
        // The stage step holds for media as for content.
        let stage_closed = facts.stage.is_missing()
            || (matches!(
                facts.stage,
                StageFacts::Found {
                    visibility: StageVisibilityFact::Internal,
                    ..
                }
            ) && !facts.viewer.authenticated);
        let expected = if facts.viewer.admin {
            AccessDecision {
                allowed: true,
                step: AccessStep::Bypass,
            }
        } else if stage_closed {
            AccessDecision {
                allowed: false,
                step: AccessStep::MediaDeny,
            }
        } else if facts.operation == "view" && facts.viewer.is_author(facts.item.author_id) {
            AccessDecision {
                allowed: true,
                step: AccessStep::MediaOwn,
            }
        } else {
            AccessDecision {
                allowed: false,
                step: AccessStep::MediaDeny,
            }
        };
        assert_eq!(got, expected, "{} as a media item", case.name);
        // Used by an item the viewer may view, it is visible to them.
        facts.item.used_by_viewable = true;
        if facts.operation == "view" && !stage_closed {
            assert!(decide_item_access(&facts).allowed, "{} used", case.name);
        }
    }
}

/// A comment (kind 1) is decided by the comment rule alone. Every case's
/// facts are read as a comment, by a viewer with none of the comment
/// permissions. The administrator is allowed. Anybody else may view it only
/// when the item it is on is visible to them, and then once it is published or
/// as its signed in author; any other operation is open only to a plugin's
/// Grant that no Deny meets. No content grant or group reaches it, and the
/// stage step holds for it as for content.
#[test]
fn a_comment_is_decided_by_the_comment_rule_alone() {
    let (_, cases) = cases();
    for case in cases.iter().filter(|c| c.facts.item.kind != 1) {
        for (host_viewable, published) in
            [(false, false), (false, true), (true, false), (true, true)]
        {
            let mut facts = case.facts.clone();
            facts.item.kind = 1;
            facts.item.host_viewable = host_viewable;
            facts.item.published = published;
            let stage_closed = facts.stage.is_missing()
                || (matches!(
                    facts.stage,
                    StageFacts::Found {
                        visibility: StageVisibilityFact::Internal,
                        ..
                    }
                ) && !facts.viewer.authenticated);
            let author = facts.viewer.is_author(facts.item.author_id);
            let step = if facts.viewer.admin {
                AccessStep::Bypass
            } else if stage_closed {
                AccessStep::CommentDeny
            } else if facts.operation == "view" {
                match (host_viewable, published, author) {
                    (true, true, _) => AccessStep::CommentPublished,
                    (true, false, true) => AccessStep::CommentOwn,
                    _ => AccessStep::CommentDeny,
                }
            } else if facts.plugins.contains(&PluginVerdict::Deny) {
                AccessStep::CommentPluginDeny
            } else if facts.plugins.contains(&PluginVerdict::Grant) {
                AccessStep::CommentPluginGrant
            } else {
                AccessStep::CommentDeny
            };
            let allowed = !matches!(
                step,
                AccessStep::CommentDeny | AccessStep::CommentPluginDeny
            );
            assert_eq!(
                decide_item_access(&facts),
                AccessDecision { allowed, step },
                "{} as a comment, host_viewable {host_viewable}, published {published}",
                case.name
            );
        }
    }
}

/// A menu link (kind 7) is decided by the menu link rule alone. Every case's
/// facts are read as a link, by a viewer without the permission it names: the
/// administrator is allowed, and anybody else may only view it, when it is
/// enabled, on Live, and they may follow it. With the permission they may view and change
/// it. No content grant, group, authorship or plugin answer reaches it, the
/// stage step holds for it as for content, and a link that names no permission
/// is nobody's.
#[test]
fn a_menu_link_is_decided_by_the_menu_link_rule_alone() {
    let (_, cases) = cases();
    for case in cases.iter().filter(|c| c.facts.item.kind != 7) {
        for (published, target_viewable, permission) in [
            (true, true, Some("change these menus")),
            (true, false, Some("change these menus")),
            (false, true, Some("change these menus")),
            (true, true, None),
        ] {
            let mut facts = case.facts.clone();
            facts.item.kind = 7;
            facts.item.published = published;
            facts.item.target_viewable = target_viewable;
            facts.item.menu_permission = permission.map(str::to_string);
            let stage_closed = facts.stage.is_missing()
                || (matches!(
                    facts.stage,
                    StageFacts::Found {
                        visibility: StageVisibilityFact::Internal,
                        ..
                    }
                ) && !facts.viewer.authenticated);
            let known =
                ["view", "create", "edit", "update", "delete"].contains(&facts.operation.as_str());
            let step = |facts: &AccessFacts| {
                if facts.viewer.admin {
                    AccessStep::Bypass
                } else if stage_closed || !known || permission.is_none() {
                    AccessStep::LinkDeny
                } else if facts
                    .viewer
                    .permissions
                    .iter()
                    .any(|p| Some(p.as_str()) == permission)
                {
                    AccessStep::LinkAdminister
                } else if facts.operation == "view"
                    && published
                    && target_viewable
                    && facts.stage.machine_name() == Some("live")
                {
                    AccessStep::LinkFollow
                } else {
                    AccessStep::LinkDeny
                }
            };
            for holds in [false, true] {
                if holds {
                    facts
                        .viewer
                        .permissions
                        .push("change these menus".to_string());
                }
                let step = step(&facts);
                let allowed = step != AccessStep::LinkDeny;
                assert_eq!(
                    decide_item_access(&facts),
                    AccessDecision { allowed, step },
                    "{} as a menu link, published {published}, target {target_viewable}, \
                     permission {permission:?}, held {holds}",
                    case.name
                );
            }
        }
    }
}

/// A tile item (kind 6) is decided by the tile rule alone (BG15 part 13):
/// every case's facts, as a tile item, are allowed only to the administrator
/// and to a holder of the permission the facts name as the one that opens
/// the tile screens here (`administer site tiles` or `administer site`; none
/// for a tile of another site), for view, create, update and delete; no content grant, group, plugin answer or
/// authorship reaches it. The stage step holds for it as for content.
#[test]
fn a_tile_item_is_decided_by_the_tile_rule_alone() {
    let (_, cases) = cases();
    for case in cases.iter().filter(|c| c.facts.item.kind != 6) {
        for (here, extra) in [None, Some("administer site tiles"), Some("administer site")]
            .into_iter()
            .flat_map(|here| {
                [None, Some("administer site tiles"), Some("administer site")]
                    .map(move |extra| (here, extra))
            })
        {
            let mut facts = case.facts.clone();
            facts.item.kind = 6;
            facts.item.tile_permission = here.map(str::to_string);
            facts
                .viewer
                .permissions
                .retain(|p| p != "administer site tiles" && p != "administer site");
            if let Some(p) = extra {
                facts.viewer.permissions.push(p.to_string());
            }
            let got = decide_item_access(&facts);
            let stage_open = !facts.stage.is_missing()
                && !(matches!(
                    facts.stage,
                    StageFacts::Found {
                        visibility: StageVisibilityFact::Internal,
                        ..
                    }
                ) && !facts.viewer.authenticated);
            let operation = matches!(
                facts.operation.as_str(),
                "view" | "create" | "update" | "edit" | "delete"
            );
            let expected = if facts.viewer.admin {
                AccessDecision {
                    allowed: true,
                    step: AccessStep::Bypass,
                }
            } else if stage_open && operation && extra.is_some() && extra == here {
                AccessDecision {
                    allowed: true,
                    step: AccessStep::TileAdminister,
                }
            } else {
                AccessDecision {
                    allowed: false,
                    step: AccessStep::TileDeny,
                }
            };
            assert_eq!(
                got, expected,
                "{} as a tile with {extra:?} where {here:?} opens the tile screens",
                case.name
            );
        }
    }
}

/// A translation (kind 8) is decided by the translation rule alone. Every case's
/// facts are read as a translation, for each thing the viewer may do with the
/// original, by a viewer with and without `translate content`: the administrator
/// is allowed, and anybody else views, writes and deletes the translation as they
/// may view, translate and delete the original. No content grant, group,
/// authorship or plugin answer reaches it, and the stage step holds for it as for
/// content.
#[test]
fn a_translation_is_decided_by_the_translation_rule_alone() {
    let (_, cases) = cases();
    let mut allowed_by = std::collections::BTreeSet::new();
    for case in cases.iter().filter(|c| c.facts.item.kind != 8) {
        for bits in 0..64_u8 {
            let bit = |n: u8| bits & (1 << n) != 0;
            let original = OriginalFacts {
                content: bit(0),
                viewable: bit(1),
                editable: bit(2),
                deletable: bit(3),
            };
            let (published, translator) = (bit(4), bit(5));
            for operation in ["view", "create", "edit", "update", "delete", "publish"] {
                let mut facts = case.facts.clone();
                facts.operation = operation.to_string();
                facts.item.kind = 8;
                facts.item.published = published;
                facts.item.original = Some(original);
                if translator {
                    facts
                        .viewer
                        .permissions
                        .push("translate content".to_string());
                }
                let stage_closed = facts.stage.is_missing()
                    || (matches!(
                        facts.stage,
                        StageFacts::Found {
                            visibility: StageVisibilityFact::Internal,
                            ..
                        }
                    ) && !facts.viewer.authenticated);
                let writes = if original.editable {
                    AccessStep::TranslationEdit
                } else if original.content && original.viewable && translator {
                    AccessStep::TranslationTranslate
                } else {
                    AccessStep::TranslationDeny
                };
                let step = match operation {
                    _ if facts.viewer.admin => AccessStep::Bypass,
                    _ if stage_closed => AccessStep::TranslationDeny,
                    "view" if published && original.viewable => AccessStep::TranslationPublished,
                    "view" | "create" | "edit" | "update" => writes,
                    "delete" if original.deletable => AccessStep::TranslationDelete,
                    _ => AccessStep::TranslationDeny,
                };
                let allowed = step != AccessStep::TranslationDeny;
                assert_eq!(
                    decide_item_access(&facts),
                    AccessDecision { allowed, step },
                    "{} as a translation, {operation}, {original:?}, published {published}, \
                     translator {translator}",
                    case.name
                );
                allowed_by.insert(format!("{step:?}"));
                // An original that could not be read opens nothing.
                facts.item.original = None;
                let unread = decide_item_access(&facts);
                assert_eq!(unread.allowed, facts.viewer.admin, "{}", case.name);
            }
        }
    }
    assert_eq!(
        allowed_by.len(),
        6,
        "every answer was reached: {allowed_by:?}"
    );
}

/// A profile (kind 4) is decided by the profile rule alone (BG11 part 14). Every
/// case's facts are read as a profile, the viewer's own and somebody else's, of
/// an active and of a blocked account, by a viewer with and without each of the
/// rule's two permissions. No content grant, group, plugin answer or status
/// reaches it, and the stage step holds for it as for content.
#[test]
fn a_profile_is_decided_by_the_profile_rule_alone() {
    let (_, cases) = cases();
    let mut allowed_by = std::collections::BTreeSet::new();
    for case in cases.iter().filter(|c| c.facts.item.kind != 4) {
        for bits in 0..16_u8 {
            let bit = |n: u8| bits & (1 << n) != 0;
            let (own, active, reads, administers) = (bit(0), bit(1), bit(2), bit(3));
            for operation in ["view", "create", "edit", "update", "delete", "publish"] {
                let mut facts = case.facts.clone();
                facts.operation = operation.to_string();
                facts.item.kind = 4;
                facts.item.account_active = active;
                facts.item.author_id = if own {
                    facts.viewer.id
                } else {
                    Uuid::from_u128(0xF0E)
                };
                let held = &mut facts.viewer.permissions;
                held.retain(|p| p != "access user profiles" && p != "administer users");
                if reads {
                    held.push("access user profiles".to_string());
                }
                if administers {
                    held.push("administer users".to_string());
                }
                let stage_closed = facts.stage.is_missing()
                    || (matches!(
                        facts.stage,
                        StageFacts::Found {
                            visibility: StageVisibilityFact::Internal,
                            ..
                        }
                    ) && !facts.viewer.authenticated);
                let person = own && facts.viewer.authenticated && !facts.viewer.background;
                let step = match operation {
                    _ if facts.viewer.admin => AccessStep::Bypass,
                    _ if stage_closed => AccessStep::ProfileDeny,
                    "create" | "publish" => AccessStep::ProfileDeny,
                    _ if person => AccessStep::ProfileOwn,
                    _ if administers => AccessStep::ProfileAdminister,
                    "view" if active && reads => AccessStep::ProfileView,
                    _ => AccessStep::ProfileDeny,
                };
                let allowed = step != AccessStep::ProfileDeny;
                assert_eq!(
                    decide_item_access(&facts),
                    AccessDecision { allowed, step },
                    "{} as a profile, {operation}, own {own}, active {active}, reads {reads}, \
                     administers {administers}",
                    case.name
                );
                allowed_by.insert(format!("{step:?}"));
            }
        }
    }
    assert_eq!(
        allowed_by.len(),
        5,
        "every answer was reached: {allowed_by:?}"
    );
}

/// What `KNOWN-ISSUES.md` tells a person who wants an item private: a private
/// group hides it from outsiders when it is the item's only group and the
/// group's type governs `view`. Without either condition an outsider may view
/// it, so the page has to name both.
#[test]
fn the_known_issues_advice_on_private_groups_holds() {
    let group = |private: bool, governs: &str| GroupStanding {
        group_type: GroupTypeFacts {
            machine_name: "team".to_string(),
            private,
            governs: vec![governs.to_string()],
            roles: vec![GroupRoleFacts {
                name: "public".to_string(),
                scope: RoleScope::Outsider,
                site_roles: vec!["anonymous".to_string()],
                admin: false,
                permissions: vec!["view content".to_string()],
            }],
        },
        standing: Standing::default(),
    };
    let (_, cases) = cases();
    let outsider_views = |groups: Vec<GroupStanding>| {
        let mut facts = cases[0].facts.clone();
        facts.operation = "view".to_string();
        facts.viewer = ViewerFacts {
            id: Uuid::nil(),
            authenticated: false,
            admin: false,
            background: false,
            permissions: vec!["access content".to_string()],
            site_roles: vec!["anonymous".to_string()],
        };
        facts.item.kind = 0;
        facts.item.published = true;
        facts.stage = StageFacts::live();
        facts.groups = GroupAccessFacts::Read {
            own_type: None,
            own_standing: Standing::default(),
            listed_as_content: true,
            groups,
        };
        facts.plugins = Vec::new();
        decide_item_access(&facts).allowed
    };

    assert!(!outsider_views(vec![group(true, "view")]));
    assert!(outsider_views(vec![
        group(true, "view"),
        group(false, "view")
    ]));
    assert!(outsider_views(vec![group(true, "update")]));

    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../KNOWN-ISSUES.md");
    let page = std::fs::read_to_string(path).expect("KNOWN-ISSUES.md");
    for condition in [
        "in no other group",
        "as long as the group's type governs viewing",
    ] {
        assert!(
            page.contains(condition),
            "KNOWN-ISSUES.md must say {condition:?}"
        );
    }
}
