#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The Rust stage publish plan against its Lean model (B400f).
//!
//! `verification/Trovato/StagePublish.lean` models `stage/plan.rs`;
//! `verification/Trovato/StagePublishTheorems.lean` proves what a plan
//! guarantees. Those proofs carry over to the Rust only as far as the two make
//! the same plan, and this test checks that: it starts the model's oracle,
//! `trovato_spec --publish`, streams generated snapshots and resolutions to it
//! one JSON line at a time, and compares each plan with
//! [`plan_publish`]'s: the outcome, every conflict in order and every step in
//! order.
//!
//! Skipped (each test returns at once, passing) unless `TROVATO_SPEC_BIN`
//! names the oracle. CI's Lean job always sets it:
//!
//! ```sh
//! cd verification && lake build
//! TROVATO_SPEC_BIN=$PWD/.lake/build/bin/trovato_spec PROPTEST_CASES=20000 \
//!   cargo test -p trovato-kernel --test stage_publish_lean_differential_test -- --nocapture
//! ```
//!
//! A mismatch prints the case as JSON: feed that line to
//! `trovato_spec --publish` to see the model's plan.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use proptest::prelude::*;
use proptest::test_runner::{Config, TestCaseError, TestRunner};
use serde_json::{Value, json};
use trovato_kernel::stage::plan::{
    Deletion, HostedTranslation, ITEM, LiveAlias, LiveConfig, LiveCurrent, LiveItem, LiveMenuLink,
    LiveRow, LiveState, MENU_LINK, OtherStageTouch, OtherTouch, ParentLink, PendingRevision,
    PublishPlan, PublishSnapshot, PublishStep, StagedAlias, StagedConfig, StagedItem,
    StagedMenuLink, URL_ALIAS, item_of_path, item_paths, plan_publish,
};
use trovato_kernel::stage::{ConflictResolution, ConflictType, Resolution};
use uuid::Uuid;

/// The oracle, started once per test.
struct Oracle {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl Oracle {
    /// `None` when `TROVATO_SPEC_BIN` is not set.
    fn start() -> Option<Self> {
        let Ok(bin) = std::env::var("TROVATO_SPEC_BIN") else {
            eprintln!("skipped: TROVATO_SPEC_BIN is not set (see verification/README.md)");
            return None;
        };
        let mut child = Command::new(&bin)
            .arg("--publish")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap_or_else(|e| panic!("start the Lean oracle {bin}: {e}"));
        let stdin = child.stdin.take().expect("stdin");
        let stdout = BufReader::new(child.stdout.take().expect("stdout"));
        Some(Self {
            child,
            stdin,
            stdout,
        })
    }

    /// The model's plan for one case.
    fn ask(&mut self, line: &str) -> Value {
        writeln!(self.stdin, "{line}").expect("write to the oracle");
        self.stdin.flush().expect("flush to the oracle");
        let mut answer = String::new();
        self.stdout
            .read_line(&mut answer)
            .expect("read from the oracle");
        assert!(!answer.is_empty(), "the oracle closed its output on {line}");
        serde_json::from_str(&answer)
            .unwrap_or_else(|e| panic!("the oracle wrote {answer:?} for {line}: {e}"))
    }
}

impl Drop for Oracle {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

// ---------------------------------------------------------------------------
// The generator
// ---------------------------------------------------------------------------

/// How many items the pool has. Small, so ids, paths and stages collide.
const POOL: usize = 6;
/// How many rows of each kind a stage or Live has at most.
const ROWS: usize = 5;
const LANGUAGES: [&str; 2] = ["en", "fr"];
const CONFIG_IDS: [&str; 3] = ["t0", "t1", "t2"];

/// Pool item `n`. The digits hold letters, so its upper case path differs.
fn item(n: usize) -> Uuid {
    Uuid::from_u128(0x0193_a5a0_abcd_7000_8000_0000_0000_00f0 + n as u128)
}

fn id(n: usize) -> Uuid {
    Uuid::from_u128(n as u128)
}

/// Row `n` of a kind: staged ones from the base, Live ones from 500 above.
fn row_id(base: usize, n: usize) -> Uuid {
    id(base + n)
}

const STAGED_ALIAS: usize = 1000;
const LIVE_ALIAS: usize = 1500;
const STAGED_LINK: usize = 2000;
const LIVE_LINK: usize = 2500;
/// Links above the staged ones that no deletion names: on Live, on another
/// stage, and one the snapshot does not know.
const PARENT_LINK: usize = 2600;

/// The alias paths. The last is spelled like the path of pool item 0, which
/// nothing refuses.
fn alias_text(n: usize) -> String {
    match n {
        3 => format!("/item/{}", item(0)),
        n => format!("/a{n}"),
    }
}

/// Where a pool item is.
#[derive(Debug, Clone, Copy)]
enum Place {
    Live {
        changed: i64,
        legacy: bool,
        revision: Option<usize>,
    },
    Staged {
        staged_at: i64,
    },
    Elsewhere,
}

fn place() -> impl Strategy<Value = Place> {
    prop_oneof![
        5 => (0..12i64, prop::bool::weighted(0.2), prop::option::weighted(0.9, 0..2usize))
            .prop_map(|(changed, legacy, revision)| Place::Live { changed, legacy, revision }),
        3 => (0..12i64).prop_map(|staged_at| Place::Staged { staged_at }),
        1 => Just(Place::Elsewhere),
    ]
}

/// A path to pool item `n`, in any form `item_of_path` reads.
fn item_path() -> impl Strategy<Value = String> {
    (0..POOL, 0..4usize).prop_map(|(n, form)| item_paths(item(n))[form].clone())
}

/// Text near an item path that is none: mixed case, braces, a digit short.
fn near_item_path() -> impl Strategy<Value = String> {
    (0..POOL, 0..4u8).prop_map(|(n, form)| {
        let id = item(n).to_string();
        match form {
            0 => format!("/item/{}{}", id[..9].to_uppercase(), &id[9..]),
            1 => format!("/item/{{{id}}}"),
            2 => format!("/item/{}", &id[1..]),
            _ => format!("/items/{id}"),
        }
    })
}

/// Where a menu link leads.
fn path() -> impl Strategy<Value = String> {
    prop_oneof![
        8 => item_path(),
        6 => (0..4usize).prop_map(alias_text),
        1 => near_item_path(),
        1 => Just("/contact".to_string()),
    ]
}

/// Where an alias leads.
fn source() -> impl Strategy<Value = String> {
    prop_oneof![
        12 => item_path(),
        1 => near_item_path(),
        1 => Just("/contact".to_string()),
    ]
}

/// The site a row names: most name one, as the loader reads them.
fn tenant() -> impl Strategy<Value = Option<Uuid>> {
    prop_oneof![
        6 => Just(Some(id(900))),
        2 => Just(Some(id(901))),
        1 => Just(None),
    ]
}

/// The link a staged one hangs under: a staged one (which may be itself, not be
/// there, or close a loop), a Live one the stage may delete, a Live one it
/// leaves alone, one on another stage, or one the snapshot knows nothing of.
fn parent_link() -> impl Strategy<Value = Option<Uuid>> {
    prop_oneof![
        4 => Just(None),
        5 => (0..ROWS).prop_map(|n| Some(row_id(STAGED_LINK, n))),
        3 => (0..ROWS).prop_map(|n| Some(row_id(LIVE_LINK, n))),
        2 => (0..3usize).prop_map(|n| Some(row_id(PARENT_LINK, n))),
    ]
}

/// A recorded deletion's base version, if it names one.
fn version() -> impl Strategy<Value = Option<u8>> {
    prop::option::weighted(0.7, 0..2u8)
}

fn touch() -> impl Strategy<Value = OtherStageTouch> {
    let touch = prop_oneof![
        4 => (0..POOL).prop_map(|n| OtherTouch::ItemGroup { group: item(n) }),
        1 => (0..POOL).prop_map(|n| OtherTouch::ItemGroup { group: legacy_group(n) }),
        3 => (0..4usize, 0..2usize).prop_map(|(a, l)| OtherTouch::Alias {
            alias: alias_text(a),
            language: LANGUAGES[l].to_string(),
        }),
        1 => (0..3usize).prop_map(|c| OtherTouch::Config {
            entity_type: "item_type".to_string(),
            entity_id: CONFIG_IDS[c].to_string(),
        }),
    ];
    // Stage 300 is the one published, whose own touches count for nothing.
    (prop_oneof![8 => 200..203usize, 1 => Just(300usize)], touch).prop_map(|(stage, touch)| {
        OtherStageTouch {
            stage_id: id(stage),
            touch,
        }
    })
}

/// The group of an item config import wrote before groups were ids.
fn legacy_group(n: usize) -> Uuid {
    id(100 + n)
}

type AliasDraw = (usize, usize, String, Option<Uuid>);
type LinkDraw = (String, Option<Uuid>, Option<Uuid>);

fn alias_draw() -> impl Strategy<Value = AliasDraw> {
    (0..4usize, 0..2usize, source(), tenant())
}

fn link_draw() -> impl Strategy<Value = LinkDraw> {
    (path(), parent_link(), tenant())
}

/// The rows of a case, before the rows a database could not hold are dropped.
#[derive(Debug, Clone)]
struct Rows {
    places: Vec<Place>,
    staged_aliases: Vec<AliasDraw>,
    live_aliases: Vec<AliasDraw>,
    staged_links: Vec<LinkDraw>,
    /// The parent is that of the link in `PublishSnapshot::parents`.
    live_links: Vec<LinkDraw>,
}

/// What the stage records and what other stages and Live hold.
#[derive(Debug, Clone)]
struct Records {
    /// Per pool item: deleted at, and the base revision if any.
    items: Vec<Option<(i64, Option<usize>)>>,
    /// Per Live row: whether its deletion is recorded, with which base, and the
    /// version the row has.
    aliases: Vec<(bool, Option<u8>, u8)>,
    links: Vec<(bool, Option<u8>, u8)>,
    others: usize,
    config: Vec<(usize, Option<i64>)>,
    live_config: Vec<(usize, i64)>,
    touches: Vec<OtherStageTouch>,
    /// Per pool item: a pending revision, its base if any, when it was staged.
    revisions: Vec<Option<(Option<usize>, i64)>>,
    categories: bool,
    /// Translations: of which pool item, and whether each was added or changed
    /// after the stage recorded that item's deletion.
    translations: Vec<(usize, bool)>,
}

fn rows() -> impl Strategy<Value = Rows> {
    (
        prop::collection::vec(place(), POOL),
        prop::collection::vec(alias_draw(), 0..=ROWS),
        prop::collection::vec(alias_draw(), 0..=ROWS),
        prop::collection::vec(link_draw(), 0..=ROWS),
        prop::collection::vec(link_draw(), 0..=ROWS),
    )
        .prop_map(
            |(places, staged_aliases, live_aliases, staged_links, live_links)| Rows {
                places,
                staged_aliases,
                live_aliases,
                staged_links,
                live_links,
            },
        )
}

fn records() -> impl Strategy<Value = Records> {
    let deletion = || (prop::bool::weighted(0.35), version(), 0..2u8);
    (
        prop::collection::vec(
            prop::option::weighted(0.4, (0..12i64, prop::option::of(0..2usize))),
            POOL,
        ),
        prop::collection::vec(deletion(), ROWS),
        prop::collection::vec(deletion(), ROWS),
        0..2usize,
        prop::collection::vec((0..3usize, prop::option::weighted(0.8, 0..12i64)), 0..2),
        prop::collection::vec((0..3usize, 0..12i64), 0..3),
        prop::collection::vec(touch(), 0..4),
        prop::collection::vec(
            prop::option::weighted(0.25, (prop::option::weighted(0.9, 0..2usize), 0..12i64)),
            POOL,
        ),
        prop::bool::weighted(0.05),
        prop::collection::vec((0..POOL, prop::bool::weighted(0.3)), 0..3),
    )
        .prop_map(
            |(
                items,
                aliases,
                links,
                others,
                config,
                live_config,
                touches,
                revisions,
                categories,
                translations,
            )| {
                Records {
                    items,
                    aliases,
                    links,
                    others,
                    config,
                    live_config,
                    touches,
                    revisions,
                    categories,
                    translations,
                }
            },
        )
}

/// A revision an item can have as its current one.
fn revision(n: usize) -> Uuid {
    id(4000 + n)
}

/// The draws of `rows` whose path and language no earlier one has.
fn unique_aliases(rows: &[AliasDraw]) -> impl Iterator<Item = (usize, &AliasDraw)> {
    let mut seen = BTreeSet::new();
    rows.iter()
        .enumerate()
        .filter(move |(_, (a, l, _, t))| seen.insert((*a, *l, *t)))
}

/// The snapshot a database holding these rows gives: each id in one place,
/// one alias per path, language and site, one record per deletion.
fn build(rows: &Rows, records: &Records) -> PublishSnapshot {
    let mut live = LiveState::default();
    let mut items = Vec::new();
    let mut deletions = Vec::new();
    let mut revisions = Vec::new();
    for (n, place) in rows.places.iter().enumerate() {
        let title = format!("Item {n}");
        let mut group = item(n);
        match *place {
            Place::Live {
                changed,
                legacy,
                revision: current,
            } => {
                if legacy {
                    group = legacy_group(n);
                }
                live.items.push(LiveItem {
                    id: item(n),
                    group,
                    changed,
                    title: title.clone(),
                });
                live.current.push(LiveCurrent {
                    item: item(n),
                    revision: current.map(revision),
                });
            }
            Place::Staged { staged_at } => items.push(StagedItem {
                id: item(n),
                group,
                staged_at,
                title: title.clone(),
            }),
            Place::Elsewhere => {}
        }
        if let Some((deleted_at, base)) = records.items[n] {
            deletions.push(Deletion::Item {
                id: item(n),
                deleted_at,
                base: base.map(revision),
            });
        }
        if let Some((base, staged_at)) = records.revisions[n] {
            revisions.push(PendingRevision {
                item: item(n),
                group,
                revision: id(5000 + n),
                base: base.map(revision),
                staged_at,
                title,
            });
        }
    }
    let aliases = unique_aliases(&rows.staged_aliases)
        .map(|(n, (a, l, source, tenant))| StagedAlias {
            id: row_id(STAGED_ALIAS, n),
            alias: alias_text(*a),
            language: LANGUAGES[*l].to_string(),
            source: source.clone(),
            tenant: *tenant,
        })
        .collect();
    let row = |entity: &str, id, version, label: &str, tenant| LiveRow {
        entity_type: entity.to_string(),
        id,
        version: format!("v{version}"),
        label: label.to_string(),
        changed: 7,
        tenant,
        item: None,
    };
    let base = |b: Option<u8>| b.map(|b| format!("v{b}"));
    for (n, (a, _, source, tenant)) in unique_aliases(&rows.live_aliases) {
        let alias = LiveAlias {
            id: row_id(LIVE_ALIAS, n),
            alias: alias_text(*a),
            source: source.clone(),
            tenant: *tenant,
        };
        let (recorded, version, has) = records.aliases[n];
        if recorded {
            deletions.push(Deletion::UrlAlias {
                id: alias.id,
                base: base(version),
            });
            if version.is_some() {
                live.rows
                    .push(row(URL_ALIAS, alias.id, has, &alias.alias, *tenant));
            }
        }
        live.aliases.push(alias);
    }
    let menu_links = rows
        .staged_links
        .iter()
        .enumerate()
        .map(|(n, (path, parent, tenant))| StagedMenuLink {
            page: None,
            id: row_id(STAGED_LINK, n),
            path: path.clone(),
            parent: *parent,
            tenant: *tenant,
        })
        .collect();
    let above = |id, parent, live| ParentLink {
        id,
        parent,
        live,
        title: String::new(),
    };
    let mut parents = Vec::new();
    for (n, (path, parent, tenant)) in rows.live_links.iter().enumerate() {
        let id = row_id(LIVE_LINK, n);
        parents.push(above(id, *parent, true));
        let (recorded, version, has) = records.links[n];
        if recorded {
            deletions.push(Deletion::MenuLink {
                id,
                base: base(version),
            });
            if version.is_some() {
                live.rows.push(row(MENU_LINK, id, has, "A link", *tenant));
            }
        }
        live.menu_links.push(LiveMenuLink {
            page: None,
            id,
            path: path.clone(),
            tenant: *tenant,
        });
    }
    parents.push(above(row_id(PARENT_LINK, 0), None, true));
    parents.push(above(row_id(PARENT_LINK, 1), None, false));
    for n in 0..records.others {
        deletions.push(Deletion::Other {
            entity_type: "category".to_string(),
            entity_id: format!("term{n}"),
        });
    }
    let mut seen = BTreeSet::new();
    let config = records
        .config
        .iter()
        .filter(|(c, _)| seen.insert(*c))
        .map(|(c, staged_at)| StagedConfig {
            entity_type: "item_type".to_string(),
            entity_id: CONFIG_IDS[*c].to_string(),
            staged_at: *staged_at,
        })
        .collect();
    live.config = records
        .live_config
        .iter()
        .map(|(c, changed)| LiveConfig {
            entity_type: "item_type".to_string(),
            entity_id: CONFIG_IDS[*c].to_string(),
            changed: *changed,
        })
        .collect();
    let categories = if records.categories {
        vec![trovato_kernel::stage::plan::StagedCategory {
            id: "term9".to_string(),
        }]
    } else {
        Vec::new()
    };
    PublishSnapshot {
        stage_id: id(300),
        config,
        categories,
        items,
        aliases,
        menu_links,
        deletions,
        live,
        other_stages: records.touches.clone(),
        revisions,
        parents,
        translations: records
            .translations
            .iter()
            .enumerate()
            .map(|(n, (of, since_deletion))| HostedTranslation {
                original: item(*of),
                id: id(6000 + n),
                language: LANGUAGES[n % 2].to_string(),
                title: format!("Translation {n}"),
                revision: Some(id(6500 + n)),
                changed: 1,
                since_deletion: *since_deletion,
            })
            .collect(),
    }
}

/// Every key a per entity resolution could name.
fn resolution_keys() -> Vec<String> {
    let mut keys: Vec<String> = (0..POOL).map(|n| format!("item:{}", item(n))).collect();
    keys.extend((0..4).map(|a| format!("url_alias:{}", alias_text(a))));
    keys.extend(CONFIG_IDS.iter().map(|c| format!("item_type:{c}")));
    for n in 0..ROWS {
        keys.push(format!("url_alias:{}", row_id(LIVE_ALIAS, n)));
        keys.push(format!("menu_link:{}", row_id(LIVE_LINK, n)));
        keys.push(format!("menu_link:{}", row_id(STAGED_LINK, n)));
    }
    keys
}

fn resolution() -> impl Strategy<Value = ConflictResolution> {
    let keys = resolution_keys();
    // Each key is named with a choice, or left out, which is a Skip.
    let choice = prop_oneof![
        5 => Just(Some(Resolution::Overwrite)),
        2 => Just(Some(Resolution::Skip)),
        2 => Just(None),
    ];
    let per_entity = prop::collection::vec(choice, keys.len()).prop_map(move |choices| {
        ConflictResolution::PerEntity(
            keys.iter()
                .cloned()
                .zip(choices)
                .filter_map(|(k, c)| Some((k, c?)))
                .collect::<HashMap<_, _>>(),
        )
    });
    prop_oneof![
        1 => Just(ConflictResolution::Cancel),
        2 => Just(ConflictResolution::SkipAll),
        2 => Just(ConflictResolution::OverwriteAll),
        5 => per_entity,
    ]
}

/// The snapshot of a quiet publish: nothing changed anywhere since the stage's
/// rows were made, and they lead to items that are there. Random rows almost
/// always conflict somewhere, so without these a plan without a conflict, which
/// Cancel carries out whole, would hardly be drawn.
fn quiet(mut s: PublishSnapshot) -> PublishSnapshot {
    s.other_stages.clear();
    s.config.clear();
    for t in &mut s.translations {
        t.since_deletion = false;
    }
    for d in &mut s.deletions {
        match d {
            Deletion::Item {
                deleted_at, base, ..
            } => {
                *deleted_at = 100;
                *base = None;
            }
            Deletion::UrlAlias { id, base } | Deletion::MenuLink { id, base } => {
                if let Some(row) = s.live.rows.iter().find(|r| r.id == *id) {
                    *base = Some(row.version.clone());
                }
            }
            Deletion::Other { .. } => {}
        }
    }
    let gone: BTreeSet<Uuid> = s
        .deletions
        .iter()
        .filter_map(|d| match d {
            Deletion::Item { id, .. } => Some(*id),
            _ => None,
        })
        .collect();
    let current: BTreeMap<Uuid, Option<Uuid>> = s
        .live
        .current
        .iter()
        .map(|c| (c.item, c.revision))
        .collect();
    s.revisions
        .retain(|r| current.contains_key(&r.item) && !gone.contains(&r.item));
    for r in &mut s.revisions {
        r.base = current[&r.item];
        r.staged_at = 100;
    }
    let there: BTreeSet<Uuid> = current
        .keys()
        .copied()
        .chain(s.items.iter().map(|i| i.id))
        .chain(gone.iter().copied())
        .collect();
    let leads = |path: &str| item_of_path(path).is_none_or(|i| there.contains(&i));
    s.aliases.retain(|a| leads(&a.source));
    s.menu_links.retain(|l| leads(&l.path));
    let live: BTreeSet<Uuid> = s.parents.iter().filter(|p| p.live).map(|p| p.id).collect();
    let staged: Vec<Uuid> = s.menu_links.iter().map(|l| l.id).collect();
    for l in &mut s.menu_links {
        // Under a Live link, or a staged one above it in the list.
        l.parent = l
            .parent
            .filter(|p| live.contains(p) || (staged.contains(p) && *p < l.id));
    }
    s
}

fn case() -> impl Strategy<Value = (PublishSnapshot, ConflictResolution)> {
    (rows(), records(), resolution(), prop::bool::weighted(0.15)).prop_map(
        |(rows, records, r, calm)| {
            let snapshot = build(&rows, &records);
            (if calm { quiet(snapshot) } else { snapshot }, r)
        },
    )
}

// ---------------------------------------------------------------------------
// Comparing
// ---------------------------------------------------------------------------

fn case_json(snapshot: &PublishSnapshot, resolution: &ConflictResolution) -> Value {
    json!({ "snapshot": snapshot, "resolution": resolution })
}

/// The Rust plan as the oracle writes one: without the conflicts' labels.
fn plan_json(plan: &PublishPlan) -> Value {
    let mut plan = serde_json::to_value(plan).expect("a plan is JSON");
    for conflict in plan["conflicts"].as_array_mut().expect("conflicts") {
        conflict
            .as_object_mut()
            .expect("a conflict")
            .remove("label");
    }
    plan
}

/// `None` when the Rust and the model make the same plan, else a report.
fn disagreement(case: &Value, rust: &Value, lean: &Value) -> Option<String> {
    (rust != lean).then(|| {
        format!(
            "the Rust publish plan and the Lean model's disagree\n  Rust: {rust}\n  Lean: {lean}\n  case: {case}"
        )
    })
}

/// What the generated cases covered: how many cases had each thing.
#[derive(Default)]
struct Counts {
    cases: u64,
    seen: BTreeMap<&'static str, u64>,
}

/// The things at least a quarter of the cases must have.
const COMMON: [&str; 4] = [
    "a conflict",
    "a conflict the resolution skips",
    "a deleted item a Live alias leads to",
    "a deleted item a menu link leads to",
];

/// The things at least one case in a hundred must have.
const COVERED: [&str; 25] = [
    "cancelled",
    "cancel without a conflict",
    "conflict cross_stage",
    "conflict live_modified",
    "conflict missing_target",
    "conflict needed_by_skipped",
    "conflict on config",
    "conflict on an item",
    "conflict on an alias path",
    "conflict on an alias row",
    "conflict on a menu link",
    "a menu link held for its parent",
    "step move_item",
    "step delete_item",
    "step publish_revision",
    "step move_alias",
    "step delete_alias",
    "step move_menu_link",
    "step delete_menu_link",
    "step discard_deletion",
    "a link moved under a moved one",
    "a recorded row deletion not carried out",
    "a menu loop on the stage",
    "a deletion in conflict for a translation alone",
    "a translation gone with its item",
];

/// Whether staged links hang under each other in a loop.
fn has_loop(s: &PublishSnapshot) -> bool {
    let parent = |id: Uuid| s.menu_links.iter().find(|l| l.id == id)?.parent;
    s.menu_links.iter().any(|l| {
        let mut at = l.parent;
        for _ in 0..s.menu_links.len() {
            let Some(up) = at else { return false };
            if up == l.id {
                return true;
            }
            at = parent(up);
        }
        false
    })
}

impl Counts {
    fn add(&mut self, s: &PublishSnapshot, r: &ConflictResolution, plan: &PublishPlan) {
        let mut had: BTreeSet<&'static str> = BTreeSet::new();
        if !plan.conflicts().is_empty() {
            had.insert("a conflict");
        } else if matches!(r, ConflictResolution::Cancel) {
            had.insert("cancel without a conflict");
        }
        if matches!(plan, PublishPlan::Cancelled { .. }) {
            had.insert("cancelled");
        }
        for c in plan.conflicts() {
            if r.resolution_for(&c.entity_type, &c.entity_id) == Some(Resolution::Skip) {
                had.insert("a conflict the resolution skips");
            }
            let kind = match &c.conflict_type {
                ConflictType::CrossStage { .. } => "conflict cross_stage",
                ConflictType::LiveModified { .. } => "conflict live_modified",
                ConflictType::MissingTarget { target } => {
                    if target.starts_with("menu_link:") {
                        had.insert("a menu link held for its parent");
                    }
                    "conflict missing_target"
                }
                ConflictType::NeededBySkipped { .. } => "conflict needed_by_skipped",
            };
            had.insert(kind);
            had.insert(match c.entity_type.as_str() {
                ITEM => "conflict on an item",
                URL_ALIAS if c.entity_id.starts_with('/') => "conflict on an alias path",
                URL_ALIAS => "conflict on an alias row",
                MENU_LINK => "conflict on a menu link",
                _ => "conflict on config",
            });
        }
        // Deleted by the plan, not only recorded: a cancelled or skipped
        // deletion takes nothing with it.
        let deleted: BTreeSet<Uuid> = plan
            .steps()
            .iter()
            .filter_map(|step| match step {
                PublishStep::DeleteItem { id } => Some(*id),
                _ => None,
            })
            .collect();
        let leads = |path: &str| item_of_path(path).is_some_and(|i| deleted.contains(&i));
        if s.live.aliases.iter().any(|a| leads(&a.source)) {
            had.insert("a deleted item a Live alias leads to");
        }
        if s.live.menu_links.iter().any(|l| leads(&l.path)) {
            had.insert("a deleted item a menu link leads to");
        }
        if s.translations.iter().any(|t| deleted.contains(&t.original)) {
            had.insert("a translation gone with its item");
        }
        // The same case without the change to the translations has no such
        // conflict on that item.
        let live_modified = |plan: &PublishPlan| -> BTreeSet<String> {
            plan.conflicts()
                .iter()
                .filter(|c| c.entity_type == ITEM)
                .filter(|c| matches!(c.conflict_type, ConflictType::LiveModified { .. }))
                .map(|c| c.entity_id.clone())
                .collect()
        };
        if s.translations.iter().any(|t| t.since_deletion) {
            let mut before = s.clone();
            before.translations.clear();
            if live_modified(plan) != live_modified(&plan_publish(&before, r)) {
                had.insert("a deletion in conflict for a translation alone");
            }
        }
        if has_loop(s) {
            had.insert("a menu loop on the stage");
        }
        let steps: BTreeSet<&PublishStep> = plan.steps().iter().collect();
        for step in &steps {
            let kind = match step {
                PublishStep::MoveItem { .. } => "step move_item",
                PublishStep::DeleteItem { .. } => "step delete_item",
                PublishStep::PublishRevision { .. } => "step publish_revision",
                PublishStep::MoveAlias { .. } => "step move_alias",
                PublishStep::DeleteAlias { .. } => "step delete_alias",
                PublishStep::MoveMenuLink { id } => {
                    let parent = s.menu_links.iter().find(|l| l.id == *id).unwrap().parent;
                    if parent.is_some_and(|id| steps.contains(&PublishStep::MoveMenuLink { id })) {
                        had.insert("a link moved under a moved one");
                    }
                    "step move_menu_link"
                }
                PublishStep::DeleteMenuLink { .. } => "step delete_menu_link",
                PublishStep::DiscardDeletion { .. } => "step discard_deletion",
                PublishStep::PublishConfig { .. } | PublishStep::PublishCategory { .. } => {
                    panic!("config and categories are never planned: {step:?}")
                }
            };
            had.insert(kind);
        }
        let undone = s.deletions.iter().any(|d| match d {
            Deletion::UrlAlias { id, .. } => !steps.contains(&PublishStep::DeleteAlias { id: *id }),
            Deletion::MenuLink { id, .. } => {
                !steps.contains(&PublishStep::DeleteMenuLink { id: *id })
            }
            _ => false,
        });
        if undone && matches!(plan, PublishPlan::Writes { .. }) {
            had.insert("a recorded row deletion not carried out");
        }
        self.cases += 1;
        for what in had {
            *self.seen.entry(what).or_default() += 1;
        }
    }
}

#[test]
fn the_rust_plan_and_the_lean_plan_agree_on_generated_cases() {
    let Some(oracle) = Oracle::start() else {
        return;
    };
    let oracle = RefCell::new(oracle);
    let counts = RefCell::new(Counts::default());
    // PROPTEST_CASES sets the number of cases (256 when unset).
    let config = Config {
        failure_persistence: None,
        ..Config::default()
    };
    let cases = config.cases;
    let mut runner = TestRunner::new(config);
    let result = runner.run(&case(), |(snapshot, resolution)| {
        let plan = plan_publish(&snapshot, &resolution);
        let case = case_json(&snapshot, &resolution);
        let lean = oracle.borrow_mut().ask(&case.to_string());
        counts.borrow_mut().add(&snapshot, &resolution, &plan);
        match disagreement(&case, &plan_json(&plan), &lean) {
            None => Ok(()),
            Some(report) => Err(TestCaseError::fail(report)),
        }
    });
    if let Err(e) = result {
        panic!("{e}");
    }

    let c = counts.into_inner();
    println!(
        "{} generated cases ({cases} asked for), each planned alike by Rust and Lean",
        c.cases
    );
    for (floor, whats) in [(25.0, &COMMON[..]), (1.0, &COVERED[..])] {
        for what in whats {
            let n = c.seen.get(what).copied().unwrap_or(0);
            let pct = 100.0 * n as f64 / c.cases.max(1) as f64;
            println!("  {what:<42} {n:>9}  {pct:>5.1}%");
            // A few cases say nothing of a share.
            assert!(
                c.cases < 1000 || pct >= floor,
                "the generator should give {what} in at least {floor}% of cases, not {pct:.1}%"
            );
        }
    }
}

/// The case the "Skip wins" rule was made for, by hand: an undo deletes a
/// page and its alias, the alias was edited on Live since, and the editor
/// overwrites the page and skips the alias. Both models keep both.
#[test]
fn a_skipped_alias_keeps_its_page_in_both() {
    let Some(mut oracle) = Oracle::start() else {
        return;
    };
    let page = item(0);
    let alias = row_id(LIVE_ALIAS, 0);
    let snapshot = PublishSnapshot {
        stage_id: id(300),
        deletions: vec![
            Deletion::Item {
                id: page,
                deleted_at: 9,
                base: Some(revision(0)),
            },
            Deletion::UrlAlias {
                id: alias,
                base: Some("v0".to_string()),
            },
        ],
        live: LiveState {
            items: vec![LiveItem {
                id: page,
                group: page,
                changed: 1,
                title: "Page".to_string(),
            }],
            aliases: vec![LiveAlias {
                id: alias,
                alias: "/page".to_string(),
                source: format!("/item/{page}"),
                tenant: None,
            }],
            current: vec![LiveCurrent {
                item: page,
                revision: Some(revision(0)),
            }],
            rows: vec![LiveRow {
                entity_type: URL_ALIAS.to_string(),
                id: alias,
                version: "v1".to_string(),
                label: "/page".to_string(),
                changed: 12,
                tenant: None,
                item: None,
            }],
            ..LiveState::default()
        },
        ..PublishSnapshot::default()
    };
    let choice = |alias_choice| {
        ConflictResolution::PerEntity(HashMap::from([
            (format!("item:{page}"), Resolution::Overwrite),
            (format!("url_alias:{alias}"), alias_choice),
        ]))
    };
    for (resolution, steps) in [
        (choice(Resolution::Skip), 0),
        (choice(Resolution::Overwrite), 2),
        (ConflictResolution::OverwriteAll, 2),
        (ConflictResolution::SkipAll, 0),
        (ConflictResolution::Cancel, 0),
    ] {
        let plan = plan_publish(&snapshot, &resolution);
        assert_eq!(plan.steps().len(), steps, "{resolution:?}: {plan:?}");
        let case = case_json(&snapshot, &resolution);
        let lean = oracle.ask(&case.to_string());
        if let Some(report) = disagreement(&case, &plan_json(&plan), &lean) {
            panic!("{report}");
        }
    }
}
