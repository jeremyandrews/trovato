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

/// Logical item (group) `n`.
fn group(n: u128) -> Uuid {
    Uuid::from_u128(100 + n)
}

/// Another stage, `n`.
fn other_stage(n: u128) -> Uuid {
    Uuid::from_u128(200 + n)
}

fn staged_item(id: Uuid, group: Uuid, staged_at: i64) -> StagedItem {
    StagedItem {
        id,
        group,
        staged_at,
        title: format!("Item {id}"),
    }
}

fn live_item_row(id: Uuid, group: Uuid, changed: i64) -> LiveItem {
    LiveItem {
        id,
        group,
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
        items: vec![staged_item(staged, group(0), 5)],
        aliases: vec![StagedAlias {
            id: alias_id,
            alias: "/about".into(),
            language: "en".into(),
            source: format!("/item/{staged}"),
        }],
        menu_links: vec![StagedMenuLink {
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
fn two_staged_items_of_one_logical_item_never_both_reach_live() {
    // Two staged rows share group 9, which nothing on Live has: one publish
    // must not put two rows of it on Live.
    let shared = item(9);
    let snapshot = PublishSnapshot {
        stage_id: stage(),
        items: vec![
            staged_item(item(1), shared, 10),
            staged_item(item(2), shared, 10),
        ],
        ..PublishSnapshot::default()
    };
    let plan = plan_publish(&snapshot, &ConflictResolution::OverwriteAll);
    let moved = plan
        .steps()
        .iter()
        .filter(|s| matches!(s, PublishStep::MoveItem { .. }))
        .count();
    assert_eq!(moved, 0, "{plan:?}");
    assert_eq!(
        detect_conflicts(&snapshot)
            .iter()
            .filter(|c| c.conflict_type == ConflictType::StagedCopy { live_item: shared })
            .count(),
        2
    );

    // The item whose id names the group is the original: its copy is the
    // conflict, and while the copy is there nothing moves; once it is gone
    // the original moves.
    let mut with_original = snapshot.clone();
    with_original.items[0].id = shared;
    let plan = plan_publish(&with_original, &ConflictResolution::OverwriteAll);
    assert!(plan.steps().is_empty(), "{plan:?}");
    assert_eq!(
        detect_conflicts(&with_original)
            .iter()
            .map(|c| c.entity_id.clone())
            .collect::<Vec<_>>(),
        vec![item(2).to_string()]
    );
    with_original.items.truncate(1);
    let plan = plan_publish(&with_original, &ConflictResolution::OverwriteAll);
    assert_eq!(plan.steps(), &[PublishStep::MoveItem { id: shared }]);
}

#[test]
fn a_snapshot_holding_a_copy_publishes_nothing_whatever_the_resolution() {
    // A copy of a Live item beside an unrelated new page: the snapshot is
    // malformed, so the page waits with the copy, under every resolution.
    let live = item(0);
    let copy = item(1);
    let page = item(2);
    let snapshot = PublishSnapshot {
        stage_id: stage(),
        items: vec![staged_item(copy, live, 10), staged_item(page, page, 10)],
        live: LiveState {
            items: vec![live_item_row(live, live, 5)],
            ..LiveState::default()
        },
        ..PublishSnapshot::default()
    };
    for resolution in [
        ConflictResolution::Cancel,
        ConflictResolution::SkipAll,
        ConflictResolution::OverwriteAll,
    ] {
        let plan = plan_publish(&snapshot, &resolution);
        assert!(plan.steps().is_empty(), "{resolution:?}: {plan:?}");
        assert!(
            plan.conflicts()
                .iter()
                .any(|c| c.conflict_type == ConflictType::StagedCopy { live_item: live }),
            "{resolution:?}: {plan:?}"
        );
    }
    // Without the copy the page publishes.
    let mut clean = snapshot.clone();
    clean.items.remove(0);
    let plan = plan_publish(&clean, &ConflictResolution::OverwriteAll);
    assert_eq!(plan.steps(), &[PublishStep::MoveItem { id: page }]);
}

#[test]
fn an_item_changed_on_live_after_staging_is_live_modified() {
    let live = item(0);
    let copy = item(1);
    let snapshot = PublishSnapshot {
        stage_id: stage(),
        items: vec![staged_item(copy, live, 10)],
        live: LiveState {
            items: vec![live_item_row(live, live, 20)],
            ..LiveState::default()
        },
        ..PublishSnapshot::default()
    };
    let plan = plan_publish(&snapshot, &ConflictResolution::Cancel);
    let PublishPlan::Cancelled { conflicts } = plan else {
        panic!("Cancel with a conflict should cancel");
    };
    // A copy is also refused outright (B441): it is never moved to Live.
    let refused = ConflictType::StagedCopy { live_item: live };
    assert_eq!(conflicts.len(), 2, "{conflicts:?}");
    assert!(
        conflicts
            .iter()
            .all(|c| c.entity_type == ITEM && c.entity_id == copy.to_string())
    );
    let kinds: Vec<&ConflictType> = conflicts.iter().map(|c| &c.conflict_type).collect();
    assert!(kinds.contains(&&ConflictType::LiveModified {
        staged_at: 10,
        live_changed: 20
    }));
    assert!(kinds.contains(&&refused));

    // A Live copy changed before the stage copy was made is not live
    // modified; the copy is still refused.
    let mut earlier = snapshot.clone();
    earlier.live.items[0].changed = 9;
    let left: Vec<ConflictType> = detect_conflicts(&earlier)
        .into_iter()
        .map(|c| c.conflict_type)
        .collect();
    assert_eq!(left, vec![refused]);
}

#[test]
fn an_item_in_two_stages_is_cross_stage_and_skip_keeps_it_and_its_alias() {
    let copy = item(0);
    let alias_id = Uuid::from_u128(1000);
    let snapshot = PublishSnapshot {
        stage_id: stage(),
        items: vec![staged_item(copy, group(0), 10)],
        aliases: vec![StagedAlias {
            id: alias_id,
            alias: "/x".into(),
            language: "en".into(),
            source: format!("/item/{copy}"),
        }],
        other_stages: vec![OtherStageTouch {
            stage_id: other_stage(1),
            touch: OtherTouch::ItemGroup { group: group(0) },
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
            id: staged_alias,
            alias: "/doomed-too".into(),
            language: "en".into(),
            source: source.clone(),
        }],
        deletions: vec![Deletion::Item {
            id: doomed,
            deleted_at: 50,
        }],
        live: LiveState {
            items: vec![live_item_row(doomed, doomed, 10)],
            aliases: vec![LiveAlias {
                id: live_alias,
                alias: "/doomed".into(),
                source: source.clone(),
            }],
            menu_links: vec![
                LiveMenuLink {
                    id: link_to_item,
                    path: source.clone(),
                },
                LiveMenuLink {
                    id: link_to_alias,
                    path: "/doomed".into(),
                },
                LiveMenuLink {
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

#[test]
fn a_reference_to_an_item_not_on_live_is_held_and_reported() {
    let elsewhere = item(3);
    let alias_id = Uuid::from_u128(1000);
    let link_id = Uuid::from_u128(2000);
    let snapshot = PublishSnapshot {
        stage_id: stage(),
        aliases: vec![StagedAlias {
            id: alias_id,
            alias: "/held".into(),
            language: "en".into(),
            source: format!("/item/{elsewhere}"),
        }],
        menu_links: vec![StagedMenuLink {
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
            id: alias_id,
            alias: "/x".into(),
            language: "en".into(),
            source: format!("/item/{doomed}"),
        }],
        menu_links: vec![StagedMenuLink {
            id: link_id,
            path: "/x".into(),
            parent: None,
        }],
        deletions: vec![Deletion::Item {
            id: doomed,
            deleted_at: 50,
        }],
        live: LiveState {
            items: vec![live_item_row(doomed, doomed, 10)],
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
                id: parent,
                path: format!("/item/{}", item(5)),
                parent: None,
            },
            StagedMenuLink {
                id: child,
                path: "/contact".into(),
                parent: Some(parent),
            },
            StagedMenuLink {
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
    on_live.live.items.push(live_item_row(item(5), item(5), 1));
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

#[test]
fn a_live_edit_in_the_same_second_as_staging_is_live_modified() {
    let live = item(0);
    let copy = item(1);
    let snapshot = PublishSnapshot {
        stage_id: stage(),
        items: vec![staged_item(copy, live, 10)],
        live: LiveState {
            items: vec![live_item_row(live, live, 10)],
            ..LiveState::default()
        },
        ..PublishSnapshot::default()
    };
    let plan = plan_publish(&snapshot, &ConflictResolution::Cancel);
    assert!(matches!(plan, PublishPlan::Cancelled { .. }));
}

#[test]
fn a_plan_round_trips_through_json() {
    let snapshot = PublishSnapshot {
        stage_id: stage(),
        items: vec![staged_item(item(0), group(0), 1)],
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
            items: vec![live_item_row(live, live, 5)],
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
            items: vec![live_item_row(live, live, 5)],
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
            items: vec![live_item_row(live, live, 5)],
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
        }],
        live: LiveState {
            items: vec![live_item_row(live, live, 5)],
            current: vec![live_current(live, Some(rev(0)))],
            ..LiveState::default()
        },
        ..PublishSnapshot::default()
    };
    let plan = plan_publish(&snapshot, &ConflictResolution::OverwriteAll);
    assert_eq!(plan.steps(), &[PublishStep::DeleteItem { id: live }]);
}

#[test]
fn a_copy_of_a_live_item_is_refused_and_never_moved() {
    let live = item(0);
    let copy = item(1);
    let snapshot = PublishSnapshot {
        stage_id: stage(),
        items: vec![staged_item(copy, live, 10)],
        live: LiveState {
            items: vec![live_item_row(live, live, 5)],
            ..LiveState::default()
        },
        ..PublishSnapshot::default()
    };
    for resolution in [
        ConflictResolution::OverwriteAll,
        ConflictResolution::SkipAll,
        ConflictResolution::Cancel,
    ] {
        let plan = plan_publish(&snapshot, &resolution);
        assert!(plan.steps().is_empty(), "{resolution:?}: {plan:?}");
        assert!(
            plan.conflicts()
                .iter()
                .any(|c| c.entity_id == copy.to_string()
                    && c.conflict_type == ConflictType::StagedCopy { live_item: live }),
            "{plan:?}"
        );
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Random snapshots
// ─────────────────────────────────────────────────────────────────────────────

/// How many items the pool has. Small, so that ids, groups, paths and stages
/// collide often.
const POOL: u128 = 8;
const ALIAS_TEXTS: [&str; 4] = ["/a0", "/a1", "/a2", "/a3"];
const LANGUAGES: [&str; 2] = ["en", "fr"];
const CONFIG_IDS: [&str; 3] = ["t0", "t1", "t2"];

/// Where pool item `n` is.
#[derive(Debug, Clone, Copy)]
enum Place {
    Live {
        group: u128,
        changed: i64,
    },
    Staged {
        group: u128,
        staged_at: i64,
    },
    /// On another stage, or nowhere: not in the snapshot as an item.
    Elsewhere,
}

fn place() -> impl Strategy<Value = Place> {
    prop_oneof![
        (0..4u128, 0..20i64).prop_map(|(group, changed)| Place::Live { group, changed }),
        (0..4u128, 0..20i64).prop_map(|(group, staged_at)| Place::Staged { group, staged_at }),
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
        (0..4u128).prop_map(|g| OtherTouch::ItemGroup { group: group(g) }),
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

/// The raw draw a snapshot is built from.
#[derive(Debug, Clone)]
struct Raw {
    places: Vec<Place>,
    staged_aliases: Vec<(usize, usize, String)>,
    live_aliases: Vec<(usize, usize, String)>,
    staged_links: Vec<(String, Option<usize>)>,
    live_links: Vec<String>,
    item_deletions: Vec<(u128, i64)>,
    alias_deletions: Vec<usize>,
    link_deletions: Vec<usize>,
    other_deletions: usize,
    config: Vec<(usize, Option<i64>)>,
    live_config: Vec<(usize, i64)>,
    other_stages: Vec<OtherStageTouch>,
    /// Each pool item's current revision when it is on Live: `rev(n)`.
    live_current: Vec<u128>,
    /// Pending revisions: (pool item, base `rev(n)` if any, staged at).
    revisions: Vec<(u128, Option<u128>, i64)>,
}

fn raw() -> impl Strategy<Value = Raw> {
    (
        prop::collection::vec(place(), POOL as usize),
        prop::collection::vec(alias_row(), 0..5),
        prop::collection::vec(alias_row(), 0..5),
        prop::collection::vec((path(), prop::option::of(0..5usize)), 0..5),
        prop::collection::vec(path(), 0..5),
        prop::collection::vec((0..POOL, 0..20i64), 0..4),
        prop::collection::vec(0..5usize, 0..3),
        prop::collection::vec(0..5usize, 0..3),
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
            Place::Live { group: g, changed } => {
                snapshot
                    .live
                    .items
                    .push(live_item_row(id, group(g), changed));
                snapshot
                    .live
                    .current
                    .push(live_current(id, Some(rev(raw.live_current[n]))));
            }
            Place::Staged {
                group: g,
                staged_at,
            } => snapshot.items.push(staged_item(id, group(g), staged_at)),
            Place::Elsewhere => {}
        }
    }

    let mut keys = BTreeSet::new();
    for (n, (a, l, source)) in raw.staged_aliases.iter().enumerate() {
        if keys.insert((*a, *l)) {
            snapshot.aliases.push(StagedAlias {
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
                id: Uuid::from_u128(1500 + n as u128),
                alias: ALIAS_TEXTS[*a].to_string(),
                source: source.clone(),
            });
        }
    }
    for (n, (path, parent)) in raw.staged_links.iter().enumerate() {
        // A parent among the links before it, so the tree has no cycle.
        let parent = parent
            .filter(|p| *p < n)
            .map(|p| Uuid::from_u128(2000 + p as u128));
        snapshot.menu_links.push(StagedMenuLink {
            id: Uuid::from_u128(2000 + n as u128),
            path: path.clone(),
            parent,
        });
    }
    for (n, path) in raw.live_links.iter().enumerate() {
        snapshot.live.menu_links.push(LiveMenuLink {
            id: Uuid::from_u128(2500 + n as u128),
            path: path.clone(),
        });
    }

    let mut deleted = BTreeSet::new();
    for (n, deleted_at) in &raw.item_deletions {
        if deleted.insert(*n) {
            snapshot.deletions.push(Deletion::Item {
                id: item(*n),
                deleted_at: *deleted_at,
            });
        }
    }
    let mut seen = BTreeSet::new();
    for n in &raw.alias_deletions {
        if let Some(a) = snapshot.live.aliases.get(*n)
            && seen.insert(a.id)
        {
            snapshot.deletions.push(Deletion::UrlAlias { id: a.id });
        }
    }
    let mut seen = BTreeSet::new();
    for n in &raw.link_deletions {
        if let Some(l) = snapshot.live.menu_links.get(*n)
            && seen.insert(l.id)
        {
            snapshot.deletions.push(Deletion::MenuLink { id: l.id });
        }
    }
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

/// The staged link that staged link `id` hangs under after the plan's
/// deletes: its parent, or past a deleted one, that one's parent.
fn staged_parent_after(s: &PublishSnapshot, plan: &PublishPlan, id: Uuid) -> Option<Uuid> {
    let deleted: BTreeSet<Uuid> = plan
        .steps()
        .iter()
        .filter_map(|st| match st {
            PublishStep::DeleteMenuLink { id } => Some(*id),
            _ => None,
        })
        .collect();
    let mut parent = staged_link(s, id)?.parent;
    while let Some(p) = parent {
        let row = staged_link(s, p)?;
        if !deleted.contains(&p) {
            return Some(p);
        }
        parent = row.parent;
    }
    None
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
            Deletion::UrlAlias { id } => {
                aliases.insert(*id);
            }
            Deletion::MenuLink { id } => {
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
/// `(alias id -> (text, source), link id -> path, items)`.
#[derive(Debug, Clone, Default)]
struct World {
    items: BTreeSet<Uuid>,
    aliases: std::collections::BTreeMap<Uuid, (String, String)>,
    links: std::collections::BTreeMap<Uuid, String>,
}

fn initial_world(s: &PublishSnapshot) -> World {
    World {
        items: s.live.items.iter().map(|i| i.id).collect(),
        aliases: s
            .live
            .aliases
            .iter()
            .map(|a| (a.id, (a.alias.clone(), a.source.clone())))
            .collect(),
        links: s
            .live
            .menu_links
            .iter()
            .map(|l| (l.id, l.path.clone()))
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
                .insert(*id, (a.alias.clone(), a.source.clone()));
        }
        PublishStep::MoveMenuLink { id } => {
            let l = staged_link(s, *id).unwrap();
            world.links.insert(*id, l.path.clone());
        }
        PublishStep::PublishConfig { .. }
        | PublishStep::PublishCategory { .. }
        | PublishStep::PublishRevision { .. }
        | PublishStep::DiscardDeletion { .. } => {}
    }
}

/// The references in `world` that point at nothing: aliases and menu links
/// to a missing item, and menu links to an alias path that was on Live (in
/// `live_aliases`, Live's aliases before and after the publish) for an item
/// that is now `gone`. A staged alias that never reaches Live is not a path
/// on Live, so it gives a Live menu link nothing to point at.
fn dangling(
    world: &World,
    gone: &BTreeSet<Uuid>,
    live_aliases: &std::collections::BTreeMap<Uuid, (String, String)>,
) -> BTreeSet<(&'static str, Uuid)> {
    let alias_items: std::collections::BTreeMap<&str, Uuid> = live_aliases
        .values()
        .filter_map(|(alias, source)| Some((alias.as_str(), item_of_path(source)?)))
        .filter(|(_, item)| gone.contains(item))
        .collect();
    let mut out = BTreeSet::new();
    for (id, (_, source)) in &world.aliases {
        if let Some(item) = item_of_path(source)
            && !world.items.contains(&item)
        {
            out.insert(("alias", *id));
        }
    }
    for (id, path) in &world.links {
        let missing = match item_of_path(path) {
            Some(item) => !world.items.contains(&item),
            None => alias_items.contains_key(path.as_str()),
        };
        if missing {
            out.insert(("menu_link", *id));
        }
    }
    out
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
                && let Some(parent) = staged_parent_after(&s, &plan, *id)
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
        let skipped = skipped_by(&plan, &resolution);
        let (_, alias_records, link_records) = recorded(&s);
        for step in plan.steps() {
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
                    prop_assert!(!skipped.contains(&(URL_ALIAS.into(), l.path.clone())), "{step:?}");
                    if let Some(item) = item_of_path(&l.path) {
                        prop_assert!(!skipped.contains(&(ITEM.into(), item.to_string())), "{step:?}");
                    }
                }
                PublishStep::DeleteAlias { id } if !alias_records.contains(id) => {
                    // A cascade: its item is deleted, so not skipped, and a
                    // skipped staged alias is never what it deletes.
                    let item = item_of_path(any_alias_source(&s, *id).unwrap()).unwrap();
                    prop_assert!(!skipped.contains(&(ITEM.into(), item.to_string())), "{step:?}");
                    if let Some(a) = staged_alias(&s, *id) {
                        prop_assert!(!skipped.contains(&(URL_ALIAS.into(), a.alias.clone())), "{step:?}");
                    }
                }
                PublishStep::DeleteMenuLink { id } if !link_records.contains(id) => {
                    prop_assert!(!skipped.contains(&(MENU_LINK.into(), id.to_string())), "{step:?}");
                    if let Some(item) = item_of_path(any_link_path(&s, *id).unwrap()) {
                        prop_assert!(!skipped.contains(&(ITEM.into(), item.to_string())), "{step:?}");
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
            if s.live.items.iter().any(|l| l.group == i.group && l.id != i.id && l.changed >= i.staged_at) {
                prop_assert!(reported(ITEM, &i.id.to_string(), false), "live modified {i:?}");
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
            if let Deletion::Item { id, deleted_at } = d
                && let Some(l) = s.live.items.iter().find(|l| l.id == *id)
            {
                if others(&OtherTouch::ItemGroup { group: l.group }) {
                    prop_assert!(reported(ITEM, &id.to_string(), true), "cross stage deletion {d:?}");
                }
                if l.changed >= *deleted_at {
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
    fn the_published_state_has_no_new_dangling_reference(raw in raw(), resolution in resolution()) {
        let s = build(&raw);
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

    /// After any plan no item id is on Live twice, and no logical item gains
    /// a second Live row: a stage's change to a Live item publishes as a
    /// revision of it, and a copy (of a Live item, or of another staged
    /// item) is never moved beside its original.
    #[test]
    fn no_item_or_logical_item_is_on_live_twice_after_a_plan(raw in raw(), resolution in resolution()) {
        let s = build(&raw);
        let plan = plan_publish(&s, &resolution);
        let group_of = |id: Uuid| s.items.iter().find(|i| i.id == id).map(|i| i.group);
        let mut rows: Vec<(Uuid, Uuid)> = s.live.items.iter().map(|l| (l.id, l.group)).collect();
        // Live rows per logical item, counted: a group already doubled on
        // Live (bad data the generator allows) must not get a third row.
        let per_group = |rows: &[(Uuid, Uuid)]| -> BTreeMap<Uuid, usize> {
            let mut counts = BTreeMap::new();
            for (_, g) in rows {
                *counts.entry(*g).or_insert(0) += 1;
            }
            counts
        };
        let before = per_group(&rows);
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
            let allowed = before.get(&group).copied().unwrap_or(0).max(1);
            prop_assert!(
                count <= allowed,
                "logical item {group} has {count} Live rows after the plan, {allowed} allowed"
            );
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
