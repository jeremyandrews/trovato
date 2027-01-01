//! Content moderation: configurable editorial workflows (B158, B301).
//!
//! A content type whose settings say `moderation: true` is moderated, and
//! each of its revisions carries a state, `item_revision.moderation_state`.
//! Which states and transitions exist is no longer compiled into the kernel:
//! one site configuration variable, [`WORKFLOWS_KEY`] (`moderation.workflows`),
//! holds every workflow a site has defined, each with its own states (each
//! either published or not, and either the default revision of its item or a
//! forward one, see below) and transitions, and a type names the workflow it
//! uses in its own settings (`moderation_workflow`, defaulting to
//! [`EDITORIAL`]). Each transition is granted by its own permission, named
//! `use <workflow id> transition <transition id>`; the shipped default,
//! [`builtin_editorial`], keeps the existing permission names exactly
//! (`use editorial transition publish`, and so on), so an existing site's
//! roles keep their grants and its items keep moving exactly as they did.
//!
//! A state's `default_revision` flag decides what a save that reaches it does
//! to the item row, the one visitors see: `true` replaces it, as Published and
//! Archived do today; `false` means a save into that state over a published
//! item is a forward revision, recorded but not shown, so the item row stays
//! the published one until a later transition reaches a `default_revision`
//! state. A published state (`published: true`) must be a default-revision
//! state too: an item cannot be both visible and not what the item row holds.
//!
//! This module is pure: [`ItemService`](super::ItemService) loads the
//! workflow a type uses and applies it on every write path. See
//! `docs/design/moderation-workflows.md`.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::tap::UserContext;

/// The site configuration key the kernel reads every stored workflow from.
pub const WORKFLOWS_KEY: &str = "moderation.workflows";

/// The type setting that turns moderation on.
pub const SETTING: &str = "moderation";

/// The type setting naming which workflow it uses; absent means
/// [`EDITORIAL`].
pub const WORKFLOW_SETTING: &str = "moderation_workflow";

/// The shipped workflow's id, and the default for a moderated type that names
/// none.
pub const EDITORIAL: &str = "editorial";

/// The permission that lets a user read the latest revision of an item they
/// may view, when it is ahead of the one the item row holds, and the
/// moderated content list.
pub const VIEW_LATEST_VERSION: &str = "view latest version";

/// A state a workflow's items may be in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    /// The machine name, at most 32 characters, matching `^[a-z][a-z0-9_]*$`.
    pub id: String,
    /// What a person calls it.
    pub label: String,
    /// Whether an item in this state is shown to a holder of
    /// `access content`. A published state is always a default-revision
    /// state: an item cannot be visible and not what the item row holds.
    #[serde(default)]
    pub published: bool,
    /// Whether a save that reaches this state replaces the item row (`true`,
    /// what Published and Archived do today) or, over a published item,
    /// becomes a forward revision left beside it (`false`, what Draft does
    /// today).
    #[serde(default)]
    pub default_revision: bool,
}

/// A move from one state to another that holders of its permission may make.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Transition {
    /// The machine name, which the permission carries.
    pub id: String,
    /// What a person calls it.
    pub label: String,
    /// The states it leaves from.
    pub from: Vec<String>,
    /// The state it arrives at.
    pub to: String,
}

/// One site's named workflow: its states, in the order a form offers them,
/// its transitions, and the state a new item starts in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModerationWorkflow {
    /// The machine name. Carried by every transition's permission
    /// (`use <id> transition <transition id>`).
    pub id: String,
    /// What a person calls it.
    pub label: String,
    /// The state a new item starts in.
    pub default_state: String,
    /// Every state, in the order a form offers them.
    pub states: Vec<State>,
    /// Every transition.
    pub transitions: Vec<Transition>,
}

/// The stored shape of [`WORKFLOWS_KEY`]: every workflow the site has
/// defined.
#[derive(Debug, Clone, Deserialize)]
struct Workflows {
    workflows: Vec<ModerationWorkflow>,
}

fn parse(value: &serde_json::Value) -> Result<Workflows, String> {
    serde_json::from_value::<Workflows>(value.clone()).map_err(|e| {
        format!(
            "`{WORKFLOWS_KEY}` must be {{workflows: [{{id, label, default_state, states, \
             transitions}}]}}: {e}"
        )
    })
}

/// The Editorial workflow: Draft, Published and Archived, with the five
/// transitions the workflow has always had, with their permission names. Pure, and what a moderated type uses when
/// [`WORKFLOWS_KEY`] is absent or unreadable, or names no workflow with the
/// id the type asks for (each logged as a warning, since it is otherwise
/// invisible to an operator).
pub fn builtin_editorial() -> ModerationWorkflow {
    ModerationWorkflow {
        id: EDITORIAL.to_string(),
        label: "Editorial".to_string(),
        default_state: "draft".to_string(),
        states: vec![
            State {
                id: "draft".to_string(),
                label: "Draft".to_string(),
                published: false,
                default_revision: false,
            },
            State {
                id: "published".to_string(),
                label: "Published".to_string(),
                published: true,
                default_revision: true,
            },
            State {
                id: "archived".to_string(),
                label: "Archived".to_string(),
                published: false,
                default_revision: true,
            },
        ],
        transitions: vec![
            Transition {
                id: "create_new_draft".to_string(),
                label: "Create New Draft".to_string(),
                from: vec!["draft".to_string(), "published".to_string()],
                to: "draft".to_string(),
            },
            Transition {
                id: "publish".to_string(),
                label: "Publish".to_string(),
                from: vec!["draft".to_string(), "published".to_string()],
                to: "published".to_string(),
            },
            Transition {
                id: "archive".to_string(),
                label: "Archive".to_string(),
                from: vec!["published".to_string()],
                to: "archived".to_string(),
            },
            Transition {
                id: "archived_draft".to_string(),
                label: "Restore to Draft".to_string(),
                from: vec!["archived".to_string()],
                to: "draft".to_string(),
            },
            Transition {
                id: "archived_published".to_string(),
                label: "Restore".to_string(),
                from: vec!["archived".to_string()],
                to: "published".to_string(),
            },
        ],
    }
}

impl ModerationWorkflow {
    /// The state named `id`, if this workflow has one.
    pub fn state(&self, id: &str) -> Option<&State> {
        self.states.iter().find(|s| s.id == id)
    }

    /// What a person calls the state named `id`; "Unknown" when this workflow
    /// has none by that name (a revision stored by a workflow this type no
    /// longer uses).
    pub fn label(&self, id: &str) -> String {
        self.state(id)
            .map(|s| s.label.clone())
            .unwrap_or_else(|| "Unknown".to_string())
    }

    /// Whether the state named `id` is published.
    pub fn is_published(&self, id: &str) -> bool {
        self.state(id).is_some_and(|s| s.published)
    }

    /// The transition from `from` to `to`, if this workflow has one.
    pub fn transition(&self, from: &str, to: &str) -> Option<&Transition> {
        self.transitions
            .iter()
            .find(|t| t.to == to && t.from.iter().any(|f| f == from))
    }

    /// The permission that grants the transition named `id`.
    pub fn permission(&self, transition_id: &str) -> String {
        format!("use {} transition {transition_id}", self.id)
    }

    /// Whether `user` may move an item from `from` to `to`: the workflow has
    /// the transition and the user holds its permission. An administrator
    /// holds every permission; the kernel's background principal acts for the
    /// site.
    pub fn may(&self, from: &str, to: &str, user: &UserContext) -> bool {
        // Any transition between the two states may carry the grant, so two
        // transitions with the same endpoints are each usable on their own.
        self.transitions.iter().any(|t| {
            t.to == to && t.from.iter().any(|f| f == from) && user.can(&self.permission(&t.id))
        })
    }

    /// The states `user` may move an item in state `from` to, in form order.
    pub fn targets(&self, from: &str, user: &UserContext) -> Vec<String> {
        self.states
            .iter()
            .map(|s| &s.id)
            .filter(|to| self.may(from, to, user))
            .cloned()
            .collect()
    }

    /// The state a save goes to when it names none: the current one if the
    /// user may stay there, else the first they may reach. `None` when they
    /// may make no transition at all.
    pub fn default_target(&self, from: &str, user: &UserContext) -> Option<String> {
        let targets = self.targets(from, user);
        targets
            .iter()
            .find(|t| t.as_str() == from)
            .cloned()
            .or_else(|| targets.first().cloned())
    }

    /// The first published state, in workflow order, reachable by a
    /// transition from `from`: what a bare `status: 1` save maps to.
    pub fn first_published_target(&self, from: &str) -> Option<String> {
        self.states
            .iter()
            .filter(|s| s.published)
            .find(|s| self.transition(from, &s.id).is_some())
            .map(|s| s.id.clone())
    }

    /// The first non-published, default-revision state, in workflow order,
    /// reachable by a transition from `from`: what a bare `status: 0` save
    /// maps to when `from` is published (Archive, in the shipped workflow).
    pub fn first_archival_target(&self, from: &str) -> Option<String> {
        self.states
            .iter()
            .filter(|s| !s.published && s.default_revision)
            .find(|s| self.transition(from, &s.id).is_some())
            .map(|s| s.id.clone())
    }

    /// The first published state, in workflow order, whether or not `from`
    /// can reach it.
    ///
    /// The fallback a bare `status: 1` save names when
    /// [`Self::first_published_target`] finds no reachable one: naming the
    /// published state itself, rather than falling back to the state already
    /// held, is what lets [`apply_save`] refuse the save by the pair it
    /// actually asked for (`from` -> the published state) instead of quietly
    /// approving a no-op stay a workflow's unrelated self-transition (a
    /// "create" permission, say) happens to allow.
    pub fn first_published_state(&self) -> Option<String> {
        self.states
            .iter()
            .find(|s| s.published)
            .map(|s| s.id.clone())
    }

    /// The state of a revision: what it stored, or for a revision saved
    /// before the type was moderated (or by a workflow that no longer names
    /// its stored state), Published-equivalent if it was published and the
    /// default state if not.
    pub fn state_of(&self, stored: Option<&str>, status: i16) -> String {
        if let Some(state) = stored.and_then(|id| self.state(id)) {
            return state.id.clone();
        }
        if status == 1 {
            self.states
                .iter()
                .find(|s| s.published)
                .map(|s| s.id.clone())
                .unwrap_or_else(|| self.default_state.clone())
        } else {
            self.default_state.clone()
        }
    }

    /// The states a chain of transitions leads to from the default state,
    /// itself included, taking only the transitions `allowed` lets through.
    fn reachable(&self, allowed: impl Fn(&Transition) -> bool) -> HashSet<&str> {
        let mut reached = HashSet::from([self.default_state.as_str()]);
        let mut pending = vec![self.default_state.as_str()];
        while let Some(from) = pending.pop() {
            for t in self.transitions.iter().filter(|t| allowed(t)) {
                if t.from.iter().any(|f| f == from) && reached.insert(&t.to) {
                    pending.push(&t.to);
                }
            }
        }
        reached
    }

    /// The state `request` comes to for an item in state `from` whose row has
    /// `row_status`: the one it names, or what a bare status or a save that
    /// names nothing is mapped to. Whether the user may go there is
    /// [`apply_save`]'s question.
    fn requested_state(
        &self,
        from: &str,
        request: Request<'_>,
        user: &UserContext,
        row_status: i16,
    ) -> String {
        match request {
            Request::State(name) => name.to_string(),
            Request::Status(status) if status != row_status => if status == 1 {
                self.first_published_target(from)
                    .or_else(|| self.first_published_state())
            } else if self.is_published(from) {
                self.first_archival_target(from)
            } else {
                None
            }
            .unwrap_or_else(|| self.default_state.clone()),
            // The item has the status asked for, in the state it is in: what
            // the same save leaves when it is sent again.
            Request::Status(status)
                if self.status_of(from) == status && !self.has_shipped_rules() =>
            {
                from.to_string()
            }
            Request::Status(_) | Request::Unnamed => self
                .default_target(from, user)
                .filter(|to| to == from || self.may_drift(to, user, row_status))
                .unwrap_or_else(|| from.to_string()),
        }
    }

    /// Whether a save that asks for no move may still make one, to `to`,
    /// because its user may not leave the item where it is.
    ///
    /// Only a move that nobody would have to have asked for: it does not
    /// publish or unpublish the item, and the same save sent again would stop
    /// there too, rather than take the item one state further each time. The
    /// shipped workflow is held to neither: it decides every save as it did
    /// before this rule (`docs/design/moderation-workflows.md`, section 8).
    fn may_drift(&self, to: &str, user: &UserContext, row_status: i16) -> bool {
        if self.has_shipped_rules() {
            return true;
        }
        let forward = row_status == 1 && !self.state(to).is_some_and(|s| s.default_revision);
        (forward || self.status_of(to) == row_status)
            && self.default_target(to, user).is_none_or(|next| next == to)
    }

    /// Whether this is the shipped workflow, whatever its labels say: the
    /// same id, states, transitions and default state, in the same order.
    fn has_shipped_rules(&self) -> bool {
        static SHIPPED: LazyLock<ModerationWorkflow> = LazyLock::new(builtin_editorial);
        let shipped = &*SHIPPED;
        self.id == shipped.id
            && self.default_state == shipped.default_state
            && self
                .states
                .iter()
                .map(|s| (&s.id, s.published, s.default_revision))
                .eq(shipped
                    .states
                    .iter()
                    .map(|s| (&s.id, s.published, s.default_revision)))
            && self
                .transitions
                .iter()
                .map(|t| (&t.id, &t.from, &t.to))
                .eq(shipped.transitions.iter().map(|t| (&t.id, &t.from, &t.to)))
    }

    /// The published status an item in state `id` has.
    pub fn status_of(&self, id: &str) -> i16 {
        i16::from(self.is_published(id))
    }
}

/// What a save asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Request<'a> {
    /// The state it names, as the item form and `moderation_state` in the JSON
    /// API do.
    State(&'a str),
    /// A published status and no state: a publish or unpublish button, an
    /// import, scheduled publishing.
    Status(i16),
    /// Neither: a save of the title or the fields alone.
    Unnamed,
}

/// The item row, as far as a workflow is concerned: whether it is published,
/// and what it holds. `C` is whatever the caller calls content; a property
/// test uses a number, the write path `()`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row<C> {
    /// `item.status`.
    pub status: i16,
    /// What the row holds.
    pub content: C,
}

impl<C> Row<C> {
    /// What visitors see: the content of a published row, else nothing.
    pub fn visible(&self) -> Option<&C> {
        (self.status == 1).then_some(&self.content)
    }
}

/// What a save that a workflow allows does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Saved<C> {
    /// The state of the revision it writes.
    pub state: String,
    /// The item row after it.
    pub row: Row<C>,
    /// Whether the revision is a forward one: recorded beside the published
    /// item, whose row is left as it is.
    pub forward: bool,
}

/// A save the workflow refuses: it has no transition between the two states,
/// or the user holds the permission of none it has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// The state the item is in.
    pub from: String,
    /// The state the save asked for.
    pub to: String,
}

/// Decide one save of an item: the state it reaches and what the item row
/// holds after it, or the refusal. The one rule every write path asks.
///
/// `current` is the state of the revision the save continues, `row` the item
/// row it would replace and `content` what it writes.
///
/// # Errors
///
/// [`Refusal`] when `workflow` gives `user` no transition from `current` to
/// the state the request comes to. Nothing may be written then.
pub fn apply_save<C>(
    workflow: &ModerationWorkflow,
    current: &str,
    request: Request<'_>,
    user: &UserContext,
    row: Row<C>,
    content: C,
) -> Result<Saved<C>, Refusal> {
    let to = workflow.requested_state(current, request, user, row.status);
    let refusal = || Refusal {
        from: current.to_string(),
        to: to.clone(),
    };
    let state = workflow.state(&to).ok_or_else(refusal)?;
    // Asked to unpublish, a workflow whose default state is published has
    // nowhere to fall back to: publishing the save is not an answer.
    let unpublishes = matches!(request, Request::Status(s) if s != 1 && s != row.status);
    if (unpublishes && state.published) || !workflow.may(current, &state.id, user) {
        return Err(refusal());
    }
    let forward = !state.default_revision && row.status == 1;
    Ok(Saved {
        state: state.id.clone(),
        row: if forward {
            row
        } else {
            Row {
                status: workflow.status_of(&state.id),
                content,
            }
        },
        forward,
    })
}

/// [`apply_save`] for a new item: a move from the workflow's default state,
/// over no row at all. A create that names neither a state nor `status: 1`
/// asks for the default state itself.
///
/// # Errors
///
/// As [`apply_save`].
pub fn apply_create<C: Default>(
    workflow: &ModerationWorkflow,
    request: Request<'_>,
    user: &UserContext,
    content: C,
) -> Result<Saved<C>, Refusal> {
    let request = match request {
        Request::State(_) | Request::Status(1) => request,
        Request::Status(_) | Request::Unnamed => Request::State(&workflow.default_state),
    };
    let none = Row {
        status: 0,
        content: C::default(),
    };
    apply_save(
        workflow,
        &workflow.default_state,
        request,
        user,
        none,
        content,
    )
}

/// The state a record that says what an item is, rather than asking for a
/// save, moves a stored item to: an import's. `current` is the state of the
/// item's latest revision and `row_status` the status of its row.
///
/// A save like any other, except that it must reach the item row: a draft
/// beside the published item is not what the record says.
///
/// # Errors
///
/// [`Refusal`] as [`apply_save`], and when the save would be a forward draft.
pub fn apply_record(
    workflow: &ModerationWorkflow,
    current: &str,
    row_status: i16,
    status: i16,
    user: &UserContext,
) -> Result<String, Refusal> {
    let row = Row {
        status: row_status,
        content: (),
    };
    let saved = apply_save(workflow, current, Request::Status(status), user, row, ())?;
    if saved.forward || saved.row.status != status {
        return Err(Refusal {
            from: current.to_string(),
            to: saved.state,
        });
    }
    Ok(saved.state)
}

/// The state a record puts an item in that the workflow has not moderated
/// yet: a new one, or one that changes to a type of this workflow.
///
/// It is placed there in one step, but only where `user` could have taken it
/// from the default state by transitions they hold, one after another. The
/// default state needs none. Of several states with the record's status the
/// default is preferred, then the first in workflow order.
///
/// # Errors
///
/// [`Refusal`] when no state with that status is within the user's reach.
pub fn apply_placement(
    workflow: &ModerationWorkflow,
    status: i16,
    user: &UserContext,
) -> Result<String, Refusal> {
    let with_status = || {
        std::iter::once(&workflow.default_state)
            .chain(workflow.states.iter().map(|s| &s.id))
            .filter(|id| workflow.state(id).is_some() && workflow.status_of(id) == status)
    };
    let reached = workflow.reachable(|t| user.can(&workflow.permission(&t.id)));
    with_status()
        .find(|id| reached.contains(id.as_str()))
        .cloned()
        .ok_or_else(|| Refusal {
            from: workflow.default_state.clone(),
            to: with_status()
                .next()
                .unwrap_or(&workflow.default_state)
                .clone(),
        })
}

/// What keeps the workflow named `workflow_id` in the stored
/// [`WORKFLOWS_KEY`] value from being used; empty when it may be. `editorial`
/// needs no stored value: [`builtin_editorial`] stands in for it.
pub fn stored_problems(value: Option<&serde_json::Value>, workflow_id: &str) -> Vec<String> {
    match find_stored(value, workflow_id) {
        Ok(_) => Vec::new(),
        Err(problems) => problems,
    }
}

/// The workflow named `workflow_id` in the stored [`WORKFLOWS_KEY`] value, for
/// a write to be decided by.
///
/// # Errors
///
/// Everything that keeps the workflow from being used. A write is refused
/// then: another workflow's permissions say nothing about this one's items.
pub fn find_stored(
    value: Option<&serde_json::Value>,
    workflow_id: &str,
) -> Result<ModerationWorkflow, Vec<String>> {
    let stored = match value {
        Some(value) => parse(value).map_err(|e| vec![e])?.workflows,
        None => Vec::new(),
    };
    let mut named = stored.into_iter().filter(|w| w.id == workflow_id);
    let Some(workflow) = named.next() else {
        if workflow_id == EDITORIAL {
            return Ok(builtin_editorial());
        }
        return Err(vec![format!(
            "there is no moderation workflow named '{workflow_id}'"
        )]);
    };
    let mut problems: Vec<String> = validate_workflow(&workflow)
        .iter()
        .map(Problem::to_string)
        .collect();
    if named.next().is_some() {
        problems.push(two_workflows(workflow_id));
    }
    if problems.is_empty() {
        Ok(workflow)
    } else {
        Err(problems)
    }
}

/// The problem of two workflows sharing an id.
fn two_workflows(id: &str) -> String {
    format!("has two workflows named '{id}'")
}

/// The workflow named `workflow_id`, from the stored [`WORKFLOWS_KEY`] value:
/// [`builtin_editorial`] when `value` is unreadable, names no workflow with
/// that id or holds one that is not valid ([`stored_problems`]), each logged,
/// so an operator can tell why an item is moving on the shipped workflow when
/// it should not be. An invalid workflow is never used.
///
/// What a page shows. A write asks [`find_stored`], which has no fallback.
pub fn resolve(value: Option<&serde_json::Value>, workflow_id: &str) -> ModerationWorkflow {
    find_stored(value, workflow_id).unwrap_or_else(|problems| {
        warn!(
            workflow_id,
            problems = %problems.join("; "),
            "a moderation workflow cannot be used: pages show the built-in editorial workflow and \
             saves are refused"
        );
        builtin_editorial()
    })
}

/// Whether the `settings` of the content type `item_type` turn moderation on.
///
/// Never of a profile: nobody publishes one, and a person's own save of their account is
/// theirs to make. A type that says so all the same is read as one that does not.
pub fn is_moderated(item_type: &str, settings: &serde_json::Value) -> bool {
    item_type != crate::content::kind::PROFILE_TYPE && asks_for_moderation(settings)
}

/// Whether `settings` say that a type is moderated, whichever it is.
pub(crate) fn asks_for_moderation(settings: &serde_json::Value) -> bool {
    settings
        .get(SETTING)
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
}

/// The workflow id a content type's settings name, [`EDITORIAL`] when absent.
pub fn workflow_of(settings: &serde_json::Value) -> String {
    settings
        .get(WORKFLOW_SETTING)
        .and_then(serde_json::Value::as_str)
        .unwrap_or(EDITORIAL)
        .to_string()
}

/// Every workflow a `moderation.workflows` value names, or the parse error.
/// Distinct from [`all_stored`], which falls back to [`builtin_editorial`]
/// for a blank or unreadable value; `config import` wants the error itself.
pub fn parse_workflows(value: &serde_json::Value) -> Result<Vec<ModerationWorkflow>, String> {
    parse(value).map(|p| p.workflows)
}

/// Every workflow stored in a `moderation.workflows` value: the parsed list,
/// or just [`builtin_editorial`] when `value` is absent, empty or unreadable,
/// so a site never loses every moderation permission to a blank or broken
/// variable. Used to list the workflows a site may assign a type to (the
/// content type form, the permission grid, `config import`'s known-permission
/// set), never on the write path, which resolves one workflow by id
/// ([`resolve`]).
pub fn all_stored(value: Option<&serde_json::Value>) -> Vec<ModerationWorkflow> {
    let fallback = || vec![builtin_editorial()];
    let Some(value) = value else {
        return fallback();
    };
    match parse(value) {
        Ok(parsed) if !parsed.workflows.is_empty() => parsed.workflows,
        _ => fallback(),
    }
}

/// A permission the grid and `config import` derive from a stored workflow:
/// one per transition.
pub struct DerivedPermission {
    /// `use <workflow id> transition <transition id>`.
    pub name: String,
    /// Names the workflow and the transition, for the permission grid.
    pub description: String,
}

/// Every permission `workflows` grants, one per transition. The caller
/// chooses whether `workflows` is only the stored ones or also an import's
/// incoming ones.
pub fn derived_permissions(workflows: &[ModerationWorkflow]) -> Vec<DerivedPermission> {
    workflows
        .iter()
        .flat_map(|w| {
            w.transitions.iter().map(move |t| DerivedPermission {
                name: w.permission(&t.id),
                description: format!("Use the {} workflow's {} transition.", w.label, t.label),
            })
        })
        .collect()
}

/// A state id: at most 32 characters, matching `^[a-z][a-z0-9_]*$`.
fn valid_state_id(id: &str) -> bool {
    id.len() <= 32
        && id.chars().next().is_some_and(|c| c.is_ascii_lowercase())
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// One thing wrong with a workflow, found by [`validate_workflow`]. Displayed,
/// it names the workflow and says what to change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Problem {
    /// The workflow's own id is not a machine name.
    WorkflowId {
        /// The workflow.
        workflow: String,
    },
    /// Two of its states share an id.
    DuplicateState {
        /// The workflow.
        workflow: String,
        /// The id.
        state: String,
    },
    /// A state's id is not a machine name.
    StateId {
        /// The workflow.
        workflow: String,
        /// The id.
        state: String,
    },
    /// A state is published and not what the item row holds.
    PublishedNotDefault {
        /// The workflow.
        workflow: String,
        /// The state.
        state: String,
    },
    /// No state is published.
    NoPublishedState {
        /// The workflow.
        workflow: String,
    },
    /// The state a new item starts in does not exist.
    DefaultState {
        /// The workflow.
        workflow: String,
        /// The state it names.
        state: String,
    },
    /// No chain of transitions leads to a state from the one new items start
    /// in, so no item is ever in it.
    Unreachable {
        /// The workflow.
        workflow: String,
        /// The state.
        state: String,
        /// The state new items start in.
        default_state: String,
    },
    /// Two transitions share an id, and so a permission.
    DuplicateTransition {
        /// The workflow.
        workflow: String,
        /// The id.
        transition: String,
    },
    /// A transition's id is not a machine name, so it names no permission.
    TransitionId {
        /// The workflow.
        workflow: String,
        /// The id.
        transition: String,
    },
    /// A transition leaves from no state.
    NoFrom {
        /// The workflow.
        workflow: String,
        /// The transition.
        transition: String,
    },
    /// A transition leaves from a state that does not exist.
    UnknownFrom {
        /// The workflow.
        workflow: String,
        /// The transition.
        transition: String,
        /// The state.
        state: String,
    },
    /// A transition arrives at a state that does not exist.
    UnknownTo {
        /// The workflow.
        workflow: String,
        /// The transition.
        transition: String,
        /// The state.
        state: String,
    },
}

impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        const MACHINE_NAME: &str = "must be at most 32 characters and match ^[a-z][a-z0-9_]*$";
        match self {
            Self::WorkflowId { workflow } => write!(
                f,
                "workflow id '{workflow}' {MACHINE_NAME} (it is part of every transition \
                 permission name)"
            ),
            Self::DuplicateState { workflow, state } => {
                write!(f, "workflow '{workflow}': has two states named '{state}'")
            }
            Self::StateId { workflow, state } => {
                write!(
                    f,
                    "workflow '{workflow}': state id '{state}' {MACHINE_NAME}"
                )
            }
            Self::PublishedNotDefault { workflow, state } => write!(
                f,
                "workflow '{workflow}': state '{state}' is published, so it must also be a \
                 default-revision state"
            ),
            Self::NoPublishedState { workflow } => write!(
                f,
                "workflow '{workflow}': must have at least one published state"
            ),
            Self::DefaultState { workflow, state } => write!(
                f,
                "workflow '{workflow}': default_state '{state}' is not one of its states"
            ),
            Self::Unreachable {
                workflow,
                state,
                default_state,
            } => write!(
                f,
                "workflow '{workflow}': state '{state}' cannot be reached from the default \
                 state '{default_state}' by its transitions"
            ),
            Self::DuplicateTransition {
                workflow,
                transition,
            } => write!(
                f,
                "workflow '{workflow}': has two transitions named '{transition}'"
            ),
            Self::TransitionId {
                workflow,
                transition,
            } => write!(
                f,
                "workflow '{workflow}': transition id '{transition}' {MACHINE_NAME} (it is part \
                 of the permission name)"
            ),
            Self::NoFrom {
                workflow,
                transition,
            } => write!(
                f,
                "workflow '{workflow}': transition '{transition}': from must name at least one \
                 state"
            ),
            Self::UnknownFrom {
                workflow,
                transition,
                state,
            } => write!(
                f,
                "workflow '{workflow}': transition '{transition}': from state '{state}' does not \
                 exist"
            ),
            Self::UnknownTo {
                workflow,
                transition,
                state,
            } => write!(
                f,
                "workflow '{workflow}': transition '{transition}': to state '{state}' does not \
                 exist"
            ),
        }
    }
}

/// What is wrong with one workflow, taken by itself; empty when it is valid.
pub fn validate_workflow(workflow: &ModerationWorkflow) -> Vec<Problem> {
    let id = || workflow.id.clone();
    let mut problems = Vec::new();
    if !valid_state_id(&workflow.id) {
        problems.push(Problem::WorkflowId { workflow: id() });
    }
    let mut states = HashSet::new();
    for s in &workflow.states {
        let state = || s.id.clone();
        if !states.insert(s.id.as_str()) {
            problems.push(Problem::DuplicateState {
                workflow: id(),
                state: state(),
            });
        }
        if !valid_state_id(&s.id) {
            problems.push(Problem::StateId {
                workflow: id(),
                state: state(),
            });
        }
        if s.published && !s.default_revision {
            problems.push(Problem::PublishedNotDefault {
                workflow: id(),
                state: state(),
            });
        }
    }
    if !workflow.states.iter().any(|s| s.published) {
        problems.push(Problem::NoPublishedState { workflow: id() });
    }
    if !states.contains(workflow.default_state.as_str()) {
        problems.push(Problem::DefaultState {
            workflow: id(),
            state: workflow.default_state.clone(),
        });
    }
    let mut transitions = HashSet::new();
    for t in &workflow.transitions {
        let transition = || t.id.clone();
        if !transitions.insert(t.id.as_str()) {
            problems.push(Problem::DuplicateTransition {
                workflow: id(),
                transition: transition(),
            });
        }
        if !valid_state_id(&t.id) {
            problems.push(Problem::TransitionId {
                workflow: id(),
                transition: transition(),
            });
        }
        if t.from.is_empty() {
            problems.push(Problem::NoFrom {
                workflow: id(),
                transition: transition(),
            });
        }
        for from in t.from.iter().filter(|f| !states.contains(f.as_str())) {
            problems.push(Problem::UnknownFrom {
                workflow: id(),
                transition: transition(),
                state: from.clone(),
            });
        }
        if !states.contains(t.to.as_str()) {
            problems.push(Problem::UnknownTo {
                workflow: id(),
                transition: transition(),
                state: t.to.clone(),
            });
        }
    }
    // With no state to start from, every state would be unreachable: the
    // default state is the problem, and is already named.
    if states.contains(workflow.default_state.as_str()) {
        let reachable = workflow.reachable(|_| true);
        for s in &workflow.states {
            if !reachable.contains(s.id.as_str()) {
                problems.push(Problem::Unreachable {
                    workflow: id(),
                    state: s.id.clone(),
                    default_state: workflow.default_state.clone(),
                });
            }
        }
    }
    problems
}

/// What is wrong with a `moderation.workflows` value `config import` is about
/// to store, one message per problem; empty when it is valid.
///
/// Checks only what the value says about itself: each workflow by itself
/// ([`validate_workflow`]), two workflows sharing an id, and the same state id
/// meaning something different (a different `published` or `default_revision`)
/// in two workflows of the same value. Whether a type names a workflow that
/// exists, and whether a removed state is still held by a stored revision, need
/// the database and the rest of the import set, so `config_storage::yaml`
/// checks those itself.
pub fn problems(value: &serde_json::Value) -> Vec<String> {
    let parsed = match parse(value) {
        Ok(parsed) => parsed,
        Err(e) => return vec![e],
    };
    let mut problems = Vec::new();
    let mut flags_of: HashMap<&str, (bool, bool)> = HashMap::new();
    let mut ids = HashSet::new();
    for workflow in &parsed.workflows {
        problems.extend(validate_workflow(workflow).iter().map(Problem::to_string));
        if !ids.insert(workflow.id.as_str()) {
            problems.push(two_workflows(&workflow.id));
        }
        for state in &workflow.states {
            let flags = (state.published, state.default_revision);
            if *flags_of.entry(&state.id).or_insert(flags) != flags {
                problems.push(format!(
                    "state id '{}' is published/default_revision differently in two workflows \
                     of the same value",
                    state.id
                ));
            }
        }
    }
    problems
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod props {
    //! Properties of [`apply_save`] and [`validate_workflow`] over random
    //! workflows, permission sets and sequences of saves (`proptest`;
    //! `PROPTEST_CASES` sets the count), and the seeded `editorial` workflow
    //! compared, case by case, with the rules it has always had.
    //!
    //! Each property works the answer out again from the workflow's own lists, not
    //! from the methods [`apply_save`] uses.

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

        /// A publish or an unpublish sent twice does what it did once, to the
        /// state as much as to what visitors see.
        #[test]
        fn replaying_a_status_save_changes_nothing_more(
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
            prop_assert_eq!(after(&w, &once, &asks, &user, 99).1, once);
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

    proptest! {
        /// An import places an item only where its person could have moved it:
        /// each step of the way is a transition they hold.
        #[test]
        fn a_placement_is_within_the_persons_reach(
            w in workflow(), status in 0i16..=1, holds in any::<u32>()
        ) {
            let held = permissions(&w, holds);
            let mut reach = vec![w.default_state.clone()];
            for _ in 0..w.states.len() {
                for t in &w.transitions {
                    if t.from.iter().any(|f| reach.contains(f))
                        && held.contains(&format!("use random transition {}", t.id))
                    {
                        reach.push(t.to.clone());
                    }
                }
            }
            let may: Vec<&String> = reach
                .iter()
                .filter(|id| i16::from(flags(&w, id).0) == status)
                .collect();
            match apply_placement(&w, status, &person(&w, holds)) {
                Ok(state) => prop_assert!(may.contains(&&state), "{state} of {may:?}"),
                Err(_) => prop_assert!(may.is_empty(), "refused with {may:?}"),
            }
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
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;
    use uuid::Uuid;

    fn holding(workflow_id: &str, transitions: &[&str]) -> UserContext {
        UserContext::authenticated(
            Uuid::now_v7(),
            transitions
                .iter()
                .map(|t| format!("use {workflow_id} transition {t}"))
                .collect(),
        )
    }

    /// Umami's three roles: an author holds Create New Draft only; an editor
    /// every transition but Restore to Draft; an administrator all of them.
    fn roles() -> Vec<(&'static str, UserContext)> {
        vec![
            ("author", holding(EDITORIAL, &["create_new_draft"])),
            (
                "editor",
                holding(
                    EDITORIAL,
                    &[
                        "create_new_draft",
                        "publish",
                        "archive",
                        "archived_published",
                    ],
                ),
            ),
            ("admin", UserContext::administrator(Uuid::nil(), vec![])),
            ("nobody", holding(EDITORIAL, &[])),
        ]
    }

    /// Every (from, to) pair for every role: exactly the transitions the role
    /// holds are allowed, and every other pair is refused.
    #[test]
    fn every_transition_is_allowed_or_refused_per_role() {
        let workflow = builtin_editorial();
        let allowed: &[(&str, &str, &str)] = &[
            ("author", "draft", "draft"),
            ("author", "published", "draft"),
            ("editor", "draft", "draft"),
            ("editor", "published", "draft"),
            ("editor", "draft", "published"),
            ("editor", "published", "published"),
            ("editor", "published", "archived"),
            ("editor", "archived", "published"),
            ("admin", "draft", "draft"),
            ("admin", "published", "draft"),
            ("admin", "draft", "published"),
            ("admin", "published", "published"),
            ("admin", "published", "archived"),
            ("admin", "archived", "published"),
            ("admin", "archived", "draft"),
        ];
        for (role, user) in roles() {
            for from in &workflow.states {
                for to in &workflow.states {
                    let want = allowed.contains(&(role, from.id.as_str(), to.id.as_str()));
                    assert_eq!(
                        workflow.may(&from.id, &to.id, &user),
                        want,
                        "{role}: {} -> {} should be {}",
                        from.id,
                        to.id,
                        if want { "allowed" } else { "refused" }
                    );
                }
            }
        }
    }

    /// No role reaches a pair the workflow has no transition for: draft to
    /// archived and archived to archived.
    #[test]
    fn a_pair_without_a_transition_is_refused_even_to_an_administrator() {
        let workflow = builtin_editorial();
        let admin = UserContext::administrator(Uuid::nil(), vec![]);
        assert!(!workflow.may("draft", "archived", &admin));
        assert!(!workflow.may("archived", "archived", &admin));
        assert!(!workflow.may("unknown", "published", &admin));
        assert!(!workflow.may("draft", "unknown", &admin));
    }

    #[test]
    fn the_form_offers_the_reachable_states_and_defaults_to_staying() {
        let workflow = builtin_editorial();
        let author = holding(EDITORIAL, &["create_new_draft"]);
        assert_eq!(
            workflow.targets("draft", &author),
            vec!["draft".to_string()]
        );
        assert_eq!(
            workflow.default_target("published", &author),
            Some("draft".to_string())
        );
        assert_eq!(workflow.targets("archived", &author), Vec::<String>::new());
        assert_eq!(workflow.default_target("archived", &author), None);

        let editor = holding(
            EDITORIAL,
            &[
                "create_new_draft",
                "publish",
                "archive",
                "archived_published",
            ],
        );
        assert_eq!(
            workflow.targets("published", &editor),
            vec![
                "draft".to_string(),
                "published".to_string(),
                "archived".to_string()
            ]
        );
        assert_eq!(
            workflow.default_target("published", &editor),
            Some("published".to_string())
        );
        assert_eq!(
            workflow.targets("archived", &editor),
            vec!["published".to_string()]
        );
    }

    /// What a person calls a state says nothing about how it moves: the
    /// shipped workflow with other labels decides as it did.
    #[test]
    fn a_label_changes_no_decision() {
        let mut renamed = builtin_editorial();
        renamed.label = "Redaktion".to_string();
        renamed.states[0].label = "Entwurf".to_string();
        renamed.transitions[0].label = "Neuer Entwurf".to_string();
        let restorer = holding(EDITORIAL, &["archived_published"]);
        for workflow in [builtin_editorial(), renamed] {
            let row = Row {
                status: 0,
                content: (),
            };
            let saved = apply_save(&workflow, "archived", Request::Unnamed, &restorer, row, ());
            assert_eq!(saved.unwrap().state, "published", "{}", workflow.label);
        }
    }

    /// Publishing twice is publishing once, also for a person who may start a
    /// draft of a published item but not publish it again.
    #[test]
    fn publishing_again_starts_no_draft() {
        let mut w = builtin_editorial();
        w.id = "news".to_string();
        w.transitions[1].from = vec!["draft".to_string()];
        let user = holding("news", &["create_new_draft", "publish"]);
        let save = |from: &str, status: i16| {
            let row = Row {
                status,
                content: (),
            };
            apply_save(&w, from, Request::Status(1), &user, row, ())
        };
        assert_eq!(save("draft", 0).unwrap().state, "published");
        assert_eq!(
            save("published", 1),
            Err(Refusal {
                from: "published".to_string(),
                to: "published".to_string(),
            })
        );
    }

    /// A record's status is the item's: a workflow whose new items are
    /// published places an unpublished one in an unpublished state.
    #[test]
    fn a_placement_has_the_records_status() {
        let mut w = builtin_editorial();
        w.default_state = "published".to_string();
        let admin = UserContext::administrator(Uuid::nil(), vec![]);
        assert_eq!(apply_placement(&w, 0, &admin).unwrap(), "draft");
        assert_eq!(apply_placement(&w, 1, &admin).unwrap(), "published");
        let nobody = holding(EDITORIAL, &[]);
        assert!(apply_placement(&w, 0, &nobody).is_err());
    }

    #[test]
    fn a_revision_saved_before_moderation_reads_from_its_status() {
        let workflow = builtin_editorial();
        assert_eq!(workflow.state_of(None, 1), "published");
        assert_eq!(workflow.state_of(None, 0), "draft");
        assert_eq!(workflow.state_of(Some("archived"), 0), "archived");
        assert_eq!(workflow.state_of(Some("bogus"), 1), "published");
        assert_eq!(workflow.status_of("published"), 1);
        assert_eq!(workflow.status_of("draft"), 0);
        assert_eq!(workflow.status_of("archived"), 0);
    }

    #[test]
    fn the_permission_names_are_the_existing_ones() {
        let workflow = builtin_editorial();
        let names: Vec<String> = workflow
            .transitions
            .iter()
            .map(|t| workflow.permission(&t.id))
            .collect();
        assert_eq!(
            names,
            vec![
                "use editorial transition create_new_draft",
                "use editorial transition publish",
                "use editorial transition archive",
                "use editorial transition archived_draft",
                "use editorial transition archived_published",
            ]
        );
    }

    #[test]
    fn either_of_two_transitions_with_the_same_endpoints_grants_the_move() {
        let mut w = builtin_editorial();
        w.transitions.push(Transition {
            id: "also_publish".to_string(),
            label: "Also publish".to_string(),
            from: vec!["draft".to_string()],
            to: "published".to_string(),
        });
        let user = holding(EDITORIAL, &["also_publish"]);
        assert!(w.may("draft", "published", &user));
    }

    #[test]
    fn problems_refuses_ids_that_make_ambiguous_or_oversized_permissions() {
        let mut w = builtin_editorial();
        w.id = "a transition b".to_string();
        assert!(!problems(&json!({"workflows": [w]})).is_empty());
        let mut w = builtin_editorial();
        w.transitions[0].id = "t".repeat(256);
        assert!(!problems(&json!({"workflows": [w]})).is_empty());
        let mut w = builtin_editorial();
        w.transitions[0].id = "b transition c".to_string();
        assert!(!problems(&json!({"workflows": [w]})).is_empty());
    }

    #[test]
    fn problems_names_every_broken_rule() {
        assert!(problems(&json!({"workflows": [builtin_editorial()]})).is_empty());

        let unknown_from = json!({"workflows": [{
            "id": "review", "label": "Review", "default_state": "draft",
            "states": [
                {"id": "draft", "label": "Draft", "published": false, "default_revision": false},
                {"id": "published", "label": "Published", "published": true, "default_revision": true},
            ],
            "transitions": [
                {"id": "submit", "label": "Submit", "from": ["nope"], "to": "published"},
            ],
        }]});
        let found = problems(&unknown_from);
        assert!(found.iter().any(|p| p.contains("'nope'")), "{found:?}");

        let no_published = json!({"workflows": [{
            "id": "review", "label": "Review", "default_state": "draft",
            "states": [
                {"id": "draft", "label": "Draft", "published": false, "default_revision": false},
            ],
            "transitions": [],
        }]});
        assert!(
            problems(&no_published)
                .iter()
                .any(|p| p.contains("at least one published state"))
        );

        let bad_default = json!({"workflows": [{
            "id": "review", "label": "Review", "default_state": "missing",
            "states": [
                {"id": "draft", "label": "Draft", "published": false, "default_revision": false},
                {"id": "published", "label": "Published", "published": true, "default_revision": true},
            ],
            "transitions": [],
        }]});
        assert!(
            problems(&bad_default)
                .iter()
                .any(|p| p.contains("default_state"))
        );

        let bad_id = json!({"workflows": [{
            "id": "review", "label": "Review", "default_state": "Draft-1",
            "states": [
                {"id": "Draft-1", "label": "Draft", "published": true, "default_revision": true},
            ],
            "transitions": [],
        }]});
        assert!(
            problems(&bad_id)
                .iter()
                .any(|p| p.contains("^[a-z][a-z0-9_]*$"))
        );

        let published_not_default = json!({"workflows": [{
            "id": "review", "label": "Review", "default_state": "published",
            "states": [
                {"id": "published", "label": "Published", "published": true, "default_revision": false},
            ],
            "transitions": [],
        }]});
        assert!(
            problems(&published_not_default)
                .iter()
                .any(|p| p.contains("must also be a"))
        );

        let conflicting_flags = json!({"workflows": [
            {
                "id": "a", "label": "A", "default_state": "draft",
                "states": [
                    {"id": "draft", "label": "Draft", "published": false, "default_revision": false},
                    {"id": "published", "label": "Published", "published": true, "default_revision": true},
                ],
                "transitions": [],
            },
            {
                "id": "b", "label": "B", "default_state": "draft",
                "states": [
                    {"id": "draft", "label": "Draft", "published": true, "default_revision": true},
                ],
                "transitions": [],
            },
        ]});
        assert!(
            problems(&conflicting_flags)
                .iter()
                .any(|p| p.contains("differently")),
            "{:?}",
            problems(&conflicting_flags)
        );

        let duplicate_workflow = json!({"workflows": [
            {
                "id": "review", "label": "Review", "default_state": "draft",
                "states": [
                    {"id": "draft", "label": "Draft", "published": false, "default_revision": false},
                    {"id": "published", "label": "Published", "published": true, "default_revision": true},
                ],
                "transitions": [],
            },
            {
                "id": "review", "label": "Review again", "default_state": "draft",
                "states": [
                    {"id": "draft", "label": "Draft", "published": false, "default_revision": false},
                    {"id": "published", "label": "Published", "published": true, "default_revision": true},
                ],
                "transitions": [],
            },
        ]});
        assert!(
            problems(&duplicate_workflow)
                .iter()
                .any(|p| p.contains("two workflows named 'review'")),
            "{:?}",
            problems(&duplicate_workflow)
        );

        let duplicate_transition = json!({"workflows": [{
            "id": "review", "label": "Review", "default_state": "draft",
            "states": [
                {"id": "draft", "label": "Draft", "published": false, "default_revision": false},
                {"id": "published", "label": "Published", "published": true, "default_revision": true},
            ],
            "transitions": [
                {"id": "publish", "label": "Publish", "from": ["draft"], "to": "published"},
                {"id": "publish", "label": "Publish again", "from": ["published"], "to": "draft"},
            ],
        }]});
        assert!(
            problems(&duplicate_transition)
                .iter()
                .any(|p| p.contains("two transitions named 'publish'")),
            "{:?}",
            problems(&duplicate_transition)
        );

        let empty_from = json!({"workflows": [{
            "id": "review", "label": "Review", "default_state": "draft",
            "states": [
                {"id": "draft", "label": "Draft", "published": false, "default_revision": false},
                {"id": "published", "label": "Published", "published": true, "default_revision": true},
            ],
            "transitions": [
                {"id": "publish", "label": "Publish", "from": [], "to": "published"},
            ],
        }]});
        assert!(
            problems(&empty_from)
                .iter()
                .any(|p| p.contains("at least one state")),
            "{:?}",
            problems(&empty_from)
        );
    }
}
