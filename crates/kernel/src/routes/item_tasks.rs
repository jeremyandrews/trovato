//! The edit bar on public item pages (B657): what `viewer` may do with the
//! item they are reading, as links.
//!
//! [`item_tasks`] answers for the item page's handler, which puts the answer
//! in the page context; `templates/base.html` draws it, outside every block,
//! so it shows in every theme. The bar decides nothing: each link is offered
//! by asking what the page behind it asks, on the version of the item that
//! page loads, so a link never leads to a refusal.

use serde::Serialize;
use uuid::Uuid;

use crate::content::ItemService;
use crate::menu::{is_route_parameter, viewer_may_see};
use crate::models::Item;
use crate::state::AppState;
use crate::tap::UserContext;

/// The page context key `templates/base.html` reads the bar from. Set only
/// when there is a bar to draw.
pub const ITEM_TASKS_KEY: &str = "item_tasks";

/// The parent path a plugin's local task names to sit beside an item's own.
const ITEM_TASKS_PARENT: &str = "/admin/content/:id";

/// One link of the bar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ItemTask {
    /// The link's words, an English source the template translates.
    pub title: String,
    /// Where it leads.
    pub href: String,
    /// Whether it is the page being read.
    pub current: bool,
}

impl ItemTask {
    fn new(title: &str, href: String) -> Self {
        Self {
            title: title.to_string(),
            href,
            current: false,
        }
    }
}

/// The item page a bar is drawn on.
#[derive(Debug, Clone, Copy)]
pub struct ItemPage<'a> {
    /// The item shown.
    pub id: Uuid,
    /// The stage whose version of it is shown, `None` on Live.
    pub stage: Option<Uuid>,
    /// The stage the viewer's session works in, whose version the edit form
    /// opens. The same as `stage` unless the page's link named another.
    pub working_stage: Option<Uuid>,
    /// The language the page is read in.
    pub language: &'a str,
    /// The path asked for, as the visitor sees it.
    pub path: &'a str,
    /// The query asked for with it.
    pub query: Option<&'a str>,
}

/// The tasks `viewer` may open for the item `page` shows, View first; empty
/// when they may neither edit nor translate it, which is no bar at all.
///
/// Access is asked of the item as it is stored, not of the copy the page
/// renders: that one has lost the fields the viewer may not see, which a
/// plugin's answer may depend on. The edit form reads the version of the
/// session's stage; the revisions and translation pages read the Live item.
/// On Live they are one item, already in the item cache.
pub async fn item_tasks(
    state: &AppState,
    viewer: &UserContext,
    page: ItemPage<'_>,
) -> Vec<ItemTask> {
    let items = state.items();
    let Some(shown) = load(items, page.id, page.stage).await else {
        return Vec::new();
    };
    let mut may_edit = allowed(items, &shown, "edit", viewer).await;
    if may_edit && page.working_stage != page.stage {
        may_edit = match load(items, page.id, page.working_stage).await {
            Some(opened) => allowed(items, &opened, "edit", viewer).await,
            None => false,
        };
    }

    // The item as the Live only pages read it, when they let this viewer view
    // it. On Live the page being drawn has already answered that.
    let live = match page.stage {
        None => Some(shown),
        Some(_) => match load(items, page.id, None).await {
            Some(live) if allowed(items, &live, "view", viewer).await => Some(live),
            _ => None,
        },
    };
    let may_translate = live.is_some()
        && viewer.can(crate::content::TRANSLATE_CONTENT)
        && super::translation_home::offered(state);
    if !may_edit && !may_translate {
        return Vec::new();
    }

    let id = page.id;
    let mut tasks = vec![ItemTask {
        title: "View".to_string(),
        href: address(page.path, page.query, id),
        current: true,
    }];
    if may_edit {
        tasks.push(ItemTask::new("Edit", edit_path(viewer, id)));
    }
    if may_translate {
        let list = super::translation_home::languages_path(id);
        let href = if page.language == state.default_language() {
            list
        } else {
            format!("{list}/{}", page.language)
        };
        tasks.push(ItemTask::new("Translate", href));
    }
    if let Some(live) = &live {
        // Whoever may edit an item may read its revisions, so on Live, where
        // the edit answer is about this very item, it is not asked twice.
        let asked = may_edit && page.stage.is_none();
        if asked
            || items
                .may_read_revisions(live, viewer)
                .await
                .unwrap_or(false)
        {
            tasks.push(ItemTask::new("Revisions", format!("/item/{id}/revisions")));
        }
    }
    tasks.extend(plugin_tasks(state, viewer, id));
    tasks
}

/// The bar of the form at `/item/{id}/edit` for `item`, which has no page to
/// carry one (a media item) and which `viewer` may edit.
pub(super) async fn form_tasks(
    state: &AppState,
    viewer: &UserContext,
    item: &Item,
) -> Vec<ItemTask> {
    let id = item.id;
    let mut tasks = vec![ItemTask {
        current: true,
        ..ItemTask::new("Edit", format!("/item/{id}/edit"))
    }];
    if let Some(translations) = super::translation_home::link(state, viewer, item).await {
        tasks.push(ItemTask::new("Translate", translations));
    }
    // Whoever may edit an item may read its revisions.
    tasks.push(ItemTask::new("Revisions", format!("/item/{id}/revisions")));
    tasks
}

/// The edit form `viewer`, who may edit item `id`, is admitted to: the admin
/// one, or the front end's.
pub(super) fn edit_path(viewer: &UserContext, id: Uuid) -> String {
    if super::admin_content::admits_to_edit_form(viewer) {
        format!("/admin/content/{id}/edit")
    } else {
        format!("/item/{id}/edit")
    }
}

/// The tabs plugins registered beside an item's own, less those `viewer`
/// lacks the permission for. One whose path has a parameter besides the
/// item's id is a route, not a link.
fn plugin_tasks(state: &AppState, viewer: &UserContext, id: Uuid) -> Vec<ItemTask> {
    let id = id.to_string();
    state
        .menu_registry()
        .local_tasks(ITEM_TASKS_PARENT)
        .into_iter()
        .filter(|task| state.is_plugin_enabled(&task.plugin) && viewer_may_see(task, viewer))
        .map(|task| ItemTask::new(&task.title, task.path.replace(":id", &id)))
        .filter(|task| !task.href.split('/').any(is_route_parameter))
        .collect()
}

/// The address being read, its query included, so that following View stays
/// on the version, language and comment page shown.
fn address(path: &str, query: Option<&str>, id: Uuid) -> String {
    let own = format!("/item/{id}");
    // A path that starts with two slashes, or a slash and a backslash, would
    // name another host.
    let path = if super::front::is_local_path(path) {
        path
    } else {
        &own
    };
    match query.filter(|query| !query.is_empty()) {
        Some(query) => format!("{path}?{query}"),
        None => path.to_string(),
    }
}

/// Item `id` as `stage` reads it; an item that cannot be read offers nothing.
async fn load(items: &ItemService, id: Uuid, stage: Option<Uuid>) -> Option<Item> {
    match items.load_in_stage(id, stage).await {
        Ok(item) => item,
        Err(e) => {
            tracing::warn!(error = %e, item_id = %id, "could not read the item for its edit bar");
            None
        }
    }
}

/// `check_access`, a check that fails offering nothing.
async fn allowed(items: &ItemService, item: &Item, op: &str, viewer: &UserContext) -> bool {
    items.check_access(item, op, viewer).await.unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_address_being_read_never_names_another_host() {
        let id = Uuid::nil();
        let own = format!("/item/{id}");
        assert_eq!(address("/about", None, id), "/about");
        assert_eq!(address("/it/about", Some(""), id), "/it/about");
        assert_eq!(address("/about", Some("a=1&b=2"), id), "/about?a=1&b=2");
        for elsewhere in [
            "//evil.example",
            "/\\evil.example",
            "https://evil.example",
            "",
        ] {
            assert_eq!(address(elsewhere, None, id), own, "{elsewhere:?}");
        }
    }
}
