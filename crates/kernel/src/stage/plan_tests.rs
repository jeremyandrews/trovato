//! Tests of [`plan_publish`]: named scenarios, then properties over random
//! snapshots and resolutions (`proptest`; `PROPTEST_CASES` sets the count).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, BTreeSet, HashMap};

use proptest::prelude::*;
use uuid::Uuid;

use super::*;

// ─────────────────────────────────────────────────────────────────────────────
// Fixtures
// ─────────────────────────────────────────────────────────────────────────────

/// The stage being published.
fn stage() -> Uuid {
    Uuid::from_u128(300)
}

/// Item `n` of the pool.
fn item(n: u128) -> Uuid {
    Uuid::from_u128(1 + n)
}

/// Another stage, `n`.
fn other_stage(n: u128) -> Uuid {
    Uuid::from_u128(200 + n)
}

/// An item created on the stage: its own logical item, as every writer of
/// an item row makes it.
fn staged_item(id: Uuid, staged_at: i64) -> StagedItem {
    StagedItem {
        id,
        group: id,
        staged_at,
        title: format!("Item {id}"),
    }
}

/// An item on Live: its own logical item.
fn live_item_row(id: Uuid, changed: i64) -> LiveItem {
    LiveItem {
        id,
        group: id,
        changed,
        title: format!("Item {id}"),
    }
}

fn has_conflict(plan: &PublishPlan, entity_type: &str, entity_id: &str) -> bool {
    plan.conflicts()
        .iter()
        .any(|c| c.entity_type == entity_type && c.entity_id == entity_id)
}

// ─────────────────────────────────────────────────────────────────────────────
// Named scenarios
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn an_empty_stage_plans_nothing() {
    let snapshot = PublishSnapshot {
        stage_id: stage(),
        ..PublishSnapshot::default()
    };
    let plan = plan_publish(&snapshot, &ConflictResolution::Cancel);
    assert_eq!(
        plan,
        PublishPlan::Writes {
            conflicts: vec![],
            steps: vec![]
        }
    );
}

#[test]
fn a_skipped_alias_keeps_its_steps_and_its_menu_links_out() {
    let staged = item(0);
    let alias_id = Uuid::from_u128(1000);
    let link_id = Uuid::from_u128(2000);
    let snapshot = PublishSnapshot {
        stage_id: stage(),
        items: vec![staged_item(staged, 5)],
        aliases: vec![StagedAlias {
            tenant: None,
            id: alias_id,
            alias: "/about".into(),
            language: "en".into(),
            source: format!("/item/{staged}"),
        }],
        menu_links: vec![StagedMenuLink {
            tenant: None,
            id: link_id,
            path: "/about".into(),
            parent: None,
        }],
        other_stages: vec![OtherStageTouch {
            stage_id: other_stage(0),
            touch: OtherTouch::Alias {
                alias: "/about".into(),
                language: "en".into(),
            },
        }],
        ..PublishSnapshot::default()
    };
    let mut map = HashMap::new();
    map.insert("url_alias:/about".to_string(), Resolution::Skip);
    let plan = plan_publish(&snapshot, &ConflictResolution::PerEntity(map));
    assert_eq!(plan.steps(), &[PublishStep::MoveItem { id: staged }]);
    assert!(has_conflict(&plan, URL_ALIAS, "/about"));

    let plan = plan_publish(&snapshot, &ConflictResolution::OverwriteAll);
    assert_eq!(
        plan.steps(),
        &[
            PublishStep::MoveItem { id: staged },
            PublishStep::MoveAlias { id: alias_id },
            PublishStep::MoveMenuLink { id: link_id },
        ]
    );
}

#[test]
fn an_item_changed_on_live_after_its_deletion_was_staged_is_live_modified() {
    let live = item(0);
    let snapshot = PublishSnapshot {
        stage_id: stage(),
        deletions: vec![Deletion::Item {
            id: live,
            deleted_at: 10,
            base: None,
        }],
        live: LiveState {
            items: vec![live_item_row(live, 20)],
            ..LiveState::default()
        },
        ..PublishSnapshot::default()
    };
    let plan = plan_publish(&snapshot, &ConflictResolution::Cancel);
    let PublishPlan::Cancelled { conflicts } = plan else {
        panic!("Cancel with a conflict should cancel");
    };
    assert_eq!(conflicts.len(), 1, "{conflicts:?}");
    assert_eq!(conflicts[0].entity_type, ITEM);
    assert_eq!(conflicts[0].entity_id, live.to_string());
    assert_eq!(
        conflicts[0].conflict_type,
        ConflictType::LiveModified {
            staged_at: 10,
            live_changed: 20
        }
    );

    // A Live edit before the deletion was recorded is not live modified.
    let mut earlier = snapshot.clone();
    earlier.live.items[0].changed = 9;
    assert!(detect_conflicts(&earlier).is_empty());
}

#[test]
fn an_item_in_two_stages_is_cross_stage_and_skip_keeps_it_and_its_alias() {
    // A new item another stage also has a pending revision of.
    let page = item(0);
    let alias_id = Uuid::from_u128(1000);
    let snapshot = PublishSnapshot {
        stage_id: stage(),
        items: vec![staged_item(page, 10)],
        aliases: vec![StagedAlias {
            tenant: None,
            id: alias_id,
            alias: "/x".into(),
            language: "en".into(),
            source: format!("/item/{page}"),
        }],
        other_stages: vec![OtherStageTouch {
            stage_id: other_stage(1),
            touch: OtherTouch::ItemGroup { group: page },
        }],
        ..PublishSnapshot::default()
    };
    let plan = plan_publish(&snapshot, &ConflictResolution::SkipAll);
    assert_eq!(
        plan.conflicts()[0].conflict_type,
        ConflictType::CrossStage {
            other_stages: vec![other_stage(1)]
        }
    );
    assert!(plan.steps().is_empty(), "{:?}", plan.steps());
}

#[test]
fn deleting_an_item_deletes_what_points_at_it() {
    let doomed = item(0);
    let source = format!("/item/{doomed}");
    let live_alias = Uuid::from_u128(1000);
    let staged_alias = Uuid::from_u128(1001);
    let link_to_item = Uuid::from_u128(2000);
    let link_to_alias = Uuid::from_u128(2001);
    let unrelated_link = Uuid::from_u128(2002);
    let snapshot = PublishSnapshot {
        stage_id: stage(),
        aliases: vec![StagedAlias {
            tenant: None,
            id: staged_alias,
            alias: "/doomed-too".into(),
            language: "en".into(),
            source: source.clone(),
        }],
        deletions: vec![Deletion::Item {
            id: doomed,
            deleted_at: 50,
            base: None,
        }],
        live: LiveState {
            items: vec![live_item_row(doomed, 10)],
            aliases: vec![LiveAlias {
                tenant: None,
                id: live_alias,
                alias: "/doomed".into(),
                source: source.clone(),
            }],
            menu_links: vec![
                LiveMenuLink {
                    tenant: None,
                    id: link_to_item,
                    path: source.clone(),
                },
                LiveMenuLink {
                    tenant: None,
                    id: link_to_alias,
                    path: "/doomed".into(),
                },
                LiveMenuLink {
                    tenant: None,
                    id: unrelated_link,
                    path: "/contact".into(),
                },
            ],
            ..LiveState::default()
        },
        ..PublishSnapshot::default()
    };
    let plan = plan_publish(&snapshot, &ConflictResolution::Cancel);
    assert_eq!(
        plan.steps(),
        &[
            PublishStep::DeleteItem { id: doomed },
            PublishStep::DeleteAlias { id: live_alias },
            PublishStep::DeleteAlias { id: staged_alias },
            PublishStep::DeleteMenuLink { id: link_to_item },
            PublishStep::DeleteMenuLink { id: link_to_alias },
        ]
    );
}

/// Hosted tenancy: an alias path is one site's. Deleting site A's item takes
/// A's link to A's `/about` with it, never site B's link to B's own `/about`.
#[test]
fn deleting_an_item_leaves_another_sites_link_to_the_same_path() {
    let doomed = item(0);
    let site_a = Some(Uuid::from_u128(900));
    let site_b = Some(Uuid::from_u128(901));
    let alias_a = Uuid::from_u128(1000);
    let link_a = Uuid::from_u128(2000);
    let link_b = Uuid::from_u128(2001);
    let snapshot = PublishSnapshot {
        stage_id: stage(),
        deletions: vec![Deletion::Item {
            id: doomed,
            deleted_at: 50,
            base: None,
        }],
        live: LiveState {
            items: vec![live_item_row(doomed, 10)],
            aliases: vec![LiveAlias {
                tenant: site_a,
                id: alias_a,
                alias: "/about".into(),
                source: format!("/item/{doomed}"),
            }],
            menu_links: vec![
                LiveMenuLink {
                    tenant: site_a,
                    id: link_a,
                    path: "/about".into(),
                },
                LiveMenuLink {
                    tenant: site_b,
                    id: link_b,
                    path: "/about".into(),
                },
            ],
            ..LiveState::default()
        },
        ..PublishSnapshot::default()
    };
    let plan = plan_publish(&snapshot, &ConflictResolution::Cancel);
    assert_eq!(
        plan.steps(),
        &[
            PublishStep::DeleteItem { id: doomed },
            PublishStep::DeleteAlias { id: alias_a },
            PublishStep::DeleteMenuLink { id: link_a },
        ]
    );
}

#[test]
fn a_reference_to_an_item_not_on_live_is_held_and_reported() {
    let elsewhere = item(3);
    let alias_id = Uuid::from_u128(1000);
    let link_id = Uuid::from_u128(2000);
    let snapshot = PublishSnapshot {
        stage_id: stage(),
        aliases: vec![StagedAlias {
            tenant: None,
            id: alias_id,
            alias: "/held".into(),
            language: "en".into(),
            source: format!("/item/{elsewhere}"),
        }],
        menu_links: vec![StagedMenuLink {
            tenant: None,
            id: link_id,
            path: "/held".into(),
            parent: None,
        }],
        ..PublishSnapshot::default()
    };
    let plan = plan_publish(&snapshot, &ConflictResolution::OverwriteAll);
    assert!(plan.steps().is_empty(), "{:?}", plan.steps());
    assert!(has_conflict(&plan, URL_ALIAS, "/held"));
    assert!(has_conflict(&plan, MENU_LINK, &link_id.to_string()));
    let plan = plan_publish(&snapshot, &ConflictResolution::Cancel);
    assert!(matches!(plan, PublishPlan::Cancelled { .. }));
}

#[test]
fn item_paths_in_each_form_the_route_takes_are_references() {
    let id = Uuid::from_u128(0x0193_a5a0_abcd_7000_8000_0000_0000_00ff);
    for path in item_paths(id) {
        assert_eq!(item_of_path(&path), Some(id), "{path}");
    }
    assert_eq!(item_paths(id)[0], format!("/item/{id}"));
    // Mixed case and the braced form are not written by anything.
    assert_eq!(
        item_of_path("/item/0193A5A0-abcd-7000-8000-0000000000ff"),
        None
    );
    assert_eq!(item_of_path(&format!("/item/{}", id.braced())), None);
    assert_eq!(item_of_path("/about"), None);
}

#[test]
fn an_upper_case_reference_to_an_item_not_on_live_is_held() {
    let elsewhere = Uuid::from_u128(0x0193_a5a0_abcd_7000_8000_0000_0000_00ff);
    let snapshot = PublishSnapshot {
        stage_id: stage(),
        aliases: vec![StagedAlias {
            tenant: None,
            id: Uuid::from_u128(1000),
            alias: "/shouty".into(),
            language: "en".into(),
            source: format!("/item/{}", elsewhere.to_string().to_uppercase()),
        }],
        ..PublishSnapshot::default()
    };
    let plan = plan_publish(&snapshot, &ConflictResolution::OverwriteAll);
    assert!(plan.steps().is_empty(), "{:?}", plan.steps());
    assert!(has_conflict(&plan, URL_ALIAS, "/shouty"));
}

#[test]
fn deleting_an_item_spares_a_staged_alias_to_it_that_is_skipped() {
    let doomed = item(0);
    let alias_id = Uuid::from_u128(1000);
    let link_id = Uuid::from_u128(2000);
    let snapshot = PublishSnapshot {
        stage_id: stage(),
        aliases: vec![StagedAlias {
            tenant: None,
            id: alias_id,
            alias: "/x".into(),
            language: "en".into(),
            source: format!("/item/{doomed}"),
        }],
        menu_links: vec![StagedMenuLink {
            tenant: None,
            id: link_id,
            path: "/x".into(),
            parent: None,
        }],
        deletions: vec![Deletion::Item {
            id: doomed,
            deleted_at: 50,
            base: None,
        }],
        live: LiveState {
            items: vec![live_item_row(doomed, 10)],
            ..LiveState::default()
        },
        other_stages: vec![OtherStageTouch {
            stage_id: other_stage(0),
            touch: OtherTouch::Alias {
                alias: "/x".into(),
                language: "en".into(),
            },
        }],
        ..PublishSnapshot::default()
    };
    let mut map = HashMap::new();
    map.insert("url_alias:/x".to_string(), Resolution::Skip);
    let plan = plan_publish(&snapshot, &ConflictResolution::PerEntity(map));
    assert_eq!(plan.steps(), &[PublishStep::DeleteItem { id: doomed }]);

    // Not skipped, the same alias and its link go with the item.
    let plan = plan_publish(&snapshot, &ConflictResolution::OverwriteAll);
    assert_eq!(
        plan.steps(),
        &[
            PublishStep::DeleteItem { id: doomed },
            PublishStep::DeleteAlias { id: alias_id },
            PublishStep::DeleteMenuLink { id: link_id },
        ]
    );
}

#[test]
fn a_child_menu_link_stays_with_a_parent_held_on_the_stage() {
    let parent = Uuid::from_u128(2000);
    let child = Uuid::from_u128(2001);
    let grandchild = Uuid::from_u128(2002);
    let snapshot = PublishSnapshot {
        stage_id: stage(),
        menu_links: vec![
            StagedMenuLink {
                tenant: None,
                id: parent,
                path: format!("/item/{}", item(5)),
                parent: None,
            },
            StagedMenuLink {
                tenant: None,
                id: child,
                path: "/contact".into(),
                parent: Some(parent),
            },
            StagedMenuLink {
                tenant: None,
                id: grandchild,
                path: "/contact".into(),
                parent: Some(child),
            },
        ],
        ..PublishSnapshot::default()
    };
    let plan = plan_publish(&snapshot, &ConflictResolution::OverwriteAll);
    assert!(plan.steps().is_empty(), "{:?}", plan.steps());
    for id in [parent, child, grandchild] {
        assert!(has_conflict(&plan, MENU_LINK, &id.to_string()), "{id}");
    }

    // With the parent's item on Live, all three move, parents first.
    let mut on_live = snapshot.clone();
    on_live.live.items.push(live_item_row(item(5), 1));
    let plan = plan_publish(&on_live, &ConflictResolution::OverwriteAll);
    assert_eq!(
        plan.steps(),
        &[
            PublishStep::MoveMenuLink { id: parent },
            PublishStep::MoveMenuLink { id: child },
            PublishStep::MoveMenuLink { id: grandchild },
        ]
    );
}

/// A staged link whose parent will not be on Live is held with what hangs
/// under it, and reported (B400f): a parent on another stage or one the
/// snapshot does not know, and a loop, which data stored before the rule can
/// still hold.
#[test]
fn a_menu_link_whose_parent_will_not_be_on_live_is_held() {
    let id = |n: u128| Uuid::from_u128(2000 + n);
    let link = |n: u128, parent: Option<u128>| StagedMenuLink {
        tenant: None,
        id: id(n),
        path: format!("/page-{n}"),
        parent: parent.map(id),
    };
    let snapshot = PublishSnapshot {
        stage_id: stage(),
        menu_links: vec![
            link(0, None),
            // Under a link that is neither on Live nor on the stage.
            link(1, Some(90)),
            link(2, Some(1)),
            // A loop, and a link under it.
            link(3, Some(4)),
            link(4, Some(3)),
            link(5, Some(4)),
        ],
        ..PublishSnapshot::default()
    };
    for resolution in [
        ConflictResolution::OverwriteAll,
        ConflictResolution::SkipAll,
    ] {
        let plan = plan_publish(&snapshot, &resolution);
        assert_eq!(plan.steps(), &[PublishStep::MoveMenuLink { id: id(0) }]);
        for n in 1..=5 {
            assert!(has_conflict(&plan, MENU_LINK, &id(n).to_string()), "{n}");
        }
    }
    let plan = plan_publish(&snapshot, &ConflictResolution::Cancel);
    assert!(matches!(plan, PublishPlan::Cancelled { .. }));
}

/// Skipping an item's deletion keeps its aliases and menu links, the ones the
/// stage deletes separately among them (B400f), and nothing else's.
#[test]
fn a_skipped_item_deletion_keeps_what_the_stage_deletes_beside_it() {
    let (page, gone) = (item(0), item(1));
    let row = |n: u128| Uuid::from_u128(n);
    let alias = |n: u128, path: &str, of: Uuid| LiveAlias {
        tenant: None,
        id: row(n),
        alias: path.into(),
        source: format!("/item/{of}"),
    };
    let link = |n: u128, path: String| LiveMenuLink {
        tenant: None,
        id: row(n),
        path,
    };
    let snapshot = PublishSnapshot {
        stage_id: stage(),
        deletions: vec![
            Deletion::Item {
                id: page,
                deleted_at: 10,
                base: None,
            },
            Deletion::Item {
                id: gone,
                deleted_at: 10,
                base: None,
            },
            Deletion::UrlAlias {
                id: row(1500),
                base: None,
            },
            Deletion::UrlAlias {
                id: row(1501),
                base: None,
            },
            Deletion::MenuLink {
                id: row(2500),
                base: None,
            },
            Deletion::MenuLink {
                id: row(2501),
                base: None,
            },
            Deletion::MenuLink {
                id: row(2502),
                base: None,
            },
        ],
        live: LiveState {
            // `page` was edited on Live since; `gone` was not.
            items: vec![live_item_row(page, 20), live_item_row(gone, 5)],
            aliases: vec![alias(1500, "/page", page), alias(1501, "/gone", gone)],
            menu_links: vec![
                link(2500, format!("/item/{page}")),
                link(2501, "/page".into()),
                link(2502, "/gone".into()),
            ],
            ..LiveState::default()
        },
        ..PublishSnapshot::default()
    };
    let plan = plan_publish(&snapshot, &ConflictResolution::SkipAll);
    assert_eq!(
        plan.steps(),
        &[
            PublishStep::DeleteItem { id: gone },
            PublishStep::DeleteAlias { id: row(1501) },
            PublishStep::DeleteMenuLink { id: row(2502) },
        ]
    );
}

/// An alias whose text is an item path is never resolved (the alias
/// middleware leaves `/item` alone), so a menu link with that path leads to
/// the item it names and goes or stays with that one only (B400f).
#[test]
fn a_menu_link_to_an_item_is_not_a_link_through_an_alias_spelled_like_it() {
    let (named, other) = (item(0), item(1));
    let spelled = LiveAlias {
        tenant: None,
        id: Uuid::from_u128(1500),
        alias: format!("/item/{named}"),
        source: format!("/item/{other}"),
    };
    let link = Uuid::from_u128(2500);
    let deletion = |id: Uuid| Deletion::Item {
        id,
        deleted_at: 10,
        base: None,
    };
    let snapshot = PublishSnapshot {
        stage_id: stage(),
        deletions: vec![deletion(named), deletion(other)],
        live: LiveState {
            // `other` was edited on Live since, so Skip keeps it.
            items: vec![live_item_row(named, 5), live_item_row(other, 20)],
            aliases: vec![spelled],
            menu_links: vec![LiveMenuLink {
                tenant: None,
                id: link,
                path: format!("/item/{named}"),
            }],
            ..LiveState::default()
        },
        ..PublishSnapshot::default()
    };
    let plan = plan_publish(&snapshot, &ConflictResolution::SkipAll);
    assert_eq!(
        plan.steps(),
        &[
            PublishStep::DeleteItem { id: named },
            PublishStep::DeleteMenuLink { id: link },
        ]
    );
    // The other way round: deleting `other` alone leaves the link to `named`.
    let mut only_other = snapshot;
    only_other.deletions = vec![deletion(other)];
    let plan = plan_publish(&only_other, &ConflictResolution::OverwriteAll);
    assert_eq!(
        plan.steps(),
        &[
            PublishStep::DeleteItem { id: other },
            PublishStep::DeleteAlias {
                id: Uuid::from_u128(1500)
            },
        ]
    );
}

/// A staged menu link to an item publishes with that item, whatever becomes of
/// a staged alias spelled like the item's path (B400f): the alias middleware
/// never looks one up there, so the link does not lead through it.
#[test]
fn a_staged_link_to_an_item_does_not_wait_for_an_alias_spelled_like_it() {
    let (named, missing) = (item(0), item(1));
    let link = Uuid::from_u128(2000);
    let mut snapshot = PublishSnapshot {
        stage_id: stage(),
        aliases: vec![StagedAlias {
            tenant: None,
            id: Uuid::from_u128(1000),
            alias: format!("/item/{named}"),
            language: "en".into(),
            source: format!("/item/{missing}"),
        }],
        menu_links: vec![StagedMenuLink {
            tenant: None,
            id: link,
            path: format!("/item/{named}"),
            parent: None,
        }],
        live: LiveState {
            items: vec![live_item_row(named, 5)],
            ..LiveState::default()
        },
        ..PublishSnapshot::default()
    };
    let moves = [PublishStep::MoveMenuLink { id: link }];

    // The alias is held: the item it leads to is not on Live.
    let plan = plan_publish(&snapshot, &ConflictResolution::OverwriteAll);
    assert_eq!(plan.steps(), &moves);
    assert!(
        !has_conflict(&plan, "menu_link", &link.to_string()),
        "{plan:?}"
    );

    // The alias is skipped: another stage has one of the same path.
    snapshot.other_stages = vec![OtherStageTouch {
        stage_id: other_stage(1),
        touch: OtherTouch::Alias {
            alias: format!("/item/{named}"),
            language: "en".into(),
        },
    }];
    let plan = plan_publish(&snapshot, &ConflictResolution::SkipAll);
    assert_eq!(plan.steps(), &moves);
}

/// One path can be the alias of two items, one per language. A menu link
/// through it depends on both, so it stays with the one that is skipped when
/// the other's item goes (B400f).
#[test]
fn a_menu_link_through_two_aliases_stays_with_the_skipped_one() {
    let (kept, gone) = (item(0), item(1));
    let gone_alias = Uuid::from_u128(1500);
    let live = LiveState {
        items: vec![live_item_row(gone, 5)],
        aliases: vec![LiveAlias {
            tenant: None,
            id: gone_alias,
            alias: "/x".into(),
            source: format!("/item/{gone}"),
        }],
        ..LiveState::default()
    };
    let deletion = Deletion::Item {
        id: gone,
        deleted_at: 10,
        base: None,
    };
    let goes = [
        PublishStep::DeleteItem { id: gone },
        PublishStep::DeleteAlias { id: gone_alias },
    ];

    // A staged link, through the alias of a new page that is skipped.
    let staged = PublishSnapshot {
        stage_id: stage(),
        items: vec![staged_item(kept, 5)],
        aliases: vec![StagedAlias {
            tenant: None,
            id: Uuid::from_u128(1000),
            alias: "/x".into(),
            language: "en".into(),
            source: format!("/item/{kept}"),
        }],
        menu_links: vec![StagedMenuLink {
            tenant: None,
            id: Uuid::from_u128(2000),
            path: "/x".into(),
            parent: None,
        }],
        deletions: vec![deletion.clone()],
        live: live.clone(),
        other_stages: vec![OtherStageTouch {
            stage_id: other_stage(1),
            touch: OtherTouch::ItemGroup { group: kept },
        }],
        ..PublishSnapshot::default()
    };
    let plan = plan_publish(&staged, &ConflictResolution::SkipAll);
    assert_eq!(plan.steps(), &goes);

    // A Live link, through a Live alias whose own deletion is skipped.
    let edited = Uuid::from_u128(1501);
    let mut on_live = PublishSnapshot {
        stage_id: stage(),
        deletions: vec![
            deletion,
            Deletion::UrlAlias {
                id: edited,
                base: Some("v0".into()),
            },
        ],
        live,
        ..PublishSnapshot::default()
    };
    on_live.live.rows = vec![LiveRow {
        entity_type: URL_ALIAS.into(),
        id: edited,
        version: "v1".into(),
        label: "/x".into(),
        changed: 1,
        tenant: None,
    }];
    on_live.live.menu_links = vec![LiveMenuLink {
        tenant: None,
        id: Uuid::from_u128(2500),
        path: "/x".into(),
    }];
    let plan = plan_publish(&on_live, &ConflictResolution::SkipAll);
    assert_eq!(plan.steps(), &goes);
}

#[test]
fn a_live_edit_in_the_same_second_as_a_deletion_is_live_modified() {
    let live = item(0);
    let snapshot = PublishSnapshot {
        stage_id: stage(),
        deletions: vec![Deletion::Item {
            id: live,
            deleted_at: 10,
            base: None,
        }],
        live: LiveState {
            items: vec![live_item_row(live, 10)],
            ..LiveState::default()
        },
        ..PublishSnapshot::default()
    };
    let plan = plan_publish(&snapshot, &ConflictResolution::Cancel);
    assert!(matches!(plan, PublishPlan::Cancelled { .. }));
}

/// B432: an undo deletes an item its publish created against the revision
/// the publish left current. Live still at that revision is no conflict,
/// however recently the item changed; a later Live revision is one.
#[test]
fn a_deletion_against_a_revision_is_judged_by_revision_ids() {
    let live = item(0);
    let snapshot = |current: u128| PublishSnapshot {
        stage_id: stage(),
        deletions: vec![Deletion::Item {
            id: live,
            deleted_at: 10,
            base: Some(rev(1)),
        }],
        live: LiveState {
            items: vec![live_item_row(live, 50)],
            current: vec![live_current(live, Some(rev(current)))],
            ..LiveState::default()
        },
        ..PublishSnapshot::default()
    };
    let unchanged = plan_publish(&snapshot(1), &ConflictResolution::Cancel);
    assert!(unchanged.conflicts().is_empty(), "{unchanged:?}");
    assert_eq!(unchanged.steps(), &[PublishStep::DeleteItem { id: live }]);
    let edited = plan_publish(&snapshot(2), &ConflictResolution::SkipAll);
    assert!(has_conflict(&edited, ITEM, &live.to_string()), "{edited:?}");
    assert!(edited.steps().is_empty(), "{edited:?}");
}

/// A deletion without a base serializes as it always did, so a snapshot
/// recorded before B432 keeps its fingerprint.
#[test]
fn a_deletion_without_a_base_serializes_as_before() {
    let d = Deletion::Item {
        id: item(0),
        deleted_at: 3,
        base: None,
    };
    let json = serde_json::to_value(&d).unwrap();
    assert_eq!(
        json,
        serde_json::json!({ "kind": "item", "id": item(0), "deleted_at": 3 })
    );
    let back: Deletion = serde_json::from_value(json).unwrap();
    assert_eq!(back, d);
}

#[test]
fn a_plan_round_trips_through_json() {
    let snapshot = PublishSnapshot {
        stage_id: stage(),
        items: vec![staged_item(item(0), 1)],
        deletions: vec![Deletion::Other {
            entity_type: "category".into(),
            entity_id: "tags".into(),
        }],
        ..PublishSnapshot::default()
    };
    let plan = plan_publish(&snapshot, &ConflictResolution::OverwriteAll);
    let json = serde_json::to_string(&plan).unwrap();
    assert_eq!(serde_json::from_str::<PublishPlan>(&json).unwrap(), plan);
    let json = serde_json::to_string(&snapshot).unwrap();
    assert_eq!(
        serde_json::from_str::<PublishSnapshot>(&json).unwrap(),
        snapshot
    );
}

// ── Pending revisions (B441) ────────────────────────────────────────────────

/// Revision `n` of the pool.
fn rev(n: u128) -> Uuid {
    Uuid::from_u128(4000 + n)
}

fn pending(item: Uuid, revision: Uuid, base: Option<Uuid>, staged_at: i64) -> PendingRevision {
    PendingRevision {
        item,
        group: item,
        revision,
        base,
        staged_at,
        title: format!("Item {item}"),
    }
}

fn live_current(item: Uuid, revision: Option<Uuid>) -> LiveCurrent {
    LiveCurrent { item, revision }
}

#[test]
fn a_pending_revision_publishes_as_a_revision_of_the_same_item() {
    let live = item(0);
    let snapshot = PublishSnapshot {
        stage_id: stage(),
        revisions: vec![pending(live, rev(1), Some(rev(0)), 10)],
        live: LiveState {
            items: vec![live_item_row(live, 5)],
            current: vec![live_current(live, Some(rev(0)))],
            ..LiveState::default()
        },
        ..PublishSnapshot::default()
    };
    let plan = plan_publish(&snapshot, &ConflictResolution::Cancel);
    assert_eq!(
        plan,
        PublishPlan::Writes {
            conflicts: vec![],
            steps: vec![PublishStep::PublishRevision {
                item: live,
                revision: rev(1)
            }]
        }
    );
    // Live's `changed` moving past the edit is no conflict: the base is still
    // current.
    let mut later = snapshot.clone();
    later.live.items[0].changed = 50;
    assert!(detect_conflicts(&later).is_empty());
}

#[test]
fn a_pending_revision_whose_base_is_not_current_is_live_modified() {
    let live = item(0);
    let snapshot = PublishSnapshot {
        stage_id: stage(),
        revisions: vec![pending(live, rev(1), Some(rev(0)), 10)],
        live: LiveState {
            items: vec![live_item_row(live, 5)],
            current: vec![live_current(live, Some(rev(2)))],
            ..LiveState::default()
        },
        ..PublishSnapshot::default()
    };
    // Decided by revision ids: Live's `changed` is before the edit here.
    let plan = plan_publish(&snapshot, &ConflictResolution::Cancel);
    let PublishPlan::Cancelled { conflicts } = plan else {
        panic!("Cancel with a conflict should cancel");
    };
    assert_eq!(conflicts.len(), 1);
    assert_eq!(conflicts[0].entity_id, live.to_string());
    assert!(matches!(
        conflicts[0].conflict_type,
        ConflictType::LiveModified { .. }
    ));
    assert!(
        plan_publish(&snapshot, &ConflictResolution::SkipAll)
            .steps()
            .is_empty(),
        "Skip leaves Live on its current revision"
    );
    assert_eq!(
        plan_publish(&snapshot, &ConflictResolution::OverwriteAll).steps(),
        &[PublishStep::PublishRevision {
            item: live,
            revision: rev(1)
        }]
    );
}

#[test]
fn a_pending_revision_another_stage_also_has_is_cross_stage() {
    let live = item(0);
    let snapshot = PublishSnapshot {
        stage_id: stage(),
        revisions: vec![pending(live, rev(1), Some(rev(0)), 10)],
        live: LiveState {
            items: vec![live_item_row(live, 5)],
            current: vec![live_current(live, Some(rev(0)))],
            ..LiveState::default()
        },
        other_stages: vec![OtherStageTouch {
            stage_id: other_stage(1),
            touch: OtherTouch::ItemGroup { group: live },
        }],
        ..PublishSnapshot::default()
    };
    let plan = plan_publish(&snapshot, &ConflictResolution::SkipAll);
    assert_eq!(
        plan.conflicts(),
        &[ConflictInfo::new(
            ITEM,
            live.to_string(),
            ConflictType::CrossStage {
                other_stages: vec![other_stage(1)]
            }
        )
        .with_label(format!("Item {live}"))]
    );
    assert!(plan.steps().is_empty());
}

#[test]
fn a_pending_revision_of_an_item_the_stage_deletes_does_not_publish() {
    let live = item(0);
    let snapshot = PublishSnapshot {
        stage_id: stage(),
        revisions: vec![pending(live, rev(1), Some(rev(0)), 10)],
        deletions: vec![Deletion::Item {
            id: live,
            deleted_at: 20,
            base: None,
        }],
        live: LiveState {
            items: vec![live_item_row(live, 5)],
            current: vec![live_current(live, Some(rev(0)))],
            ..LiveState::default()
        },
        ..PublishSnapshot::default()
    };
    let plan = plan_publish(&snapshot, &ConflictResolution::OverwriteAll);
    assert_eq!(plan.steps(), &[PublishStep::DeleteItem { id: live }]);
}

// ─────────────────────────────────────────────────────────────────────────────
// Skip of a Live alias or menu link (B400f)
// ─────────────────────────────────────────────────────────────────────────────

/// Item 1 on Live with an alias and a menu link to it, both edited since the
/// stage recorded their deletions, and the stage's deletion of the item,
/// against its current revision (`by_revision`) or by a later time.
fn edited_dependents(by_revision: bool) -> PublishSnapshot {
    let (x, a, l) = (item(1), Uuid::from_u128(1500), Uuid::from_u128(2500));
    let row = |entity: &str, id, label: &str| LiveRow {
        entity_type: entity.into(),
        id,
        version: "v1".into(),
        label: label.into(),
        changed: 1,
        tenant: None,
    };
    PublishSnapshot {
        stage_id: stage(),
        deletions: vec![
            Deletion::Item {
                id: x,
                deleted_at: 20,
                base: by_revision.then(|| rev(0)),
            },
            Deletion::UrlAlias {
                id: a,
                base: Some("v0".into()),
            },
            Deletion::MenuLink {
                id: l,
                base: Some("v0".into()),
            },
        ],
        live: LiveState {
            items: vec![live_item_row(x, 5)],
            aliases: vec![LiveAlias {
                id: a,
                alias: "/a0".into(),
                source: format!("/item/{x}"),
                tenant: None,
            }],
            menu_links: vec![LiveMenuLink {
                id: l,
                path: format!("/item/{x}"),
                tenant: None,
            }],
            current: vec![live_current(x, Some(rev(0)))],
            rows: vec![row(URL_ALIAS, a, "/a0"), row(MENU_LINK, l, "Link")],
            ..LiveState::default()
        },
        ..PublishSnapshot::default()
    }
}

/// Overwrite for each of `keys`, Skip for every other conflict.
fn overwrite(keys: &[String]) -> ConflictResolution {
    ConflictResolution::PerEntity(
        keys.iter()
            .map(|k| (k.clone(), Resolution::Overwrite))
            .collect(),
    )
}

/// Whether the plan says the deletion of `entity_type:entity_id` is held
/// because a skipped row needs it.
fn reports_needed(plan: &PublishPlan, entity_type: &str, entity_id: &str) -> bool {
    let conflicts = serde_json::to_value(plan.conflicts()).unwrap();
    conflicts.as_array().unwrap().iter().any(|c| {
        c["entity_type"] == entity_type
            && c["entity_id"] == entity_id
            && c["conflict_type"]["kind"] == "needed_by_skipped"
    })
}

#[test]
fn skipping_an_edited_alias_and_link_holds_an_overwritten_item_deletion() {
    let s = edited_dependents(true);
    let x = item(1).to_string();
    let plan = plan_publish(&s, &overwrite(&[format!("item:{x}")]));
    assert!(plan.steps().is_empty(), "{:?}", plan.steps());
    assert!(reports_needed(&plan, ITEM, &x), "{plan:?}");
    // Either row alone holds it, and with it the other, whose own Overwrite
    // cannot take it from an item that stays. Only when both go does it go.
    for gone in [
        format!("menu_link:{}", Uuid::from_u128(2500)),
        format!("url_alias:{}", Uuid::from_u128(1500)),
    ] {
        let plan = plan_publish(&s, &overwrite(&[format!("item:{x}"), gone]));
        assert!(reports_needed(&plan, ITEM, &x), "{plan:?}");
        assert!(plan.steps().is_empty(), "{:?}", plan.steps());
    }
    let all = plan_publish(&s, &ConflictResolution::OverwriteAll);
    assert_eq!(all.steps().len(), 3, "{:?}", all.steps());
    assert!(!reports_needed(&all, ITEM, &x));
}

#[test]
fn skipping_an_edited_alias_and_link_holds_an_item_deletion_decided_by_time() {
    let plan = plan_publish(&edited_dependents(false), &ConflictResolution::SkipAll);
    assert!(plan.steps().is_empty(), "{:?}", plan.steps());
    assert!(
        reports_needed(&plan, ITEM, &item(1).to_string()),
        "{plan:?}"
    );
}

/// A menu link that reaches the item through its alias holds the item, and
/// with the item the alias it goes through and every other alias of it, though
/// nobody changed those and the stage deletes them itself.
#[test]
fn a_skipped_link_through_an_alias_holds_the_item_and_its_aliases() {
    let mut s = edited_dependents(true);
    let (x, l) = (item(1), Uuid::from_u128(2500));
    let other = Uuid::from_u128(1501);
    s.live.menu_links[0].path = "/a0".into();
    s.live.rows.remove(0);
    s.live.aliases.push(LiveAlias {
        id: other,
        alias: "/a1".into(),
        source: format!("/item/{x}"),
        tenant: None,
    });
    s.deletions.push(Deletion::UrlAlias {
        id: other,
        base: None,
    });
    for resolution in [
        overwrite(&[format!("item:{x}")]),
        ConflictResolution::SkipAll,
    ] {
        let plan = plan_publish(&s, &resolution);
        assert_eq!(plan.steps(), &[], "{resolution:?}");
        assert!(reports_needed(&plan, ITEM, &x.to_string()), "{plan:?}");
    }
    // Another site's link to the same path is not a way to this item.
    s.live.aliases[0].tenant = Some(Uuid::from_u128(1));
    s.live.menu_links[0].tenant = Some(Uuid::from_u128(2));
    let plan = plan_publish(&s, &overwrite(&[format!("item:{x}")]));
    assert!(plan.steps().contains(&PublishStep::DeleteItem { id: x }));
    assert!(
        !plan
            .steps()
            .contains(&PublishStep::DeleteMenuLink { id: l })
    );
}

/// A held deletion is a skipped item to the rest of the plan: its pending
/// revision, its staged aliases and links, and the links under those stay
/// on the stage, and what points at it on Live stays there. A second item
/// the stage deletes, which no skipped row needs, goes as before.
#[test]
fn a_held_item_deletion_holds_everything_that_depends_on_it() {
    let mut s = edited_dependents(true);
    let (x, y) = (item(1), item(2));
    let path = format!("/item/{x}");
    s.live.items.push(live_item_row(y, 5));
    s.deletions.push(Deletion::Item {
        id: y,
        deleted_at: 20,
        base: None,
    });
    s.revisions
        .push(pending(x, Uuid::from_u128(5000), Some(rev(0)), 10));
    s.aliases.push(StagedAlias {
        id: Uuid::from_u128(1000),
        alias: "/staged".into(),
        language: "en".into(),
        source: path.clone(),
        tenant: None,
    });
    let link = |n: u128, path: &str, parent: Option<u128>| StagedMenuLink {
        id: Uuid::from_u128(n),
        path: path.into(),
        parent: parent.map(Uuid::from_u128),
        tenant: None,
    };
    s.menu_links = vec![
        link(2000, "/staged", None),
        link(2001, "/contact", Some(2000)),
        link(2002, "/contact", None),
    ];
    let plan = plan_publish(&s, &overwrite(&[format!("item:{x}")]));
    assert_eq!(
        plan.steps(),
        &[
            PublishStep::DeleteItem { id: y },
            PublishStep::MoveMenuLink {
                id: Uuid::from_u128(2002)
            },
        ]
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// Random snapshots
// ─────────────────────────────────────────────────────────────────────────────

/// How many items the pool has. Small, so that ids, paths and stages collide
/// often.
const POOL: u128 = 8;
/// The last is spelled like the path of pool item 1, which nothing refuses.
const ALIAS_TEXTS: [&str; 5] = [
    "/a0",
    "/a1",
    "/a2",
    "/a3",
    "/item/00000000-0000-0000-0000-000000000002",
];
const LANGUAGES: [&str; 2] = ["en", "fr"];
const CONFIG_IDS: [&str; 3] = ["t0", "t1", "t2"];

/// Where pool item `n` is. Every item is its own logical item, on Live or
/// created on the stage; a stage's change to a Live item is a pending
/// revision of it (`Raw::revisions`). A Live item's group is its id, or, for
/// one config import wrote before it used ids as groups, a value of its own
/// that no item id equals ([`legacy_group`]).
#[derive(Debug, Clone, Copy)]
enum Place {
    Live {
        changed: i64,
        legacy: bool,
    },
    Staged {
        staged_at: i64,
    },
    /// On another stage, or nowhere: not in the snapshot as an item.
    Elsewhere,
}

/// The stored group of pool item `n` when it is not the item's id: never
/// any pool item's id, as the importers refuse an id that names a group.
fn legacy_group(n: u128) -> Uuid {
    Uuid::from_u128(100 + n)
}

fn place() -> impl Strategy<Value = Place> {
    prop_oneof![
        (0..20i64, any::<bool>()).prop_map(|(changed, legacy)| Place::Live { changed, legacy }),
        (0..20i64).prop_map(|staged_at| Place::Staged { staged_at }),
        Just(Place::Elsewhere),
    ]
}

/// A path to pool item `n`, in any form `item_of_path` reads.
fn item_path_any_form() -> impl Strategy<Value = String> {
    (0..POOL, 0..4usize).prop_map(|(n, form)| item_paths(item(n))[form].clone())
}

/// A path an alias source or a menu link can have.
fn path() -> impl Strategy<Value = String> {
    prop_oneof![
        3 => item_path_any_form(),
        2 => (0..ALIAS_TEXTS.len()).prop_map(|i| ALIAS_TEXTS[i].to_string()),
        1 => Just("/contact".to_string()),
    ]
}

/// An alias source: an item path or a plain path.
fn source() -> impl Strategy<Value = String> {
    prop_oneof![
        4 => item_path_any_form(),
        1 => Just("/contact".to_string()),
    ]
}

/// An alias key and its source.
fn alias_row() -> impl Strategy<Value = (usize, usize, String)> {
    (0..ALIAS_TEXTS.len(), 0..LANGUAGES.len(), source())
}

fn other_touch() -> impl Strategy<Value = OtherStageTouch> {
    let touch = prop_oneof![
        (0..POOL).prop_map(|n| OtherTouch::ItemGroup { group: item(n) }),
        (0..POOL).prop_map(|n| OtherTouch::ItemGroup {
            group: legacy_group(n)
        }),
        (0..ALIAS_TEXTS.len(), 0..LANGUAGES.len()).prop_map(|(a, l)| OtherTouch::Alias {
            alias: ALIAS_TEXTS[a].to_string(),
            language: LANGUAGES[l].to_string(),
        }),
        (0..CONFIG_IDS.len()).prop_map(|c| OtherTouch::Config {
            entity_type: "item_type".to_string(),
            entity_id: CONFIG_IDS[c].to_string(),
        }),
    ];
    (0..3u128, touch).prop_map(|(s, touch)| OtherStageTouch {
        stage_id: other_stage(s),
        touch,
    })
}

/// How many links [`parent_link`] can name.
const PARENTS: usize = 10;

/// The link a staged one can be drawn under: a staged one (which may not be
/// there, or close a loop, as old data can), one of the first two Live links
/// the stage may delete, a Live link it leaves alone, one on another stage, or
/// one the snapshot knows nothing of.
fn parent_link(n: usize) -> Uuid {
    let n = n as u128;
    Uuid::from_u128(match n {
        0..=4 => 2000 + n,
        5..=6 => 2500 + (n - 5),
        _ => 2600 + (n - 7),
    })
}

/// The raw draw a snapshot is built from.
#[derive(Debug, Clone)]
struct Raw {
    places: Vec<Place>,
    staged_aliases: Vec<(usize, usize, String)>,
    live_aliases: Vec<(usize, usize, String)>,
    /// Path, and parent by [`parent_link`].
    staged_links: Vec<(String, Option<usize>)>,
    live_links: Vec<String>,
    /// Item deletions: (pool item, deleted at, base `rev(n)` if any).
    item_deletions: Vec<(u128, i64, Option<u128>)>,
    /// Alias and menu link deletions: (Live row, base version `v{n}` if
    /// any, B432).
    alias_deletions: Vec<(usize, Option<u8>)>,
    link_deletions: Vec<(usize, Option<u8>)>,
    other_deletions: usize,
    config: Vec<(usize, Option<i64>)>,
    live_config: Vec<(usize, i64)>,
    other_stages: Vec<OtherStageTouch>,
    /// Each pool item's current revision when it is on Live: `rev(n)`.
    live_current: Vec<u128>,
    /// Pending revisions: (pool item, base `rev(n)` if any, staged at).
    revisions: Vec<(u128, Option<u128>, i64)>,
    /// The version of each Live alias (first five) and menu link (last
    /// five) row: `v{n}`.
    row_versions: Vec<u8>,
}

fn raw() -> impl Strategy<Value = Raw> {
    (
        prop::collection::vec(place(), POOL as usize),
        prop::collection::vec(alias_row(), 0..5),
        prop::collection::vec(alias_row(), 0..5),
        prop::collection::vec((path(), prop::option::of(0..PARENTS)), 0..5),
        prop::collection::vec(path(), 0..5),
        prop::collection::vec((0..POOL, 0..20i64, prop::option::of(0..2u128)), 0..4),
        prop::collection::vec((0..5usize, prop::option::of(0..2u8)), 0..3),
        prop::collection::vec((0..5usize, prop::option::of(0..2u8)), 0..3),
        0..2usize,
        prop::collection::vec((0..CONFIG_IDS.len(), prop::option::of(0..20i64)), 0..3),
        prop::collection::vec((0..CONFIG_IDS.len(), 0..20i64), 0..3),
        prop::collection::vec(other_touch(), 0..6),
    )
        .prop_flat_map(|first| {
            (
                Just(first),
                prop::collection::vec(0..2u128, POOL as usize),
                prop::collection::vec((0..POOL, prop::option::of(0..2u128), 0..20i64), 0..4),
                prop::collection::vec(0..2u8, 10),
            )
        })
        .prop_map(
            |(
                (
                    places,
                    staged_aliases,
                    live_aliases,
                    staged_links,
                    live_links,
                    item_deletions,
                    alias_deletions,
                    link_deletions,
                    other_deletions,
                    config,
                    live_config,
                    other_stages,
                ),
                live_current,
                revisions,
                row_versions,
            )| Raw {
                places,
                staged_aliases,
                live_aliases,
                staged_links,
                live_links,
                item_deletions,
                alias_deletions,
                link_deletions,
                other_deletions,
                config,
                live_config,
                other_stages,
                live_current,
                revisions,
                row_versions,
            },
        )
}

/// Build a snapshot a database could hold from a raw draw: every id in one
/// place, aliases unique per path and language within a stage, deletion
/// records unique.
fn build(raw: &Raw) -> PublishSnapshot {
    let mut snapshot = PublishSnapshot {
        stage_id: stage(),
        ..PublishSnapshot::default()
    };
    for (n, place) in raw.places.iter().enumerate() {
        let id = item(n as u128);
        match *place {
            Place::Live { changed, legacy } => {
                let mut row = live_item_row(id, changed);
                if legacy {
                    row.group = legacy_group(n as u128);
                }
                snapshot.live.items.push(row);
                snapshot
                    .live
                    .current
                    .push(live_current(id, Some(rev(raw.live_current[n]))));
            }
            Place::Staged { staged_at } => snapshot.items.push(staged_item(id, staged_at)),
            Place::Elsewhere => {}
        }
    }

    let mut keys = BTreeSet::new();
    for (n, (a, l, source)) in raw.staged_aliases.iter().enumerate() {
        if keys.insert((*a, *l)) {
            snapshot.aliases.push(StagedAlias {
                tenant: None,
                id: Uuid::from_u128(1000 + n as u128),
                alias: ALIAS_TEXTS[*a].to_string(),
                language: LANGUAGES[*l].to_string(),
                source: source.clone(),
            });
        }
    }
    let mut keys = BTreeSet::new();
    for (n, (a, l, source)) in raw.live_aliases.iter().enumerate() {
        if keys.insert((*a, *l)) {
            snapshot.live.aliases.push(LiveAlias {
                tenant: None,
                id: Uuid::from_u128(1500 + n as u128),
                alias: ALIAS_TEXTS[*a].to_string(),
                source: source.clone(),
            });
        }
    }
    for (n, (path, parent)) in raw.staged_links.iter().enumerate() {
        let parent = parent.map(parent_link);
        snapshot.menu_links.push(StagedMenuLink {
            tenant: None,
            id: Uuid::from_u128(2000 + n as u128),
            path: path.clone(),
            parent,
        });
    }
    for (n, path) in raw.live_links.iter().enumerate() {
        snapshot.live.menu_links.push(LiveMenuLink {
            tenant: None,
            id: Uuid::from_u128(2500 + n as u128),
            path: path.clone(),
        });
    }

    // Above the staged links: the first two Live ones, the second under the
    // first and that one under the Live one the stage leaves alone, and one on
    // another stage.
    let above = |id: u128, parent: Option<u128>, live: bool| ParentLink {
        id: Uuid::from_u128(id),
        parent: parent.map(Uuid::from_u128),
        live,
        title: String::new(),
    };
    snapshot.parents = vec![above(2600, None, true), above(2601, None, false)];
    for (n, parent) in [(2500, 2600), (2501, 2500)] {
        let id = Uuid::from_u128(n);
        if snapshot.live.menu_links.iter().any(|l| l.id == id) {
            snapshot.parents.push(above(n, Some(parent), true));
        }
    }

    let mut deleted = BTreeSet::new();
    for (n, deleted_at, base) in &raw.item_deletions {
        if deleted.insert(*n) {
            snapshot.deletions.push(Deletion::Item {
                id: item(*n),
                deleted_at: *deleted_at,
                base: base.map(rev),
            });
        }
    }
    let mut seen = BTreeSet::new();
    let mut rows = Vec::new();
    for (n, base) in &raw.alias_deletions {
        if let Some(a) = snapshot.live.aliases.get(*n)
            && seen.insert(a.id)
        {
            let base = base.map(|b| format!("v{b}"));
            if base.is_some() {
                rows.push(LiveRow {
                    entity_type: URL_ALIAS.to_string(),
                    id: a.id,
                    version: format!("v{}", raw.row_versions[*n]),
                    label: a.alias.clone(),
                    changed: 1,
                    tenant: None,
                });
            }
            snapshot
                .deletions
                .push(Deletion::UrlAlias { id: a.id, base });
        }
    }
    let mut seen = BTreeSet::new();
    for (n, base) in &raw.link_deletions {
        if let Some(l) = snapshot.live.menu_links.get(*n)
            && seen.insert(l.id)
        {
            let base = base.map(|b| format!("v{b}"));
            if base.is_some() {
                rows.push(LiveRow {
                    entity_type: MENU_LINK.to_string(),
                    id: l.id,
                    version: format!("v{}", raw.row_versions[5 + *n]),
                    label: l.path.clone(),
                    changed: 1,
                    tenant: None,
                });
            }
            snapshot
                .deletions
                .push(Deletion::MenuLink { id: l.id, base });
        }
    }
    snapshot.live.rows = rows;
    for n in 0..raw.other_deletions {
        snapshot.deletions.push(Deletion::Other {
            entity_type: "category".to_string(),
            entity_id: format!("term{n}"),
        });
    }

    let mut seen = BTreeSet::new();
    for (c, staged_at) in &raw.config {
        if seen.insert(*c) {
            snapshot.config.push(StagedConfig {
                entity_type: "item_type".to_string(),
                entity_id: CONFIG_IDS[*c].to_string(),
                staged_at: *staged_at,
            });
        }
    }
    let mut seen = BTreeSet::new();
    for (c, changed) in &raw.live_config {
        if seen.insert(*c) {
            snapshot.live.config.push(LiveConfig {
                entity_type: "item_type".to_string(),
                entity_id: CONFIG_IDS[*c].to_string(),
                changed: *changed,
            });
        }
    }
    snapshot.other_stages = raw.other_stages.clone();
    // One pending revision per item, of any pool item: one on Live, one the
    // stage holds (which the database never makes), or one on neither.
    let mut seen = BTreeSet::new();
    for (k, (n, base, staged_at)) in raw.revisions.iter().enumerate() {
        if seen.insert(*n) {
            let id = item(*n);
            let group = snapshot
                .live
                .items
                .iter()
                .find(|l| l.id == id)
                .map_or(id, |l| l.group);
            snapshot.revisions.push(PendingRevision {
                item: id,
                group,
                revision: Uuid::from_u128(5000 + k as u128),
                base: base.map(rev),
                staged_at: *staged_at,
                title: format!("Item {id}"),
            });
        }
    }
    snapshot
}

/// Every key a per entity resolution could name.
fn resolution_keys() -> Vec<String> {
    let mut keys: Vec<String> = (0..POOL).map(|n| format!("item:{}", item(n))).collect();
    keys.extend(ALIAS_TEXTS.iter().map(|a| format!("url_alias:{a}")));
    keys.extend(CONFIG_IDS.iter().map(|c| format!("item_type:{c}")));
    keys.extend((0..5u128).map(|n| format!("menu_link:{}", Uuid::from_u128(2000 + n))));
    // The Live rows a based alias or menu link deletion names (B432).
    keys.extend((0..5u128).map(|n| format!("url_alias:{}", Uuid::from_u128(1500 + n))));
    keys.extend((0..5u128).map(|n| format!("menu_link:{}", Uuid::from_u128(2500 + n))));
    keys
}

fn resolution() -> impl Strategy<Value = ConflictResolution> {
    let per_entity = prop::collection::vec(
        (
            0..resolution_keys().len(),
            prop_oneof![Just(Resolution::Skip), Just(Resolution::Overwrite)],
        ),
        0..8,
    )
    .prop_map(|choices| {
        let keys = resolution_keys();
        ConflictResolution::PerEntity(
            choices
                .into_iter()
                .map(|(k, r)| (keys[k].clone(), r))
                .collect(),
        )
    });
    prop_oneof![
        Just(ConflictResolution::Cancel),
        Just(ConflictResolution::SkipAll),
        Just(ConflictResolution::OverwriteAll),
        per_entity,
    ]
}

// ─────────────────────────────────────────────────────────────────────────────
// Oracles
// ─────────────────────────────────────────────────────────────────────────────

fn staged_alias(s: &PublishSnapshot, id: Uuid) -> Option<&StagedAlias> {
    s.aliases.iter().find(|a| a.id == id)
}

fn staged_link(s: &PublishSnapshot, id: Uuid) -> Option<&StagedMenuLink> {
    s.menu_links.iter().find(|l| l.id == id)
}

/// The source of alias `id`, on the stage or on Live.
fn any_alias_source(s: &PublishSnapshot, id: Uuid) -> Option<&str> {
    staged_alias(s, id).map(|a| a.source.as_str()).or_else(|| {
        s.live
            .aliases
            .iter()
            .find(|a| a.id == id)
            .map(|a| a.source.as_str())
    })
}

/// The path of menu link `id`, on the stage or on Live.
fn any_link_path(s: &PublishSnapshot, id: Uuid) -> Option<&str> {
    staged_link(s, id).map(|l| l.path.as_str()).or_else(|| {
        s.live
            .menu_links
            .iter()
            .find(|l| l.id == id)
            .map(|l| l.path.as_str())
    })
}

/// The link staged link `id` hangs under after the plan's deletes, wherever
/// that one is: its parent, or past deleted ones, the nearest above them.
fn parent_after(s: &PublishSnapshot, plan: &PublishPlan, id: Uuid) -> Option<Uuid> {
    let deleted = |id: &Uuid| {
        plan.steps()
            .contains(&PublishStep::DeleteMenuLink { id: *id })
    };
    let mut seen = BTreeSet::new();
    let mut parent = staged_link(s, id)?.parent;
    while let Some(p) = parent {
        if !deleted(&p) {
            return Some(p);
        }
        if !seen.insert(p) {
            // Every link of a loop is deleted: none is left.
            return None;
        }
        parent = match staged_link(s, p) {
            Some(row) => row.parent,
            None => s.parents.iter().find(|l| l.id == p)?.parent,
        };
    }
    None
}

/// The items whose recorded deletion the plan does not carry out.
fn items_kept(s: &PublishSnapshot, plan: &PublishPlan) -> BTreeSet<Uuid> {
    let (items, _, _) = recorded(s);
    items
        .into_iter()
        .filter(|id| !plan.steps().contains(&PublishStep::DeleteItem { id: *id }))
        .collect()
}

/// The ids the stage recorded deletions of, by kind.
fn recorded(s: &PublishSnapshot) -> (BTreeSet<Uuid>, BTreeSet<Uuid>, BTreeSet<Uuid>) {
    let mut items = BTreeSet::new();
    let mut aliases = BTreeSet::new();
    let mut links = BTreeSet::new();
    for d in &s.deletions {
        match d {
            Deletion::Item { id, .. } => {
                items.insert(*id);
            }
            Deletion::UrlAlias { id, .. } => {
                aliases.insert(*id);
            }
            Deletion::MenuLink { id, .. } => {
                links.insert(*id);
            }
            Deletion::Other { .. } => {}
        }
    }
    (items, aliases, links)
}

/// The entities the resolution skips among the plan's conflicts.
fn skipped_by(plan: &PublishPlan, resolution: &ConflictResolution) -> BTreeSet<(String, String)> {
    plan.conflicts()
        .iter()
        .filter(|c| {
            resolution.resolution_for(&c.entity_type, &c.entity_id) == Some(Resolution::Skip)
        })
        .map(|c| (c.entity_type.clone(), c.entity_id.clone()))
        .collect()
}

/// Live's aliases, menu links and items after the steps, as
/// What is on Live: the items, each alias's text, source and site, and each
/// menu link's path and site.
#[derive(Debug, Clone, Default)]
struct World {
    items: BTreeSet<Uuid>,
    aliases: std::collections::BTreeMap<Uuid, WorldAlias>,
    links: std::collections::BTreeMap<Uuid, (String, Option<Uuid>)>,
}

/// An alias's text, source and site.
type WorldAlias = (String, String, Option<Uuid>);

fn initial_world(s: &PublishSnapshot) -> World {
    World {
        items: s.live.items.iter().map(|i| i.id).collect(),
        aliases: s
            .live
            .aliases
            .iter()
            .map(|a| (a.id, (a.alias.clone(), a.source.clone(), a.tenant)))
            .collect(),
        links: s
            .live
            .menu_links
            .iter()
            .map(|l| (l.id, (l.path.clone(), l.tenant)))
            .chain(
                s.parents
                    .iter()
                    .filter(|l| l.live && !s.live.menu_links.iter().any(|m| m.id == l.id))
                    .map(|l| (l.id, ("/elsewhere".to_string(), None))),
            )
            .collect(),
    }
}

fn apply(s: &PublishSnapshot, world: &mut World, step: &PublishStep) {
    match step {
        PublishStep::MoveItem { id } => {
            world.items.insert(*id);
        }
        PublishStep::DeleteItem { id } => {
            world.items.remove(id);
        }
        PublishStep::DeleteAlias { id } => {
            world.aliases.remove(id);
        }
        PublishStep::DeleteMenuLink { id } => {
            world.links.remove(id);
        }
        PublishStep::MoveAlias { id } => {
            let a = staged_alias(s, *id).unwrap();
            world
                .aliases
                .insert(*id, (a.alias.clone(), a.source.clone(), a.tenant));
        }
        PublishStep::MoveMenuLink { id } => {
            let l = staged_link(s, *id).unwrap();
            world.links.insert(*id, (l.path.clone(), l.tenant));
        }
        PublishStep::PublishConfig { .. }
        | PublishStep::PublishCategory { .. }
        | PublishStep::PublishRevision { .. }
        | PublishStep::DiscardDeletion { .. } => {}
    }
}

/// The references in `world` that point at nothing: aliases and menu links
/// to a missing item, and menu links to a path that was their site's alias on
/// Live (in `live_aliases`, Live's aliases before and after the publish) for
/// an item that is now `gone`. A staged alias that never reaches Live is not a
/// path on Live, so it gives a Live menu link nothing to point at.
fn dangling(
    world: &World,
    gone: &BTreeSet<Uuid>,
    live_aliases: &std::collections::BTreeMap<Uuid, WorldAlias>,
) -> BTreeSet<(&'static str, Uuid)> {
    let mut out = BTreeSet::new();
    for (id, (_, source, _)) in &world.aliases {
        if let Some(item) = item_of_path(source)
            && !world.items.contains(&item)
        {
            out.insert(("alias", *id));
        }
    }
    for (id, (path, tenant)) in &world.links {
        let serves = |(text, _, site): &WorldAlias| text == path && same_site(*site, *tenant);
        let missing = match item_of_path(path) {
            Some(item) => !world.items.contains(&item),
            // One path can be two items' alias, one per language: a link is
            // served while one of its own site is on Live
            // (`a_menu_link_through_two_aliases_stays_with_the_skipped_one`).
            None => {
                live_aliases
                    .values()
                    .any(|a| serves(a) && item_of_path(&a.1).is_some_and(|i| gone.contains(&i)))
                    && !world.aliases.values().any(serves)
            }
        };
        if missing {
            out.insert(("menu_link", *id));
        }
    }
    out
}

/// `s` with each alias and menu link on the site `sites` draws for it, or on
/// none it names, and each changed Live row on its own row's site.
fn on_sites(mut s: PublishSnapshot, sites: &[Option<u128>]) -> PublishSnapshot {
    let mut drawn = sites
        .iter()
        .map(|site| site.map(|n| Uuid::from_u128(9000 + n)));
    let mut next = || drawn.next().flatten();
    s.aliases.iter_mut().for_each(|a| a.tenant = next());
    s.live.aliases.iter_mut().for_each(|a| a.tenant = next());
    s.menu_links.iter_mut().for_each(|l| l.tenant = next());
    s.live.menu_links.iter_mut().for_each(|l| l.tenant = next());
    for row in &mut s.live.rows {
        let alias = s.live.aliases.iter().find(|a| a.id == row.id);
        let link = s.live.menu_links.iter().find(|l| l.id == row.id);
        row.tenant = alias.map(|a| a.tenant).or(link.map(|l| l.tenant)).flatten();
    }
    s
}

// ─────────────────────────────────────────────────────────────────────────────
// Properties
// ─────────────────────────────────────────────────────────────────────────────

proptest! {
    /// Steps run in phase order, and each step's reference is on Live or was
    /// put there by an earlier step.
    #[test]
    fn steps_run_in_phase_order_with_references_satisfied(raw in raw(), resolution in resolution()) {
        let s = build(&raw);
        let plan = plan_publish(&s, &resolution);
        let mut world = initial_world(&s);
        let mut phase = PublishPhase::ConfigTypes;
        for step in plan.steps() {
            prop_assert!(step.phase() >= phase, "{step:?} after phase {phase}");
            phase = step.phase();
            let reference = match step {
                PublishStep::MoveAlias { id } => item_of_path(&staged_alias(&s, *id).unwrap().source),
                PublishStep::MoveMenuLink { id } => item_of_path(&staged_link(&s, *id).unwrap().path),
                PublishStep::PublishRevision { item, .. } => Some(*item),
                _ => None,
            };
            if let Some(item) = reference {
                prop_assert!(world.items.contains(&item), "{step:?} points at {item}, not on Live");
            }
            if let PublishStep::MoveMenuLink { id } = step
                && let Some(parent) = parent_after(&s, &plan, *id)
            {
                prop_assert!(world.links.contains_key(&parent), "{step:?} hangs under {parent}, not on Live");
            }
            apply(&s, &mut world, step);
        }
    }

    /// Cancel with any conflict writes nothing; a cancel happens only then.
    #[test]
    fn cancel_with_a_conflict_writes_nothing(raw in raw(), resolution in resolution()) {
        let s = build(&raw);
        let plan = plan_publish(&s, &resolution);
        let is_cancel = matches!(resolution, ConflictResolution::Cancel);
        match &plan {
            PublishPlan::Cancelled { conflicts } => {
                prop_assert!(is_cancel);
                prop_assert!(!conflicts.is_empty());
            }
            PublishPlan::Writes { conflicts, .. } => {
                prop_assert!(!is_cancel || conflicts.is_empty());
            }
        }
        if is_cancel && !plan.conflicts().is_empty() {
            prop_assert!(plan.steps().is_empty());
        }
    }

    /// A skipped entity and what depends on it appear in no step.
    #[test]
    fn skipped_entities_and_their_dependents_are_not_written(raw in raw(), resolution in resolution()) {
        let s = build(&raw);
        let plan = plan_publish(&s, &resolution);
        let (item_records, alias_records, link_records) = recorded(&s);
        // An item held for a skipped row is skipped too, whatever was chosen
        // for it.
        let mut skipped = skipped_by(&plan, &resolution);
        for c in plan.conflicts() {
            if matches!(c.conflict_type, ConflictType::NeededBySkipped { .. }) {
                skipped.insert((c.entity_type.clone(), c.entity_id.clone()));
            }
        }
        for step in plan.steps() {
            // Whatever deletes it, recorded or taken with its item (B400f).
            if let PublishStep::DeleteAlias { id } = step {
                prop_assert!(!skipped.contains(&(URL_ALIAS.into(), id.to_string())), "{step:?}");
            }
            if let PublishStep::DeleteMenuLink { id } = step {
                prop_assert!(!skipped.contains(&(MENU_LINK.into(), id.to_string())), "{step:?}");
            }
            match step {
                PublishStep::MoveItem { id }
                | PublishStep::DeleteItem { id }
                | PublishStep::PublishRevision { item: id, .. } => {
                    prop_assert!(!skipped.contains(&(ITEM.into(), id.to_string())), "{step:?}");
                }
                PublishStep::MoveAlias { id } => {
                    let a = staged_alias(&s, *id).unwrap();
                    prop_assert!(!skipped.contains(&(URL_ALIAS.into(), a.alias.clone())), "{step:?}");
                    if let Some(item) = item_of_path(&a.source) {
                        prop_assert!(!skipped.contains(&(ITEM.into(), item.to_string())), "{step:?}");
                    }
                }
                PublishStep::MoveMenuLink { id } => {
                    let l = staged_link(&s, *id).unwrap();
                    prop_assert!(!skipped.contains(&(MENU_LINK.into(), id.to_string())), "{step:?}");
                    // A path names an item or leads through an alias, not both
                    // (`a_staged_link_to_an_item_does_not_wait_for_an_alias_spelled_like_it`).
                    let depends_on = match item_of_path(&l.path) {
                        Some(item) => (ITEM.to_string(), item.to_string()),
                        None => (URL_ALIAS.to_string(), l.path.clone()),
                    };
                    prop_assert!(!skipped.contains(&depends_on), "{step:?}");
                }
                // Taken with its item, or recorded beside the deletion of
                // its item (B400f): no row of an item whose deletion is
                // skipped goes, and no skipped staged alias. A deletion of a
                // row whose item the stage only edits is a change of its own.
                PublishStep::DeleteAlias { id } => {
                    let item = item_of_path(any_alias_source(&s, *id).unwrap());
                    prop_assert!(alias_records.contains(id) || item.is_some(), "{step:?}");
                    if let Some(item) = item
                        && (!alias_records.contains(id) || item_records.contains(&item))
                    {
                        prop_assert!(!skipped.contains(&(ITEM.into(), item.to_string())), "{step:?}");
                    }
                    if let Some(a) = staged_alias(&s, *id) {
                        prop_assert!(!skipped.contains(&(URL_ALIAS.into(), a.alias.clone())), "{step:?}");
                    }
                }
                PublishStep::DeleteMenuLink { id } => {
                    if let Some(item) = item_of_path(any_link_path(&s, *id).unwrap())
                        && (!link_records.contains(id) || item_records.contains(&item))
                    {
                        prop_assert!(!skipped.contains(&(ITEM.into(), item.to_string())), "{step:?}");
                    }
                    // Nor a link through an alias that stays because it, or
                    // its item, is skipped.
                    let path = any_link_path(&s, *id).unwrap();
                    if !link_records.contains(id) && item_of_path(path).is_none() {
                        // A staged alias serves only the links beside it.
                        let staged = staged_link(&s, *id).is_some();
                        let stays = staged && s.aliases.iter().any(|a| a.alias == path
                            && (skipped.contains(&(URL_ALIAS.into(), a.alias.clone()))
                                || item_of_path(&a.source).is_some_and(|i| skipped.contains(&(ITEM.into(), i.to_string())))))
                            || s.live.rows.iter().any(|r| r.entity_type == URL_ALIAS && r.label == path
                                && skipped.contains(&(URL_ALIAS.into(), r.id.to_string())));
                        prop_assert!(!stays, "{step:?}: its alias stays");
                    }
                }
                _ => {}
            }
        }
    }

    /// Every entity another stage also touches, or that Live changed after it
    /// was staged, is reported (checked against an independent oracle).
    #[test]
    fn every_cross_stage_or_live_modified_entity_is_a_conflict(raw in raw(), resolution in resolution()) {
        let s = build(&raw);
        let plan = plan_publish(&s, &resolution);
        let reported = |t: &str, id: &str, cross: bool| plan.conflicts().iter().any(|c| {
            c.entity_type == t && c.entity_id == id && matches!(
                (&c.conflict_type, cross),
                (ConflictType::CrossStage { .. }, true) | (ConflictType::LiveModified { .. }, false)
            )
        });
        let others = |touch: &OtherTouch| s.other_stages.iter().any(|o| &o.touch == touch);
        for i in &s.items {
            if others(&OtherTouch::ItemGroup { group: i.group }) {
                prop_assert!(reported(ITEM, &i.id.to_string(), true), "cross stage {i:?}");
            }
        }
        for r in &s.revisions {
            if others(&OtherTouch::ItemGroup { group: r.group }) {
                prop_assert!(reported(ITEM, &r.item.to_string(), true), "cross stage {r:?}");
            }
            if let Some(current) = s.live.current.iter().find(|c| c.item == r.item)
                && current.revision != r.base
            {
                prop_assert!(reported(ITEM, &r.item.to_string(), false), "live modified {r:?}");
            }
        }
        for d in &s.deletions {
            if let Deletion::Item { id, deleted_at, base } = d
                && let Some(l) = s.live.items.iter().find(|l| l.id == *id)
            {
                if others(&OtherTouch::ItemGroup { group: l.group }) {
                    prop_assert!(reported(ITEM, &id.to_string(), true), "cross stage deletion {d:?}");
                }
                // A deletion recorded against a revision (B432) is judged
                // by revision ids, any other by time.
                let modified = match base {
                    Some(base) => s
                        .live
                        .current
                        .iter()
                        .find(|c| c.item == *id)
                        .is_none_or(|c| c.revision != Some(*base)),
                    None => l.changed >= *deleted_at,
                };
                if modified {
                    prop_assert!(reported(ITEM, &id.to_string(), false), "live modified deletion {d:?}");
                }
            }
        }
        for a in &s.aliases {
            if others(&OtherTouch::Alias { alias: a.alias.clone(), language: a.language.clone() }) {
                prop_assert!(reported(URL_ALIAS, &a.alias, true), "cross stage {a:?}");
            }
        }
        for c in &s.config {
            if others(&OtherTouch::Config { entity_type: c.entity_type.clone(), entity_id: c.entity_id.clone() }) {
                prop_assert!(reported(&c.entity_type, &c.entity_id, true), "cross stage {c:?}");
            }
            let live = s.live.config.iter().find(|l| l.entity_id == c.entity_id);
            if let (Some(staged_at), Some(live)) = (c.staged_at, live)
                && live.changed > staged_at
            {
                prop_assert!(reported(&c.entity_type, &c.entity_id, false), "live modified {c:?}");
            }
        }
    }

    /// Every step names something of the stage: a staged entity, a deletion
    /// it recorded, or a reference to an item the same plan deletes.
    #[test]
    fn the_plan_names_only_the_stage_and_what_its_deletions_cascade_to(raw in raw(), resolution in resolution()) {
        let s = build(&raw);
        let plan = plan_publish(&s, &resolution);
        let (item_records, alias_records, link_records) = recorded(&s);
        let deleted: BTreeSet<Uuid> = plan.steps().iter().filter_map(|st| match st {
            PublishStep::DeleteItem { id } => Some(*id),
            _ => None,
        }).collect();
        let to_deleted = |path: &str| item_of_path(path).is_some_and(|id| deleted.contains(&id));
        let cascaded_texts: BTreeSet<&str> = s.aliases.iter().map(|a| (a.alias.as_str(), a.source.as_str()))
            .chain(s.live.aliases.iter().map(|a| (a.alias.as_str(), a.source.as_str())))
            .filter(|(_, source)| to_deleted(source))
            .map(|(alias, _)| alias)
            .collect();
        for step in plan.steps() {
            let ok = match step {
                PublishStep::MoveItem { id } => s.items.iter().any(|i| i.id == *id),
                PublishStep::PublishRevision { item, revision } => s
                    .revisions
                    .iter()
                    .any(|r| r.item == *item && r.revision == *revision),
                PublishStep::DeleteItem { id } => item_records.contains(id),
                PublishStep::MoveAlias { id } => staged_alias(&s, *id).is_some(),
                PublishStep::MoveMenuLink { id } => staged_link(&s, *id).is_some(),
                PublishStep::DeleteAlias { id } => alias_records.contains(id)
                    || any_alias_source(&s, *id).is_some_and(to_deleted),
                PublishStep::DeleteMenuLink { id } => link_records.contains(id)
                    || any_link_path(&s, *id).is_some_and(|p| to_deleted(p) || cascaded_texts.contains(p)),
                PublishStep::DiscardDeletion { entity_type, entity_id } => s.deletions.iter().any(|d| matches!(d,
                    Deletion::Other { entity_type: t, entity_id: i } if t == entity_type && i == entity_id)),
                PublishStep::PublishConfig { .. } | PublishStep::PublishCategory { .. } => false,
            };
            prop_assert!(ok, "{step:?} names something outside the stage");
        }
        // Nothing is written twice.
        let distinct: BTreeSet<&PublishStep> = plan.steps().iter().collect();
        prop_assert_eq!(distinct.len(), plan.steps().len());
    }

    /// The published state has no dangling reference the publish made.
    #[test]
    fn the_published_state_has_no_new_dangling_reference(
        raw in raw(),
        sites in prop::collection::vec(prop::option::weighted(0.8, 0..2u128), 20),
        resolution in resolution(),
    ) {
        let s = on_sites(build(&raw), &sites);
        let plan = plan_publish(&s, &resolution);
        let before = initial_world(&s);
        let mut after = before.clone();
        for step in plan.steps() {
            apply(&s, &mut after, step);
        }
        let gone: BTreeSet<Uuid> = before.items.difference(&after.items).copied().collect();
        let mut live_aliases = before.aliases.clone();
        live_aliases.extend(after.aliases.clone());
        let was = dangling(&before, &BTreeSet::new(), &live_aliases);
        let now = dangling(&after, &gone, &live_aliases);
        let new: Vec<_> = now.difference(&was).collect();
        prop_assert!(new.is_empty(), "dangling after publish: {new:?}");
    }

    /// After any plan no item id is on Live twice, and no logical item has
    /// a second Live row: a stage's change to a Live item publishes as a
    /// revision of it, on the same row, and every item the stage moves is a
    /// new one.
    #[test]
    fn no_item_or_logical_item_is_on_live_twice_after_a_plan(raw in raw(), resolution in resolution()) {
        let s = build(&raw);
        let plan = plan_publish(&s, &resolution);
        let group_of = |id: Uuid| s.items.iter().find(|i| i.id == id).map(|i| i.group);
        let mut rows: Vec<(Uuid, Uuid)> = s.live.items.iter().map(|l| (l.id, l.group)).collect();
        // Live rows per logical item, counted.
        let per_group = |rows: &[(Uuid, Uuid)]| -> BTreeMap<Uuid, usize> {
            let mut counts = BTreeMap::new();
            for (_, g) in rows {
                *counts.entry(*g).or_insert(0) += 1;
            }
            counts
        };
        for step in plan.steps() {
            match step {
                PublishStep::MoveItem { id } => rows.push((*id, group_of(*id).unwrap())),
                PublishStep::DeleteItem { id } => rows.retain(|(i, _)| i != id),
                PublishStep::PublishRevision { item, .. } => {
                    prop_assert!(rows.iter().any(|(i, _)| i == item), "{step:?}: not on Live");
                }
                _ => {}
            }
        }
        let ids: BTreeSet<Uuid> = rows.iter().map(|(i, _)| *i).collect();
        prop_assert_eq!(ids.len(), rows.len(), "an item on Live twice: {:?}", rows);
        for (group, count) in per_group(&rows) {
            prop_assert!(
                count == 1,
                "logical item {group} has {count} Live rows after the plan"
            );
        }
    }

    /// B432: no item is reported live modified without a cause: a
    /// deletion recorded against a revision Live no longer has, a deletion
    /// by time with a Live change at or after it, or a pending revision
    /// whose base is not current. An undo's deletion of an item its
    /// publish created, against the revision Live still has, is never a
    /// conflict however recently the item changed.
    #[test]
    fn every_live_modified_item_has_a_cause(raw in raw()) {
        let s = build(&raw);
        for c in detect_conflicts(&s) {
            if c.entity_type != ITEM || !matches!(c.conflict_type, ConflictType::LiveModified { .. }) {
                continue;
            }
            let id: Uuid = c.entity_id.parse().expect("an item id");
            let current = s.live.current.iter().find(|l| l.item == id).map(|l| l.revision);
            let live = s.live.items.iter().find(|l| l.id == id);
            let by_deletion = s.deletions.iter().any(|d| match d {
                Deletion::Item { id: d_id, deleted_at, base } if *d_id == id => match base {
                    Some(base) => {
                        current != Some(Some(*base)) || dependent_not_kept(&s, id)
                    }
                    None => live.is_some_and(|l| l.changed >= *deleted_at),
                },
                _ => false,
            });
            let by_revision = s
                .revisions
                .iter()
                .any(|r| r.item == id && current.is_some_and(|c| c != r.base));
            prop_assert!(by_deletion || by_revision, "no cause for {c:?}");
        }
    }

    /// B432: an alias or menu link is reported live modified only when a
    /// based deletion names it and its Live row is of another version.
    #[test]
    fn every_live_modified_row_has_a_cause(raw in raw()) {
        let s = build(&raw);
        for c in detect_conflicts(&s) {
            let row = c.entity_type == URL_ALIAS || c.entity_type == MENU_LINK;
            if !row || !matches!(c.conflict_type, ConflictType::LiveModified { .. }) {
                continue;
            }
            let id: Uuid = c.entity_id.parse().expect("a row id");
            let live = s.live.rows.iter().find(|r| r.id == id && r.entity_type == c.entity_type);
            let based = s.deletions.iter().find_map(|d| match d {
                Deletion::UrlAlias { id: d_id, base: Some(b) } if *d_id == id => Some(b),
                Deletion::MenuLink { id: d_id, base: Some(b) } if *d_id == id => Some(b),
                _ => None,
            });
            prop_assert!(
                live.zip(based).is_some_and(|(l, b)| l.version != *b),
                "no cause for {c:?}"
            );
        }
    }

    /// A Live alias or menu link changed since a based deletion was recorded
    /// (B432) is deleted only by an Overwrite of that row itself: not by
    /// the deletion of the item it points at, whether that deletion is by
    /// revision or by time and whatever the item's own resolution (B400f).
    #[test]
    fn a_changed_row_goes_only_by_an_overwrite(raw in raw(), resolution in resolution()) {
        let s = build(&raw);
        let PublishPlan::Writes { steps, .. } = plan_publish(&s, &resolution) else {
            return Ok(());
        };
        for (entity, id) in modified_rows(&s) {
            let step = if entity == URL_ALIAS {
                PublishStep::DeleteAlias { id }
            } else {
                PublishStep::DeleteMenuLink { id }
            };
            let overwritten = resolution.resolution_for(entity, &id.to_string())
                == Some(Resolution::Overwrite);
            prop_assert!(
                overwritten || !steps.contains(&step),
                "{entity} {id} deleted without an Overwrite"
            );
        }
    }

    /// A row an editor skipped leads where it led (B400f): the item it
    /// points at is still on Live, and so is the alias a kept menu link goes
    /// through to an item the stage deletes.
    #[test]
    fn a_skipped_live_row_keeps_what_it_leads_to(raw in raw(), resolution in resolution()) {
        let s = build(&raw);
        let plan = plan_publish(&s, &resolution);
        let skipped = skipped_by(&plan, &resolution);
        let (item_records, _, _) = recorded(&s);
        let before = initial_world(&s);
        let mut after = before.clone();
        for step in plan.steps() {
            apply(&s, &mut after, step);
        }
        for (id, (_, source, _)) in &before.aliases {
            if skipped.contains(&(URL_ALIAS.into(), id.to_string())) {
                prop_assert!(after.aliases.contains_key(id));
                if let Some(item) = item_of_path(source).filter(|i| before.items.contains(i)) {
                    prop_assert!(after.items.contains(&item), "alias {id} leads to {item}, gone");
                }
            }
        }
        for (id, (path, _)) in &before.links {
            if !skipped.contains(&(MENU_LINK.into(), id.to_string())) {
                continue;
            }
            prop_assert!(after.links.contains_key(id));
            if let Some(item) = item_of_path(path).filter(|i| before.items.contains(i)) {
                prop_assert!(after.items.contains(&item), "link {id} leads to {item}, gone");
            }
            for (alias, (text, source, _)) in &before.aliases {
                if item_of_path(path).is_none()
                    && text == path
                    && let Some(item) = item_of_path(source)
                    && item_records.contains(&item)
                {
                    prop_assert!(after.aliases.contains_key(alias), "link {id} lost alias {alias}");
                    let kept = after.items.contains(&item) || !before.items.contains(&item);
                    prop_assert!(
                        kept,
                        "link {id} leads through {alias} to {item}, gone"
                    );
                }
            }
        }
    }

    /// An item that stays though the stage deletes it keeps every alias and
    /// menu link its deletion would have taken from Live, the ones the stage
    /// deletes in records of their own among them, whatever was chosen for
    /// those (B400f).
    #[test]
    fn an_item_that_stays_keeps_its_aliases_and_menu_links(raw in raw(), resolution in resolution()) {
        let s = build(&raw);
        let plan = plan_publish(&s, &resolution);
        for x in items_kept(&s, &plan) {
            let leads = |path: &str| item_of_path(path) == Some(x);
            for a in s.live.aliases.iter().filter(|a| leads(&a.source)) {
                let goes = plan.steps().contains(&PublishStep::DeleteAlias { id: a.id });
                prop_assert!(!goes, "alias {} of {}", a.id, x);
                for l in s.live.menu_links.iter().filter(|l| l.path == a.alias && item_of_path(&l.path).is_none()) {
                    let goes = plan.steps().contains(&PublishStep::DeleteMenuLink { id: l.id });
                    prop_assert!(!goes, "link {} through {} to {}", l.id, a.id, x);
                }
            }
            for l in s.live.menu_links.iter().filter(|l| leads(&l.path)) {
                let goes = plan.steps().contains(&PublishStep::DeleteMenuLink { id: l.id });
                prop_assert!(!goes, "link {} to {}", l.id, x);
            }
        }
    }

    /// A staged menu link that stays on the stage is skipped, depends on
    /// something skipped, or is reported (B400f): none is left without a word,
    /// a loop and a parent on another stage among the reasons.
    #[test]
    fn every_menu_link_left_on_the_stage_is_skipped_or_reported(raw in raw(), resolution in resolution()) {
        let s = build(&raw);
        let plan = plan_publish(&s, &resolution);
        if matches!(plan, PublishPlan::Cancelled { .. }) {
            return Ok(());
        }
        let mut skipped = skipped_by(&plan, &resolution);
        skipped.extend(items_kept(&s, &plan).iter().map(|x| (ITEM.to_string(), x.to_string())));
        let skips = |entity: &str, id: String| skipped.contains(&(entity.to_string(), id));
        let to_skipped = |path: &str| item_of_path(path).is_some_and(|i| skips(ITEM, i.to_string()));
        for l in &s.menu_links {
            let written = plan.steps().iter().any(|st| matches!(st,
                PublishStep::MoveMenuLink { id } | PublishStep::DeleteMenuLink { id } if *id == l.id));
            if written || has_conflict(&plan, MENU_LINK, &l.id.to_string()) {
                continue;
            }
            // Somewhere at or above it, something is skipped.
            let mut at = Some(l.id);
            let mut cause = false;
            for _ in 0..=s.menu_links.len() {
                let Some(row) = at.and_then(|id| staged_link(&s, id)) else { break };
                cause |= skips(MENU_LINK, row.id.to_string())
                    || skips(URL_ALIAS, row.path.clone())
                    || to_skipped(&row.path)
                    || s.aliases.iter().any(|a| a.alias == row.path && to_skipped(&a.source));
                at = parent_after(&s, &plan, row.id);
            }
            prop_assert!(cause, "{l:?} stays without a word");
        }
    }

    /// An item deletion is reported as needed exactly when a skipped Live
    /// row needs it: an alias to the item, or a menu link to it or through
    /// one of its aliases (B400f). None is held without that cause.
    #[test]
    fn a_deletion_is_held_for_a_skipped_row_only_when_one_needs_it(raw in raw(), resolution in resolution()) {
        let s = build(&raw);
        let plan = plan_publish(&s, &resolution);
        let skipped = skipped_by(&plan, &resolution);
        let (item_records, _, _) = recorded(&s);
        for x in item_records {
            let paths = item_paths(x).to_vec();
            let skip = |entity: &str, id: Uuid| skipped.contains(&(entity.to_string(), id.to_string()));
            // The texts of the aliases deleting `x` would take: Live's, and
            // staged ones unless the path is a cross stage conflict skipped.
            let cross = |a: &StagedAlias| {
                plan.conflicts().iter().any(|c| {
                    c.entity_type == URL_ALIAS
                        && c.entity_id == a.alias
                        && matches!(c.conflict_type, ConflictType::CrossStage { .. })
                })
            };
            let texts: BTreeSet<&str> = s.live.aliases.iter()
                .filter(|a| paths.contains(&a.source)).map(|a| a.alias.as_str())
                .chain(s.aliases.iter()
                    .filter(|a| paths.contains(&a.source)
                        && !(cross(a) && skipped.contains(&(URL_ALIAS.to_string(), a.alias.clone()))))
                    .map(|a| a.alias.as_str()))
                .collect();
            let needed = s.live.aliases.iter().any(|a| paths.contains(&a.source) && skip(URL_ALIAS, a.id))
                || s.live.menu_links.iter().any(|l| skip(MENU_LINK, l.id)
                    && (paths.contains(&l.path)
                        || item_of_path(&l.path).is_none() && texts.contains(l.path.as_str())));
            prop_assert_eq!(reports_needed(&plan, ITEM, &x.to_string()), needed, "item {}", x);
            if needed {
                let goes = plan.steps().contains(&PublishStep::DeleteItem { id: x });
                prop_assert!(!goes, "item {} is needed and deleted", x);
            }
        }
    }

    /// The decision survives a JSON round trip of its input.
    #[test]
    fn a_snapshot_round_trips_and_plans_the_same(raw in raw(), resolution in resolution()) {
        let s = build(&raw);
        let back: PublishSnapshot = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        prop_assert_eq!(&back, &s);
        prop_assert_eq!(plan_publish(&back, &resolution), plan_publish(&s, &resolution));
    }
}

/// Whether deleting item `id` would take a Live alias or menu link the
/// stage does not delete, by a based deletion, as it was (B432): written
/// out from the rule rather than calling it.
fn dependent_not_kept(s: &PublishSnapshot, id: Uuid) -> bool {
    let paths: Vec<String> = item_paths(id).to_vec();
    let aliases: Vec<&LiveAlias> = s
        .live
        .aliases
        .iter()
        .filter(|a| paths.contains(&a.source))
        .collect();
    let alias_paths: Vec<&str> = aliases
        .iter()
        .map(|a| a.alias.as_str())
        .chain(
            s.aliases
                .iter()
                .filter(|a| paths.contains(&a.source))
                .map(|a| a.alias.as_str()),
        )
        .collect();
    let links = s
        .live
        .menu_links
        .iter()
        .filter(|l| paths.contains(&l.path) || alias_paths.contains(&l.path.as_str()));
    let kept = |entity: &str, row: Uuid| {
        let base = s.deletions.iter().find_map(|d| match d {
            Deletion::UrlAlias { id, base: Some(b) } if entity == URL_ALIAS && *id == row => {
                Some(b)
            }
            Deletion::MenuLink { id, base: Some(b) } if entity == MENU_LINK && *id == row => {
                Some(b)
            }
            _ => None,
        });
        let version = s
            .live
            .rows
            .iter()
            .find(|r| r.entity_type == entity && r.id == row)
            .map(|r| &r.version);
        base.is_some_and(|b| version.is_none_or(|v| v == b))
    };
    aliases.iter().any(|a| !kept(URL_ALIAS, a.id))
        || links.into_iter().any(|l| !kept(MENU_LINK, l.id))
}
