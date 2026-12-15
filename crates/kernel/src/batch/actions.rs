//! The bulk actions a batch can run.
//!
//! One [`BulkActionRegistry`] is built at startup and held in `AppState`. The
//! content list renders its action select from it, `/api/v1/batch` refuses any
//! name it does not hold, and the executor looks every batch's `operation_type`
//! up in it. The permission sets an action needs live here and nowhere else.
//!
//! A plugin's `[[bulk_actions]]` join as `<plugin>.<name>` ([`BulkOp::Plugin`]).
//! They are loaded with the plugins at startup and listed only while the plugin
//! is enabled in the scope asking, so disabling a plugin removes its actions
//! from the select and from `/api/v1/batch`, and a batch of one fails.

use std::collections::HashSet;
use std::sync::Arc;

use parking_lot::RwLock;
use uuid::Uuid;

use crate::content::{ADMINISTER_CONTENT, PUBLISH_CONTENT};
use crate::i18n::UiMessage;
use crate::models::UpdateItem;
use crate::plugin::BulkActionDecl;
use crate::tap::UserContext;

/// The permissions that admit someone to edit content, their own at least.
const EDIT: &[&str] = &["edit any content", "edit own content"];

/// The permissions that admit someone to delete content, their own at least.
const DELETE: &[&str] = &["delete any content", "delete own content"];

/// What changing an item's published state needs besides the edit permission.
const PUBLISH: &[&str] = &[PUBLISH_CONTENT];

/// What setting an item's promote or sticky flag needs besides the edit
/// permission: the answer `ItemService` gives one item at a time, asked once.
const PROMOTE: &[&str] = &[PUBLISH_CONTENT, ADMINISTER_CONTENT];

/// What one action does to each item it is given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BulkOp {
    /// Set the published state.
    SetStatus(i16),
    /// Set the promoted to the front page flag.
    SetPromote(i16),
    /// Set the sticky flag.
    SetSticky(i16),
    /// Move to the stage the batch's `stage` parameter names.
    MoveToStage,
    /// Delete.
    Delete,
    /// Run the declaring plugin's `tap_bulk_action`, once per chunk.
    Plugin,
}

/// One bulk action: its name, its label, who may run it and what it does.
#[derive(Debug, Clone)]
pub struct BulkAction {
    /// The name a form posts and `/api/v1/batch` takes as `operation_type`.
    pub name: String,
    /// The select's option, an English source the form templates translate.
    pub label: String,
    /// Sets of permissions: the user must hold one of every set.
    permissions: Vec<Vec<String>>,
    /// What it does to each item.
    op: BulkOp,
    /// The plugin that declared it, and that the tap goes to; `None` for the
    /// kernel's own.
    plugin: Option<String>,
}

/// What a batch of a bulk action works on, read from its `params`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BulkParams {
    /// The selected items, each once, in the order they were chosen.
    pub item_ids: Vec<Uuid>,
    /// The target of a move.
    pub stage: Option<Uuid>,
}

impl BulkAction {
    /// Whether `user` holds the permissions the action needs. A site
    /// administrator holds them all ([`UserContext::can`]).
    pub fn permits(&self, user: &UserContext) -> bool {
        self.permissions
            .iter()
            .all(|set| set.iter().any(|permission| user.can(permission)))
    }

    /// An action a plugin declared: registered as `<plugin>.<name>`, and run
    /// by that plugin's tap. Each permission it names is a set of its own, so
    /// the user must hold them all.
    pub fn from_declaration(plugin: &str, decl: &BulkActionDecl) -> Self {
        Self {
            name: format!("{plugin}.{}", decl.name),
            label: decl.label.clone(),
            permissions: decl.permissions.iter().map(|p| vec![p.clone()]).collect(),
            op: BulkOp::Plugin,
            plugin: Some(plugin.to_string()),
        }
    }

    /// The plugin whose tap runs the action, and the name it knows it by:
    /// `None` for a kernel action.
    pub fn plugin_tap(&self) -> Option<(&str, &str)> {
        let plugin = self.plugin.as_deref()?;
        Some((plugin, self.name.strip_prefix(plugin)?.strip_prefix('.')?))
    }

    /// Whether the action needs a target stage.
    pub fn needs_stage(&self) -> bool {
        self.op == BulkOp::MoveToStage
    }

    /// Read a batch's `params`: `item_ids`, an array of UUIDs with at least
    /// one, and for a move `stage`, a stage id.
    pub fn parse_params(&self, params: &serde_json::Value) -> Result<BulkParams, String> {
        let ids = params
            .get("item_ids")
            .and_then(|v| v.as_array())
            .ok_or("params.item_ids must be an array of item ids")?;
        let mut item_ids: Vec<Uuid> = Vec::with_capacity(ids.len());
        let mut seen = std::collections::HashSet::with_capacity(ids.len());
        for value in ids {
            let id = value
                .as_str()
                .and_then(|s| Uuid::parse_str(s).ok())
                .ok_or("params.item_ids holds a value that is not an item id")?;
            if seen.insert(id) {
                item_ids.push(id);
            }
        }
        if item_ids.is_empty() {
            return Err("No items selected.".to_string());
        }
        let stage = if self.needs_stage() {
            let stage = params
                .get("stage")
                .and_then(|v| v.as_str())
                .and_then(|s| Uuid::parse_str(s.trim()).ok())
                .ok_or("params.stage must be a stage id")?;
            Some(stage)
        } else {
            None
        };
        Ok(BulkParams { item_ids, stage })
    }

    /// The change one item gets, or `None` when the action deletes.
    pub fn update(&self, stage: Option<Uuid>) -> Option<UpdateItem> {
        let mut update = UpdateItem {
            author_id: None,
            created: None,
            stage_id: None,
            title: None,
            status: None,
            fields: None,
            promote: None,
            sticky: None,
            log: Some(format!("Bulk {}", self.name)),
        };
        match self.op {
            BulkOp::SetStatus(status) => update.status = Some(status),
            BulkOp::SetPromote(flag) => update.promote = Some(flag),
            BulkOp::SetSticky(flag) => update.sticky = Some(flag),
            BulkOp::MoveToStage => {
                update.stage_id = stage;
                update.log = Some("Bulk move to stage".to_string());
            }
            BulkOp::Delete | BulkOp::Plugin => return None,
        }
        Some(update)
    }

    /// The sentence a finished run is reported with: one whole sentence per
    /// action, singular and plural, so each can be translated, and the
    /// failures as a number after it.
    pub fn message(&self, succeeded: u32, failed: u32) -> UiMessage {
        let (one, many) = match (self.op, self.name.as_str()) {
            (BulkOp::Delete, _) => ("{count} item deleted.", "{count} items deleted."),
            (BulkOp::Plugin, _) => ("{count} item processed.", "{count} items processed."),
            (BulkOp::MoveToStage, _) => ("{count} item moved.", "{count} items moved."),
            (BulkOp::SetStatus(1), _) => ("{count} item published.", "{count} items published."),
            (BulkOp::SetStatus(_), _) => {
                ("{count} item unpublished.", "{count} items unpublished.")
            }
            (BulkOp::SetPromote(1), _) => (
                "{count} item promoted to the front page.",
                "{count} items promoted to the front page.",
            ),
            (BulkOp::SetPromote(_), _) => (
                "{count} item removed from the front page.",
                "{count} items removed from the front page.",
            ),
            (BulkOp::SetSticky(1), _) => {
                ("{count} item made sticky.", "{count} items made sticky.")
            }
            (BulkOp::SetSticky(_), _) => (
                "{count} item made not sticky.",
                "{count} items made not sticky.",
            ),
        };
        if failed > 0 {
            UiMessage::new(format!("{one} Failed: {{failed}}."))
                .plural(format!("{many} Failed: {{failed}}."), i64::from(succeeded))
                .arg("failed", failed.to_string())
                .error()
        } else {
            UiMessage::new(one).plural(many, i64::from(succeeded))
        }
    }
}

/// Every bulk action the site can run, in the order the select lists them.
#[derive(Debug, Clone)]
pub struct BulkActionRegistry {
    /// The plugins enabled network wide, shared with `AppState`. `None` for a
    /// registry of kernel actions alone.
    enabled: Option<Arc<RwLock<HashSet<String>>>>,
    actions: Vec<BulkAction>,
}

impl BulkActionRegistry {
    /// The registry with the kernel's own actions.
    pub fn kernel_actions() -> Self {
        let kernel =
            |name: &str, label: &str, permissions: Vec<&'static [&'static str]>, op| BulkAction {
                name: name.to_string(),
                label: label.to_string(),
                permissions: permissions
                    .into_iter()
                    .map(|set| set.iter().map(|p| (*p).to_string()).collect())
                    .collect(),
                op,
                plugin: None,
            };
        Self {
            enabled: None,
            actions: vec![
                kernel(
                    "publish",
                    "Publish selected",
                    vec![EDIT, PUBLISH],
                    BulkOp::SetStatus(1),
                ),
                kernel(
                    "unpublish",
                    "Unpublish selected",
                    vec![EDIT, PUBLISH],
                    BulkOp::SetStatus(0),
                ),
                kernel(
                    "promote",
                    "Promote selected to front page",
                    vec![EDIT, PROMOTE],
                    BulkOp::SetPromote(1),
                ),
                kernel(
                    "demote",
                    "Remove selected from front page",
                    vec![EDIT, PROMOTE],
                    BulkOp::SetPromote(0),
                ),
                kernel(
                    "sticky",
                    "Make selected sticky",
                    vec![EDIT, PROMOTE],
                    BulkOp::SetSticky(1),
                ),
                kernel(
                    "unsticky",
                    "Make selected not sticky",
                    vec![EDIT, PROMOTE],
                    BulkOp::SetSticky(0),
                ),
                kernel("delete", "Delete selected", vec![DELETE], BulkOp::Delete),
                // A move is an edit; each item's move is decided by the
                // editorial workflow in `ItemService::update`.
                kernel(
                    "move_to_stage",
                    "Move selected to stage",
                    vec![EDIT],
                    BulkOp::MoveToStage,
                ),
            ],
        }
    }

    /// Add the actions the loaded plugins declare, each listed while its
    /// plugin is in `enabled` (and active in the scope asking). A name
    /// already held is skipped so one can never shadow another.
    pub fn with_plugins<'a>(
        mut self,
        enabled: Arc<RwLock<HashSet<String>>>,
        plugins: impl IntoIterator<Item = (&'a str, &'a [BulkActionDecl])>,
    ) -> Self {
        self.enabled = Some(enabled);
        // The plugins are a map: list their actions in one order, by plugin.
        let mut plugins: Vec<_> = plugins.into_iter().collect();
        plugins.sort_by_key(|(plugin, _)| *plugin);
        for (plugin, decls) in plugins {
            for decl in decls {
                if !self.push(BulkAction::from_declaration(plugin, decl)) {
                    tracing::warn!(plugin, action = %decl.name, "bulk action name already taken");
                }
            }
        }
        self
    }

    /// Add an action; a name already held is refused so one can never shadow
    /// another.
    fn push(&mut self, action: BulkAction) -> bool {
        if self.actions.iter().any(|a| a.name == action.name) {
            return false;
        }
        self.actions.push(action);
        true
    }

    /// The action called `name`.
    pub fn get(&self, name: &str) -> Option<&BulkAction> {
        self.actions
            .iter()
            .find(|a| a.name == name)
            .filter(|a| self.is_live(a))
    }

    /// Whether the action's plugin, if it has one, is enabled where we are.
    fn is_live(&self, action: &BulkAction) -> bool {
        let Some(plugin) = action.plugin.as_deref() else {
            return true;
        };
        self.enabled
            .as_ref()
            .is_some_and(|enabled| enabled.read().contains(plugin))
            && crate::plugin::site_plugins::active_here(plugin)
    }

    /// The actions `user` may run, in select order.
    pub fn offered<'a>(&'a self, user: &'a UserContext) -> impl Iterator<Item = &'a BulkAction> {
        self.actions
            .iter()
            .filter(|a| self.is_live(a) && a.permits(user))
    }
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn user(permissions: &[&str]) -> UserContext {
        UserContext::authenticated(
            Uuid::now_v7(),
            permissions.iter().map(|p| (*p).to_string()).collect(),
        )
    }

    #[test]
    fn publish_needs_edit_and_publish() {
        let registry = BulkActionRegistry::kernel_actions();
        let publish = registry.get("publish").unwrap();
        assert!(publish.permits(&user(&["edit own content", PUBLISH_CONTENT])));
        assert!(!publish.permits(&user(&["edit any content"])));
        assert!(!publish.permits(&user(&[PUBLISH_CONTENT])));
    }

    #[test]
    fn delete_is_not_given_with_publish() {
        let registry = BulkActionRegistry::kernel_actions();
        let held = user(&["edit any content", PUBLISH_CONTENT]);
        assert!(!registry.get("delete").unwrap().permits(&held));
        assert!(registry.get("sticky").unwrap().permits(&held));
    }

    #[test]
    fn unknown_names_are_not_registered() {
        assert!(
            BulkActionRegistry::kernel_actions()
                .get("reindex")
                .is_none()
        );
    }

    #[test]
    fn params_keep_each_id_once_and_need_a_stage_for_a_move() {
        let registry = BulkActionRegistry::kernel_actions();
        let a = Uuid::now_v7();
        let b = Uuid::now_v7();
        let params = serde_json::json!({ "item_ids": [a, b, a] });
        let parsed = registry
            .get("publish")
            .unwrap()
            .parse_params(&params)
            .unwrap();
        assert_eq!(parsed.item_ids, vec![a, b]);
        assert!(
            registry
                .get("move_to_stage")
                .unwrap()
                .parse_params(&params)
                .is_err()
        );
        assert!(
            registry
                .get("publish")
                .unwrap()
                .parse_params(&serde_json::json!({ "item_ids": [] }))
                .is_err()
        );
    }

    #[test]
    fn a_plugin_action_needs_every_permission_it_names_and_its_plugin_on() {
        let enabled = Arc::new(RwLock::new(HashSet::from(["pl".to_string()])));
        let decls = vec![BulkActionDecl {
            name: "archive".to_string(),
            label: "Archive selected".to_string(),
            permissions: vec![
                "edit any content".to_string(),
                "archive content".to_string(),
            ],
        }];
        let registry = BulkActionRegistry::kernel_actions()
            .with_plugins(enabled.clone(), [("pl", decls.as_slice())]);
        let action = registry.get("pl.archive").unwrap();
        assert_eq!(action.plugin_tap(), Some(("pl", "archive")));
        let both = user(&["edit any content", "archive content"]);
        assert!(action.permits(&both));
        assert!(!action.permits(&user(&["archive content"])));
        assert!(!action.permits(&user(&["edit any content"])));
        assert!(registry.offered(&both).any(|a| a.name == "pl.archive"));

        enabled.write().clear();
        assert!(registry.get("pl.archive").is_none());
        assert!(registry.offered(&both).all(|a| a.name != "pl.archive"));
        assert!(registry.get("publish").is_some());
    }

    #[test]
    fn a_registered_name_is_not_taken_twice() {
        let mut registry = BulkActionRegistry::kernel_actions();
        let again = registry.get("publish").unwrap().clone();
        assert!(!registry.push(again));
    }
}
