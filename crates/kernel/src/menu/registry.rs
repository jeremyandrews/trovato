//! Menu registry - collects and manages menu definitions from plugins.
//!
//! Plugins register menus via the `tap_menu` tap, which returns JSON arrays
//! of MenuDefinition objects.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use tracing::{debug, warn};

use super::entries::Placed;

/// A menu/route definition from a plugin.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MenuDefinition {
    /// URL path pattern (e.g., "/admin/content", "/blog/:slug")
    pub path: String,
    /// Human-readable title
    pub title: String,
    /// Plugin that owns this menu
    #[serde(default)]
    pub plugin: String,
    /// Required permission to access (empty = public)
    #[serde(default)]
    pub permission: String,
    /// Handler name dispatched to the owning plugin's `tap_page` when
    /// `handler_type` is `"route"` (**G-NO-PLUGIN-HTTP**, K1 fix 1).
    ///
    /// The SDK's `MenuDefinition` has carried this field with a builder since
    /// before the freeze; the kernel's did not, so it was **dropped on
    /// deserialize** and a plugin author who set it had registered nothing. The
    /// registry now keeps it, and `routes::plugin_api` dispatches on it.
    #[serde(default)]
    pub callback: String,
    /// Parent menu path for hierarchy
    #[serde(default)]
    pub parent: Option<String>,
    /// Sort weight (lower = higher priority)
    #[serde(default)]
    pub weight: i32,
    /// Whether this appears in navigation
    #[serde(default = "default_true")]
    pub visible: bool,
    /// HTTP method (GET, POST, etc.)
    #[serde(default = "default_get")]
    pub method: String,
    /// Handler type: "page", "api", "form"
    #[serde(default = "default_page")]
    pub handler_type: String,
    /// Whether this is a local task (tab-style navigation on entity pages)
    #[serde(default)]
    pub local_task: bool,
    /// Request headers an `api` route is handed, as the plugin declared them;
    /// `routes::plugin_api` normalizes them when it registers the route.
    #[serde(default)]
    pub request_headers: Vec<String>,
}

fn default_true() -> bool {
    true
}
fn default_get() -> String {
    "GET".to_string()
}
fn default_page() -> String {
    "page".to_string()
}

/// Result of matching a path against registered routes.
#[derive(Debug, Clone)]
pub struct RouteMatch {
    /// The matched menu definition.
    pub menu: MenuDefinition,
    /// Path parameters extracted (e.g., {"slug": "my-post"})
    pub params: HashMap<String, String>,
}

/// Registry of all menu definitions from plugins.
#[derive(Debug)]
pub struct MenuRegistry {
    /// Every registration, in the order the plugins declared them.
    ///
    /// Routing needs all of them, and [`MenuRegistry::menus`] cannot hold them:
    /// it is keyed by path, so `GET /contact` and `POST /contact` are one key
    /// and the second registration used to overwrite the first. That pair is
    /// exactly what a form posting back to its own URL is, so a plugin serving
    /// one silently lost either the page or the submit handler, whichever it
    /// declared first.
    registrations: Vec<MenuDefinition>,
    /// One menu definition per path, for navigation and page lookup
    menus: HashMap<String, MenuDefinition>,
    /// The paths of [`MenuRegistry::menus`] in the order they were first registered: the
    /// order of plugins by weight and name and then each plugin's own, so the same on every
    /// start.
    order: Vec<String>,
    /// Menus organized by parent for tree building
    children: HashMap<String, Vec<String>>,
    /// Route patterns for matching (path -> menu path)
    routes: Vec<(String, String)>,
    /// Entries refused, with the reason, shown on the plugins admin page.
    rejections: Vec<MenuRejection>,
}

/// A menu entry the registry refused, and why.
#[derive(Debug, Clone)]
pub struct MenuRejection {
    /// The plugin that declared it.
    pub plugin: String,
    /// Its path.
    pub path: String,
    /// Why it was refused.
    pub reason: String,
}

/// The `handler_type` of a plugin entry that served JSON, which a plugin may no
/// longer declare: a JSON operation is a tool (`tap_tools`, B419e).
pub const REFUSED_JSON_HANDLER_TYPE: &str = "api";

impl MenuRegistry {
    /// Create an empty menu registry.
    pub fn new() -> Self {
        Self {
            registrations: Vec::new(),
            menus: HashMap::new(),
            order: Vec::new(),
            children: HashMap::new(),
            routes: Vec::new(),
            rejections: Vec::new(),
        }
    }

    /// Entries the registry refused.
    pub fn rejections(&self) -> &[MenuRejection] {
        &self.rejections
    }

    /// Create a menu registry from JSON arrays returned by tap_menu.
    ///
    /// Each element in `menu_jsons` is a (plugin_name, json_array) tuple.
    pub fn from_tap_results(menu_jsons: Vec<(String, String)>) -> Self {
        let mut registry = Self::new();

        for (plugin_name, json) in menu_jsons {
            match serde_json::from_str::<Vec<MenuDefinition>>(&json) {
                Ok(menus) => {
                    for mut menu in menus {
                        menu.plugin = plugin_name.clone();
                        registry.register(menu);
                    }
                }
                Err(e) => {
                    warn!(
                        plugin = %plugin_name,
                        error = %e,
                        "failed to parse tap_menu result"
                    );
                }
            }
        }

        registry.build_routes();
        registry
    }

    /// Register a menu definition.
    ///
    /// Every registration is kept for routing. The path-keyed index keeps one
    /// per path, preferring `GET`: navigation, the menu tree and page lookup are
    /// all asking a `GET` question, so a `POST` entry must not displace the
    /// page it submits to.
    pub fn register(&mut self, menu: MenuDefinition) {
        if menu.handler_type == REFUSED_JSON_HANDLER_TYPE {
            warn!(
                plugin = %menu.plugin,
                path = %menu.path,
                "dropping a plugin route with handler_type \"api\": a JSON operation is a tool"
            );
            self.rejections.push(MenuRejection {
                plugin: menu.plugin.clone(),
                path: menu.path.clone(),
                reason: "handler_type \"api\" is no longer served: declare the operation as a tool in tap_tools, and serve a page for a browser with handler_type \"route\"".to_string(),
            });
            return;
        }
        let path = menu.path.clone();

        // Track parent-child relationships, once per path however many methods
        // that path serves.
        if let Some(ref parent) = menu.parent {
            let siblings = self.children.entry(parent.clone()).or_default();
            if !siblings.contains(&path) {
                siblings.push(path.clone());
            }
        }

        let displaced = match self.menus.get(&path) {
            None => {
                self.order.push(path.clone());
                true
            }
            Some(existing) => is_get(&menu) || !is_get(existing),
        };
        if displaced {
            self.menus.insert(path, menu.clone());
        }

        self.registrations.push(menu);
    }

    /// Build route patterns for path matching.
    fn build_routes(&mut self) {
        self.routes = self
            .menus
            .keys()
            .map(|path| {
                // Convert path params to regex-like pattern for sorting
                // More specific routes (fewer params) come first
                let _specificity = path.matches(':').count();
                (path.clone(), path.clone())
            })
            .collect();

        // Sort by specificity (fewer params = more specific = first)
        self.routes.sort_by_key(|(path, _)| {
            let param_count = path.matches(':').count();
            let segment_count = path.matches('/').count();
            (param_count, -(segment_count as i32))
        });

        debug!(routes = self.routes.len(), "built route table");
    }

    /// Match a request path against registered routes.
    pub fn match_path(&self, path: &str) -> Option<RouteMatch> {
        for (pattern, menu_path) in &self.routes {
            if let Some(params) = match_pattern(pattern, path)
                && let Some(menu) = self.menus.get(menu_path)
            {
                return Some(RouteMatch {
                    menu: menu.clone(),
                    params,
                });
            }
        }
        None
    }

    /// Get a menu by its path.
    pub fn get(&self, path: &str) -> Option<&MenuDefinition> {
        self.menus.get(path)
    }

    /// Get every registration, including two methods on one path.
    ///
    /// This is what the routers are built from, so it has to be every one: a
    /// path served by both `GET` and `POST` is two routes.
    pub fn all(&self) -> impl Iterator<Item = &MenuDefinition> {
        self.registrations.iter()
    }

    /// Get one menu per path, which is what navigation and listings want.
    ///
    /// Where a path is registered for several methods this yields the `GET`
    /// entry, so a listing shows the page rather than its submit handler. In the order the
    /// paths were registered.
    pub fn by_path(&self) -> impl Iterator<Item = &MenuDefinition> {
        self.order.iter().filter_map(|path| self.menus.get(path))
    }

    /// Every place navigation has an entry at: its number in the order of registration, the
    /// path it is under, and the entry.
    pub(super) fn places(&self) -> impl Iterator<Item = (usize, Option<&str>, &MenuDefinition)> {
        let order: HashMap<&str, usize> = self
            .order
            .iter()
            .enumerate()
            .map(|(at, path)| (path.as_str(), at))
            .collect();
        let under = self.children.iter().flat_map(|(parent, paths)| {
            paths
                .iter()
                .filter_map(|path| self.menus.get(path))
                .map(|entry| (Some(parent.as_str()), entry))
        });
        self.by_path()
            .filter(|entry| entry.parent.is_none())
            .map(|entry| (None, entry))
            .chain(under)
            .map(move |(parent, entry)| {
                let at = order
                    .get(entry.path.as_str())
                    .copied()
                    .unwrap_or(usize::MAX);
                (at, parent, entry)
            })
    }

    /// Get child menus of a parent path.
    pub fn children_of(&self, parent: &str) -> Vec<&MenuDefinition> {
        self.children
            .get(parent)
            .map(|paths| paths.iter().filter_map(|p| self.menus.get(p)).collect())
            .unwrap_or_default()
    }

    /// Get top-level menus (no parent).
    pub fn root_menus(&self) -> Vec<&MenuDefinition> {
        self.by_path()
            .filter(|m| m.parent.is_none() && m.visible)
            .collect()
    }

    /// Root navigation entries this viewer may access, sorted by weight, as the plugins say
    /// and without what a site says of them ([`super::entries`]).
    ///
    /// The `permission` field on a [`MenuDefinition`] gates visibility **per
    /// viewer**: an entry appears when it requires no permission, when the
    /// viewer holds the one it requires, or when the viewer is an admin. Admins
    /// implicitly hold every permission, matching
    /// [`require_permission`](crate::routes::helpers::require_permission), so
    /// navigation never hides a page an admin can in fact open.
    ///
    /// Navigation used to be built as `root_menus().filter(|m|
    /// m.permission.is_empty())`, which reads as a permission check and is not
    /// one: it kept only the entries that need no permission, so **every**
    /// gated entry was hidden from **every** viewer, the holder and the admin
    /// included. A plugin declaring a gated nav entry could not get it into the
    /// navigation at all — Argus's `/stories` and `/articles`, both gated on
    /// `access content`, were unreachable from the menu for everyone.
    ///
    /// The entries are [`nav_entry_for`] the viewer: a `{uid}` segment carries
    /// the viewer's id, and an entry no one could follow is left out.
    pub fn root_menus_for(&self, viewer: &crate::tap::UserContext) -> Vec<MenuDefinition> {
        self.root_entries_for(viewer)
            .into_iter()
            .map(|(_, entry)| entry)
            .collect()
    }

    /// [`root_menus_for`](Self::root_menus_for), each entry beside the path it
    /// is registered under, which is what its own children name as their
    /// parent.
    pub fn root_entries_for(
        &self,
        viewer: &crate::tap::UserContext,
    ) -> Vec<(String, MenuDefinition)> {
        Placed::as_registered(self).roots_for(viewer)
    }

    /// The navigation entries under `parent` this viewer may see, sorted by
    /// weight, each beside the path it is registered under.
    ///
    /// The same rule as [`root_menus_for`](Self::root_menus_for), through the
    /// same [`nav_entry_for`]; local tasks are tabs, not navigation, and are
    /// left to [`local_tasks`](Self::local_tasks). The registered path is what
    /// an entry's own children name as their parent, which a `{uid}` entry no
    /// longer carries once the viewer's id is in it.
    pub fn children_for(
        &self,
        parent: &str,
        viewer: &crate::tap::UserContext,
    ) -> Vec<(String, MenuDefinition)> {
        Placed::as_registered(self).children_for(parent, viewer)
    }

    /// Every path some registered entry names as its parent.
    pub fn parent_paths(&self) -> impl Iterator<Item = &str> {
        self.children.keys().map(String::as_str)
    }

    /// Get visible local task menus for a parent path, sorted by weight.
    ///
    /// Only returns menus where `visible` is `true`. Menus with
    /// `visible: false` are excluded even if `local_task` is set — as of
    /// the Epic 28 audit no registered plugin uses that combination.
    ///
    /// Permission filtering is handled at the route level (admin routes
    /// require `require_admin()`), so tabs are only shown on pages the
    /// user already has access to.
    pub fn local_tasks(&self, parent: &str) -> Vec<&MenuDefinition> {
        let mut tasks: Vec<&MenuDefinition> = self
            .by_path()
            .filter(|m| m.local_task && m.visible && m.parent.as_deref() == Some(parent))
            .filter(|m| crate::plugin::site_plugins::active_here(&m.plugin))
            .collect();
        tasks.sort_by_key(|m| m.weight);
        tasks
    }

    /// Get the number of registrations, counting each method on a path.
    pub fn len(&self) -> usize {
        self.registrations.len()
    }

    /// Check if registry is empty.
    pub fn is_empty(&self) -> bool {
        self.registrations.is_empty()
    }
}

/// Whether an entry serves `GET`, which is the method navigation and page
/// lookup are asking about. An entry that declares no method defaults to `GET`.
fn is_get(menu: &MenuDefinition) -> bool {
    menu.method.eq_ignore_ascii_case("GET")
}

impl Default for MenuRegistry {
    fn default() -> Self {
        Self::new()
    }
}

/// Whether a viewer may see a menu entry, by the entry's declared permission.
///
/// Empty permission means public. A site administrator holds every permission
/// implicitly, which is what `can` carries.
pub(crate) fn viewer_may_see(menu: &MenuDefinition, viewer: &crate::tap::UserContext) -> bool {
    menu.permission.is_empty() || crate::models::role::holds_here(viewer, &menu.permission)
}

/// Whether one segment of a route path is a parameter: `:slug`, `*path`, or
/// `{id}`.
///
/// The one test for it. A path with a parameter names a family of pages, not
/// a page, so it is a route only and never a link: navigation leaves it out
/// ([`nav_entry_for`]) and so do breadcrumbs. `{uid}` is a parameter too;
/// navigation alone fills it with the viewer's id before asking.
pub fn is_route_parameter(segment: &str) -> bool {
    segment.starts_with(':')
        || segment.starts_with('*')
        || (segment.starts_with('{') && segment.ends_with('}'))
}

/// Whether any segment of `path` is a parameter ([`is_route_parameter`]).
pub fn has_route_parameter(path: &str) -> bool {
    path.split('/').any(is_route_parameter)
}

/// A menu entry as `viewer` would follow it, or `None` when they would not.
///
/// The one rule for plugin entries in navigation: the entry is visible, the
/// viewer may see it (`viewer_may_see`), and its path is a link they can
/// follow. A `{uid}` segment becomes the signed-in viewer's id. An entry with
/// any other parameter ([`is_route_parameter`]: `:slug`, `*path`, `{id}`), or
/// with `{uid}` for an anonymous viewer, names a page nobody can be sent to,
/// so it is not a link at all: `trovato_blog`'s `/blog/:slug` is the route its
/// posts are served under, not a "Post" link.
pub fn nav_entry_for(
    menu: &MenuDefinition,
    viewer: &crate::tap::UserContext,
) -> Option<MenuDefinition> {
    if !menu.visible || !viewer_may_see(menu, viewer) {
        return None;
    }
    let mut segments = Vec::new();
    for segment in menu.path.split('/') {
        if segment == "{uid}" {
            if !viewer.authenticated {
                return None;
            }
            segments.push(viewer.id.to_string());
        } else if is_route_parameter(segment) {
            return None;
        } else {
            segments.push(segment.to_string());
        }
    }
    let mut entry = menu.clone();
    entry.path = segments.join("/");
    Some(entry)
}

/// Match a route pattern against a path, extracting parameters.
///
/// Pattern: "/blog/:slug/edit"
/// Path: "/blog/my-post/edit"
/// Result: Some({"slug": "my-post"})
fn match_pattern(pattern: &str, path: &str) -> Option<HashMap<String, String>> {
    let pattern_parts: Vec<&str> = pattern.split('/').collect();
    let path_parts: Vec<&str> = path.split('/').collect();

    if pattern_parts.len() != path_parts.len() {
        return None;
    }

    let mut params = HashMap::new();

    for (pat, actual) in pattern_parts.iter().zip(path_parts.iter()) {
        if let Some(param_name) = pat.strip_prefix(':') {
            // Parameter segment
            params.insert(param_name.to_string(), actual.to_string());
        } else if pat != actual {
            // Literal segment doesn't match
            return None;
        }
    }

    Some(params)
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use uuid::Uuid;

    use super::*;

    #[test]
    fn match_pattern_exact() {
        let params = match_pattern("/admin/content", "/admin/content");
        assert!(params.is_some());
        assert!(params.unwrap().is_empty());
    }

    #[test]
    fn match_pattern_with_param() {
        let params = match_pattern("/blog/:slug", "/blog/my-post");
        assert!(params.is_some());
        let params = params.unwrap();
        assert_eq!(params.get("slug"), Some(&"my-post".to_string()));
    }

    #[test]
    fn match_pattern_multiple_params() {
        let params = match_pattern("/api/:type/:id", "/api/posts/123");
        assert!(params.is_some());
        let params = params.unwrap();
        assert_eq!(params.get("type"), Some(&"posts".to_string()));
        assert_eq!(params.get("id"), Some(&"123".to_string()));
    }

    #[test]
    fn match_pattern_no_match() {
        assert!(match_pattern("/admin/content", "/admin/users").is_none());
        assert!(match_pattern("/blog/:slug", "/blog/a/b").is_none());
    }

    #[test]
    fn registry_from_json() {
        let json = r#"[
            {"path": "/admin/blog", "title": "Blog"},
            {"path": "/admin/blog/:id", "title": "Edit Post"}
        ]"#;

        let registry = MenuRegistry::from_tap_results(vec![("blog".to_string(), json.to_string())]);

        assert_eq!(registry.len(), 2);
        assert!(registry.get("/admin/blog").is_some());
    }

    /// A form posts back to the URL it was served from, so one path carries two
    /// methods. Keying only by path lost one of them, which is what this pins.
    #[test]
    fn one_path_can_be_registered_for_two_methods() {
        let json = r#"[
            {"path": "/contact", "title": "Contact", "method": "GET",
             "handler_type": "route", "callback": "show"},
            {"path": "/contact", "title": "Contact", "method": "POST",
             "handler_type": "route", "callback": "submit"}
        ]"#;

        let registry =
            MenuRegistry::from_tap_results(vec![("contact".to_string(), json.to_string())]);

        // Both survive, which is what the routers are built from.
        let callbacks: Vec<&str> = registry.all().map(|m| m.callback.as_str()).collect();
        assert!(callbacks.contains(&"show"), "{callbacks:?}");
        assert!(callbacks.contains(&"submit"), "{callbacks:?}");
        assert_eq!(registry.len(), 2);

        // And the path-keyed view keeps the GET one, so navigation and listings
        // show the page rather than its submit handler.
        assert_eq!(registry.by_path().count(), 1);
        assert_eq!(
            registry.get("/contact").map(|m| m.method.as_str()),
            Some("GET")
        );
    }

    /// Declaration order must not decide which method the page-facing index
    /// keeps, so the same pair the other way round gives the same answer.
    #[test]
    fn a_post_declared_first_does_not_displace_the_get() {
        let json = r#"[
            {"path": "/contact", "title": "Contact", "method": "POST",
             "handler_type": "route", "callback": "submit"},
            {"path": "/contact", "title": "Contact", "method": "GET",
             "handler_type": "route", "callback": "show"}
        ]"#;

        let registry =
            MenuRegistry::from_tap_results(vec![("contact".to_string(), json.to_string())]);

        assert_eq!(registry.len(), 2);
        assert_eq!(
            registry.get("/contact").map(|m| m.callback.as_str()),
            Some("show")
        );
    }

    /// A path registered twice for the same method is still last-wins in the
    /// path-keyed index, which is what it was before any of this.
    #[test]
    fn a_repeated_method_on_one_path_is_still_last_wins_per_path() {
        let json = r#"[
            {"path": "/x", "title": "First", "handler_type": "route", "callback": "first"},
            {"path": "/x", "title": "Second", "handler_type": "route", "callback": "second"}
        ]"#;

        let registry = MenuRegistry::from_tap_results(vec![("x".to_string(), json.to_string())]);

        assert_eq!(
            registry.get("/x").map(|m| m.callback.as_str()),
            Some("second")
        );
        // Both are still handed to the router, which refuses the duplicate
        // itself with a warning rather than letting axum panic on it.
        assert_eq!(registry.all().count(), 2);
    }

    /// A parent lists a child path once however many methods that path serves.
    #[test]
    fn a_child_path_is_listed_once_per_path_not_once_per_method() {
        let json = r#"[
            {"path": "/parent", "title": "Parent"},
            {"path": "/parent/form", "title": "Form", "parent": "/parent", "method": "GET",
             "handler_type": "route", "callback": "show"},
            {"path": "/parent/form", "title": "Form", "parent": "/parent", "method": "POST",
             "handler_type": "route", "callback": "submit"}
        ]"#;

        let registry = MenuRegistry::from_tap_results(vec![("p".to_string(), json.to_string())]);

        assert_eq!(registry.children_of("/parent").len(), 1);
    }

    #[test]
    fn registry_match_path() {
        let json = r#"[
            {"path": "/blog", "title": "Blog"},
            {"path": "/blog/:slug", "title": "Post"}
        ]"#;

        let registry = MenuRegistry::from_tap_results(vec![("blog".to_string(), json.to_string())]);

        let result = registry.match_path("/blog/hello-world");
        assert!(result.is_some());
        let result = result.unwrap();
        assert_eq!(result.menu.path, "/blog/:slug");
        assert_eq!(result.params.get("slug"), Some(&"hello-world".to_string()));
    }

    #[test]
    fn registry_local_tasks() {
        let json = r#"[
            {"path": "/admin/content/:id", "title": "View", "parent": "/admin/content/:id", "local_task": true, "weight": 0},
            {"path": "/admin/content/:id/edit", "title": "Edit", "parent": "/admin/content/:id", "local_task": true, "weight": 1},
            {"path": "/admin/content/:id/revisions", "title": "Revisions", "parent": "/admin/content/:id", "local_task": true, "weight": 2},
            {"path": "/admin/content", "title": "Content"}
        ]"#;

        let registry =
            MenuRegistry::from_tap_results(vec![("content".to_string(), json.to_string())]);

        let tasks = registry.local_tasks("/admin/content/:id");
        assert_eq!(tasks.len(), 3);
        assert_eq!(tasks[0].title, "View");
        assert_eq!(tasks[1].title, "Edit");
        assert_eq!(tasks[2].title, "Revisions");

        // Non-local-task items should not appear
        let no_tasks = registry.local_tasks("/admin/content");
        assert!(no_tasks.is_empty());
    }

    // --- root_menus_for: per-viewer navigation visibility ---

    /// A public entry, a gated one, an admin-gated one, a child, and an
    /// invisible API route — the five shapes navigation has to sort out.
    fn nav_registry() -> MenuRegistry {
        let json = r#"[
            {"path": "/", "title": "Home", "weight": -10},
            {"path": "/stories", "title": "Stories", "permission": "access content", "weight": 0},
            {"path": "/admin/argus/feeds", "title": "Argus feeds", "permission": "argus:administer", "weight": 5},
            {"path": "/stories/:id", "title": "Story", "parent": "/stories"},
            {"path": "/argus/story/:id/react", "title": "React", "permission": "argus:react", "visible": false, "handler_type": "route", "method": "POST"}
        ]"#;
        MenuRegistry::from_tap_results(vec![("argus".to_string(), json.to_string())])
    }

    fn viewer(permissions: &[&str]) -> crate::tap::UserContext {
        crate::tap::UserContext::authenticated(
            Uuid::now_v7(),
            permissions.iter().map(|p| (*p).to_string()).collect(),
        )
    }

    /// A site administrator: a holder of a role with `is_admin`, holding no
    /// permissions of their own. Since BL-33 that column is what makes an
    /// administrator — a role granted `administer site` is an ordinary viewer
    /// holding an ordinary permission.
    fn admin_viewer() -> crate::tap::UserContext {
        crate::tap::UserContext::administrator(Uuid::now_v7(), Vec::new())
    }

    fn titles(menus: &[MenuDefinition]) -> Vec<&str> {
        menus.iter().map(|m| m.title.as_str()).collect()
    }

    #[test]
    fn gated_menu_appears_for_a_viewer_holding_the_permission() {
        let menus = nav_registry().root_menus_for(&viewer(&["access content"]));
        assert_eq!(titles(&menus), vec!["Home", "Stories"]);
    }

    #[test]
    fn gated_menu_is_absent_for_a_viewer_without_the_permission() {
        let menus = nav_registry().root_menus_for(&viewer(&[]));
        assert_eq!(titles(&menus), vec!["Home"]);
    }

    #[test]
    fn gated_menu_appears_for_an_admin() {
        // A site administrator implicitly holds every permission, so navigation
        // shows both gated entries even though their roles grant neither by
        // name — and here grant nothing at all.
        let menus = nav_registry().root_menus_for(&admin_viewer());
        assert_eq!(titles(&menus), vec!["Home", "Stories", "Argus feeds"]);
    }

    #[test]
    fn administer_site_alone_does_not_open_a_menu_gated_on_another_permission() {
        // BL-33: `administer site` used to be the string `is_admin()` read, so
        // a viewer holding it saw every gated entry. It is an ordinary
        // permission now, and it is not the one these entries declare.
        let menus = nav_registry().root_menus_for(&viewer(&["administer site"]));
        assert_eq!(titles(&menus), vec!["Home"]);
    }

    #[test]
    fn anonymous_viewer_with_the_permission_still_sees_the_gated_menu() {
        // The anonymous role commonly grants "access content", and an anonymous
        // context is not `authenticated` — visibility must key on the
        // permission, not on being logged in.
        let mut anon = crate::tap::UserContext::anonymous();
        anon.permissions = vec!["access content".to_string()];
        let menus = nav_registry().root_menus_for(&anon);
        assert_eq!(titles(&menus), vec!["Home", "Stories"]);
    }

    #[test]
    fn navigation_excludes_children_and_invisible_api_routes() {
        // An administrator sees everything permission can allow, so anything
        // still missing here is excluded structurally: child entries belong
        // under their parent, and an `api` route is a write endpoint, not a
        // link.
        let menus = nav_registry().root_menus_for(&admin_viewer());
        assert!(!titles(&menus).contains(&"Story"));
        assert!(!titles(&menus).contains(&"React"));
    }

    #[test]
    fn registry_parent_child() {
        let json = r#"[
            {"path": "/admin", "title": "Admin"},
            {"path": "/admin/content", "title": "Content", "parent": "/admin"},
            {"path": "/admin/users", "title": "Users", "parent": "/admin"}
        ]"#;

        let registry =
            MenuRegistry::from_tap_results(vec![("admin".to_string(), json.to_string())]);

        let children = registry.children_of("/admin");
        assert_eq!(children.len(), 2);
    }

    fn account_registry() -> MenuRegistry {
        let json = r#"[
            {"path": "/user/extra", "title": "Extra", "parent": "/user", "permission": "see extra", "weight": 1},
            {"path": "/user/{uid}/mine", "title": "Mine", "parent": "/user", "weight": 2},
            {"path": "/user/{slug}/odd", "title": "Odd", "parent": "/user", "weight": 3},
            {"path": "/user/{uid}", "title": "Me", "weight": 4},
            {"path": "/user/tab", "title": "Tab", "parent": "/user", "local_task": true}
        ]"#;
        MenuRegistry::from_tap_results(vec![("acct".to_string(), json.to_string())])
    }

    #[test]
    fn a_child_entry_follows_the_root_permission_rule() {
        let registry = account_registry();
        let holder = registry.children_for("/user", &viewer(&["see extra"]));
        assert!(holder.iter().any(|(_, m)| m.title == "Extra"));
        let other = registry.children_for("/user", &viewer(&[]));
        assert!(!other.iter().any(|(_, m)| m.title == "Extra"));
        assert!(
            !other.iter().any(|(_, m)| m.title == "Tab"),
            "local tasks are tabs"
        );
    }

    #[test]
    fn uid_becomes_the_viewers_id_and_nothing_else_is_filled() {
        let registry = account_registry();
        let member = viewer(&[]);
        let children = registry.children_for("/user", &member);
        let mine = children.iter().find(|(_, m)| m.title == "Mine").unwrap();
        assert_eq!(mine.0, "/user/{uid}/mine");
        assert_eq!(mine.1.path, format!("/user/{}/mine", member.id));
        assert!(!children.iter().any(|(_, m)| m.title == "Odd"));

        let roots = registry.root_menus_for(&member);
        assert_eq!(roots[0].path, format!("/user/{}", member.id));
    }

    #[test]
    fn a_uid_entry_is_left_out_for_an_anonymous_viewer() {
        let registry = account_registry();
        let anonymous = crate::tap::UserContext::anonymous();
        let children = registry.children_for("/user", &anonymous);
        assert!(!children.iter().any(|(_, m)| m.path.contains('{')));
        assert!(!children.iter().any(|(_, m)| m.title == "Mine"));
        assert!(registry.root_menus_for(&anonymous).is_empty());
    }

    // --- route patterns are never navigation (BG78) ---

    fn entry(path: &str) -> MenuDefinition {
        serde_json::from_value(serde_json::json!({"path": path, "title": path}))
            .expect("a menu entry")
    }

    #[test]
    fn a_path_with_a_parameter_is_no_navigation_entry() {
        let member = viewer(&[]);
        for pattern in ["/blog/:slug", "/files/*path", "/item/{id}"] {
            assert!(
                nav_entry_for(&entry(pattern), &member).is_none(),
                "{pattern} is a route, not a link"
            );
        }
        assert_eq!(
            nav_entry_for(&entry("/blog"), &member).map(|m| m.path),
            Some("/blog".to_string())
        );
        assert_eq!(
            nav_entry_for(&entry("/user/{uid}"), &member).map(|m| m.path),
            Some(format!("/user/{}", member.id))
        );
    }

    #[test]
    fn a_parameter_is_a_whole_segment_that_opens_with_colon_star_or_brace() {
        for path in ["/blog/:slug", "/files/*path", "/item/{id}", "/user/{uid}"] {
            assert!(has_route_parameter(path), "{path} has a parameter");
        }
        // Punctuation inside a literal segment is part of an address, and a
        // brace that is not closed is no parameter.
        for path in ["/blog", "/time/12:30", "/a*b", "/odd/{open", "/"] {
            assert!(!has_route_parameter(path), "{path} has no parameter");
        }
    }

    #[test]
    fn the_blog_plugins_post_route_is_not_a_root_entry() {
        // `trovato_blog`'s two entries, as its `tap_menu` declares them.
        let json = r#"[
            {"path": "/blog", "title": "Blog", "permission": "access content"},
            {"path": "/blog/:slug", "title": "Post", "permission": "access content"}
        ]"#;
        let registry =
            MenuRegistry::from_tap_results(vec![("trovato_blog".to_string(), json.to_string())]);
        let roots = registry.root_entries_for(&viewer(&["access content"]));
        let paths: Vec<&str> = roots.iter().map(|(_, m)| m.path.as_str()).collect();
        assert_eq!(paths, vec!["/blog"]);
        assert!(
            registry.match_path("/blog/hello").is_some(),
            "the pattern is still a route"
        );
    }

    #[test]
    fn a_parameter_child_of_a_real_parent_is_dropped() {
        let json = r#"[
            {"path": "/stories", "title": "Stories"},
            {"path": "/stories/latest", "title": "Latest", "parent": "/stories"},
            {"path": "/stories/:id", "title": "Story", "parent": "/stories"},
            {"path": "/stories/*rest", "title": "Rest", "parent": "/stories"}
        ]"#;
        let registry = MenuRegistry::from_tap_results(vec![("s".to_string(), json.to_string())]);
        let children = registry.children_for("/stories", &viewer(&[]));
        let paths: Vec<&str> = children.iter().map(|(_, m)| m.path.as_str()).collect();
        assert_eq!(paths, vec!["/stories/latest"]);
    }

    #[test]
    fn content_translation_routes_are_not_root_entries_even_for_an_admin() {
        // `trovato_content_translation`'s two entries: following either from
        // a menu answered 400, "Cannot parse `id` with value `:id`".
        let json = r#"[
            {"path": "/admin/content/:id/translate", "title": "Translate", "permission": "translate content"},
            {"path": "/admin/content/:id/translate/:lang", "title": "Translate Language", "permission": "translate content"}
        ]"#;
        let registry = MenuRegistry::from_tap_results(vec![(
            "trovato_content_translation".to_string(),
            json.to_string(),
        )]);
        assert!(registry.root_entries_for(&admin_viewer()).is_empty());
        assert!(registry.root_menus_for(&admin_viewer()).is_empty());
    }
}
