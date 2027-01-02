//! Admin routes for menus and their links.
//!
//! A menu is a [`Menu`] record and its links are items of kind menu link. These
//! screens list the menus, add, change and delete one, and do the same for the
//! links in it. What they check and write is [`crate::services::menu_edit`],
//! reached through the menu tools ([`crate::tools::menu_ops`]).
//!
//! ## What these screens own, and what they do not
//!
//! Plugin-registered navigation (`tap_menu`) is not rows at all: it lives in
//! the in-memory [`MenuRegistry`](crate::menu::MenuRegistry), rebuilt from the
//! plugins at startup. The list of all of it is read-only. A menu's page lists the
//! entries that are in that menu, and what the site says of one, another title, place
//! or weight or that it is hidden, is kept in the menu's record
//! ([`crate::menu::entries`]). A link that some plugin inserted
//! and stamped with its own name is treated the same way: shown, labelled, not
//! editable here. `core` is what this form writes and what it will edit.
//!
//! ## Whose menus
//!
//! The menus of where the request is, for whoever holds
//! [`permission_here`]: a hosted site's own on the site's own host (its owner,
//! with `administer site menus`), and the network's or the single site's with
//! `administer menus`. A link or a menu of anywhere else is not found.

use std::collections::{HashMap, HashSet};

use crate::routes::routing::{Erase as _, get};
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Redirect, Response};
use axum::{Form, Router};
use serde::Serialize;
use serde_json::Value;
use tower_sessions::Session;
use uuid::Uuid;

use crate::content::SUBMIT_WEIGHT;
use crate::content::menu_link_kind::{MENU_LINK_TYPE, added_fields};
use crate::content::menu_tree::DEPTH_LIMIT;
use crate::content::submission::{
    PostedForm, build_item_fields_with_kinds, permitted_text_formats,
};
use crate::form::{FormElement, FormState, ValidationError};
use crate::i18n::UiMessage;
use crate::menu::entries::{self, Entry, EntryOverride, MainHasEntries, Shown};
use crate::models::stage::LIVE_STAGE_ID;
use crate::models::{Item, Menu, MenuLink, User};
use crate::services::menu_edit::{self, CORE_PLUGIN, FoundPage, LinkFields, MenuError, MenuFields};
use crate::services::site_menu::permission_here;
use crate::services::tile_edit::Problem;
use crate::services::type_admin;
use crate::state::AppState;
use crate::tap::UserContext;
use crate::tools::ToolError;
use crate::tools::menu_ops::{
    MENU_CREATE, MENU_DELETE, MENU_LINK_CREATE, MENU_LINK_DELETE, MENU_LINK_UPDATE,
    MENU_OVERRIDE_SET, MENU_UPDATE,
};

use super::admin_form;
use super::admin_list::{ListQuery, page_of, sort_rows};
use super::helpers::{
    render_admin_template, render_error, render_not_found, render_server_error, require_permission,
};
use super::item_media::FormMedia;
use super::{item_form, item_media, web_tool};

/// Where the menus are listed.
const BASE: &str = "/admin/structure/menus";

/// The id of the add and edit form of a menu.
const MENU_FORM_ID: &str = "menu_form";

/// The id of the form that confirms a menu's deletion.
const MENU_DELETE_FORM_ID: &str = "menu_delete_form";

/// The id of the add and edit form of a link.
const LINK_FORM_ID: &str = "menu_link_form";

/// The id of the form that confirms a link's deletion.
const DELETE_FORM_ID: &str = "menu_link_delete_form";

/// The id of the form that says how an entry of a plugin looks.
const OVERRIDE_FORM_ID: &str = "menu_override_form";

/// The menu listing's sortable columns. The list is sorted in memory, so the
/// second value is only the key's name.
const MENU_SORTS: &[(&str, &str)] = &[("name", "name"), ("links", "links")];

/// How deep the indented tree renders before it stops descending.
///
/// A guard rather than a design limit: cycles are rejected on save, and this
/// keeps a row that predates that rejection (or arrived through config import
/// against an older kernel) from rendering forever.
const MAX_TREE_DEPTH: usize = 16;

// =============================================================================
// Form data
// =============================================================================

/// What the add and edit form shows in its fields: a link's saved values, or
/// what was submitted when the form is shown again with its errors.
#[derive(Debug, Clone)]
struct LinkValues {
    title: String,
    path: String,
    /// The path the form was opened with, empty for a form that does not say.
    path_shown: String,
    /// The parent link's id, empty for a top-level link, or [`STAYS_UNDER`].
    parent_id: String,
    /// The weight as typed, so a value that is not a number is shown back.
    weight: String,
    hidden: bool,
    /// The revision of the link the form was opened on, empty for a new link and
    /// for a form that does not say.
    revision: String,
    /// Whether it leads to a page that was picked, and not to the path.
    leads_to_page: bool,
    /// The id of the page picked, or empty.
    page: String,
    /// What the search box holds: the title of the page picked, or what was typed.
    search: String,
}

impl LinkValues {
    /// The values of a link not yet made.
    fn blank() -> Self {
        Self {
            title: String::new(),
            path: String::new(),
            path_shown: String::new(),
            parent_id: String::new(),
            weight: "0".to_string(),
            hidden: false,
            revision: String::new(),
            leads_to_page: true,
            page: String::new(),
            search: String::new(),
        }
    }

    /// The values of a saved link, `item` being the item it is. One that follows its
    /// page opens on the page, whose title is `page_title` when the viewer may see it.
    fn of(link: &MenuLink, item: &Item, page_title: Option<String>) -> Self {
        let page = menu_edit::page_followed(item);
        let path = if page.is_some() {
            String::new()
        } else {
            link.path.clone()
        };
        Self {
            title: link.title.clone(),
            path_shown: path.clone(),
            path,
            leads_to_page: page.is_some(),
            page: page.map(|id| id.to_string()).unwrap_or_default(),
            search: page_title.unwrap_or_default(),
            parent_id: link.parent_id.map(|p| p.to_string()).unwrap_or_default(),
            weight: link.weight.to_string(),
            hidden: link.hidden,
            revision: item
                .current_revision_id
                .map(|id| id.to_string())
                .unwrap_or_default(),
        }
    }

    /// What was posted. `hidden` is an HTML checkbox, which submits nothing
    /// at all when unchecked, so absence means false.
    /// A form that does not say where the link leads means the path, which was all a
    /// link had.
    fn posted(posted: &PostedForm) -> Self {
        let value = |name: &str| posted.get(name).unwrap_or_default().trim().to_string();
        // A page chosen among those a search found stands before the one of before.
        let page = [value("found"), value("page")]
            .into_iter()
            .find(|id| !id.is_empty())
            .unwrap_or_default();
        Self {
            leads_to_page: posted.get("leads") == Some(TO_PAGE),
            page,
            search: value(SEARCH_BOX),
            title: posted.get("title").unwrap_or_default().to_string(),
            path: posted.get("path").unwrap_or_default().to_string(),
            path_shown: value(PATH_SHOWN),
            parent_id: posted.get("parent_id").unwrap_or_default().to_string(),
            weight: posted.get("weight").unwrap_or_default().to_string(),
            hidden: posted.get("hidden").is_some(),
            revision: posted.get("revision").unwrap_or_default().to_string(),
        }
    }
}

/// What the choice of where a link leads posts.
const TO_PAGE: &str = "page";
const TO_PATH: &str = "path";

/// The control that carries the path the form was opened with.
const PATH_SHOWN: &str = "path_shown";

/// What a form's parent select posts for the parent it does not offer: the one the link
/// has now, which the save leaves alone.
pub(crate) const STAYS_UNDER: &str = "stay";

/// What it says of it, without a word on which link that is.
pub(crate) const STAYS_UNDER_LABEL: &str = "As it is now, under a link that is not in this menu";

/// The box a page is searched for in, and the button that searches without a script.
const SEARCH_BOX: &str = "page_autocomplete";
const FIND_PAGES: &str = "find_pages";

/// What a search for pages found, as the form shows it.
#[derive(Default)]
struct Found {
    pages: Vec<FoundPage>,
}

/// The submitted weight: blank means `fallback`, anything else must be a
/// whole number.
fn parse_weight(raw: &str, fallback: i32) -> Result<i32, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(fallback);
    }
    raw.parse::<i32>()
        .map_err(|_| "Weight must be a whole number.".to_string())
}

// =============================================================================
// Display structs
// =============================================================================

/// One menu on the index.
#[derive(Debug, Clone, Serialize)]
struct MenuSummary {
    name: String,
    label: String,
    description: String,
    links: usize,
    /// Links this form can edit, i.e. those owned by `core`.
    editable: usize,
    /// Whether the menu can be deleted at all: false for one every site has.
    deletable: bool,
}

/// One row of the indented tree.
#[derive(Debug, Clone, Serialize)]
struct TreeRow {
    id: Uuid,
    title: String,
    path: String,
    /// The title of the page it leads to, when the viewer may see the page.
    page: Option<String>,
    /// Whether it follows a page the viewer may not see. A link that leads there by an
    /// address says the address, and nothing of whose it is.
    unseen: bool,
    /// The text of the link it is under. The indent alone does not say so once the
    /// list is filtered.
    parent: Option<String>,
    weight: i32,
    hidden: bool,
    plugin: String,
    /// Nesting depth, 0 for a top-level link. Drives the indent.
    depth: usize,
    /// Whether this form may edit and delete the row.
    editable: bool,
    /// How many children the row has, so delete can say what happens to them.
    children: usize,
}

/// One option in the parent select.
#[derive(Debug, Serialize)]
pub(crate) struct ParentOption {
    pub(crate) id: Uuid,
    /// Title prefixed with depth markers, so the select reads as a tree.
    pub(crate) label: String,
}

/// One plugin-registered navigation entry, shown read-only.
#[derive(Debug, Serialize)]
struct PluginEntry {
    path: String,
    title: String,
    plugin: String,
    parent: Option<String>,
    /// Whether it is under an entry that is not to be named here; then `parent` is none.
    under_another: bool,
    weight: i32,
    /// The menu on whose page it can be changed.
    menu: Option<&'static str>,
}

// =============================================================================
// Tree helpers
// =============================================================================

/// The links under each link, and those at the top under `None`, lightest first and
/// then by title. A link whose parent is not among `links` is at the top: dropping it
/// would hide it from the only screen that can fix it.
fn by_parent(links: &[MenuLink]) -> HashMap<Option<Uuid>, Vec<&MenuLink>> {
    let ids: HashSet<Uuid> = links.iter().map(|link| link.id).collect();
    let mut under: HashMap<Option<Uuid>, Vec<&MenuLink>> = HashMap::new();
    for link in links {
        let parent = link.parent_id.filter(|parent| ids.contains(parent));
        under.entry(parent).or_default().push(link);
    }
    for links in under.values_mut() {
        links.sort_by(|a, b| a.weight.cmp(&b.weight).then_with(|| a.title.cmp(&b.title)));
    }
    under
}

/// Order links depth-first by (weight, title) so the listing reads as a tree.
fn build_tree(links: &[MenuLink]) -> Vec<TreeRow> {
    let under = by_parent(links);
    let titles: HashMap<Uuid, &str> = links.iter().map(|l| (l.id, l.title.as_str())).collect();
    let row = |link: &MenuLink, depth: usize| TreeRow {
        id: link.id,
        title: link.title.clone(),
        path: link.path.clone(),
        page: None,
        unseen: link.follows_page,
        parent: link
            .parent_id
            .and_then(|parent| titles.get(&parent))
            .map(|title| (*title).to_string()),
        weight: link.weight,
        hidden: link.hidden,
        plugin: link.plugin.clone(),
        depth,
        editable: link.plugin == CORE_PLUGIN,
        children: under.get(&Some(link.id)).map_or(0, Vec::len),
    };

    let mut rows = Vec::with_capacity(links.len());
    let mut emitted: HashSet<Uuid> = HashSet::new();
    // The links still to list, the next one last.
    let top = under.get(&None).map(Vec::as_slice).unwrap_or_default();
    let mut waiting: Vec<(&MenuLink, usize)> = top.iter().rev().map(|link| (*link, 0)).collect();
    while let Some((link, depth)) = waiting.pop() {
        if depth > MAX_TREE_DEPTH || !emitted.insert(link.id) {
            continue;
        }
        rows.push(row(link, depth));
        let children = under.get(&Some(link.id)).map(Vec::as_slice);
        let children = children.unwrap_or_default().iter().rev();
        waiting.extend(children.map(|link| (*link, depth + 1)));
    }

    // Anything the walk could not reach (a pre-existing cycle) is still listed,
    // flat, rather than silently dropped from the only screen that can fix it.
    for link in links {
        if !emitted.contains(&link.id) {
            rows.push(row(link, 0));
        }
    }

    rows
}

/// Parent options for the select, excluding `exclude` and its descendants.
///
/// Excluding the subtree is what makes a cycle unreachable from the form rather
/// than merely rejected by it: a link cannot be offered its own child as parent.
pub(crate) fn parent_options(links: &[MenuLink], exclude: Option<Uuid>) -> Vec<ParentOption> {
    let excluded = match exclude {
        Some(id) => descendants_of(links, id),
        None => HashSet::new(),
    };

    build_tree(links)
        .into_iter()
        .filter(|row| !excluded.contains(&row.id))
        .map(|row| ParentOption {
            id: row.id,
            label: format!("{}{}", "— ".repeat(row.depth), row.title),
        })
        .collect()
}

/// `id` and everything under it.
pub(crate) fn descendants_of(links: &[MenuLink], id: Uuid) -> HashSet<Uuid> {
    let mut under: HashMap<Uuid, Vec<Uuid>> = HashMap::new();
    for link in links {
        if let Some(parent) = link.parent_id {
            under.entry(parent).or_default().push(link.id);
        }
    }
    let mut found = HashSet::from([id]);
    let mut waiting = vec![id];
    while let Some(link) = waiting.pop() {
        for child in under.get(&link).into_iter().flatten() {
            if found.insert(*child) {
                waiting.push(*child);
            }
        }
    }
    found
}

/// Load a menu's links on the Live stage, ordered by weight then title.
async fn menu_links(state: &AppState, menu_name: &str) -> Result<Vec<MenuLink>, anyhow::Error> {
    MenuLink::find_by_menu_and_stage(state.db(), menu_name, LIVE_STAGE_ID).await
}

/// The links of a menu that one on `stage` may be under: those of Live and of its own
/// stage, in the order of [`menu_links`]. One statement more for a link not on Live.
async fn links_to_hang_under(
    state: &AppState,
    menu_name: &str,
    stage: Uuid,
) -> Result<Vec<MenuLink>, anyhow::Error> {
    let mut links = menu_links(state, menu_name).await?;
    if stage != LIVE_STAGE_ID {
        links.extend(MenuLink::find_by_menu_and_stage(state.db(), menu_name, stage).await?);
        links.sort_by(|a, b| (a.weight, &a.title, a.id).cmp(&(b.weight, &b.title, b.id)));
    }
    Ok(links)
}

/// Plugin-registered navigation, sorted for a deterministic listing.
///
/// One row per path (`by_path`) rather than one per registration (`all`): a path
/// a plugin serves for both `GET` and `POST` is one page in a listing that has no
/// method column, and showing it twice would read as a duplicate rather than as
/// a form. On a site's own host, only the entries of the plugins the site runs, without those the operator
/// assigned to it, which no site role is shown (`plugin::site_plugins`).
fn plugin_entries(state: &AppState) -> Vec<PluginEntry> {
    let (registry, main) = (state.menu_registry(), MainHasEntries::on(state));
    let mut entries: Vec<PluginEntry> = registry
        .by_path()
        .filter(|menu| entries::named_here(&menu.plugin))
        .map(|menu| {
            let above = menu.parent.as_deref().and_then(|path| registry.get(path));
            let under_another = above.is_some_and(|above| !entries::named_here(&above.plugin));
            PluginEntry {
                menu: [entries::MAIN, entries::ACCOUNT]
                    .into_iter()
                    .find(|name| entries::offered_at(registry, name, main, &menu.path).is_some()),
                path: menu.path.clone(),
                title: menu.title.clone(),
                plugin: menu.plugin.clone(),
                parent: menu.parent.clone().filter(|_| !under_another),
                under_another,
                weight: menu.weight,
            }
        })
        .collect();
    entries.sort_by(|a, b| a.plugin.cmp(&b.plugin).then_with(|| a.path.cmp(&b.path)));
    entries
}

/// Failing to read the menus, as a page.
fn unread(e: &anyhow::Error) -> Response {
    tracing::error!(error = %e, "failed to read the menus");
    render_server_error("Failed to load menus.")
}

/// The person asking, when they may edit the menus here and there is a menu
/// called `name` for them to put links in, and that menu.
///
/// On a site's own host a menu is one the site has: any other name answers as
/// nothing there, whichever site has it. Elsewhere a name no menu has will do
/// when a menu could have it (`menu_edit::takes_links`).
async fn require_menu(
    state: &AppState,
    session: &Session,
    name: &str,
) -> Result<(User, Menu), Response> {
    let user = require_permission(state, session, permission_here()).await?;
    match Menu::find(state.db(), name).await {
        Ok(Some(menu)) => Ok((user, menu)),
        Ok(None) => match menu_edit::takes_links(state.db(), name).await {
            Ok(true) => Ok((user, Menu::named(name, name))),
            Ok(false) => Err(render_not_found()),
            Err(e) => Err(unread(&e)),
        },
        Err(e) => Err(unread(&e)),
    }
}

/// `problems` as the form's errors, in the viewer's admin language.
async fn as_errors(state: &AppState, user: &User, problems: Vec<Problem>) -> Vec<ValidationError> {
    let viewer = super::helpers::user_context_for(state, user).await;
    let text = super::admin_nav::AdminText::for_page(state, &viewer, BASE).await;
    let locale = state.locale().map(|l| &**l);
    problems
        .into_iter()
        .map(|problem| {
            ValidationError::field(problem.field, problem.message.text(locale, &text.lang))
        })
        .collect()
}

/// `errors` in the order the form shows its `fields`, after those of the form as a
/// whole and before those of any other field.
fn in_order(mut errors: Vec<ValidationError>, fields: &[&str]) -> Vec<ValidationError> {
    errors.sort_by_key(|error| match &error.field {
        None => 0,
        Some(at) => fields
            .iter()
            .position(|field| field == at)
            .map_or(usize::MAX, |place| place + 1),
    });
    errors
}

/// A write the form's own check let through and the tool did not run: the
/// errors to show the form again with, or the page to answer with.
// The refusal is the page's own response; boxing it would only be unboxed by
// the handler that returns it.
#[allow(clippy::result_large_err)]
fn unsaved(error: &ToolError, what: &'static str) -> Result<Vec<ValidationError>, Response> {
    match error {
        ToolError::NotFound { .. } => Err(render_not_found()),
        ToolError::Conflict { message, .. } => Ok(vec![ValidationError::form(message.clone())]),
        _ => web_tool::named_errors(error).ok_or_else(|| {
            tracing::error!(error = %error, "{what}");
            web_tool::failure(error, what)
        }),
    }
}

// =============================================================================
// Handlers
// =============================================================================

/// List the site's menus.
///
/// GET /admin/structure/menus
async fn list_menus(
    State(state): State<AppState>,
    session: Session,
    axum::extract::Query(params): axum::extract::Query<HashMap<String, String>>,
) -> Response {
    let user = match require_permission(&state, &session, permission_here()).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };

    let counts: Vec<(String, i64, i64)> = match sqlx::query_as(sqlx::AssertSqlSafe(
        crate::services::site_menu::without_seeded_links(&crate::tenant_scope::scoped_sql(
            concat!(
                "SELECT menu_name, COUNT(*), COUNT(*) FILTER (WHERE plugin = $1) FROM ",
                crate::models::menu_link_store::links!(),
                " menu_link WHERE stage_id = $2 /*TENANT*//*SEEDED*/ \
             GROUP BY menu_name ORDER BY menu_name",
            ),
        )),
    ))
    .bind(CORE_PLUGIN)
    .bind(LIVE_STAGE_ID)
    .fetch_all(state.db())
    .await
    {
        Ok(rows) => rows,
        Err(e) => return unread(&e.into()),
    };
    let counted = |name: &str| {
        counts
            .iter()
            .find(|(menu, ..)| menu == name)
            .map_or((0, 0), |(_, total, editable)| {
                (
                    usize::try_from(*total).unwrap_or(0),
                    usize::try_from(*editable).unwrap_or(0),
                )
            })
    };

    let mut menus: Vec<MenuSummary> = match Menu::list(state.db()).await {
        Ok(menus) => menus
            .into_iter()
            .map(|menu| {
                let (links, editable) = counted(&menu.name);
                MenuSummary {
                    links,
                    editable,
                    deletable: !crate::models::menu::is_standard(&menu.name),
                    name: menu.name,
                    label: menu.label,
                    description: menu.description,
                }
            })
            .collect(),
        Err(e) => return unread(&e),
    };
    // A short list held in memory: filtered, sorted and paged here.
    let query = ListQuery::from_params(&params);
    let sort = query.sort(MENU_SORTS, ("name", false));
    menus.retain(|m| query.matches(&[&m.name, &m.label]));
    menus.sort_by(|a, b| a.name.cmp(&b.name));
    sort_rows(
        &mut menus,
        &sort,
        &[
            ("name", |m: &MenuSummary| m.label.to_lowercase()),
            ("links", |m: &MenuSummary| format!("{:020}", m.links)),
        ],
    );
    let total = i64::try_from(menus.len()).unwrap_or(i64::MAX);
    let menus = page_of(&menus, &query);

    let list = query.view(total, menus.len(), Some(&sort));
    let forms = match super::admin_list::render_forms(
        &state,
        &session,
        &user,
        &list,
        BASE,
        "Filter menus",
        "Menu name contains",
        Vec::new(),
    )
    .await
    {
        Ok(forms) => forms,
        Err(response) => return response,
    };
    let mut context = tera::Context::new();
    forms.insert_into(&mut context);
    context.insert("list", &list);
    context.insert("menus", &menus);
    context.insert("plugin_entries", &plugin_entries(&state));
    context.insert("path", BASE);
    let viewer = crate::routes::helpers::get_user_context(&session, &state).await;
    context.insert(
        "link_fields",
        &(viewer.can(type_admin::permission_here())
            && type_admin::administered_here(&state, MENU_LINK_TYPE).await),
    );

    render_admin_template(&state, &viewer, "admin/menus.html", context).await
}

/// What the form of a menu shows in its fields.
#[derive(Debug, Clone)]
struct MenuValues {
    label: String,
    machine_name: String,
    description: String,
    /// The number of levels as typed; `None` when the form had no such field.
    max_depth: Option<String>,
}

impl MenuValues {
    /// The values of a menu not yet made.
    fn blank() -> Self {
        Self {
            max_depth: Some(Menu::named("", "").max_depth.to_string()),
            label: String::new(),
            machine_name: String::new(),
            description: String::new(),
        }
    }

    fn of(menu: &Menu) -> Self {
        Self {
            label: menu.label.clone(),
            machine_name: menu.name.clone(),
            description: menu.description.clone(),
            max_depth: Some(menu.max_depth.to_string()),
        }
    }

    fn posted(posted: &PostedForm) -> Self {
        let value = |name: &str| posted.get(name).unwrap_or_default().to_string();
        Self {
            label: value("label"),
            machine_name: value("machine_name").trim().to_string(),
            description: value("description"),
            max_depth: posted.get("max_depth").map(str::to_string),
        }
    }

    /// What they ask for, and what is wrong with the number of levels when it is no
    /// number.
    fn fields(&self) -> (MenuFields, Option<Problem>) {
        let levels = self.max_depth.as_deref().map(|typed| typed.trim().parse());
        let fields = MenuFields {
            label: Some(self.label.clone()),
            description: Some(self.description.clone()),
            max_depth: levels.clone().and_then(Result::ok),
        };
        let bad = matches!(levels, Some(Err(_))).then(menu_edit::depth_out_of_range);
        (fields, bad)
    }
}

/// Render the form of a menu: `editing`, or a new one.
async fn render_menu_form(
    state: &AppState,
    session: &Session,
    user: &User,
    editing: Option<&Menu>,
    values: &MenuValues,
    errors: &[ValidationError],
) -> Response {
    let action = match editing {
        Some(menu) => format!("{BASE}/{}/edit", menu.name),
        None => format!("{BASE}/add"),
    };
    let back = match editing {
        Some(menu) => format!("{BASE}/{}", menu.name),
        None => BASE.to_string(),
    };
    let mut machine_name = FormElement::textfield()
        .title("Machine name")
        .description(if editing.is_some() {
            "What links, tiles and exports call this menu. It never changes."
        } else {
            "What links, tiles and exports will call this menu: lowercase letters, numbers and \
             underscores. It cannot be changed later."
        })
        .default_value(values.machine_name.clone())
        .attribute("spellcheck", "false")
        .attribute("autocapitalize", "none")
        .attribute("maxlength", "64")
        .weight(1);
    machine_name = if editing.is_some() {
        machine_name.disabled()
    } else {
        machine_name.required()
    };
    let form = crate::form::Form::new(MENU_FORM_ID)
        .action(&action)
        .element(
            "label",
            FormElement::textfield()
                .title("Label")
                .description("What people call this menu, such as Opening hours.")
                .default_value(values.label.clone())
                .attribute("maxlength", "255")
                .required()
                .weight(0),
        )
        .element("machine_name", machine_name)
        .element(
            "description",
            FormElement::textarea(3)
                .title("Description")
                .description("What the menu is for. Only the people who edit menus see it.")
                .default_value(values.description.clone())
                .weight(2),
        )
        .element(
            "max_depth",
            FormElement::input("number")
                .title("Most levels")
                .description(
                    "How many levels deep links may nest, from 1 to 16. A menu with one level is \
                     a flat list.",
                )
                .default_value(values.max_depth.clone().unwrap_or_default())
                .attribute("min", "1")
                .attribute("max", DEPTH_LIMIT.to_string())
                .attribute("step", "1")
                .weight(3),
        )
        .element(
            "op",
            FormElement::submit(if editing.is_some() {
                "Save changes"
            } else {
                "Create menu"
            })
            .suffix(cancel_link(state, user, &back).await)
            .weight(10),
        );
    let form_html = match admin_form::render(state, session, user, form, errors).await {
        Ok(html) => html,
        Err(response) => return response,
    };
    let mut context = tera::Context::new();
    context.insert("editing", &editing.is_some());
    context.insert("label", &editing.map(|menu| menu.label.as_str()));
    context.insert("form", &form_html);
    context.insert("path", &action);
    render_admin_template(
        state,
        &super::helpers::user_context_for(state, user).await,
        "admin/menu-form.html",
        context,
    )
    .await
}

/// The form that adds a menu.
///
/// GET /admin/structure/menus/add
async fn add_menu_form(State(state): State<AppState>, session: Session) -> Response {
    let user = match require_permission(&state, &session, permission_here()).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    render_menu_form(&state, &session, &user, None, &MenuValues::blank(), &[]).await
}

/// Save the form of a menu: `editing`, or a new one.
async fn save_menu(
    state: &AppState,
    session: &Session,
    user: &User,
    editing: Option<&Menu>,
    posted: &PostedForm,
) -> Response {
    const FIELDS: [&str; 4] = ["label", "machine_name", "description", "max_depth"];
    let mut values = MenuValues::posted(posted);
    if let Some(menu) = editing {
        // The name is shown and never changes, whatever was posted.
        values.machine_name.clone_from(&menu.name);
    }
    let (fields, no_number) = values.fields();
    let problems = match editing {
        Some(_) => Ok(menu_edit::update_menu_problems(&fields)),
        None => menu_edit::create_menu_problems(state.db(), &values.machine_name, &fields).await,
    };
    let errors = match problems {
        Ok(mut problems) => {
            problems.extend(no_number);
            in_order(as_errors(state, user, problems).await, &FIELDS)
        }
        Err(e) => return unread(&e),
    };
    let form_state =
        match admin_form::check(state, session, user, posted, MENU_FORM_ID, errors).await {
            Ok(form_state) => form_state,
            Err(Ok(errors)) => {
                return render_menu_form(state, session, user, editing, &values, &errors).await;
            }
            Err(Err(response)) => return response,
        };
    let mut input = serde_json::json!(fields);
    input["name"] = serde_json::json!(values.machine_name);
    let tool = if editing.is_some() {
        MENU_UPDATE
    } else {
        MENU_CREATE
    };
    match web_tool::run(state, user.id, tool, input).await {
        Ok(_) => {
            admin_form::submitted(state, user, &form_state, posted).await;
            Redirect::to(&format!("{BASE}/{}", values.machine_name)).into_response()
        }
        Err(error) => match unsaved(&error, "Failed to save the menu.") {
            Ok(errors) => render_menu_form(state, session, user, editing, &values, &errors).await,
            Err(response) => response,
        },
    }
}

/// Add a menu.
///
/// POST /admin/structure/menus/add
async fn add_menu_submit(
    State(state): State<AppState>,
    session: Session,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let user = match require_permission(&state, &session, permission_here()).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    save_menu(&state, &session, &user, None, &PostedForm(pairs)).await
}

/// The person asking, when they may edit the menus here, and the menu `name`
/// when there is one.
async fn require_stored_menu(
    state: &AppState,
    session: &Session,
    name: &str,
) -> Result<(User, Menu), Response> {
    let user = require_permission(state, session, permission_here()).await?;
    match Menu::find(state.db(), name).await {
        Ok(Some(menu)) => Ok((user, menu)),
        Ok(None) => Err(render_not_found()),
        Err(e) => Err(unread(&e)),
    }
}

/// The form that changes a menu.
///
/// GET /admin/structure/menus/{menu}/edit
async fn edit_menu_form(
    State(state): State<AppState>,
    session: Session,
    Path(name): Path<String>,
) -> Response {
    let (user, menu) = match require_stored_menu(&state, &session, &name).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    let values = MenuValues::of(&menu);
    render_menu_form(&state, &session, &user, Some(&menu), &values, &[]).await
}

/// Change a menu.
///
/// POST /admin/structure/menus/{menu}/edit
async fn edit_menu_submit(
    State(state): State<AppState>,
    session: Session,
    Path(name): Path<String>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let (user, menu) = match require_stored_menu(&state, &session, &name).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    save_menu(&state, &session, &user, Some(&menu), &PostedForm(pairs)).await
}

/// Ask before deleting a menu, or say why it cannot be deleted.
async fn render_menu_delete(
    state: &AppState,
    session: &Session,
    user: &User,
    name: &str,
    refused: Option<String>,
) -> Response {
    let (menu, refusal) = match menu_edit::delete_menu_refusal(state.db(), name).await {
        Ok(found) => found,
        Err(MenuError::Failed(e)) => return unread(&e),
        Err(_) => return render_not_found(),
    };
    let viewer = super::helpers::user_context_for(state, user).await;
    let refusal = match refusal {
        Some(message) => {
            let text = super::admin_nav::AdminText::for_page(state, &viewer, BASE).await;
            Some(message.text(state.locale().map(|l| &**l), &text.lang))
        }
        None => refused,
    };
    let action = format!("{BASE}/{name}/delete");
    let mut context = tera::Context::new();
    if refusal.is_none() {
        let form = crate::form::Form::new(MENU_DELETE_FORM_ID)
            .action(&action)
            .element(
                "op",
                FormElement::submit("Delete")
                    .attribute("class", "button--danger")
                    .weight(10),
            );
        match admin_form::render(state, session, user, form, &[]).await {
            Ok(html) => context.insert("form", &html),
            Err(response) => return response,
        }
    }
    context.insert("menu", &menu);
    context.insert("refusal", &refusal);
    context.insert("path", &action);
    render_admin_template(state, &viewer, "admin/menu-delete.html", context).await
}

/// Ask before deleting a menu.
///
/// GET /admin/structure/menus/{menu}/delete
async fn delete_menu_form(
    State(state): State<AppState>,
    session: Session,
    Path(name): Path<String>,
) -> Response {
    let (user, _) = match require_stored_menu(&state, &session, &name).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    render_menu_delete(&state, &session, &user, &name, None).await
}

/// Delete a menu that has no link and that no tile shows.
///
/// POST /admin/structure/menus/{menu}/delete
async fn delete_menu(
    State(state): State<AppState>,
    session: Session,
    Path(name): Path<String>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let (user, _) = match require_stored_menu(&state, &session, &name).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    let form_state = match admin_form::check(
        &state,
        &session,
        &user,
        &posted,
        MENU_DELETE_FORM_ID,
        Vec::new(),
    )
    .await
    {
        Ok(form_state) => form_state,
        Err(Ok(errors)) => return admin_form::refused(&errors),
        Err(Err(response)) => return response,
    };
    let input = serde_json::json!({ "name": name });
    match web_tool::run(&state, user.id, MENU_DELETE, input).await {
        Ok(_) => {
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            Redirect::to(BASE).into_response()
        }
        // A link or a tile came after the page asked.
        Err(ToolError::Conflict { message, .. }) => {
            render_menu_delete(&state, &session, &user, &name, Some(message)).await
        }
        Err(ToolError::NotFound { .. }) => render_not_found(),
        Err(error) => {
            tracing::error!(error = %error, "failed to delete a menu");
            web_tool::failure(&error, "Failed to delete the menu.")
        }
    }
}

/// List one menu's links as an indented tree.
///
/// GET /admin/structure/menus/{menu}
async fn show_menu(
    State(state): State<AppState>,
    session: Session,
    Path(menu_name): Path<String>,
    axum::extract::Query(params): axum::extract::Query<HashMap<String, String>>,
) -> Response {
    let (user, menu) = match require_menu(&state, &session, &menu_name).await {
        Ok(found) => found,
        Err(response) => return response,
    };

    let led = match MenuLink::find_led_by_menu(state.db(), &menu_name, LIVE_STAGE_ID).await {
        Ok(led) => led,
        Err(e) => {
            tracing::error!(error = %e, menu = %menu_name, "failed to load menu links");
            return render_server_error("Failed to load menu links.");
        }
    };
    let targets: HashMap<Uuid, Uuid> = led
        .iter()
        .filter_map(|(link, target)| Some((link.id, (*target)?)))
        .collect();
    let links: Vec<MenuLink> = led.into_iter().map(|(link, _)| link).collect();

    // The links keep their tree order (depth first, by weight): filtered,
    // never sorted.
    let query = ListQuery::from_params(&params);
    let rows: Vec<TreeRow> = build_tree(&links)
        .into_iter()
        .filter(|r| query.matches(&[&r.title, &r.path]))
        .collect();
    let total = i64::try_from(rows.len()).unwrap_or(i64::MAX);
    let mut rows = page_of(&rows, &query);
    let viewer = crate::routes::helpers::get_user_context(&session, &state).await;
    // The pages of the rows shown, and no others.
    let pages: Vec<Uuid> = rows
        .iter()
        .filter_map(|row| targets.get(&row.id).copied())
        .collect();
    match menu_edit::pages_shown(&state, &viewer, &pages).await {
        Ok(shown) => {
            for row in &mut rows {
                let target = targets.get(&row.id);
                row.page = target
                    .and_then(|page| shown.get(page))
                    .map(|page| page.title.clone());
                row.unseen &= row.page.is_none();
            }
        }
        Err(e) => return unread(&e),
    }

    let list = query.view(total, rows.len(), None);
    let action = format!("/admin/structure/menus/{menu_name}");
    let forms = match super::admin_list::render_forms(
        &state,
        &session,
        &user,
        &list,
        &action,
        "Filter links",
        "Title or path contains",
        Vec::new(),
    )
    .await
    {
        Ok(forms) => forms,
        Err(response) => return response,
    };
    let mut context = tera::Context::new();
    forms.insert_into(&mut context);
    context.insert("list", &list);
    context.insert("menu", &menu);
    context.insert("rows", &rows);
    context.insert("path", &action);
    // Who may change the links may translate them, those of plugins too.
    context.insert("translates", &super::translation_home::offered(&state));
    let overrides = entries::overrides_in(&menu.settings);
    let (registry, main) = (state.menu_registry(), MainHasEntries::on(&state));
    let listed = entries::entries_of(registry, &menu.name, main, &overrides);
    let text = super::admin_nav::AdminText::for_page(&state, &viewer, BASE).await;
    let unlisted = unlisted(&text);
    context.insert("entries", &entry_rows(&menu.name, &listed, &unlisted));
    let unused: Vec<UnusedRow<'_>> = entries::unused(registry, &menu.name, main, &overrides)
        .into_iter()
        .map(|(path, says)| UnusedRow {
            path,
            href: override_address(&menu.name, path),
            hides: says.shown == Some(false),
            says,
        })
        .collect();
    context.insert("unused", &unused);
    context.insert(
        "links_instead",
        &(menu.name == entries::MAIN && !links.is_empty()),
    );

    render_admin_template(&state, &viewer, "admin/menu-links.html", context).await
}

// ---------------------------------------------------------------------------
// Entries of plugins
// ---------------------------------------------------------------------------

/// One entry a plugin put in the menu, on the menu's page. What the site changed stands
/// beside what the plugin says.
#[derive(Debug, Serialize)]
struct EntryRow<'a> {
    path: &'a str,
    title: &'a str,
    /// The plugin's title, when the site gave it another.
    plugin_title: Option<&'a str>,
    /// The title of the entry it is under, `None` at the top level.
    parent: Option<String>,
    /// Where the plugin has it, when the site moved it: `""` for the top level.
    plugin_parent: Option<String>,
    weight: i32,
    /// The plugin's weight, when the site gave it another.
    plugin_weight: Option<i32>,
    /// `yes`, `no`, or `above` when an entry above it is not drawn.
    shown: &'static str,
    plugin: &'a str,
    depth: usize,
    /// Where it is changed.
    href: String,
}

/// An override of an entry the menu does not have here.
#[derive(Debug, Serialize)]
struct UnusedRow<'a> {
    path: &'a str,
    says: &'a EntryOverride,
    hides: bool,
    href: String,
}

/// Where the form is that changes the entry at `path` of `menu`. The path is in the query,
/// since it has slashes of its own.
fn override_address(menu: &str, path: &str) -> String {
    format!("{BASE}/{menu}/override?path={}", urlencoding::encode(path))
}

/// What the screens call an entry above another that is none of theirs, as one of a plugin
/// the operator gave the site is.
fn unlisted(text: &super::admin_nav::AdminText) -> String {
    text.plain("Another entry", &[])
}

/// The title the entry at `path` has on the screens, or `unlisted` for one they do not list:
/// its path is not to be named.
fn entry_title<'a>(entries: &'a [Entry<'_>], path: &str, unlisted: &'a str) -> &'a str {
    entries::listed(entries, path).map_or(unlisted, |entry| entry.title.as_str())
}

/// The path of the entry the plugin of `entry` has it under, or `None` at the top of the menu.
fn plugins_place<'a>(menu: &str, entry: &'a Entry<'_>) -> Option<&'a str> {
    entry
        .plugin_says
        .parent
        .as_deref()
        .filter(|parent| !entries::is_top(menu, parent))
}

fn entry_rows<'a>(menu: &str, entries: &'a [Entry<'_>], unlisted: &'a str) -> Vec<EntryRow<'a>> {
    let title = |path: &str| entry_title(entries, path, unlisted);
    entries
        .iter()
        .map(|entry| {
            let plugin_says = entry.plugin_says;
            let place = plugins_place(menu, entry);
            let parent = entry.parent.as_deref();
            // Of a move between two entries of one title, the paths say which is which.
            let alike = parent != place && parent.map(title) == place.map(title);
            let title = |path: &str| match entries::listed(entries, path) {
                Some(above) if alike => format!("{} ({path})", above.title),
                _ => title(path).to_string(),
            };
            EntryRow {
                path: &plugin_says.path,
                title: &entry.title,
                plugin_title: Some(plugin_says.title.as_str())
                    .filter(|title| *title != entry.title),
                parent: parent.map(title),
                plugin_parent: (parent != place).then(|| place.map(title).unwrap_or_default()),
                weight: entry.weight,
                plugin_weight: Some(plugin_says.weight).filter(|weight| *weight != entry.weight),
                shown: match entry.shown {
                    Shown::Yes => "yes",
                    Shown::No => "no",
                    Shown::HiddenAbove => "above",
                },
                plugin: &plugin_says.plugin,
                depth: entry.depth,
                href: override_address(menu, &plugin_says.path),
            }
        })
        .collect()
}

/// What the form of an entry shows in its fields: what the site says, or what was typed.
#[derive(Debug, Clone, Default)]
struct OverrideValues {
    title: String,
    /// A path, [`AT_THE_TOP`], or empty for the plugin's place.
    parent: String,
    weight: String,
    hidden: bool,
}

/// What the select posts for the top level of the menu. No path of an entry is like it.
const AT_THE_TOP: &str = "top";

/// What the choice of whether the entry is shown posts to hide it.
const HIDE: &str = "no";

/// The button that takes the override away.
const RESET: &str = "reset";

impl OverrideValues {
    fn of(says: &EntryOverride) -> Self {
        Self {
            title: says.title.clone().unwrap_or_default(),
            parent: match says.parent.as_deref() {
                None => String::new(),
                Some("") => AT_THE_TOP.to_string(),
                Some(parent) => parent.to_string(),
            },
            weight: says
                .weight
                .map(|weight| weight.to_string())
                .unwrap_or_default(),
            hidden: says.shown == Some(false),
        }
    }

    fn posted(posted: &PostedForm) -> Self {
        let value = |name: &str| posted.get(name).unwrap_or_default().to_string();
        Self {
            title: value("title"),
            parent: value("parent"),
            weight: value("weight"),
            hidden: posted.get("shown") == Some(HIDE),
        }
    }

    /// What they say, and what is wrong with the weight when it is no number.
    fn says(&self) -> (EntryOverride, Option<Problem>) {
        let weight = self.weight.trim();
        let weight = (!weight.is_empty()).then(|| weight.parse::<i32>());
        let says = EntryOverride {
            title: Some(self.title.trim().to_string()).filter(|title| !title.is_empty()),
            weight: weight.clone().and_then(Result::ok),
            parent: match self.parent.trim() {
                "" => None,
                AT_THE_TOP => Some(String::new()),
                parent => Some(parent.to_string()),
            },
            shown: self.hidden.then_some(false),
        };
        let no_number = matches!(weight, Some(Err(_))).then(|| Problem {
            field: "weight",
            message: UiMessage::new("Weight must be a whole number."),
        });
        (says, no_number)
    }
}

/// The controls of the entry `editing` of `menu`: a field left blank is as the plugin says.
fn override_fields(
    text: &super::admin_nav::AdminText,
    menu: &Menu,
    entries: &[Entry<'_>],
    editing: &Entry<'_>,
    values: &OverrideValues,
    settings: String,
) -> [(&'static str, FormElement); 4] {
    let says = |what: &str| text.plain("As the plugin says ({value})", &[("value", what)]);
    let top = text.plain("Top level", &[]);
    let unlisted = unlisted(text);
    let place = plugins_place(&menu.name, editing)
        .map_or(top.as_str(), |path| entry_title(entries, path, &unlisted));
    let mut parents = vec![
        (String::new(), says(place)),
        (AT_THE_TOP.to_string(), top.clone()),
    ];
    // Not the entry itself, nor what is under it, which follows it.
    let mut inside = None;
    for entry in entries {
        if inside.is_some_and(|depth| entry.depth > depth) {
            continue;
        }
        inside = (entry.plugin_says.path == editing.plugin_says.path).then_some(entry.depth);
        if inside.is_none() && entries::takes_entries(&entry.plugin_says.path) {
            parents.push((
                entry.plugin_says.path.clone(),
                format!("{}{}", "— ".repeat(entry.depth), entry.title),
            ));
        }
    }
    // What is stored stays stored, though it counts for nothing now.
    if let Some(stored) = editing.says.parent.as_deref()
        && !stored.is_empty()
        && !parents.iter().any(|(path, _)| path == stored)
    {
        parents.push((
            stored.to_string(),
            text.plain("{path} (not used now)", &[("path", stored)]),
        ));
    }
    // What was posted stays chosen, so that a save of the form as it stands is refused again
    // and does not store the plugin's place.
    if !parents.iter().any(|(path, _)| *path == values.parent) {
        parents.push((
            values.parent.clone(),
            text.plain("{path} (not possible)", &[("path", &values.parent)]),
        ));
    }
    let weight = editing.plugin_says.weight.to_string();
    [
        (
            "title",
            FormElement::textfield()
                .title("Title")
                .description(text.plain(
                    "Blank is what the plugin says: {title}. A title typed here is the same in \
                     every language.",
                    &[("title", &editing.plugin_says.title)],
                ))
                .default_value(values.title.clone())
                .attribute("maxlength", entries::TITLE_MAX.to_string())
                .weight(0),
        ),
        (
            "parent",
            FormElement::select(parents)
                .data_options()
                .placeholder("")
                .title("Under")
                .description(
                    "The entry of this menu it is under. Itself and what is under it are not \
                     offered. People who may not open that entry do not see this one in the menu.",
                )
                .default_value(values.parent.clone())
                .suffix(settings)
                .weight(1),
        ),
        (
            "weight",
            FormElement::input("number")
                .title("Weight")
                .description(text.plain(
                    "Its place among the entries beside it: a lower weight comes first. Blank is \
                     what the plugin says: {weight}.",
                    &[("weight", &weight)],
                ))
                .default_value(values.weight.clone())
                .attribute("step", "1")
                .weight(2),
        ),
        (
            "shown",
            FormElement::select(vec![
                (String::new(), says(&text.plain("Shown", &[]))),
                (HIDE.to_string(), text.plain("Hidden", &[])),
            ])
            .data_options()
            .placeholder("")
            .title("Show in the menu")
            .description(
                "Hidden, what is under it is not shown either. The page it leads to stays as it \
                 is, and so does who may open it.",
            )
            .default_value(if values.hidden { HIDE } else { "" })
            .weight(3),
        ),
    ]
}

/// The form of the entry at `path` of `menu`. For an entry the menu does not have here, what
/// is stored of it and the button that takes it away.
async fn render_override_form(
    state: &AppState,
    session: &Session,
    user: &User,
    menu: &Menu,
    path: &str,
    values: Option<&OverrideValues>,
    errors: &[ValidationError],
) -> Response {
    let viewer = super::helpers::user_context_for(state, user).await;
    let text = super::admin_nav::AdminText::for_page(state, &viewer, BASE).await;
    let overrides = entries::overrides_in(&menu.settings);
    let (registry, main) = (state.menu_registry(), MainHasEntries::on(state));
    let listed = entries::entries_of(registry, &menu.name, main, &overrides);
    let editing = listed.iter().find(|entry| entry.plugin_says.path == path);
    let stored = overrides.get(path);
    if editing.is_none() && stored.is_none() {
        return render_not_found();
    }
    let action = override_address(&menu.name, path);
    let cancel = cancel_link(state, user, &format!("{BASE}/{}", menu.name)).await;
    let mut form = crate::form::Form::new(OVERRIDE_FORM_ID).action(&action);
    if let Some(editing) = editing {
        let values = values
            .cloned()
            .unwrap_or_else(|| OverrideValues::of(&editing.says));
        let settings = settings_link(state, user, menu).await;
        for (name, field) in override_fields(&text, menu, &listed, editing, &values, settings) {
            form = form.element(name, field);
        }
        let reset = stored.map_or_else(String::new, |_| {
            format!(
                r#"<button type="submit" name="{RESET}" value="1" formnovalidate class="button button--secondary">{}</button>"#,
                text.html("Use what the plugin says", &[])
            )
        });
        form = form.element(
            "op",
            FormElement::submit("Save")
                .suffix(format!("{reset}{cancel}"))
                .weight(10),
        );
    } else {
        form = form.element(
            RESET,
            FormElement::submit("Remove")
                .attribute("class", "button--danger")
                .suffix(cancel)
                .weight(10),
        );
    }
    let form_html = match admin_form::render_in(state, session, &viewer, &text, form, errors).await
    {
        Ok(html) => html,
        Err(response) => return response,
    };
    let mut context = tera::Context::new();
    context.insert("menu", menu);
    context.insert("entry", path);
    context.insert("title", &editing.map(|entry| entry.title.as_str()));
    context.insert(
        "plugin",
        &editing.map(|entry| entry.plugin_says.plugin.as_str()),
    );
    context.insert("says", &stored);
    context.insert(
        "hides",
        &stored.is_some_and(|says| says.shown == Some(false)),
    );
    context.insert("form", &form_html);
    context.insert("path", &format!("{BASE}/{}/override", menu.name));
    render_admin_template(state, &viewer, "admin/menu-override.html", context).await
}

/// The form that says how an entry of a plugin looks.
///
/// GET /admin/structure/menus/{menu}/override?path=
async fn override_form(
    State(state): State<AppState>,
    session: Session,
    Path(name): Path<String>,
    axum::extract::Query(params): axum::extract::Query<HashMap<String, String>>,
) -> Response {
    let (user, menu) = match require_stored_menu(&state, &session, &name).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    let path = params.get("path").map(String::as_str).unwrap_or_default();
    render_override_form(&state, &session, &user, &menu, path, None, &[]).await
}

/// Say how an entry of a plugin looks, or take back what was said.
///
/// POST /admin/structure/menus/{menu}/override?path=
async fn override_submit(
    State(state): State<AppState>,
    session: Session,
    Path(name): Path<String>,
    axum::extract::Query(params): axum::extract::Query<HashMap<String, String>>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    const FIELDS: [&str; 4] = ["title", "parent", "weight", "shown"];
    let (user, menu) = match require_stored_menu(&state, &session, &name).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    let path = params.get("path").map(String::as_str).unwrap_or_default();
    let posted = PostedForm(pairs);
    let values = OverrideValues::posted(&posted);
    let (says, no_number) = if posted.get(RESET).is_some() {
        (EntryOverride::default(), None)
    } else {
        values.says()
    };
    let mut problems = match menu_edit::override_problems(&state, &menu, path, &says) {
        Ok(problems) => problems,
        Err(MenuError::Invalid(problems)) => problems,
        Err(_) => return render_not_found(),
    };
    problems.extend(no_number);
    let again = async |errors: &[ValidationError]| {
        render_override_form(&state, &session, &user, &menu, path, Some(&values), errors).await
    };
    let errors = in_order(as_errors(&state, &user, problems).await, &FIELDS);
    let form_state =
        match admin_form::check(&state, &session, &user, &posted, OVERRIDE_FORM_ID, errors).await {
            Ok(form_state) => form_state,
            Err(Ok(errors)) => return again(&errors).await,
            Err(Err(response)) => return response,
        };
    let mut input = serde_json::json!(says);
    input["menu_name"] = serde_json::json!(name);
    input["path"] = serde_json::json!(path);
    match web_tool::run(&state, user.id, MENU_OVERRIDE_SET, input).await {
        Ok(_) => {
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            Redirect::to(&format!("{BASE}/{name}")).into_response()
        }
        // Another change came after the check.
        Err(error) => match unsaved(&error, "Failed to save the entry.") {
            Ok(errors) => again(&errors).await,
            Err(response) => response,
        },
    }
}

/// The Cancel link beside a form's button, back to `href`, in the viewer's
/// admin language.
async fn cancel_link(state: &AppState, user: &User, href: &str) -> String {
    let viewer = super::helpers::user_context_for(state, user).await;
    let text = super::admin_nav::AdminText::for_page(state, &viewer, href).await;
    format!(
        r#"<a href="{}" class="button button--secondary">{}</a>"#,
        tera::escape_html(href),
        text.html("Cancel", &[])
    )
}

/// The words and links beside the controls of a link's form, as HTML or as text that is
/// site data and so not translated where it is drawn.
struct FormLinks {
    /// "Save", for the button Enter presses.
    save: String,
    /// The label and the hint of the search box, and its button.
    find: String,
    find_help: String,
    find_button: String,
    /// What a search found, in words.
    found: Option<String>,
    /// Back to the menu, beside the button.
    cancel: String,
    /// To the menu's own form, where its levels are set, beside the parent.
    settings: String,
}

/// How many levels `menu` has and the way to its form, which sets them.
async fn settings_link(state: &AppState, user: &User, menu: &Menu) -> String {
    let viewer = super::helpers::user_context_for(state, user).await;
    let text = super::admin_nav::AdminText::for_page(state, &viewer, BASE).await;
    let levels = menu.max_depth.to_string();
    format!(
        r#"<p class="form-item__description">{} <a href="{BASE}/{}/edit">{}</a></p>"#,
        text.html(
            "Most levels in this menu: {levels}.",
            &[("levels", &levels)]
        ),
        tera::escape_html(&menu.name),
        text.html("Menu settings", &[])
    )
}

/// A group of the controls of one choice of where the link leads. A script shows only
/// the group of the choice made; without one both are shown, and the choice decides.
fn shown_for(choice: &str, weight: i32) -> FormElement {
    FormElement::container()
        .attribute("data-visible-when-field", "leads")
        .attribute("data-visible-when-equals", choice.to_string())
        .weight(weight)
}

/// The controls that choose a page: a box that suggests while its editor types, and
/// for a page without scripts a button that searches and the pages it found.
fn page_picker(
    action: &str,
    values: &LinkValues,
    found: Option<&Found>,
    search_url: String,
    links: &FormLinks,
) -> FormElement {
    let mut group = shown_for(TO_PAGE, -95)
        .child(
            "page",
            FormElement::widget("record_reference")
                .title(links.find.clone())
                .description(links.find_help.clone())
                .attribute("data-autocomplete-url", search_url)
                .attribute("data-search-name", SEARCH_BOX)
                .attribute("data-listed", "found")
                .attribute("data-display", values.search.clone())
                .default_value(values.page.clone())
                .weight(0),
        )
        .child(
            FIND_PAGES,
            // Back at the button, whose pages follow it.
            FormElement::markup(format!(
                r#"<button type="submit" id="{FIND_PAGES}" name="{FIND_PAGES}" value="1" class="button button--secondary" formaction="{}#{FIND_PAGES}">{}</button>"#,
                tera::escape_html(action),
                links.find_button
            ))
            .weight(1),
        );
    if let Some(words) = &links.found {
        group = group.child(
            "found_words",
            FormElement::markup(format!(r#"<p class="form-item__description">{words}</p>"#))
                .weight(2),
        );
    }
    if let Some(found) = found.filter(|found| !found.pages.is_empty()) {
        let options = found
            .pages
            .iter()
            .map(|page| {
                (
                    page.id.to_string(),
                    format!("{} ({})", page.title, page.detail),
                )
            })
            .collect();
        group = group.child(
            "found",
            FormElement::radio(options)
                .data_options()
                .title("Pages found")
                .weight(3),
        );
    }
    group
}

/// The controls every link's form has, filled with `values`; those of the fields the
/// site added come between them and the button. `parents` are the links the
/// parent select offers, already without the edited link's own subtree.
fn link_form(
    action: &str,
    editing: bool,
    parents: Vec<(String, String)>,
    values: &LinkValues,
    found: Option<&Found>,
    search_url: String,
    links: FormLinks,
) -> crate::form::Form {
    // The empty choice is the top level. The select draws its own empty
    // choice too, since the field is optional; both post the same value.
    let mut options = vec![(String::new(), "<Top level>".to_string())];
    options.extend(parents);
    let mut form = crate::form::Form::new(LINK_FORM_ID).action(action).element(
        "save",
        FormElement::markup(format!(
            r#"<span class="visually-hidden" aria-hidden="true"><button type="submit" name="op" tabindex="-1">{}</button></span>"#,
            links.save
        ))
        .weight(-200),
    );
    if !values.revision.is_empty() {
        form = form.element(
            "revision",
            FormElement::hidden().default_value(values.revision.clone()),
        );
    }
    if !values.path_shown.is_empty() {
        form = form.element(
            PATH_SHOWN,
            FormElement::hidden().default_value(values.path_shown.clone()),
        );
    }
    form.element(
        "title",
        FormElement::textfield()
            .title("Title")
            .description("The text the link shows.")
            .default_value(values.title.clone())
            .required()
            .weight(-100),
    )
    .element(
        "leads",
        FormElement::radio(vec![
            (TO_PAGE.to_string(), "A page of this site".to_string()),
            (TO_PATH.to_string(), "A path or web address".to_string()),
        ])
        .title("Where this link leads")
        .description("A link to a page follows the page when its address changes.")
        .default_value(if values.leads_to_page {
            TO_PAGE
        } else {
            TO_PATH
        })
        .weight(-96),
    )
    .element(
        "leads_page",
        page_picker(action, values, found, search_url, &links),
    )
    .element(
        "leads_path",
        shown_for(TO_PATH, -90).child(
            "path",
            FormElement::textfield()
                .title("Path")
                .description(
                    "A path of this site beginning with /, such as /about, or a whole address \
                     beginning with https://, http://, mailto: or tel:. A path that does not \
                     resolve is saved and returns 404 when followed, so check it.",
                )
                .default_value(values.path.clone())
                .attribute("spellcheck", "false")
                .attribute("autocapitalize", "none"),
        ),
    )
    .element(
        "parent_id",
        FormElement::select(options)
            .title("Parent link")
            .description(
                "The link this one nests under. A link cannot be placed below itself, so \
                     its own descendants are not offered. People who may not open that link do \
                     not see this one in the menu.",
            )
            .default_value(values.parent_id.clone())
            .suffix(links.settings)
            .weight(-80),
    )
    .element(
        "weight",
        FormElement::input("number")
            .title("Weight")
            .description("Lower sorts first among siblings. Ties break on title.")
            .default_value(values.weight.clone())
            .attribute("step", "1")
            .weight(-70),
    )
    .element(
        "hidden",
        FormElement::checkbox()
            .title("Hidden")
            .description("A hidden link is not shown, and neither are the links under it.")
            .default_value(values.hidden)
            .weight(-60),
    )
    .element(
        "op",
        FormElement::submit(if editing {
            "Save changes"
        } else {
            "Create link"
        })
        .suffix(links.cancel)
        .weight(SUBMIT_WEIGHT),
    )
}

/// Render the form of `item`, a link, or of a new one, filled with `values`, and with
/// what was `posted` when it is shown again.
#[allow(clippy::too_many_arguments)] // One form, and what it is shown with.
async fn render_form(
    state: &AppState,
    session: &Session,
    user: &User,
    menu: &Menu,
    item: Option<&Item>,
    values: &LinkValues,
    found: Option<&Found>,
    posted: Option<&PostedForm>,
    errors: &[ValidationError],
) -> Response {
    let link_id = item.map(|item| item.id);
    let menu_name = menu.name.as_str();
    let stage = item.map_or(LIVE_STAGE_ID, |item| item.stage_id);
    let links = match links_to_hang_under(state, menu_name, stage).await {
        Ok(links) => links,
        Err(e) => {
            tracing::error!(error = %e, menu = %menu_name, "failed to load menu links");
            return render_server_error("Failed to load menu links.");
        }
    };

    let action = match link_id {
        Some(id) => format!("/admin/structure/menus/{menu_name}/{id}/edit"),
        None => format!("/admin/structure/menus/{menu_name}/add"),
    };
    let mut parents: Vec<(String, String)> = parent_options(&links, link_id)
        .into_iter()
        .map(|p| (p.id.to_string(), p.label))
        .collect();
    let mut values = values.clone();
    let above = item.and_then(menu_edit::link_above);
    if let Some(above) = above.map(|id| id.to_string()) {
        if parents.iter().any(|(id, _)| *id == above) {
            if values.parent_id == STAYS_UNDER {
                values.parent_id = above;
            }
        } else {
            if values.parent_id == above {
                values.parent_id = STAYS_UNDER.to_string();
            }
            parents.insert(0, (STAYS_UNDER.to_string(), STAYS_UNDER_LABEL.to_string()));
        }
    }
    let values = &values;
    let viewer = super::helpers::user_context_for(state, user).await;
    let links = {
        let text = super::admin_nav::AdminText::for_page(state, &viewer, BASE).await;
        let hidden_page = item
            .and_then(menu_edit::page_followed)
            .filter(|page| values.page == page.to_string() && values.search.is_empty());
        let find_help = match (hidden_page, item) {
            (Some(_), Some(item)) => match drawn_path(state, item.id).await {
                Ok(address) => text.plain(
                    "The link leads to a page you may not see, at {address}. Type the \
                     beginning of another page's title to change that.",
                    &[("address", &address)],
                ),
                Err(e) => return unread(&e),
            },
            _ => text.plain("Type the beginning of the page's title.", &[]),
        };
        let typed = values.search.as_str();
        let count = found.map_or(0, |found| found.pages.len()).to_string();
        let found = found.map(|_| {
            // The same words whatever was left out: others would tell of pages the
            // viewer may not see.
            text.html(
                "Pages found for “{typed}”: {count}. Type more of the title if the page you \
                 want is not here.",
                &[("typed", typed), ("count", &count)],
            )
        });
        FormLinks {
            save: text.html("Save", &[]),
            find: text.plain("Page", &[]),
            find_help,
            find_button: text.html("Find pages", &[]),
            found,
            cancel: cancel_link(state, user, &format!("{BASE}/{menu_name}")).await,
            settings: settings_link(state, user, menu).await,
        }
    };
    let search_url = format!("{BASE}/{menu_name}/pages?type=");
    let editing = link_id.is_some();
    let mut form = link_form(&action, editing, parents, values, found, search_url, links);
    let mut media = FormMedia::default();
    if let Some(added) = state.content_types().get(MENU_LINK_TYPE).map(added_fields) {
        let fields = item_form::field_builder(
            state,
            session,
            &viewer,
            &added,
            item,
            posted,
            None,
            Some(action.as_str()),
        );
        match fields.await {
            Ok((builder, listed)) => {
                media = listed;
                let mut more =
                    crate::form::Form::new(LINK_FORM_ID).elements(builder.field_inputs(item));
                if let Some(posted) = posted {
                    item_form::redisplay(&mut more, posted);
                }
                form = form.elements(more.elements);
            }
            Err(e) => return unread(&e),
        }
    }
    let form_html = match admin_form::render_for_item(
        state,
        session,
        &viewer,
        form,
        MENU_LINK_TYPE,
        link_id,
        &media,
        errors,
    )
    .await
    {
        Ok(html) => html,
        Err(response) => return response,
    };

    let mut context = tera::Context::new();
    context.insert("menu", &menu);
    context.insert("editing", &link_id.is_some());
    context.insert("form", &form_html);
    context.insert("path", &action);
    if let Some(item) = item
        && let Some(translations) = super::translation_home::link(state, &viewer, item).await
    {
        let tabs = serde_json::json!([
            { "title": "Edit", "path": &action, "active": true },
            { "title": "Translate", "path": translations, "active": false, "of": &item.title },
        ]);
        context.insert("local_tasks", &tabs);
    }

    render_admin_template(state, &viewer, "admin/menu-link-form.html", context).await
}

/// Add-link form.
///
/// GET /admin/structure/menus/{menu}/add
async fn add_link_form(
    State(state): State<AppState>,
    session: Session,
    Path(menu_name): Path<String>,
) -> Response {
    let (user, menu) = match require_menu(&state, &session, &menu_name).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    render_form(
        &state,
        &session,
        &user,
        &menu,
        None,
        &LinkValues::blank(),
        None,
        None,
        &[],
    )
    .await
}

/// The address the link `id` is drawn with.
async fn drawn_path(state: &AppState, id: Uuid) -> anyhow::Result<String> {
    Ok(MenuLink::find_by_id(state.db(), id)
        .await?
        .map(|link| link.path)
        .unwrap_or_default())
}

/// The title of the page `id` when `viewer` may see it.
async fn title_shown(
    state: &AppState,
    viewer: &UserContext,
    id: Option<Uuid>,
) -> anyhow::Result<Option<String>> {
    let Some(id) = id else { return Ok(None) };
    let shown = menu_edit::pages_shown(state, viewer, &[id]).await?;
    Ok(shown.get(&id).map(|page| page.title.clone()))
}

/// The pages whose titles begin with `q`, for the box of a link's form.
///
/// GET /admin/structure/menus/{menu}/pages
async fn suggest_pages(
    State(state): State<AppState>,
    session: Session,
    Path(menu_name): Path<String>,
    axum::extract::Query(params): axum::extract::Query<HashMap<String, String>>,
) -> Response {
    let (user, _) = match require_menu(&state, &session, &menu_name).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    let viewer = super::helpers::user_context_for(&state, &user).await;
    let typed = params.get("q").map(String::as_str).unwrap_or_default();
    match menu_edit::find_pages(&state, &viewer, typed).await {
        Ok(pages) => axum::Json(pages).into_response(),
        Err(e) => {
            tracing::error!(error = %e, "failed to find pages");
            axum::http::StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

/// `errors`, those about the page shown at the box a page is searched for in: the page
/// itself is in a field nobody sees.
fn at_the_box(mut errors: Vec<ValidationError>) -> Vec<ValidationError> {
    for error in &mut errors {
        if error.field.as_deref() == Some("page") {
            error.field = Some(SEARCH_BOX.to_string());
        }
    }
    errors
}

/// What `posted` changes of the fields the site added to its links, by name: null for
/// a value taken away. Only the fields the form showed are read, so one its editor may
/// not see or change is never among them.
fn added_values(
    state: &AppState,
    viewer: &UserContext,
    item: Option<&Item>,
    form_state: &FormState,
    posted: &PostedForm,
) -> Result<serde_json::Map<String, Value>, Vec<ValidationError>> {
    let Some(added) = state.content_types().get(MENU_LINK_TYPE).map(added_fields) else {
        return Ok(serde_json::Map::new());
    };
    let stored = item.and_then(|item| item.fields.as_object());
    let shown = &form_state.rendered_fields;
    let built = build_item_fields_with_kinds(
        stored,
        &added,
        shown,
        posted,
        &permitted_text_formats(viewer),
        state.field_kinds(),
    )?;
    let errors = item_form::page_builder_errors(
        state.page_builder_components(),
        &added,
        &built,
        item.map(|item| &item.fields),
    );
    if !errors.is_empty() {
        return Err(errors);
    }
    let names = added.fields.into_iter().map(|field| field.field_name);
    Ok(names
        .filter(|name| built.get(name) != stored.and_then(|stored| stored.get(name)))
        .map(|name| {
            let value = built.get(&name).cloned().unwrap_or(Value::Null);
            (name, value)
        })
        .collect())
}

/// Save the form of a link in `menu`: `editing`, with the item it is, or a new one.
async fn save_link(
    state: &AppState,
    session: &Session,
    user: &User,
    menu: &Menu,
    editing: Option<(&MenuLink, &Item)>,
    posted: &PostedForm,
) -> Response {
    const FIELDS: [&str; 6] = ["title", SEARCH_BOX, "path", "parent_id", "weight", "hidden"];
    let mut values = LinkValues::posted(posted);
    let viewer = super::helpers::user_context_for(state, user).await;
    let chosen = values.page.parse::<Uuid>().ok();
    let shown = match title_shown(state, &viewer, chosen).await {
        Ok(shown) => shown.unwrap_or_default(),
        Err(e) => return unread(&e),
    };
    // Only a script puts the title of a chosen page in the box, so without one other
    // words there are a search, asked for by the button or not.
    let picked = posted.get("found").is_some_and(|id| !id.trim().is_empty());
    let asked = posted.contains(FIND_PAGES);
    let typed_anew = values.leads_to_page && !picked && values.search != shown.trim();
    let mut found = None;
    if asked || (typed_anew && !values.search.is_empty()) {
        values.leads_to_page = true;
        values.page = String::new();
        found = match menu_edit::find_pages(state, &viewer, &values.search).await {
            Ok(pages) => Some(Found { pages }),
            Err(e) => return unread(&e),
        };
    } else if picked {
        values.search = shown;
    } else if typed_anew {
        // An emptied box takes the page away.
        values.page = String::new();
    }
    let (values, found) = (values, found);
    let again = async |errors: &[ValidationError]| {
        render_form(
            state,
            session,
            user,
            menu,
            editing.map(|(_, item)| item),
            &values,
            found.as_ref(),
            Some(posted),
            errors,
        )
        .await
    };
    if asked {
        // A search stores nothing, so what is typed elsewhere is not judged yet.
        let checked = admin_form::check(state, session, user, posted, LINK_FORM_ID, Vec::new());
        return match checked.await {
            Err(Err(response)) => response,
            Ok(_) | Err(Ok(_)) if values.search.is_empty() => {
                let text = super::admin_nav::AdminText::for_page(state, &viewer, BASE).await;
                let words = text.plain("Type the beginning of the page's title first.", &[]);
                again(&[ValidationError::field(SEARCH_BOX, words)]).await
            }
            Ok(_) | Err(Ok(_)) => again(&[]).await,
        };
    }
    let item = editing.map(|(_, item)| item);
    // Media for one of the fields the site added: nothing is stored or judged yet.
    if let Some(added) = state.content_types().get(MENU_LINK_TYPE).map(added_fields) {
        match item_media::searches(state, session, &viewer, &added, item, posted).await {
            Ok(false) => {}
            Ok(true) => return again(&[]).await,
            Err(_) => return render_error("Invalid or expired form token. Please try again."),
        }
    }
    let mut errors = Vec::new();
    let stored_weight = editing.map_or(0, |(link, _)| link.weight);
    let weight = match parse_weight(&values.weight, stored_weight) {
        Ok(weight) => Some(weight),
        Err(e) => {
            errors.push(ValidationError::field("weight", e));
            None
        }
    };
    // The path the form showed is no new one, whatever address the page has by now.
    // Another is stored as it is written, when the form asks which of the two it is.
    let new_path = !values.leads_to_page
        && (editing.is_none()
            || values.path_shown.is_empty()
            || values.path.trim() != values.path_shown);
    let mut fields = LinkFields {
        title: Some(values.title.clone()),
        path: new_path.then(|| values.path.clone()),
        as_written: (new_path && posted.get("leads") == Some(TO_PATH)).then_some(true),
        page: values.leads_to_page.then(|| values.page.clone()),
        parent_id: (values.parent_id != STAYS_UNDER).then(|| values.parent_id.clone()),
        weight,
        hidden: Some(values.hidden),
        fields: None,
    };
    match menu_edit::link_problems(state, &viewer, &menu.name, editing, &fields).await {
        Ok(problems) => errors.extend(at_the_box(as_errors(state, user, problems).await)),
        Err(e) => return unread(&e),
    }
    let judge = |form_state: &FormState| {
        let added = added_values(state, &viewer, item, form_state, posted);
        match added {
            Ok(added) if errors.is_empty() => Ok(added),
            Ok(_) => Err(in_order(errors, &FIELDS)),
            Err(more) => {
                errors.extend(more);
                Err(in_order(errors, &FIELDS))
            }
        }
    };
    let checked =
        admin_form::check_with(state, session, &viewer, posted, LINK_FORM_ID, judge).await;
    let (form_state, added) = match checked {
        Ok(checked) => checked,
        Err(Ok(errors)) => return again(&errors).await,
        Err(Err(response)) => return response,
    };
    fields.fields = (!added.is_empty()).then_some(added);
    let mut input = serde_json::json!(fields);
    let tool = match editing {
        Some((link, _)) => {
            input["id"] = serde_json::json!(link.id);
            if let Ok(revision) = values.revision.parse::<Uuid>() {
                input["revision"] = serde_json::json!(revision);
            }
            MENU_LINK_UPDATE
        }
        None => {
            input["menu_name"] = serde_json::json!(menu.name);
            MENU_LINK_CREATE
        }
    };
    match web_tool::run(state, user.id, tool, input).await {
        Ok(_) => {
            admin_form::submitted(state, user, &form_state, posted).await;
            Redirect::to(&format!("{BASE}/{}", menu.name)).into_response()
        }
        Err(error) => match unsaved(&error, "Failed to save the menu link.") {
            Ok(errors) => again(&at_the_box(errors)).await,
            Err(response) => response,
        },
    }
}

/// Add-link submit.
///
/// POST /admin/structure/menus/{menu}/add
async fn add_link_submit(
    State(state): State<AppState>,
    session: Session,
    Path(menu_name): Path<String>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let (user, menu) = match require_menu(&state, &session, &menu_name).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    save_link(&state, &session, &user, &menu, None, &PostedForm(pairs)).await
}

/// Load the link `link_id` of `menu`, refusing one that is not in it or that a
/// plugin owns.
async fn editable_link(state: &AppState, menu: &Menu, link_id: Uuid) -> Result<MenuLink, Response> {
    match MenuLink::find_by_id(state.db(), link_id).await {
        Ok(Some(link)) if link.menu_name != menu.name => Err(render_not_found()),
        Ok(Some(link)) if link.plugin == CORE_PLUGIN => Ok(link),
        Ok(Some(link)) => Err(plugin_owned_response(&link.plugin)),
        Ok(None) => Err(render_not_found()),
        Err(e) => {
            tracing::error!(error = %e, "failed to load menu link");
            Err(render_server_error("Failed to load the menu link."))
        }
    }
}

/// Edit-link form.
///
/// GET /admin/structure/menus/{menu}/{id}/edit
async fn edit_link_form(
    State(state): State<AppState>,
    session: Session,
    Path((menu_name, link_id)): Path<(String, Uuid)>,
) -> Response {
    let (user, menu) = match require_menu(&state, &session, &menu_name).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    let link = match editable_link(&state, &menu, link_id).await {
        Ok(link) => link,
        Err(response) => return response,
    };
    let item = match item_of(&state, link_id).await {
        Ok(item) => item,
        Err(response) => return response,
    };
    let viewer = super::helpers::user_context_for(&state, &user).await;
    let page = menu_edit::page_followed(&item);
    let values = match title_shown(&state, &viewer, page).await {
        Ok(title) => LinkValues::of(&link, &item, title),
        Err(e) => return unread(&e),
    };
    render_form(
        &state,
        &session,
        &user,
        &menu,
        Some(&item),
        &values,
        None,
        None,
        &[],
    )
    .await
}

/// The item the link `id` is.
async fn item_of(state: &AppState, id: Uuid) -> Result<Item, Response> {
    match Item::find_by_id(state.db(), id).await {
        Ok(Some(item)) => Ok(item),
        Ok(None) => Err(render_not_found()),
        Err(e) => Err(unread(&e)),
    }
}

/// Edit-link submit.
///
/// POST /admin/structure/menus/{menu}/{id}/edit
async fn edit_link_submit(
    State(state): State<AppState>,
    session: Session,
    Path((menu_name, link_id)): Path<(String, Uuid)>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let (user, menu) = match require_menu(&state, &session, &menu_name).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    let link = match editable_link(&state, &menu, link_id).await {
        Ok(link) => link,
        Err(response) => return response,
    };
    let item = match item_of(&state, link_id).await {
        Ok(item) => item,
        Err(response) => return response,
    };
    let posted = PostedForm(pairs);
    let editing = Some((&link, &item));
    save_link(&state, &session, &user, &menu, editing, &posted).await
}

/// The form that confirms a link's deletion: one button.
fn delete_form_for(menu_name: &str, link_id: Uuid) -> crate::form::Form {
    crate::form::Form::new(DELETE_FORM_ID)
        .action(format!(
            "/admin/structure/menus/{menu_name}/{link_id}/delete"
        ))
        .element(
            "op",
            FormElement::submit("Delete")
                .attribute("class", "button--danger")
                .weight(10),
        )
}

/// Ask before deleting a link, saying what happens to its children.
///
/// GET /admin/structure/menus/{menu}/{id}/delete
async fn delete_link_form(
    State(state): State<AppState>,
    session: Session,
    Path((menu_name, link_id)): Path<(String, Uuid)>,
) -> Response {
    let (user, menu) = match require_menu(&state, &session, &menu_name).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    let link = match editable_link(&state, &menu, link_id).await {
        Ok(link) => link,
        Err(response) => return response,
    };
    let links = match menu_links(&state, &menu_name).await {
        Ok(links) => links,
        Err(e) => {
            tracing::error!(error = %e, menu = %menu_name, "failed to load menu links");
            return render_server_error("Failed to load menu links.");
        }
    };
    let viewer = super::helpers::user_context_for(&state, &user).await;
    let (target, follows) = match item_of(&state, link_id).await {
        Ok(item) => (
            menu_edit::page_led_to(&item),
            menu_edit::page_followed(&item).is_some(),
        ),
        Err(response) => return response,
    };
    let page = match title_shown(&state, &viewer, target).await {
        Ok(page) => page,
        Err(e) => return unread(&e),
    };
    let children = links
        .iter()
        .filter(|l| l.parent_id == Some(link_id))
        .count();
    let form_html = match admin_form::render(
        &state,
        &session,
        &user,
        delete_form_for(&menu_name, link_id),
        &[],
    )
    .await
    {
        Ok(html) => html,
        Err(response) => return response,
    };

    let path = format!("/admin/structure/menus/{menu_name}/{link_id}/delete");
    let mut context = tera::Context::new();
    context.insert("menu", &menu);
    context.insert("title", &link.title);
    context.insert("link_path", &link.path);
    context.insert("unseen", &(follows && page.is_none()));
    context.insert("page", &page);
    context.insert("children", &children);
    context.insert("form", &form_html);
    context.insert("path", &path);
    render_admin_template(&state, &viewer, "admin/menu-link-delete.html", context).await
}

/// Delete a link, promoting its children to its own parent.
///
/// POST /admin/structure/menus/{menu}/{id}/delete
async fn delete_link(
    State(state): State<AppState>,
    session: Session,
    Path((menu_name, link_id)): Path<(String, Uuid)>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let (user, menu) = match require_menu(&state, &session, &menu_name).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    // A plugin-owned link is refused before the form is checked: it has no
    // confirmation page to have built one.
    if let Err(response) = editable_link(&state, &menu, link_id).await {
        return response;
    }
    let form_state =
        match admin_form::check(&state, &session, &user, &posted, DELETE_FORM_ID, Vec::new()).await
        {
            Ok(form_state) => form_state,
            Err(Ok(errors)) => return super::admin_form::refused(&errors),
            Err(Err(response)) => return response,
        };

    // The service promotes the link's children to its own parent, rather than
    // letting the foreign key's ON DELETE SET NULL turn a nested branch into a
    // row of top-level links, in the delete's own transaction. The listing
    // warns which of the two happens, and this is the one it promises.
    match web_tool::run(
        &state,
        user.id,
        MENU_LINK_DELETE,
        serde_json::json!({ "id": link_id }),
    )
    .await
    {
        Ok(_) => {
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            tracing::info!(link_id = %link_id, menu = %menu_name, "menu link deleted");
            Redirect::to(&format!("/admin/structure/menus/{menu_name}")).into_response()
        }
        Err(ToolError::NotFound { .. }) => render_not_found(),
        Err(error) => {
            tracing::error!(error = %error, "failed to delete menu link");
            web_tool::failure(&error, "Failed to delete the menu link.")
        }
    }
}

/// The refusal a plugin-owned link gets.
fn plugin_owned_response(plugin: &str) -> Response {
    (
        axum::http::StatusCode::FORBIDDEN,
        axum::response::Html(format!(
            "<h1>Not editable here</h1><p>This link is owned by the <code>{}</code> plugin. \
             Change it in the plugin, not in this form.</p>",
            super::helpers::html_escape(plugin)
        )),
    )
        .into_response()
}

// =============================================================================
// Router
// =============================================================================

/// Menu administration routes.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/admin/structure/menus", get(list_menus))
        .route(
            "/admin/structure/menus/add",
            get(add_menu_form).post(add_menu_submit.erased()),
        )
        .route("/admin/structure/menus/{menu}", get(show_menu))
        .route(
            "/admin/structure/menus/{menu}/edit",
            get(edit_menu_form).post(edit_menu_submit.erased()),
        )
        .route(
            "/admin/structure/menus/{menu}/delete",
            get(delete_menu_form).post(delete_menu.erased()),
        )
        .route(
            "/admin/structure/menus/{menu}/add",
            get(add_link_form).post(add_link_submit.erased()),
        )
        .route("/admin/structure/menus/{menu}/pages", get(suggest_pages))
        .route(
            "/admin/structure/menus/{menu}/override",
            get(override_form).post(override_submit.erased()),
        )
        .route(
            "/admin/structure/menus/{menu}/{id}/edit",
            get(edit_link_form).post(edit_link_submit.erased()),
        )
        .route(
            "/admin/structure/menus/{menu}/{id}/delete",
            get(delete_link_form).post(delete_link.erased()),
        )
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn link(id: u128, title: &str, parent: Option<u128>, weight: i32) -> MenuLink {
        MenuLink {
            id: Uuid::from_u128(id),
            menu_name: "main".to_string(),
            path: format!("/{title}"),
            title: title.to_string(),
            parent_id: parent.map(Uuid::from_u128),
            weight,
            hidden: false,
            follows_page: false,
            plugin: CORE_PLUGIN.to_string(),
            stage_id: LIVE_STAGE_ID,
            created: 0,
            changed: 0,
        }
    }

    #[test]
    fn the_tree_is_depth_first_by_weight_then_title() {
        // Deliberately inserted out of order.
        let links = vec![
            link(3, "install", Some(2), 0),
            link(1, "docs", None, 0),
            link(2, "guide", Some(1), 5),
            link(4, "reference", Some(1), 1),
            link(5, "about", None, 10),
        ];
        let rows = build_tree(&links);
        let shape: Vec<(&str, usize)> = rows.iter().map(|r| (r.title.as_str(), r.depth)).collect();
        assert_eq!(
            shape,
            vec![
                ("docs", 0),
                ("reference", 1),
                ("guide", 1),
                ("install", 2),
                ("about", 0),
            ]
        );
    }

    #[test]
    fn child_counts_are_reported_so_delete_can_say_what_happens() {
        let links = vec![
            link(1, "docs", None, 0),
            link(2, "guide", Some(1), 0),
            link(3, "install", Some(2), 0),
        ];
        let rows = build_tree(&links);
        let docs = rows.iter().find(|r| r.title == "docs").unwrap();
        let install = rows.iter().find(|r| r.title == "install").unwrap();
        assert_eq!(docs.children, 1);
        assert_eq!(install.children, 0);
    }

    #[test]
    fn a_link_whose_parent_is_in_another_menu_is_listed_as_a_root() {
        let mut orphan = link(2, "orphan", Some(999), 0);
        orphan.parent_id = Some(Uuid::from_u128(999));
        let links = vec![link(1, "docs", None, 0), orphan];
        let rows = build_tree(&links);
        assert_eq!(rows.len(), 2, "the orphan must still be listed");
        assert!(rows.iter().all(|r| r.depth == 0));
    }

    #[test]
    fn a_pre_existing_cycle_is_still_listed_rather_than_dropped() {
        // Two links naming each other: no root, so the depth-first walk emits
        // nothing and the flat fallback has to.
        let links = vec![link(1, "a", Some(2), 0), link(2, "b", Some(1), 0)];
        let rows = build_tree(&links);
        assert_eq!(
            rows.len(),
            2,
            "a cyclic pair must still be listed: {rows:?}"
        );
    }

    #[test]
    fn the_parent_select_excludes_the_link_and_its_descendants() {
        let links = vec![
            link(1, "docs", None, 0),
            link(2, "guide", Some(1), 0),
            link(3, "install", Some(2), 0),
            link(4, "about", None, 0),
        ];
        let options = parent_options(&links, Some(Uuid::from_u128(1)));
        let ids: Vec<Uuid> = options.iter().map(|o| o.id).collect();
        assert_eq!(
            ids,
            vec![Uuid::from_u128(4)],
            "only a link outside the subtree may be offered as parent"
        );
    }

    #[test]
    fn the_parent_select_reads_as_a_tree() {
        let links = vec![
            link(1, "docs", None, 0),
            link(2, "guide", Some(1), 0),
            link(3, "install", Some(2), 0),
        ];
        let labels: Vec<String> = parent_options(&links, None)
            .into_iter()
            .map(|o| o.label)
            .collect();
        assert_eq!(labels, vec!["docs", "— guide", "— — install"]);
    }

    #[test]
    fn a_plugin_owned_row_is_not_editable() {
        let mut owned = link(1, "argus", None, 0);
        owned.plugin = "argus".to_string();
        let rows = build_tree(&[owned]);
        assert!(!rows[0].editable);
        assert_eq!(rows[0].plugin, "argus");
    }
}
