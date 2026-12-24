//! Properties of [`apply_save`] and [`validate_workflow`] over random
//! workflows, permission sets and sequences of saves (`proptest`;
//! `PROPTEST_CASES` sets the count), and the seeded `editorial` workflow
//! compared, case by case, with the rules it has always had.
//!
//! Each property works the answer out again from the workflow's own lists, not
//! from the methods [`apply_save`] uses.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use proptest::prelude::*;
use serde_json::json;
use uuid::Uuid;

use super::*;

// ─────────────────────────────────────────────────────────────────────────────
// Generators
// ─────────────────────────────────────────────────────────────────────────────

/// The three meanings a state may have: `(published, default_revision)`.
const KINDS: [(bool, bool); 3] = [(false, false), (true, true), (false, true)];

fn state(n: usize, (published, default_revision): (bool, bool)) -> State {
    State {
        id: format!("s{n}"),
        label: format!("State {n}"),
        published,
        default_revision,
    }
}

fn transition(n: usize, from: Vec<usize>, to: usize) -> Transition {
    Transition {
        id: format!("t{n}"),
        label: format!("Transition {n}"),
        from: from.into_iter().map(|s| format!("s{s}")).collect(),
        to: format!("s{to}"),
    }
}

/// A valid workflow of 2 to 8 states: at least one published, every one
/// reachable from `s0`, and up to ten transitions more than that takes.
fn workflow() -> impl Strategy<Value = ModerationWorkflow> {
    (2usize..=8).prop_flat_map(|n| {
        (
            prop::collection::vec(prop::sample::select(KINDS.to_vec()), n),
            0..n,
            // Which earlier state each state but the first is reached from.
            prop::collection::vec(any::<prop::sample::Index>(), n - 1),
            prop::collection::vec((prop::collection::vec(0..n, 1..=3), 0..n), 0..=10),
        )
            .prop_map(|(mut kinds, published, parents, extra)| {
                kinds[published] = (true, true);
                let tree = parents
                    .into_iter()
                    .enumerate()
                    .map(|(i, parent)| (vec![parent.index(i + 1)], i + 1));
                ModerationWorkflow {
                    id: "random".to_string(),
                    label: "Random".to_string(),
                    default_state: "s0".to_string(),
                    states: kinds
                        .into_iter()
                        .enumerate()
                        .map(|(i, k)| state(i, k))
                        .collect(),
                    transitions: tree
                        .chain(extra)
                        .enumerate()
                        .map(|(i, (from, to))| transition(i, from, to))
                        .collect(),
                }
            })
    })
}

/// One save of a sequence: what it asks for, and which transitions its user
/// holds, a bit for each.
#[derive(Debug, Clone)]
struct Save {
    asks: Asks,
    holds: u32,
}

#[derive(Debug, Clone)]
enum Asks {
    State(String),
    Status(i16),
    Nothing,
}

impl Asks {
    fn request(&self) -> Request<'_> {
        match self {
            Self::State(state) => Request::State(state),
            Self::Status(status) => Request::Status(*status),
            Self::Nothing => Request::Unnamed,
        }
    }
}

fn save() -> impl Strategy<Value = Save> {
    let asks = prop_oneof![
        // `s8` is a state no generated workflow has.
        4 => (0usize..=8).prop_map(|s| Asks::State(format!("s{s}"))),
        2 => (0i16..=1).prop_map(Asks::Status),
        1 => Just(Asks::Nothing),
    ];
    // Every transition, none, or any of them.
    let holds = prop_oneof![2 => Just(u32::MAX), 1 => Just(0), 4 => any::<u32>()];
    (asks, holds).prop_map(|(asks, holds)| Save { asks, holds })
}

/// The permissions `holds` picks from `workflow`'s transitions, spelled out.
fn permissions(workflow: &ModerationWorkflow, holds: u32) -> Vec<String> {
    workflow
        .transitions
        .iter()
        .enumerate()
        .filter(|(i, _)| holds & (1 << i) != 0)
        .map(|(_, t)| format!("use {} transition {}", workflow.id, t.id))
        .collect()
}

fn person(workflow: &ModerationWorkflow, holds: u32) -> UserContext {
    UserContext::authenticated(Uuid::from_u128(7), permissions(workflow, holds))
}

/// The scheduler's principal: the `system` account and what its role grants.
fn system(workflow: &ModerationWorkflow, holds: u32) -> UserContext {
    UserContext::system(Uuid::from_u128(9), permissions(workflow, holds))
}

/// An item as the write paths keep it: the state of its latest revision and
/// the item row. Content is the number of the save that wrote it.
#[derive(Debug, Clone, PartialEq)]
struct Stored {
    state: String,
    row: Row<usize>,
}

/// A new item whose creation is content 0.
fn created(workflow: &ModerationWorkflow, user: &UserContext) -> Option<Stored> {
    let saved = apply_create(workflow, Request::Unnamed, user, 0).ok()?;
    Some(Stored {
        state: saved.state,
        row: saved.row,
    })
}

/// Where a sequence starts: a created item, or, when the workflow lets nobody
/// create one, an unpublished one in the state new items start in.
fn start(workflow: &ModerationWorkflow) -> Stored {
    created(
        workflow,
        &UserContext::administrator(Uuid::from_u128(1), vec![]),
    )
    .unwrap_or(Stored {
        state: workflow.default_state.clone(),
        row: Row {
            status: 0,
            content: 0,
        },
    })
}

/// `item` after a save of `content`: unchanged when it is refused.
fn after(
    workflow: &ModerationWorkflow,
    item: &Stored,
    asks: &Asks,
    user: &UserContext,
    content: usize,
) -> (bool, Stored) {
    match apply_save(
        workflow,
        &item.state,
        asks.request(),
        user,
        item.row.clone(),
        content,
    ) {
        Ok(saved) => (
            true,
            Stored {
                state: saved.state,
                row: saved.row,
            },
        ),
        Err(_) => (false, item.clone()),
    }
}

/// Whether `workflow` has a transition from `from` to `to` whose permission is
/// among `held`, read from its lists.
fn holds_a_transition(
    workflow: &ModerationWorkflow,
    from: &str,
    to: &str,
    held: &[String],
) -> bool {
    workflow.transitions.iter().any(|t| {
        t.from.iter().any(|f| f == from)
            && t.to == to
            && held.contains(&format!("use {} transition {}", workflow.id, t.id))
    })
}

fn flags(workflow: &ModerationWorkflow, id: &str) -> (bool, bool) {
    let state = workflow.states.iter().find(|s| s.id == id).unwrap();
    (state.published, state.default_revision)
}

/// The ways a valid workflow is made invalid.
const BREAKS: usize = 13;

/// `workflow` with one rule broken.
fn broken(mut w: ModerationWorkflow, how: usize, at: usize) -> ModerationWorkflow {
    let s = at % w.states.len();
    let t = at % w.transitions.len();
    let n = w.states.len();
    match how {
        // A state nothing leads to, of any meaning.
        0 => w.states.push(state(n, KINDS[at % 3])),
        // Two states that lead only to each other.
        1 => {
            w.states.push(state(n, KINDS[at % 3]));
            w.states.push(state(n + 1, (false, false)));
            w.transitions.push(transition(90, vec![n], n + 1));
            w.transitions.push(transition(91, vec![n + 1], n));
        }
        // A state whose only way in leaves from itself.
        2 => {
            w.states.push(state(n, KINDS[at % 3]));
            w.transitions.push(transition(90, vec![n], n));
        }
        3 => w.states[s] = state(s, (true, false)),
        4 => w.states.push(w.states[s].clone()),
        5 => w.states.iter_mut().for_each(|s| s.published = false),
        6 => w.default_state = "nowhere".to_string(),
        7 => w.transitions.push(w.transitions[t].clone()),
        // A transition with no name has no permission of its own.
        8 => w.transitions[t].id = String::new(),
        9 => w.transitions[t].id = "Publish it".to_string(),
        10 => w.transitions[t].from.push("nowhere".to_string()),
        11 => w.transitions.push(Transition {
            to: "nowhere".to_string(),
            ..transition(90, vec![s], 0)
        }),
        _ => w.transitions.push(transition(90, vec![], s)),
    }
    w
}

// ─────────────────────────────────────────────────────────────────────────────
// Properties
// ─────────────────────────────────────────────────────────────────────────────

proptest! {
    #[test]
    fn a_valid_workflow_has_no_problems(w in workflow()) {
        prop_assert_eq!(validate_workflow(&w), vec![]);
        prop_assert_eq!(problems(&json!({"workflows": [w]})), Vec::<String>::new());
    }

    /// Every invalid workflow is refused, by itself and as the stored value.
    #[test]
    fn an_invalid_workflow_is_refused(
        w in workflow(), how in 0..BREAKS, at in any::<prop::sample::Index>()
    ) {
        let w = broken(w, how, at.index(64));
        prop_assert!(!validate_workflow(&w).is_empty(), "accepted: {w:?}");
        let stored = problems(&json!({"workflows": [w]}));
        prop_assert!(!stored.is_empty(), "accepted as a stored value");
    }

    /// No state changes, and nothing is saved at all, without a transition
    /// between the two states whose permission the user holds.
    #[test]
    fn no_state_changes_without_the_transitions_permission(
        w in workflow(), saves in prop::collection::vec(save(), 1..12)
    ) {
        let mut item = start(&w);
        for (n, s) in saves.iter().enumerate() {
            let (saved, next) = after(&w, &item, &s.asks, &person(&w, s.holds), n + 1);
            if saved {
                let held = permissions(&w, s.holds);
                prop_assert!(
                    holds_a_transition(&w, &item.state, &next.state, &held),
                    "save {n}: {} -> {} holding {held:?}", item.state, next.state
                );
            }
            item = next;
        }
    }

    /// What visitors see changes only on a transition into a published or an
    /// archived state.
    #[test]
    fn visitors_see_a_change_only_from_a_published_or_archived_state(
        w in workflow(), saves in prop::collection::vec(save(), 1..12)
    ) {
        let mut item = start(&w);
        for (n, s) in saves.iter().enumerate() {
            let (_, next) = after(&w, &item, &s.asks, &person(&w, s.holds), n + 1);
            if next.row.visible() != item.row.visible() {
                let (published, default_revision) = flags(&w, &next.state);
                prop_assert!(published || default_revision, "save {n} into {}", next.state);
                prop_assert_eq!(next.row.visible().is_some(), published);
            }
            item = next;
        }
    }

    /// A draft saved over a published item leaves the item row as it was.
    #[test]
    fn a_forward_draft_never_changes_the_row(
        w in workflow(), saves in prop::collection::vec(save(), 1..12)
    ) {
        let mut item = start(&w);
        for (n, s) in saves.iter().enumerate() {
            let (saved, next) = after(&w, &item, &s.asks, &person(&w, s.holds), n + 1);
            if saved && item.row.status == 1 && flags(&w, &next.state) == (false, false) {
                prop_assert_eq!(&next.row, &item.row, "save {}", n);
            }
            item = next;
        }
    }

    /// The scheduler, which sends a status and acts as the `system` account,
    /// makes only transitions that account holds.
    #[test]
    fn the_scheduler_makes_only_transitions_it_holds(
        w in workflow(), saves in prop::collection::vec(save(), 0..8),
        status in 0i16..=1, holds in any::<u32>()
    ) {
        let mut item = start(&w);
        for (n, s) in saves.iter().enumerate() {
            item = after(&w, &item, &s.asks, &person(&w, s.holds), n + 1).1;
        }
        let asks = Asks::Status(status);
        let (nothing, _) = after(&w, &item, &asks, &system(&w, 0), 99);
        prop_assert!(!nothing, "a principal that holds nothing saved");
        let (saved, next) = after(&w, &item, &asks, &system(&w, holds), 99);
        if saved {
            let held = permissions(&w, holds);
            prop_assert!(holds_a_transition(&w, &item.state, &next.state, &held));
        }
    }

    /// A save that names a state, sent twice, does what it did once.
    #[test]
    fn replaying_a_save_that_names_a_state_changes_nothing_more(
        w in workflow(), saves in prop::collection::vec(save(), 0..8),
        to in 0usize..=8, holds in any::<u32>()
    ) {
        let mut item = start(&w);
        for (n, s) in saves.iter().enumerate() {
            item = after(&w, &item, &s.asks, &person(&w, s.holds), n + 1).1;
        }
        let user = person(&w, holds);
        let asks = Asks::State(format!("s{to}"));
        let once = after(&w, &item, &asks, &user, 99).1;
        prop_assert_eq!(after(&w, &once, &asks, &user, 99).1, once);
    }

    /// A save that names nothing, sent twice, does what it did once: a title
    /// saved again never carries the item one state further.
    #[test]
    fn replaying_a_save_that_names_nothing_changes_nothing_more(
        w in workflow(), saves in prop::collection::vec(save(), 0..8), holds in any::<u32>()
    ) {
        let mut item = start(&w);
        for (n, s) in saves.iter().enumerate() {
            item = after(&w, &item, &s.asks, &person(&w, s.holds), n + 1).1;
        }
        let user = person(&w, holds);
        let once = after(&w, &item, &Asks::Nothing, &user, 99).1;
        prop_assert_eq!(after(&w, &once, &Asks::Nothing, &user, 99).1, once);
    }

    /// A publish or an unpublish sent twice leaves visitors with what it gave
    /// them once.
    #[test]
    fn replaying_a_status_save_shows_visitors_the_same(
        w in workflow(), saves in prop::collection::vec(save(), 0..8),
        status in 0i16..=1, holds in any::<u32>()
    ) {
        let mut item = start(&w);
        for (n, s) in saves.iter().enumerate() {
            item = after(&w, &item, &s.asks, &person(&w, s.holds), n + 1).1;
        }
        let user = person(&w, holds);
        let asks = Asks::Status(status);
        let once = after(&w, &item, &asks, &user, 99).1;
        let twice = after(&w, &once, &asks, &user, 99).1;
        prop_assert_eq!(twice.row.visible(), once.row.visible());
    }

    /// A save that does not ask for another published status never makes one:
    /// a title edit does not publish or archive, and neither does publishing
    /// an item that is published.
    #[test]
    fn a_save_that_asks_for_no_change_of_status_makes_none(
        w in workflow(), saves in prop::collection::vec(save(), 0..8),
        names_it in any::<bool>(), holds in any::<u32>()
    ) {
        let mut item = start(&w);
        for (n, s) in saves.iter().enumerate() {
            item = after(&w, &item, &s.asks, &person(&w, s.holds), n + 1).1;
        }
        let asks = if names_it { Asks::Status(item.row.status) } else { Asks::Nothing };
        let next = after(&w, &item, &asks, &person(&w, holds), 99).1;
        prop_assert_eq!(next.row.status, item.row.status, "{} -> {}", item.state, next.state);
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// The seeded workflow
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn the_seeded_workflow_is_valid() {
    assert_eq!(validate_workflow(&builtin_editorial()), vec![]);
}

/// The state a save of an `editorial` item came to before [`apply_save`] was
/// written, `None` for a refusal: `ItemService`'s own rules, copied out and
/// spelled with the three state names.
fn editorial_before(
    from: &str,
    row_status: i16,
    request: Request<'_>,
    held: &[&str],
) -> Option<(&'static str, i16, bool)> {
    let may = |from: &str, to: &str| {
        held.iter().any(|t| {
            matches!(
                (*t, from, to),
                ("create_new_draft", "draft" | "published", "draft")
                    | ("publish", "draft" | "published", "published")
                    | ("archive", "published", "archived")
                    | ("archived_draft", "archived", "draft")
                    | ("archived_published", "archived", "published")
            )
        })
    };
    let states = ["draft", "published", "archived"];
    let to = match request {
        Request::State(name) => states.into_iter().find(|s| *s == name)?,
        Request::Status(status) if status != row_status => match (status, from) {
            (1, _) => "published",
            (_, "published") => "archived",
            _ => "draft",
        },
        _ => {
            let first = || states.into_iter().find(|to| may(from, to));
            states
                .into_iter()
                .find(|to| *to == from && may(from, to))
                .or_else(first)?
        }
    };
    if !may(from, to) {
        return None;
    }
    let forward = to == "draft" && row_status == 1;
    let status = if forward {
        row_status
    } else {
        i16::from(to == "published")
    };
    Some((to, status, forward))
}

/// Every state an `editorial` item can be in, every set of its permissions and
/// everything a save can ask for: the answer is what it has always been.
#[test]
fn the_seeded_workflow_decides_every_save_as_it_always_has() {
    let w = builtin_editorial();
    let ids: Vec<&str> = w.transitions.iter().map(|t| t.id.as_str()).collect();
    let items = [
        ("draft", 0),
        // A draft ahead of the published revision.
        ("draft", 1),
        ("published", 1),
        ("archived", 0),
    ];
    let requests = [
        Request::State("draft"),
        Request::State("published"),
        Request::State("archived"),
        Request::State("nowhere"),
        Request::Status(0),
        Request::Status(1),
        Request::Unnamed,
    ];
    let mut compared = 0;
    for mask in 0u32..1 << ids.len() {
        let held: Vec<&str> = ids
            .iter()
            .enumerate()
            .filter(|(i, _)| mask & (1 << i) != 0)
            .map(|(_, t)| *t)
            .collect();
        for (from, status) in items {
            for request in requests {
                let row = Row {
                    status,
                    content: "row",
                };
                let now = apply_save(&w, from, request, &person(&w, mask), row, "save").ok();
                let before = editorial_before(from, status, request, &held);
                assert_eq!(
                    now.as_ref()
                        .map(|s| (s.state.as_str(), s.row.status, s.forward)),
                    before,
                    "{from} (status {status}), {request:?}, holding {held:?}"
                );
                if let Some(saved) = now {
                    let kept = if saved.forward { "row" } else { "save" };
                    assert_eq!(saved.row.content, kept);
                }
                compared += 1;
            }
        }
    }
    assert_eq!(compared, 32 * 4 * 7);
}
