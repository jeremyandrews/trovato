//! What a site says of the entries plugins put in its menus: another title, another place,
//! another weight, or not shown.
//!
//! It is kept in the menu's record, as `settings.overrides`, by the path the plugin
//! registered:
//!
//! ```yaml
//! overrides:
//!   /blog: { title: News, weight: 5, parent: "", shown: false }
//! ```
//!
//! A key left out is as the plugin says. `parent` is the registered path of another entry
//! of the same menu, or `""` for the top of the menu. The registry itself never changes, so
//! routes, permissions, breadcrumbs and tabs are the plugin's whatever is said here.
//!
//! An entry is in the menu its own plugin puts it in ([`menu_of`]): under `/user` it is in
//! `account`, under nothing in `main`. An override for an entry that is not
//! [`offered`] here counts for nothing and is kept: its plugin may come back.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::registry::{MenuDefinition, MenuRegistry, is_route_parameter, nav_entry_for};
use crate::content::menu_tree::DEPTH_LIMIT;
use crate::tap::UserContext;

/// The menu of the entries that name no parent.
pub const MAIN: &str = "main";
/// The menu of the entries under [`ACCOUNT_TOP`].
pub const ACCOUNT: &str = "account";
/// What the entries at the top of [`ACCOUNT`] name as their parent.
const ACCOUNT_TOP: &str = "/user";

/// The key of a menu's settings that holds its overrides.
pub const SETTING: &str = "overrides";

/// The longest title an entry may be given.
pub const TITLE_MAX: usize = 255;

/// What a site says of one entry. A field left out is as the plugin says.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EntryOverride {
    /// The text the entry shows, the same in every language.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Its place among the entries beside it: a lower weight comes first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weight: Option<i32>,
    /// The path of the entry of the same menu it is under, or "" for the top level.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// false to keep the entry, and what is under it, out of the menu. Its page stays as it
    /// is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shown: Option<bool>,
}

impl EntryOverride {
    /// Whether everything is as the plugin says.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// What a stored value says, without what this release cannot read.
    fn stored(value: &Value) -> Self {
        let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_string);
        Self {
            title: text("title").filter(|title| !title.trim().is_empty()),
            weight: value
                .get("weight")
                .and_then(Value::as_i64)
                .and_then(|weight| i32::try_from(weight).ok()),
            parent: text("parent"),
            shown: value.get("shown").and_then(Value::as_bool),
        }
    }

    fn hides(&self) -> bool {
        self.shown == Some(false)
    }
}

/// The overrides of one menu, by the path of the entry.
pub type Overrides = BTreeMap<String, EntryOverride>;

/// The overrides in a menu's stored `settings`.
pub fn overrides_in(settings: &Value) -> Overrides {
    settings.get(SETTING).map(stored).unwrap_or_default()
}

/// The overrides in the stored value of [`SETTING`].
pub fn stored(overrides: &Value) -> Overrides {
    overrides
        .as_object()
        .into_iter()
        .flatten()
        .map(|(path, value)| (path.clone(), EntryOverride::stored(value)))
        .filter(|(_, over)| !over.is_empty())
        .collect()
}

/// Put `over` in `settings` for the entry at `path`, or take away what is there when it says
/// nothing. Everything else of the settings stays.
pub fn put_in(
    settings: &mut Value,
    path: &str,
    over: &EntryOverride,
) -> Result<(), serde_json::Error> {
    if !settings.is_object() {
        *settings = Value::Object(serde_json::Map::new());
    }
    let Some(settings) = settings.as_object_mut() else {
        return Ok(());
    };
    let mut overrides = match settings.remove(SETTING) {
        Some(Value::Object(overrides)) => overrides,
        _ => serde_json::Map::new(),
    };
    if over.is_empty() {
        overrides.remove(path);
    } else {
        overrides.insert(path.to_string(), serde_json::to_value(over)?);
    }
    if !overrides.is_empty() {
        settings.insert(SETTING.to_string(), Value::Object(overrides));
    }
    Ok(())
}

/// Check the overrides in the `settings` of a menu's config file, whose entries may be of
/// plugins this server does not have.
///
/// # Errors
///
/// What is wrong, naming the entry.
pub fn check(settings: &Value) -> Result<(), String> {
    let Some(settings) = settings.as_object() else {
        return Err("settings must hold keys and their values".to_string());
    };
    let Some(overrides) = settings.get(SETTING) else {
        return Ok(());
    };
    let Some(overrides) = overrides.as_object() else {
        return Err("overrides must hold paths of entries".to_string());
    };
    for (path, value) in overrides {
        if !path.starts_with('/') || !storable(path) {
            return Err(format!("overrides: {path:?} is no path of an entry"));
        }
        let over =
            EntryOverride::deserialize(value).map_err(|why| format!("overrides: {path}: {why}"))?;
        if let Some(title) = &over.title
            && (title.trim().is_empty() || title.chars().count() > TITLE_MAX || !storable(title))
        {
            return Err(format!(
                "overrides: {path}: a title has from 1 to {TITLE_MAX} characters, none of them \
                 NUL"
            ));
        }
        if let Some(parent) = &over.parent
            && (parent == path
                || !(parent.is_empty() || parent.starts_with('/') && storable(parent)))
        {
            return Err(format!(
                "overrides: {path}: parent must be the path of another entry, or \"\" for the \
                 top level"
            ));
        }
    }
    Ok(())
}

/// The path of an override in `settings` whose parents lead back to it among the overrides
/// alone. Moves that were each in order can store such a round while a plugin was off.
pub fn round(settings: &Value) -> Option<String> {
    let overrides = overrides_in(settings);
    let mut judged: HashSet<&str> = HashSet::new();
    for start in overrides.keys() {
        let mut passed: HashSet<&str> = HashSet::new();
        let mut at = Some(start.as_str());
        while let Some(here) = at.filter(|here| !judged.contains(here)) {
            if !passed.insert(here) {
                return Some(here.to_string());
            }
            at = overrides.get(here).and_then(|over| over.parent.as_deref());
        }
        judged.extend(passed);
    }
    None
}

/// Whether the database can hold `text`: it takes every character but NUL.
pub fn storable(text: &str) -> bool {
    !text.contains('\0')
}

/// How many entries `before`, the stored settings of a menu, says something of and `after`
/// nothing.
pub fn lost(before: &Value, after: &Value) -> usize {
    let said = |settings: &Value, path: &str| {
        let overrides = settings.get(SETTING).and_then(Value::as_object);
        overrides.is_some_and(|overrides| overrides.contains_key(path))
    };
    let overrides = before.get(SETTING).and_then(Value::as_object);
    let paths = overrides.into_iter().flat_map(serde_json::Map::keys);
    paths.filter(|path| !said(after, path)).count()
}

/// Whether a menu's stored `settings` hold anything for the entry at `path`, readable by this
/// release or not.
pub fn holds(settings: &Value, path: &str) -> bool {
    let overrides = settings.get(SETTING).and_then(Value::as_object);
    overrides.is_some_and(|overrides| overrides.contains_key(path))
}

/// The menu the plugin of `entry` puts it in: [`MAIN`], [`ACCOUNT`], or none when it is
/// under something that is in neither, as an entry of the admin pages is.
pub fn menu_of(registry: &MenuRegistry, entry: &MenuDefinition) -> Option<&'static str> {
    let mut parent = entry.parent.as_deref();
    for _ in 0..DEPTH_LIMIT {
        match parent {
            None => return Some(MAIN),
            Some(ACCOUNT_TOP) => return Some(ACCOUNT),
            Some(above) => parent = registry.get(above)?.parent.as_deref(),
        }
    }
    None
}

/// Whether plugin entries are drawn in the `main` menu here: not on a hosted network, where a
/// site's main navigation is its own links (BG79).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MainHasEntries(pub bool);

impl MainHasEntries {
    /// As the server `state` is set up.
    pub fn on(state: &crate::state::AppState) -> Self {
        Self(state.runtime().tenant_resolution != crate::middleware::TenantResolution::Host)
    }
}

/// Whether `entry` is one the people of here may override in `menu`: one that is drawn
/// there for somebody, of a plugin this site runs and did not get from the operator
/// ([`SitePolicy::OperatorAssigned`]), which no site role is shown.
///
/// [`SitePolicy::OperatorAssigned`]: crate::plugin::site_plugins::SitePolicy::OperatorAssigned
fn offered(
    registry: &MenuRegistry,
    menu: &str,
    main: MainHasEntries,
    entry: &MenuDefinition,
) -> bool {
    entry.visible
        && of_menu(registry, menu, main, entry)
        && !entry.local_task
        && followable(&entry.path)
}

/// Whether `path` is an address somebody can be sent to, as [`nav_entry_for`] judges it.
fn followable(path: &str) -> bool {
    !path
        .split('/')
        .any(|segment| segment != "{uid}" && is_route_parameter(segment))
}

/// [`offered`], whether or not the plugin keeps the entry out of menus.
fn of_menu(
    registry: &MenuRegistry,
    menu: &str,
    main: MainHasEntries,
    entry: &MenuDefinition,
) -> bool {
    (menu != MAIN || main.0) && menu_of(registry, entry) == Some(menu) && named_here(&entry.plugin)
}

/// Whether the screens of here may name `plugin`: on a site's own host, one the site runs
/// and did not get from the operator.
pub fn named_here(plugin: &str) -> bool {
    use crate::plugin::site_plugins::{SitePolicy, active_here, policy_of};
    crate::services::people::site().is_none()
        || (active_here(plugin) && policy_of(plugin) != SitePolicy::OperatorAssigned)
}

/// Whether `path` is an entry of `menu` its plugin keeps out of menus.
pub fn kept_out(registry: &MenuRegistry, menu: &str, main: MainHasEntries, path: &str) -> bool {
    registry
        .get(path)
        .is_some_and(|entry| !entry.visible && of_menu(registry, menu, main, entry))
}

/// The entry at `path` when it can be overridden in `menu` here.
pub fn offered_at<'a>(
    registry: &'a MenuRegistry,
    menu: &str,
    main: MainHasEntries,
    path: &str,
) -> Option<&'a MenuDefinition> {
    registry
        .get(path)
        .filter(|entry| offered(registry, menu, main, entry))
}

/// Whether an entry may be moved under the one at `path`: not under `/user`, whose entries
/// are the account links, though it may be an entry of `main` itself.
pub fn takes_entries(path: &str) -> bool {
    path != ACCOUNT_TOP
}

/// Whether an entry of `menu` may be moved under the one at `parent` here.
fn parent_offered(registry: &MenuRegistry, menu: &str, main: MainHasEntries, parent: &str) -> bool {
    takes_entries(parent) && offered_at(registry, menu, main, parent).is_some()
}

// ---------------------------------------------------------------------------
// Where the entries are
// ---------------------------------------------------------------------------

/// One entry at one place. An entry registered more than once under more than one parent, as
/// the page and the post of a form may be, has a node for each.
#[derive(Debug)]
struct Node<'a> {
    /// The path of the entry it is under, `None` at the top of `main`.
    parent: Option<String>,
    /// When the plugins put it there, in the order they registered their entries.
    order: usize,
    entry: Cow<'a, MenuDefinition>,
}

impl Node<'_> {
    /// Whether this is the one place that counts where an entry can have only one, as on its
    /// menu's page: that of the registration the registry answers with, the page's.
    fn is_own(&self) -> bool {
        self.parent == self.entry.parent
    }

    /// The path of the entry above it in its own menu, `None` at the top. `/user` is the top
    /// of the account menu and may be an entry of `main` besides.
    fn above(&self, registry: &MenuRegistry) -> Option<&str> {
        if self.is_own() {
            above_in_menu(registry, &self.entry.path, self.parent.as_deref())
        } else {
            self.parent
                .as_deref()
                .filter(|parent| *parent != ACCOUNT_TOP)
        }
    }
}

/// The path of the entry above the one at `path` in its own menu, where that one is under
/// `parent`; `None` at the top of the menu.
fn above_in_menu<'p>(
    registry: &MenuRegistry,
    path: &str,
    parent: Option<&'p str>,
) -> Option<&'p str> {
    parent.filter(|parent| {
        let menu = || {
            registry
                .get(path)
                .and_then(|entry| menu_of(registry, entry))
        };
        *parent != ACCOUNT_TOP || menu() != Some(ACCOUNT)
    })
}

/// Every entry of the registry where it is drawn, the overrides counted in.
#[derive(Debug)]
pub struct Placed<'a> {
    registry: &'a MenuRegistry,
    /// Lightest first, and among those of one weight as the plugins registered them.
    nodes: Vec<Node<'a>>,
}

impl<'a> Placed<'a> {
    /// The entries as their plugins say.
    pub fn as_registered(registry: &'a MenuRegistry) -> Self {
        let mut nodes: Vec<Node<'a>> = registry
            .places()
            .map(|(order, parent, entry)| Node {
                parent: parent.map(str::to_string),
                order,
                entry: Cow::Borrowed(entry),
            })
            .collect();
        nodes.sort_by_key(|node| (node.entry.weight, node.order));
        Self { registry, nodes }
    }

    /// The entries with the overrides of each menu counted in. A parent that is no entry of
    /// the menu is passed over, and the rest of that override counts. So is the last by its
    /// path of the parents that lead round to where they start, or past the levels any menu
    /// has, until none does. A further place of an entry that the moves put under the entry
    /// itself is no place any more.
    pub fn new<'o>(
        registry: &'a MenuRegistry,
        main: MainHasEntries,
        menus: impl IntoIterator<Item = (&'o str, &'o Overrides)>,
    ) -> Self {
        let mut placed = Self::as_registered(registry);
        let mut hidden: HashSet<String> = HashSet::new();
        let mut moves: BTreeMap<&str, Option<&str>> = BTreeMap::new();
        let mut changed = false;
        for (menu, overrides) in menus {
            for (path, over) in overrides {
                if offered_at(registry, menu, main, path).is_none() {
                    continue;
                }
                changed = true;
                for node in placed.nodes.iter_mut().filter(|n| n.entry.path == *path) {
                    if let Some(title) = &over.title {
                        node.entry.to_mut().title.clone_from(title);
                    }
                    if let Some(weight) = over.weight {
                        node.entry.to_mut().weight = weight;
                    }
                }
                if over.hides() {
                    hidden.insert(path.clone());
                }
                if let Some(parent) = &over.parent
                    && (parent.is_empty() || parent_offered(registry, menu, main, parent))
                {
                    moves.insert(path, top_or(menu, parent));
                }
            }
        }
        if changed {
            while let Some(last) = placed.astray(&moves) {
                moves.remove(last.as_str());
            }
            if !moves.is_empty() {
                let as_registered = placed.further_under_themselves();
                for (path, parent) in moves {
                    placed.put(path, parent);
                }
                // The last registered first, and each judged without those gone before it.
                while let Some(last) = placed
                    .further_under_themselves()
                    .difference(&as_registered)
                    .max()
                    .copied()
                {
                    placed.nodes.retain(|node| node.order != last);
                }
            }
            placed.hide(hidden);
            placed
                .nodes
                .sort_by_key(|node| (node.entry.weight, node.order));
        }
        placed
    }

    /// The last by its path of the `moves` that put an entry under itself, or else of those
    /// that put one deeper than any menu goes.
    fn astray(&self, moves: &BTreeMap<&str, Option<&str>>) -> Option<String> {
        if moves.is_empty() {
            return None;
        }
        let mut above = self.above();
        above.extend(
            moves
                .iter()
                .map(|(path, parent)| (*path, above_in_menu(self.registry, path, *parent))),
        );
        // The entries above `path`, the nearest first, as far as the first that comes twice.
        let up = |path: &str| {
            let mut seen: Vec<&str> = Vec::new();
            let mut at = above.get(path).copied().flatten();
            while let Some(here) = at.filter(|here| !seen.contains(here)) {
                seen.push(here);
                at = above.get(here).copied().flatten();
            }
            seen
        };
        let round = moves.keys().rev().find(|path| up(path).contains(*path));
        let levels = usize::try_from(DEPTH_LIMIT).unwrap_or_default();
        let deep = || {
            above
                .keys()
                .map(|path| (*path, up(path)))
                .filter(|(_, up)| up.len() >= levels)
                .flat_map(|(path, up)| up.into_iter().chain([path]))
                .filter(|path| moves.contains_key(path))
                .max()
        };
        round.copied().or_else(deep).map(str::to_string)
    }

    /// Put the entry at `path` under `parent`, and nowhere else.
    fn put(&mut self, path: &str, parent: Option<&str>) {
        self.nodes
            .retain(|node| node.entry.path != path || node.is_own());
        for node in self.nodes.iter_mut().filter(|n| n.entry.path == path) {
            node.parent = parent.map(str::to_string);
            node.entry.to_mut().parent = parent.map(str::to_string);
        }
    }

    /// The [`order`](Node::order) of each place, other than an entry's own, that is under
    /// that entry itself by way of entries that are drawn: it would have no end.
    fn further_under_themselves(&self) -> HashSet<usize> {
        let round = |node: &&Node<'a>| {
            let mut seen: HashSet<&str> = HashSet::new();
            let mut waiting = vec![node.parent.as_deref()];
            while let Some(at) = waiting.pop() {
                let Some(at) = at.filter(|at| seen.insert(at)) else {
                    continue;
                };
                if at == node.entry.path {
                    return true;
                }
                let drawn = self.nodes.iter().filter(|other| can_be_drawn(other));
                let places = drawn.filter(|other| other.entry.path == at);
                waiting.extend(places.map(|other| other.parent.as_deref()));
            }
            false
        };
        let further = self.nodes.iter().filter(|node| !node.is_own());
        let drawn = further.filter(|node| can_be_drawn(node));
        drawn.filter(round).map(|node| node.order).collect()
    }

    /// Hide the entries at `hidden`, and everything of their menu under them.
    fn hide(&mut self, mut hidden: HashSet<String>) {
        if hidden.is_empty() {
            return;
        }
        loop {
            let before = hidden.len();
            for node in self.nodes.iter().filter(|node| node.is_own()) {
                if node
                    .above(self.registry)
                    .is_some_and(|above| hidden.contains(above))
                {
                    hidden.insert(node.entry.path.clone());
                }
            }
            if hidden.len() == before {
                break;
            }
        }
        for node in &mut self.nodes {
            let above = node.above(self.registry);
            if node.entry.visible
                && (hidden.contains(&node.entry.path) || above.is_some_and(|p| hidden.contains(p)))
            {
                node.entry.to_mut().visible = false;
            }
        }
    }

    /// The path of the entry above each entry in its menu, `None` at the top of that.
    fn above(&self) -> HashMap<&str, Option<&str>> {
        self.nodes
            .iter()
            .filter(|node| node.is_own())
            .map(|node| (node.entry.path.as_str(), node.above(self.registry)))
            .collect()
    }

    /// The paths of the entries that are drawn for who may open their pages and those above
    /// them: what [`Self::roots_for`] and [`Self::children_for`] give them.
    fn drawn(&self) -> HashSet<&str> {
        let nodes: HashMap<&str, &Node<'a>> = self
            .nodes
            .iter()
            .filter(|node| node.is_own())
            .map(|node| (node.entry.path.as_str(), node))
            .collect();
        let drawn = |path: &str| {
            let mut at = path;
            for _ in 0..DEPTH_LIMIT {
                let Some(node) = nodes.get(at).filter(|node| can_be_drawn(node)) else {
                    return false;
                };
                match node.above(self.registry) {
                    Some(above) => at = above,
                    None => return true,
                }
            }
            false
        };
        nodes.keys().copied().filter(|path| drawn(path)).collect()
    }

    /// How many levels down the entry at `path` and those under it would reach below
    /// `parent`.
    fn place_for(&self, path: &str, parent: Option<&str>) -> Result<i32, ParentRefused> {
        let above = self.above();
        let parent = above_in_menu(self.registry, path, parent);
        // The levels from the top of the menu down to `from`, and whether they pass `path`.
        let up = |from: Option<&str>| {
            let (mut at, mut levels, mut passes) = (from, 0, false);
            while let Some(here) = at {
                passes |= here == path;
                levels += 1;
                if levels > DEPTH_LIMIT {
                    break;
                }
                at = above.get(here).copied().flatten();
            }
            (levels, passes)
        };
        let (levels, passes) = up(parent);
        if passes {
            return Err(ParentRefused::UnderItself);
        }
        let own = up(above.get(path).copied().flatten()).0;
        let under = above
            .keys()
            .map(|at| up(Some(at)))
            .filter(|(_, passes)| *passes)
            .map(|(levels, _)| levels - own)
            .max()
            .unwrap_or(1);
        let levels = levels + under;
        if levels > DEPTH_LIMIT {
            return Err(ParentRefused::TooDeep(levels));
        }
        Ok(levels)
    }

    /// The entries at the top of `main` that `viewer` may see, each beside the path it is
    /// registered under.
    pub fn roots_for(&self, viewer: &UserContext) -> Vec<(String, MenuDefinition)> {
        self.seen_by(viewer, |node| node.parent.is_none())
    }

    /// The entries under `parent` that `viewer` may see, each beside the path it is
    /// registered under.
    pub fn children_for(
        &self,
        parent: &str,
        viewer: &UserContext,
    ) -> Vec<(String, MenuDefinition)> {
        self.seen_by(viewer, |node| node.parent.as_deref() == Some(parent))
    }

    /// Every path some entry is under or was registered under: a theme that reads what is
    /// under one finds it when an override moved the last entry away.
    pub fn parents(&self) -> std::collections::BTreeSet<&str> {
        self.nodes
            .iter()
            .filter_map(|node| node.parent.as_deref())
            .chain(self.registry.parent_paths())
            .collect()
    }

    fn seen_by(
        &self,
        viewer: &UserContext,
        here: impl Fn(&Node<'a>) -> bool,
    ) -> Vec<(String, MenuDefinition)> {
        self.nodes
            .iter()
            .filter(|node| here(node) && can_be_drawn(node))
            .filter_map(|node| {
                nav_entry_for(&node.entry, viewer).map(|entry| (node.entry.path.clone(), entry))
            })
            .collect()
    }
}

/// Whether `node` is drawn for anybody where it is: not one its plugin or the site keeps out
/// of menus, nor of a plugin that is off here, nor a tab, which is one under an entry.
fn can_be_drawn(node: &Node<'_>) -> bool {
    node.entry.visible
        && crate::plugin::site_plugins::active_here(&node.entry.plugin)
        && !(node.entry.local_task && node.parent.is_some())
        && followable(&node.entry.path)
}

/// Whether an entry of `menu` under `parent` is at the top of that menu.
pub fn is_top(menu: &str, parent: &str) -> bool {
    menu == ACCOUNT && parent == ACCOUNT_TOP
}

/// `parent` as a node has it: `""` is the top of `menu`.
fn top_or<'p>(menu: &str, parent: &'p str) -> Option<&'p str> {
    if parent.is_empty() {
        return (menu == ACCOUNT).then_some(ACCOUNT_TOP);
    }
    Some(parent)
}

/// Why an entry cannot be where it is asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParentRefused {
    /// It would be under no entry of the menu.
    NoEntry,
    /// It would be under itself, or under one of its own.
    UnderItself,
    /// It and what is under it would take this many levels.
    TooDeep(i32),
}

/// Why the entry at `path` cannot be moved to where `wanted` says, given the
/// `overrides` of `menu` and that the menu has `max_depth` levels. A place it has already is
/// never refused, nor is the plugin's for its depth.
pub fn parent_refused(
    registry: &MenuRegistry,
    menu: &str,
    main: MainHasEntries,
    overrides: &Overrides,
    path: &str,
    wanted: Option<&str>,
    max_depth: i32,
) -> Option<ParentRefused> {
    let entry = offered_at(registry, menu, main, path)?;
    if overrides.get(path).and_then(|over| over.parent.as_deref()) == wanted {
        return None;
    }
    let placed = Placed::new(registry, main, [(menu, overrides)]);
    match wanted {
        None => placed
            .place_for(path, entry.parent.as_deref())
            .err()
            .filter(|why| *why == ParentRefused::UnderItself),
        Some(parent) if !parent.is_empty() && !parent_offered(registry, menu, main, parent) => {
            Some(ParentRefused::NoEntry)
        }
        Some(parent) => match placed.place_for(path, top_or(menu, parent)) {
            Err(why) => Some(why),
            Ok(levels) if levels > max_depth => Some(ParentRefused::TooDeep(levels)),
            Ok(_) => None,
        },
    }
}

/// One entry of a menu as its screens list it.
#[derive(Debug, Clone)]
pub struct Entry<'a> {
    /// As its plugin registered it.
    pub plugin_says: &'a MenuDefinition,
    /// The text it shows.
    pub title: String,
    /// Its place among the entries beside it.
    pub weight: i32,
    /// The path of the entry it is under, `None` at the top of the menu. That one may not be
    /// listed, as one of a plugin the operator gave the site: then it is not to be named.
    pub parent: Option<String>,
    /// How deep it is among those listed, 0 at the top.
    pub depth: usize,
    /// Whether it is drawn, for who may open its page.
    pub shown: Shown,
    /// What the site says of it.
    pub says: EntryOverride,
}

/// Whether an entry is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shown {
    /// It is.
    Yes,
    /// The site hides it.
    No,
    /// An entry above it is not drawn.
    HiddenAbove,
}

/// The entries of `menu` that can be overridden here, each under the entry it is drawn
/// under.
pub fn entries_of<'a>(
    registry: &'a MenuRegistry,
    menu: &str,
    main: MainHasEntries,
    overrides: &Overrides,
) -> Vec<Entry<'a>> {
    let placed = Placed::new(registry, main, [(menu, overrides)]);
    let drawn = placed.drawn();
    let entries: Vec<Entry<'a>> = placed
        .nodes
        .iter()
        .filter(|node| node.is_own())
        .filter_map(|node| {
            let plugin_says = offered_at(registry, menu, main, &node.entry.path)?;
            let says = overrides
                .get(&plugin_says.path)
                .cloned()
                .unwrap_or_default();
            Some(Entry {
                title: node.entry.title.clone(),
                weight: node.entry.weight,
                parent: node.parent.clone().filter(|parent| !is_top(menu, parent)),
                depth: 0,
                shown: if says.hides() {
                    Shown::No
                } else if drawn.contains(plugin_says.path.as_str()) {
                    Shown::Yes
                } else {
                    Shown::HiddenAbove
                },
                says,
                plugin_says,
            })
        })
        .collect();

    // As a tree: an entry under one that is not listed stands at the top.
    let mut under: HashMap<Option<&str>, Vec<&Entry<'a>>> = HashMap::new();
    for entry in &entries {
        let parent = entry
            .parent
            .as_deref()
            .filter(|parent| listed(&entries, parent).is_some());
        under.entry(parent).or_default().push(entry);
    }
    let mut waiting: Vec<(&Entry<'a>, usize)> = under
        .get(&None)
        .into_iter()
        .flatten()
        .rev()
        .map(|entry| (*entry, 0))
        .collect();
    let mut rows = Vec::with_capacity(entries.len());
    while let Some((entry, depth)) = waiting.pop() {
        let mut row = entry.clone();
        row.depth = depth;
        rows.push(row);
        waiting.extend(
            under
                .get(&Some(entry.plugin_says.path.as_str()))
                .into_iter()
                .flatten()
                .rev()
                .map(|entry| (*entry, depth + 1)),
        );
    }
    rows
}

/// The entry at `path` among `entries`, when it is listed.
pub fn listed<'e, 'a>(entries: &'e [Entry<'a>], path: &str) -> Option<&'e Entry<'a>> {
    entries.iter().find(|entry| entry.plugin_says.path == path)
}

/// The `overrides` of `menu` that count for nothing here, since their entry is no longer
/// [`offered`].
pub fn unused<'o>(
    registry: &MenuRegistry,
    menu: &str,
    main: MainHasEntries,
    overrides: &'o Overrides,
) -> Vec<(&'o str, &'o EntryOverride)> {
    overrides
        .iter()
        .filter(|(path, _)| offered_at(registry, menu, main, path).is_none())
        .map(|(path, over)| (path.as_str(), over))
        .collect()
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use serde_json::json;
    use uuid::Uuid;

    use super::*;

    const HERE: MainHasEntries = MainHasEntries(true);

    fn registry(entries: Value) -> MenuRegistry {
        MenuRegistry::from_tap_results(vec![("p".to_string(), entries.to_string())])
    }

    fn overrides(said: Value) -> Overrides {
        overrides_in(&json!({ "overrides": said }))
    }

    fn admin() -> UserContext {
        UserContext::administrator(Uuid::from_u128(7), Vec::new())
    }

    /// The whole of `menu` as drawn: each path with the one it is under.
    fn places(registry: &MenuRegistry, menu: &str, said: Value) -> Vec<(String, String)> {
        entries_of(registry, menu, HERE, &overrides(said))
            .into_iter()
            .map(|e| (e.plugin_says.path.clone(), e.parent.unwrap_or_default()))
            .collect()
    }

    fn tree() -> MenuRegistry {
        registry(json!([
            { "path": "/a", "title": "A" },
            { "path": "/a/b", "title": "B", "parent": "/a" },
            { "path": "/a/b/c", "title": "C", "parent": "/a/b" },
            { "path": "/d", "title": "D", "weight": 1 },
            { "path": "/mine", "title": "Mine", "parent": "/user" },
            { "path": "/user/{uid}/x", "title": "X", "parent": "/mine" },
            { "path": "/admin/p", "title": "P", "parent": "/admin" },
            { "path": "/a/:slug", "title": "One", "parent": "/a" },
            { "path": "/a/tab", "title": "Tab", "parent": "/a", "local_task": true },
            { "path": "/apart", "title": "Apart", "visible": false }
        ]))
    }

    fn strings(places: &[(&str, &str)]) -> Vec<(String, String)> {
        places
            .iter()
            .map(|(path, parent)| ((*path).to_string(), (*parent).to_string()))
            .collect()
    }

    #[test]
    fn an_entry_is_in_the_menu_its_plugin_puts_it_in() {
        let registry = tree();
        for (path, menu) in [
            ("/a", Some(MAIN)),
            ("/a/b/c", Some(MAIN)),
            ("/mine", Some(ACCOUNT)),
            ("/user/{uid}/x", Some(ACCOUNT)),
            ("/admin/p", None),
        ] {
            assert_eq!(
                menu_of(&registry, registry.get(path).unwrap()),
                menu,
                "{path}"
            );
        }
        let round = self::registry(json!([
            { "path": "/a", "title": "A", "parent": "/b" },
            { "path": "/b", "title": "B", "parent": "/a" }
        ]));
        assert_eq!(menu_of(&round, round.get("/a").unwrap()), None);
    }

    #[test]
    fn only_what_is_drawn_can_be_overridden() {
        let registry = tree();
        assert_eq!(
            places(&registry, MAIN, json!({})),
            strings(&[("/a", ""), ("/a/b", "/a"), ("/a/b/c", "/a/b"), ("/d", "")])
        );
        assert_eq!(
            places(&registry, ACCOUNT, json!({})),
            strings(&[("/mine", ""), ("/user/{uid}/x", "/mine")])
        );
        let hosted = entries_of(&registry, MAIN, MainHasEntries(false), &Overrides::new());
        assert!(hosted.is_empty());
        assert!(kept_out(&registry, MAIN, HERE, "/apart"));
        assert!(!kept_out(&registry, ACCOUNT, HERE, "/apart"));
    }

    /// Two moves that are each a loop on the way to a tree without one: what counts is where
    /// they all lead, whatever their paths.
    #[test]
    fn moves_are_judged_together() {
        let turned = json!({ "/a": { "parent": "/a/b" }, "/a/b": { "parent": "" } });
        assert_eq!(
            places(&tree(), MAIN, turned),
            strings(&[("/a/b", ""), ("/a", "/a/b"), ("/a/b/c", "/a/b"), ("/d", "")])
        );
    }

    #[test]
    fn a_move_that_cannot_be_is_passed_over_alone() {
        let registry = tree();
        let as_registered = places(&registry, MAIN, json!({}));
        for parent in [
            "/a/b/c", "/a", "/gone", "/mine", "/admin/p", "/apart", "/a/:slug",
        ] {
            let said = json!({ "/a": { "parent": parent, "title": "Still" } });
            assert_eq!(
                places(&registry, MAIN, said.clone()),
                as_registered,
                "{parent}"
            );
            let entries = entries_of(&registry, MAIN, HERE, &overrides(said));
            assert_eq!(entries[0].title, "Still", "{parent}");
        }
        // Of two that lead round, the last by its path.
        let round = json!({ "/a": { "parent": "/d" }, "/d": { "parent": "/a" } });
        assert_eq!(places(&registry, MAIN, round)[0].0, "/d");
    }

    #[test]
    fn no_entry_is_lost_deeper_than_a_menu_goes() {
        let flat: Vec<Value> = (10..40)
            .map(|n| json!({ "path": format!("/e{n}"), "title": format!("E{n}") }))
            .collect();
        let registry = registry(Value::Array(flat));
        let chain: serde_json::Map<String, Value> = (11..40)
            .map(|n| {
                (
                    format!("/e{n}"),
                    json!({ "parent": format!("/e{}", n - 1) }),
                )
            })
            .collect();
        let said = overrides(Value::Object(chain));
        let entries = entries_of(&registry, MAIN, HERE, &said);
        assert_eq!(entries.len(), 30);
        let levels = usize::try_from(DEPTH_LIMIT).unwrap();
        assert_eq!(entries.iter().map(|e| e.depth).max(), Some(levels - 1));
    }

    #[test]
    fn a_hidden_entry_takes_those_under_it() {
        let registry = tree();
        let said = overrides(json!({ "/a": { "shown": false } }));
        let shown: Vec<Shown> = entries_of(&registry, MAIN, HERE, &said)
            .iter()
            .map(|entry| entry.shown)
            .collect();
        assert_eq!(
            shown,
            [
                Shown::No,
                Shown::HiddenAbove,
                Shown::HiddenAbove,
                Shown::Yes
            ]
        );
        let placed = Placed::new(&registry, HERE, [(MAIN, &said)]);
        assert_eq!(placed.roots_for(&admin()).len(), 1);
        assert!(placed.children_for("/a", &admin()).is_empty());
    }

    /// A theme looks up the entries under a path by that path, and its template fails on one
    /// that is not there.
    #[test]
    fn a_parent_stays_one_when_its_entries_are_moved_away() {
        let registry = tree();
        let before = Placed::as_registered(&registry).parents().len();
        let said = overrides(json!({ "/a/b/c": { "parent": "/d" } }));
        let placed = Placed::new(&registry, HERE, [(MAIN, &said)]);
        assert!(placed.parents().contains("/a/b"));
        assert!(placed.parents().contains("/d"));
        assert_eq!(placed.parents().len(), before + 1);
    }

    /// The top of the account menu is an entry of `main` too. Hidden there, the account menu
    /// keeps its entries, as its own page says.
    #[test]
    fn hiding_an_entry_leaves_the_menu_under_it_alone() {
        let registry = registry(json!([
            { "path": "/user", "title": "People" },
            { "path": "/mine", "title": "Mine", "parent": "/user" },
            { "path": "/mine/more", "title": "More", "parent": "/mine" },
            { "path": "/moved", "title": "Moved" }
        ]));
        let said = overrides(json!({
            "/user": { "shown": false }, "/moved": { "parent": "/user" }
        }));
        let placed = Placed::new(&registry, HERE, [(MAIN, &said)]);
        assert_eq!(placed.roots_for(&admin()).len(), 1, "/moved stays");
        let paths = |parent: &str| -> Vec<String> {
            let under = placed.children_for(parent, &admin()).into_iter();
            under.map(|(path, _)| path).collect()
        };
        assert_eq!(paths("/user"), ["/mine"]);
        assert_eq!(paths("/mine"), ["/mine/more"]);
        let shown = |menu: &str, said: &Overrides| -> Vec<Shown> {
            let listed = entries_of(&registry, menu, HERE, said);
            listed.iter().map(|entry| entry.shown).collect()
        };
        assert_eq!(shown(ACCOUNT, &Overrides::new()), [Shown::Yes, Shown::Yes]);
        assert_eq!(shown(MAIN, &said), [Shown::No, Shown::Yes]);
        // The top of the account menu can be under no entry that is under it.
        let round = overrides(json!({
            "/user": { "parent": "/moved" }, "/moved": { "parent": "/user" }
        }));
        assert_eq!(entries_of(&registry, MAIN, HERE, &round).len(), 2);
    }

    /// What is under `/user` is an account link, so an entry of `main` cannot be put there,
    /// though `/user` may be an entry of `main` itself.
    #[test]
    fn no_entry_of_main_is_put_under_the_top_of_the_account_menu() {
        let registry = registry(json!([
            { "path": "/user", "title": "People" },
            { "path": "/mine", "title": "Mine", "parent": "/user" },
            { "path": "/page", "title": "Page" }
        ]));
        let none = Overrides::new();
        let refused = |menu: &str, path: &str, wanted: &str| {
            parent_refused(&registry, menu, HERE, &none, path, Some(wanted), 9)
        };
        assert_eq!(
            refused(MAIN, "/page", "/user"),
            Some(ParentRefused::NoEntry)
        );
        assert_eq!(refused(MAIN, "/user", "/page"), None);
        assert_eq!(refused(ACCOUNT, "/mine", ""), None);

        // From a file it counts for nothing, and the rest of that override counts.
        let said = overrides(json!({ "/page": { "parent": "/user", "title": "Still" } }));
        let placed = Placed::new(&registry, HERE, [(MAIN, &said)]);
        assert_eq!(under(&placed, "/user"), ["/mine"]);
        let roots = placed.roots_for(&admin()).into_iter();
        let roots: Vec<String> = roots.map(|(_, entry)| entry.title).collect();
        assert_eq!(roots, ["People", "Still"]);
    }

    /// Entries registered more than once, as the page and the post of a form are, each time
    /// under another: `/x` under `/b` first and then, as its page, under `/a`.
    fn twice() -> MenuRegistry {
        registry(json!([
            { "path": "/a", "title": "A" },
            { "path": "/b", "title": "B" },
            { "path": "/x", "title": "X", "parent": "/b", "method": "POST" },
            { "path": "/y", "title": "Y", "parent": "/a" },
            { "path": "/x", "title": "X", "parent": "/a" },
            { "path": "/z", "title": "Z", "parent": "/a" }
        ]))
    }

    fn under(placed: &Placed<'_>, parent: &str) -> Vec<String> {
        let under = placed.children_for(parent, &admin()).into_iter();
        under.map(|(path, _)| path).collect()
    }

    /// Without an override such an entry is at both places, and among those of its weight it
    /// is where it was first put under that parent.
    #[test]
    fn an_entry_registered_twice_keeps_its_places() {
        let registry = twice();
        let placed = Placed::as_registered(&registry);
        assert_eq!(under(&placed, "/a"), ["/y", "/x", "/z"]);
        assert_eq!(under(&placed, "/b"), ["/x"]);
        let said = overrides(json!({ "/y": { "title": "Why" } }));
        let placed = Placed::new(&registry, HERE, [(MAIN, &said)]);
        assert_eq!(under(&placed, "/a"), ["/y", "/x", "/z"]);
        assert_eq!(under(&placed, "/b"), ["/x"]);
    }

    /// Its own place is that of its page, whatever the order the places are kept in: what is
    /// listed, what is refused and what is hidden all go by it.
    #[test]
    fn an_entry_registered_twice_has_one_place_of_its_own() {
        // A registry of its own each time: the order of a map is another in each.
        for _ in 0..32 {
            let registry = twice();
            let listed = places(&registry, MAIN, json!({}));
            let x = listed.iter().find(|(path, _)| path == "/x");
            assert_eq!(x.map(|(_, parent)| parent.as_str()), Some("/a"));

            let none = Overrides::new();
            let refused = |path: &str, wanted: &str| {
                parent_refused(&registry, MAIN, HERE, &none, path, Some(wanted), 9)
            };
            assert_eq!(refused("/a", "/x"), Some(ParentRefused::UnderItself));
            assert_eq!(refused("/b", "/x"), None);
            let round = json!({ "/a": { "parent": "/x" } });
            assert_eq!(places(&registry, MAIN, round), listed);

            let hides = |path: &str| {
                let said = overrides(json!({ path: { "shown": false } }));
                let placed = Placed::new(&registry, HERE, [(MAIN, &said)]);
                (under(&placed, "/a"), under(&placed, "/b"))
            };
            let paths = |paths: &[&str]| -> Vec<String> {
                paths.iter().map(|path| (*path).to_string()).collect()
            };
            assert_eq!(hides("/b"), (paths(&["/y", "/x", "/z"]), paths(&[])));
            assert_eq!(hides("/a"), (paths(&[]), paths(&[])));
        }
    }

    /// How many levels a tree drawn from `placed` has, as a theme draws it: under each entry
    /// those under its path. None when it has no end.
    fn levels(placed: &Placed<'_>, paths: Vec<String>, left: usize) -> Option<usize> {
        if paths.is_empty() {
            return Some(0);
        }
        let left = left.checked_sub(1)?;
        paths
            .iter()
            .map(|path| levels(placed, under(placed, path), left))
            .try_fold(0, |most, deep| Some(most.max(deep? + 1)))
    }

    /// A move may put an entry under one that has a further place under it. That further
    /// place would be under itself, so it is not drawn; every other place is.
    #[test]
    fn a_further_place_that_a_move_put_under_itself_is_not_drawn() {
        let roots = |placed: &Placed<'_>| -> Vec<String> {
            let roots = placed.roots_for(&admin()).into_iter();
            roots.map(|(path, _)| path).collect()
        };
        for _ in 0..32 {
            let registry = twice();
            let said = overrides(json!({ "/b": { "parent": "/x" } }));
            let placed = Placed::new(&registry, HERE, [(MAIN, &said)]);
            assert_eq!(roots(&placed), ["/a"]);
            assert_eq!(under(&placed, "/a"), ["/y", "/x", "/z"]);
            assert_eq!(under(&placed, "/x"), ["/b"]);
            assert!(under(&placed, "/b").is_empty());
            assert_eq!(levels(&placed, roots(&placed), 20), Some(3));

            // A move that leads round nowhere leaves both places.
            let said = overrides(json!({ "/b": { "parent": "/z" } }));
            let placed = Placed::new(&registry, HERE, [(MAIN, &said)]);
            assert_eq!(under(&placed, "/b"), ["/x"]);
            assert_eq!(under(&placed, "/a"), ["/y", "/x", "/z"]);
        }

        // Round through the further places of two: one of them goes, and that is enough.
        let registry = registry(json!([
            { "path": "/a", "title": "A" },
            { "path": "/b", "title": "B" },
            { "path": "/x", "title": "X", "parent": "/b", "method": "POST" },
            { "path": "/y", "title": "Y", "parent": "/x", "method": "POST" },
            { "path": "/x", "title": "X", "parent": "/a" },
            { "path": "/y", "title": "Y", "parent": "/a" }
        ]));
        let said = overrides(json!({ "/b": { "parent": "/y" } }));
        let placed = Placed::new(&registry, HERE, [(MAIN, &said)]);
        assert_eq!(under(&placed, "/b"), ["/x"]);
        assert!(under(&placed, "/x").is_empty());
        assert_eq!(levels(&placed, roots(&placed), 20), Some(4));

        // A round by way of an entry its plugin keeps out of menus is not drawn, so it is
        // neither one the plugins drew before nor one a move makes.
        let registry = self::registry(json!([
            { "path": "/a", "title": "A" },
            { "path": "/x", "title": "X", "parent": "/a" },
            { "path": "/x", "title": "X", "parent": "/b", "method": "POST" },
            { "path": "/h", "title": "H", "parent": "/x", "visible": false },
            { "path": "/b", "title": "B", "parent": "/h" },
            { "path": "/c", "title": "C" }
        ]));
        let said = overrides(json!({ "/b": { "parent": "/x" } }));
        let placed = Placed::new(&registry, HERE, [(MAIN, &said)]);
        assert_eq!(under(&placed, "/x"), ["/b"]);
        assert!(under(&placed, "/b").is_empty());
        assert_eq!(levels(&placed, roots(&placed), 20), Some(3));
        let said = overrides(json!({ "/c": { "parent": "/a" } }));
        let placed = Placed::new(&registry, HERE, [(MAIN, &said)]);
        assert_eq!(under(&placed, "/b"), ["/x"]);
    }

    /// What the plugins themselves put under itself is drawn as it was, whatever else moves.
    #[test]
    fn a_place_the_plugins_put_under_itself_is_left_to_them() {
        let registry = registry(json!([
            { "path": "/a", "title": "A" },
            { "path": "/x", "title": "X", "parent": "/a/b", "method": "POST" },
            { "path": "/x", "title": "X", "parent": "/a" },
            { "path": "/a/b", "title": "B", "parent": "/x" },
            { "path": "/c", "title": "C" }
        ]));
        for said in [json!({}), json!({ "/c": { "parent": "/a" } })] {
            let said = overrides(said);
            let placed = Placed::new(&registry, HERE, [(MAIN, &said)]);
            assert_eq!(under(&placed, "/a/b"), ["/x"]);
            assert_eq!(under(&placed, "/x"), ["/a/b"]);
        }
    }

    /// Parents that lead round among themselves can be stored by moves that were each in
    /// order, so a file with them is taken, and they are told of.
    #[test]
    fn a_file_whose_parents_lead_round_is_taken_and_told_of() {
        let round = |said: Value| {
            let settings = json!({ "overrides": said });
            check(&settings).expect("nothing malformed");
            round(&settings)
        };
        assert_eq!(
            round(json!({ "/a": { "parent": "/b" }, "/b": { "parent": "" } })),
            None
        );
        assert_eq!(
            round(json!({ "/a": { "parent": "/b" }, "/b": { "title": "B" } })),
            None
        );
        let found = round(json!({
            "/0": { "parent": "/a" },
            "/a": { "parent": "/b" }, "/b": { "parent": "/c" }, "/c": { "parent": "/a" }
        }));
        assert_eq!(found.as_deref(), Some("/a"));
    }

    #[test]
    fn settings_that_hold_no_overrides_say_nothing() {
        for settings in [
            json!(["overrides"]),
            json!("overrides"),
            json!(null),
            json!(3),
        ] {
            assert!(overrides_in(&settings).is_empty(), "{settings}");
            assert!(check(&settings).is_err(), "{settings}");
        }
        assert!(check(&json!({})).is_ok());
    }

    #[test]
    fn a_moved_entry_keeps_the_viewers_own_address() {
        let registry = tree();
        let said = overrides(json!({ "/user/{uid}/x": { "parent": "", "title": "Me" } }));
        let placed = Placed::new(&registry, HERE, [(ACCOUNT, &said)]);
        let account = placed.children_for("/user", &admin());
        let (registered, entry) = &account[1];
        assert_eq!(registered, "/user/{uid}/x");
        assert_eq!(entry.path, format!("/user/{}/x", Uuid::from_u128(7)));
        assert_eq!(entry.title, "Me");
    }

    #[test]
    fn a_place_is_refused_for_what_is_wrong_with_it() {
        let registry = tree();
        let none = Overrides::new();
        let refused = |said: &Overrides, path: &str, wanted: Option<&str>, most: i32| {
            parent_refused(&registry, MAIN, HERE, said, path, wanted, most)
        };
        for (path, wanted, most, why) in [
            ("/a", Some("/a"), 9, Some(ParentRefused::UnderItself)),
            ("/a", Some("/a/b/c"), 9, Some(ParentRefused::UnderItself)),
            ("/a", Some("/mine"), 9, Some(ParentRefused::NoEntry)),
            ("/a", Some("/gone"), 9, Some(ParentRefused::NoEntry)),
            ("/a", Some("/d"), 9, None),
            ("/a", Some("/d"), 3, Some(ParentRefused::TooDeep(4))),
            ("/a/b", Some("/d"), 3, None),
            ("/a/b", Some(""), 1, Some(ParentRefused::TooDeep(2))),
            ("/a", None, 1, None),
        ] {
            assert_eq!(refused(&none, path, wanted, most), why, "{path} {wanted:?}");
        }
        // Back under what was put under it, and a place it has already.
        let turned = overrides(json!({ "/a": { "parent": "/a/b" }, "/a/b": { "parent": "" } }));
        assert_eq!(
            refused(&turned, "/a/b", None, 9),
            Some(ParentRefused::UnderItself)
        );
        assert_eq!(refused(&turned, "/a", None, 9), None);
        assert_eq!(refused(&turned, "/a", Some("/a/b"), 1), None);
    }

    /// Entries of one weight keep the order the plugins registered them in: the roots come
    /// from a map that has none of its own.
    #[test]
    fn entries_of_one_weight_keep_the_order_they_were_registered_in() {
        let paths: Vec<String> = ["h", "c", "a", "g", "b", "f", "e", "d"]
            .iter()
            .map(|name| format!("/{name}"))
            .collect();
        let entries: Vec<Value> = paths
            .iter()
            .map(|path| json!({ "path": path, "title": path }))
            .collect();
        let registry = registry(Value::Array(entries));
        let roots: Vec<String> = registry
            .root_entries_for(&admin())
            .into_iter()
            .map(|(path, _)| path)
            .collect();
        assert_eq!(roots, paths);
    }

    #[test]
    fn an_override_is_put_in_and_taken_out_of_the_settings() {
        let mut settings = json!({ "other": 1, "overrides": { "/d": { "newer": 1 } } });
        let over = EntryOverride {
            weight: Some(3),
            ..EntryOverride::default()
        };
        put_in(&mut settings, "/a", &over).unwrap();
        assert_eq!(
            settings,
            json!({ "other": 1, "overrides": { "/d": { "newer": 1 }, "/a": { "weight": 3 } } })
        );
        // What this release cannot read says nothing, and stays.
        assert_eq!(overrides_in(&settings).len(), 1);
        put_in(&mut settings, "/a", &EntryOverride::default()).unwrap();
        put_in(&mut settings, "/d", &EntryOverride::default()).unwrap();
        assert_eq!(settings, json!({ "other": 1 }));
    }
}
