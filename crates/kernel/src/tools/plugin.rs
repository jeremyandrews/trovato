//! Tools a plugin declares (B419e).
//!
//! A plugin returns its tools from `tap_tools`, which the kernel gathers once
//! at boot, and answers a call through `tap_tool`, which only the invoker
//! dispatches (the handlers built here are private to this module's closures
//! and run by [`super::invoke()`]). A declaration that breaks a rule is dropped,
//! with the reason kept in [`PluginTools::rejections`] for the plugins admin
//! page, and never fails a boot: the same stance the Assistant scope registry
//! takes.
//!
//! The set is live. Every plugin that declared tools stays in the set; the
//! ones whose plugin is enabled are *live*, and only live tools are listed and
//! callable. Enabling or disabling a plugin flips its tools with
//! [`PluginTools::set_plugin_live`], which bumps [`PluginTools::change_count`]:
//! the number the MCP surface turns into `notifications/tools/list_changed`.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use parking_lot::RwLock;
use serde_json::Value;
use trovato_sdk::types::{
    ToolDeclaration, ToolEffect, ToolFailure, ToolMode, ToolRequest, ToolResponse,
};

use super::definition::{
    Declared, Description, Effect, RawDescribe, RawExecute, Tool, ToolContext,
};
use super::error::ToolError;
use super::registry::{is_valid_tool_name, registry};
use crate::tap::RequestState;

/// One declaration that was dropped, and why.
#[derive(Debug, Clone)]
pub struct ToolRejection {
    /// The plugin that declared it.
    pub plugin: String,
    /// The declared name, or `<unparsed>` when the output did not parse.
    pub tool: String,
    /// Why, in a sentence an operator can act on.
    pub reason: String,
}

#[derive(Default)]
struct Inner {
    /// Every registered tool, by name, with the plugin that owns it.
    tools: BTreeMap<String, (String, Arc<Tool>)>,
    /// The plugins whose tools are live.
    live: HashSet<String>,
    rejections: Vec<ToolRejection>,
}

/// Every tool the enabled plugins declared.
#[derive(Default)]
pub struct PluginTools {
    inner: RwLock<Inner>,
    changes: AtomicU64,
}

impl std::fmt::Debug for PluginTools {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginTools")
            .field("names", &self.names())
            .finish_non_exhaustive()
    }
}

impl PluginTools {
    /// An empty set.
    pub fn new() -> Self {
        Self::default()
    }

    /// Build the set from `tap_tools` output: `(plugin, json)` pairs in
    /// dispatch order. Every plugin that answered is live.
    pub fn from_tap_results(results: Vec<(String, String)>) -> Self {
        Self::from_tap_results_checked(results, &|_, _| true)
    }

    /// As [`Self::from_tap_results`], also dropping a tool whose permission is
    /// not one `known_permission(plugin, permission)` says exists (a kernel
    /// permission or one that same plugin
    /// declares in `tap_perm`).
    pub fn from_tap_results_checked(
        results: Vec<(String, String)>,
        known_permission: &dyn Fn(&str, &str) -> bool,
    ) -> Self {
        let set = Self::new();
        {
            let mut inner = set.inner.write();
            let plugins: Vec<String> = results.iter().map(|(plugin, _)| plugin.clone()).collect();
            for (plugin, json) in results {
                inner.live.insert(plugin.clone());
                match parse(&json) {
                    Ok(declarations) => {
                        for declaration in declarations {
                            register(&mut inner, &plugin, &plugins, declaration, known_permission);
                        }
                    }
                    Err(e) => inner.rejections.push(ToolRejection {
                        plugin: plugin.clone(),
                        tool: "<unparsed>".to_string(),
                        reason: format!("output did not parse: {e}"),
                    }),
                }
            }
            for rejection in &inner.rejections {
                tracing::warn!(
                    plugin = %rejection.plugin,
                    tool = %rejection.tool,
                    reason = %rejection.reason,
                    "dropping an invalid plugin tool declaration"
                );
            }
        }
        set
    }

    /// The tool called `name` whether or not its plugin is live: for redacting
    /// what a disabled plugin's stored proposals and audit rows hold.
    pub fn get_declared(&self, name: &str) -> Option<Arc<Tool>> {
        self.inner
            .read()
            .tools
            .get(name)
            .map(|(_, tool)| Arc::clone(tool))
    }

    /// The live tool called `name`.
    pub fn get(&self, name: &str) -> Option<Arc<Tool>> {
        let inner = self.inner.read();
        let (plugin, tool) = inner.tools.get(name)?;
        inner.live.contains(plugin).then(|| Arc::clone(tool))
    }

    /// Every live tool, sorted by name.
    pub fn tools(&self) -> Vec<Arc<Tool>> {
        let inner = self.inner.read();
        inner
            .tools
            .values()
            .filter(|(plugin, _)| inner.live.contains(plugin))
            .map(|(_, tool)| Arc::clone(tool))
            .collect()
    }

    /// Every live tool's name, sorted.
    pub fn names(&self) -> Vec<String> {
        self.tools().iter().map(|t| t.name().to_string()).collect()
    }

    /// Every live tool's name, grouped by the plugin that declared it, in one
    /// pass under one read lock.
    pub fn live_names_by_plugin(&self) -> std::collections::HashMap<String, Vec<String>> {
        let inner = self.inner.read();
        let mut grouped: std::collections::HashMap<String, Vec<String>> =
            std::collections::HashMap::new();
        for (name, (plugin, _)) in &inner.tools {
            if inner.live.contains(plugin) {
                grouped
                    .entry(plugin.clone())
                    .or_default()
                    .push(name.clone());
            }
        }
        grouped
    }

    /// The registered tools of `plugin` (live or not), sorted by name.
    pub fn declared_by(&self, plugin: &str) -> Vec<Arc<Tool>> {
        let inner = self.inner.read();
        inner
            .tools
            .values()
            .filter(|(owner, _)| owner == plugin)
            .map(|(_, tool)| Arc::clone(tool))
            .collect()
    }

    /// Every registered tool's name, live or not, sorted: a disabled plugin's
    /// tools still have audit rows to filter by.
    pub fn declared_names(&self) -> Vec<String> {
        self.inner.read().tools.keys().cloned().collect()
    }

    /// The names of the live tools of the plugins this host runs that `viewer` may
    /// call, sorted: what a site's own people may learn of the install's plugins.
    pub fn names_for(&self, viewer: &crate::tap::UserContext) -> Vec<String> {
        let inner = self.inner.read();
        inner
            .tools
            .iter()
            .filter(|(_, (plugin, tool))| {
                inner.live.contains(plugin)
                    && crate::plugin::site_plugins::active_here(plugin)
                    && viewer.can(tool.permission())
            })
            .map(|(name, _)| name.clone())
            .collect()
    }

    /// Every dropped declaration, with its reason.
    pub fn rejections(&self) -> Vec<ToolRejection> {
        self.inner.read().rejections.clone()
    }

    /// Whether `plugin`'s tools are live.
    pub fn is_plugin_live(&self, plugin: &str) -> bool {
        self.inner.read().live.contains(plugin)
    }

    /// Add `plugin`'s tools to the live set or remove them, bumping
    /// [`Self::change_count`] when that changes what is listed. A plugin that
    /// declared no tools changes nothing.
    pub fn set_plugin_live(&self, plugin: &str, live: bool) {
        let mut inner = self.inner.write();
        let has_tools = inner.tools.values().any(|(owner, _)| owner == plugin);
        let changed = if live {
            inner.live.insert(plugin.to_string())
        } else {
            inner.live.remove(plugin)
        };
        if changed && has_tools {
            self.changes.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// How many times the set of live tools has changed since boot. The MCP
    /// surface compares it between requests to send
    /// `notifications/tools/list_changed`.
    pub fn change_count(&self) -> u64 {
        self.changes.load(Ordering::SeqCst)
    }
}

/// Decode `tap_tools` output, tolerating the string wrapped form a
/// `String` returning tap would produce.
fn parse(json: &str) -> Result<Vec<Value>, String> {
    let value: Value = serde_json::from_str(json).map_err(|e| e.to_string())?;
    let value = match value {
        Value::String(ref inner) => serde_json::from_str::<Value>(inner).unwrap_or(value),
        other => other,
    };
    match value {
        Value::Array(items) => Ok(items),
        _ => Err("expected a JSON array of tool declarations".to_string()),
    }
}

fn register(
    inner: &mut Inner,
    plugin: &str,
    plugins: &[String],
    raw: Value,
    known_permission: &dyn Fn(&str, &str) -> bool,
) {
    let shown = raw
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("<unnamed>")
        .to_string();
    let reject = |inner: &mut Inner, reason: String| {
        inner.rejections.push(ToolRejection {
            plugin: plugin.to_string(),
            tool: shown.clone(),
            reason,
        });
    };
    let declaration: ToolDeclaration = match serde_json::from_value(raw) {
        Ok(d) => d,
        Err(e) => return reject(inner, format!("not a tool declaration: {e}")),
    };
    let prefix = format!("{plugin}_");
    if !is_valid_tool_name(&declaration.name) {
        return reject(
            inner,
            format!(
                "bad tool name {:?}: must match [a-z][a-z0-9_]* and be at most 64 characters",
                declaration.name
            ),
        );
    }
    if !declaration.name.starts_with(&prefix) || declaration.name.len() == prefix.len() {
        return reject(
            inner,
            format!(
                "tool name {:?} must be {prefix}<action>: a plugin's tools carry its own name",
                declaration.name
            ),
        );
    }
    // `notes_admin_purge` starts with `notes_` too, and is `notes_admin`'s.
    if let Some(owner) = plugins.iter().find(|other| {
        other.starts_with(&prefix)
            && declaration
                .name
                .strip_prefix(other.as_str())
                .is_some_and(|action| action.starts_with('_'))
    }) {
        return reject(
            inner,
            format!(
                "tool name {:?} belongs to plugin '{owner}', whose name it starts with",
                declaration.name
            ),
        );
    }
    if registry().get(&declaration.name).is_some() {
        return reject(
            inner,
            format!("{:?} is already a kernel tool", declaration.name),
        );
    }
    if let Some((owner, _)) = inner.tools.get(&declaration.name) {
        let owner = owner.clone();
        return reject(
            inner,
            format!(
                "{:?} is already declared by plugin '{owner}'",
                declaration.name
            ),
        );
    }
    if declaration.effect != ToolEffect::Read && !declaration.describe {
        return reject(
            inner,
            format!(
                "{:?} changes things and must answer describe (declare describe: true and answer mode \"describe\" without changing anything)",
                declaration.name
            ),
        );
    }
    if declaration.permission.trim().is_empty() {
        return reject(
            inner,
            "a tool must name the permission it needs".to_string(),
        );
    }
    if !known_permission(plugin, &declaration.permission) {
        return reject(
            inner,
            format!(
                "permission {:?} is neither a kernel permission nor declared in tap_perm",
                declaration.permission
            ),
        );
    }
    let effect = match declaration.effect {
        ToolEffect::Read => Effect::Read,
        ToolEffect::Write => Effect::Write,
        ToolEffect::Destructive => Effect::Destructive,
    };
    let describe: Option<RawDescribe> = (effect != Effect::Read)
        .then(|| describe_handler(plugin.to_string(), declaration.name.clone()));
    let built = Tool::from_declared(
        Declared {
            name: declaration.name.clone(),
            title: declaration.title,
            description: declaration.description,
            effect,
            idempotent: declaration.idempotent,
            permission: declaration.permission,
            input_schema: declaration.input_schema,
            output_schema: declaration.output_schema,
        },
        execute_handler(plugin.to_string(), declaration.name.clone()),
        describe,
    );
    match built {
        Ok(tool) => {
            inner
                .tools
                .insert(declaration.name, (plugin.to_string(), Arc::new(tool)));
        }
        Err(reason) => reject(inner, reason),
    }
}

fn execute_handler(plugin: String, tool: String) -> RawExecute {
    Arc::new(move |ctx, input| {
        let (plugin, tool) = (plugin.clone(), tool.clone());
        Box::pin(async move {
            let answer = ask(&ctx, &plugin, &tool, input, ToolMode::Execute).await?;
            Ok(answer.output)
        })
    })
}

fn describe_handler(plugin: String, tool: String) -> RawDescribe {
    Arc::new(move |ctx, input| {
        let (plugin, tool) = (plugin.clone(), tool.clone());
        Box::pin(async move {
            let answer = ask(&ctx, &plugin, &tool, input, ToolMode::Describe).await?;
            let summary = answer
                .summary
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| format!("Run {tool}."));
            let details = if answer.output.is_null() {
                serde_json::json!({})
            } else {
                answer.output
            };
            Ok(Description { summary, details })
        })
    })
}

/// Call the plugin's `tap_tool` as the caller, with services and the caller's
/// real permissions, and turn a failure into a [`ToolError`].
async fn ask(
    ctx: &ToolContext,
    plugin: &str,
    tool: &str,
    input: Value,
    mode: ToolMode,
) -> Result<ToolResponse, ToolError> {
    let mut request = ToolRequest::new(tool, input, mode, ctx.user.id.to_string());
    request.channel = ctx.channel.as_str().to_string();
    request.proposal_id = ctx.proposal_id.map(|id| id.to_string());
    let payload = serde_json::to_string(&request).map_err(ToolError::internal)?;
    let tap_state = RequestState::new((*ctx.user).clone(), ctx.state.tap_services().clone());
    let result = ctx
        .state
        .tap_dispatcher()
        .dispatch_to_plugin("tap_tool", &payload, plugin, tap_state)
        .await
        .ok_or_else(|| ToolError::internal(format!("tap_tool of {plugin} did not run")))?;
    let answer = decode(&result.output).ok_or_else(|| {
        ToolError::internal(format!(
            "tap_tool of {plugin} did not answer a ToolResponse"
        ))
    })?;
    if answer.ok {
        return Ok(answer);
    }
    Err(failure(answer.error))
}

fn decode(raw: &str) -> Option<ToolResponse> {
    let value: Value = serde_json::from_str(raw).ok()?;
    let value = match value {
        Value::String(ref inner) => serde_json::from_str::<Value>(inner).unwrap_or(value),
        other => other,
    };
    serde_json::from_value(value).ok()
}

fn failure(error: Option<ToolFailure>) -> ToolError {
    let Some(error) = error else {
        return ToolError::internal("tap_tool failed without an error");
    };
    match error.kind.as_str() {
        "not_found" => ToolError::not_found(error.message),
        "invalid_input" => ToolError::invalid("", error.message),
        "forbidden" => ToolError::forbidden(error.message),
        "conflict" => ToolError::conflict(error.message, None),
        _ => ToolError::internal(error.message),
    }
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn declaration(name: &str, permission: &str) -> Value {
        serde_json::json!({
            "name": name,
            "title": "T",
            "description": "D",
            "input_schema": {"type": "object", "properties": {}},
            "output_schema": {"type": "object", "properties": {}},
            "effect": "read",
            "permission": permission,
        })
    }

    #[test]
    fn a_plugin_may_not_use_a_permission_another_plugin_declared() {
        let results = vec![
            (
                "alpha".to_string(),
                serde_json::json!([declaration("alpha_a", "alpha use")]).to_string(),
            ),
            (
                "beta".to_string(),
                serde_json::json!([declaration("beta_b", "alpha use")]).to_string(),
            ),
        ];
        let tools = PluginTools::from_tap_results_checked(results, &|plugin, permission| {
            permission == "alpha use" && plugin == "alpha"
        });
        assert_eq!(tools.names(), vec!["alpha_a".to_string()]);
        assert_eq!(tools.rejections().len(), 1);
        assert_eq!(tools.rejections()[0].plugin, "beta");
    }

    /// `notes_admin_purge` starts with `notes_` too: it is `notes_admin`'s,
    /// in whatever order the two answer.
    #[test]
    fn a_tool_belongs_to_the_plugin_with_the_longest_name() {
        let short = (
            "notes".to_string(),
            serde_json::json!([
                declaration("notes_admin_purge", "access content"),
                declaration("notes_administer", "access content"),
            ])
            .to_string(),
        );
        let long = (
            "notes_admin".to_string(),
            serde_json::json!([declaration("notes_admin_purge", "access content")]).to_string(),
        );
        for results in [vec![short.clone(), long.clone()], vec![long, short.clone()]] {
            let tools = PluginTools::from_tap_results(results);
            assert_eq!(tools.names(), ["notes_admin_purge", "notes_administer"]);
            assert_eq!(tools.declared_by("notes_admin").len(), 1);
            assert_eq!(tools.rejections().len(), 1);
            assert_eq!(tools.rejections()[0].plugin, "notes");
        }
        // Alone, it may use the name.
        assert_eq!(PluginTools::from_tap_results(vec![short]).names().len(), 2);
    }

    /// A site's people learn of the tools of the plugins it runs that they may
    /// use: not of another site's, a disabled plugin's or one they may not use.
    #[tokio::test]
    async fn a_site_is_offered_only_its_own_plugins_tools() {
        use crate::plugin::site_plugins::{SitePolicy, set_for_tests};
        use crate::tenant_scope::{Scope, scope};
        use uuid::Uuid;
        let (here, elsewhere) = (Uuid::now_v7(), Uuid::now_v7());
        let names = ["s26_unit_here", "s26_unit_else", "s26_unit_off"];
        set_for_tests(
            &names.map(|name| (name, SitePolicy::OperatorAssigned)),
            &[(here, names[0]), (elsewhere, names[1]), (here, names[2])],
        );
        let tools = PluginTools::from_tap_results(
            names
                .map(|name| {
                    let own = [
                        declaration(&format!("{name}_open"), "access content"),
                        declaration(&format!("{name}_shut"), "administer it"),
                    ];
                    (name.to_string(), serde_json::json!(own).to_string())
                })
                .to_vec(),
        );
        tools.set_plugin_live(names[2], false);
        let viewer = crate::tap::UserContext::authenticated(
            Uuid::now_v7(),
            vec!["access content".to_string()],
        );
        let on = |tenant| Scope {
            tenant,
            network_host: false,
        };
        let offered = scope(on(here), async { tools.names_for(&viewer) }).await;
        assert_eq!(offered, ["s26_unit_here_open"]);
        let offered = scope(on(elsewhere), async { tools.names_for(&viewer) }).await;
        assert_eq!(offered, ["s26_unit_else_open"]);
    }

    #[test]
    fn a_disabled_plugins_tool_is_still_found_as_declared() {
        let results = vec![(
            "alpha".to_string(),
            serde_json::json!([declaration("alpha_a", "access content")]).to_string(),
        )];
        let tools = PluginTools::from_tap_results(results);
        tools.set_plugin_live("alpha", false);
        assert!(tools.get("alpha_a").is_none());
        assert!(tools.get_declared("alpha_a").is_some());
        assert!(tools.live_names_by_plugin().is_empty());
    }
}
