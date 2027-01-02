//! Adding, changing and deleting a menu and its links, checked in one place
//! (BG100).
//!
//! The menu screens (`routes::admin_menu`) and the menu tools
//! (`tools::menu_ops`) both come here, so a form and an MCP client meet the
//! same refusals. Everything acts on the menus of where the request is, for a
//! holder of [`crate::services::site_menu::permission_here`]. A menu or a link
//! of anywhere else is none at all.
//!
//! A change names only what it changes ([`LinkFields`], [`MenuFields`]). A
//! link's path equal to the one it is drawn with or was written with is no change,
//! so a link keeps an address this rule no longer takes until somebody writes
//! another. [`LinkFields::as_written`] says that such a path is meant.

use std::collections::{HashMap, HashSet};

use anyhow::Result;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::content::field_values::InvalidFieldValues;
use crate::content::menu_link_kind::{
    KERNEL_FIELDS, LINK, MENU_LINK_TYPE, NewMenuLink, PARENT, WEIGHT,
};
use crate::content::menu_tree::DEPTH_LIMIT;
use crate::content::rules::TITLE;
use crate::i18n::UiMessage;
use crate::menu::entries::{self, EntryOverride, MainHasEntries, ParentRefused};
use crate::menu::link_path;
use crate::models::item::RevisionChanged;
use crate::models::menu::{MenuUses, Overridden, Relabelled, is_standard};
use crate::models::menu_link::{ParentProblem, may_hang_under};
use crate::models::menu_link_store::{Leads, LinkWrite, PathTaken, UNDER, WRITTEN, target_in};
use crate::models::stage::LIVE_STAGE_ID;
use crate::models::{Item, Menu, MenuLink, UpdateItem, UrlAlias};
use crate::routes::helpers::{MACHINE_NAME_ERROR, is_valid_machine_name};
use crate::services::tile_edit::Problem;
use crate::state::AppState;
use crate::tap::UserContext;

/// The plugin name of a link a person made, the only kind changed here.
pub const CORE_PLUGIN: &str = crate::plugin::names::CORE;

/// The longest machine name, label, title and description a menu or a link
/// may have.
pub(crate) const NAME_MAX: usize = 64;
pub(crate) const LABEL_MAX: usize = 255;
const DESCRIPTION_MAX: usize = 1000;

/// The key of a content type's settings that names the menus its item form
/// offers.
pub const TYPE_SETTING: &str = "menus";

/// The menus a type with `settings` offers on its item form: the ones it
/// names, or `main` and `footer` when it was never asked.
pub fn menus_of_type(settings: Option<&serde_json::Value>) -> Vec<String> {
    match settings
        .and_then(|settings| settings.get(TYPE_SETTING))
        .and_then(serde_json::Value::as_array)
    {
        Some(names) => names
            .iter()
            .filter_map(|name| name.as_str().map(str::to_string))
            .collect(),
        None => vec!["main".to_string(), "footer".to_string()],
    }
}

/// Names a menu may not have: what follows `/admin/structure/menus/` in the
/// address of another screen.
const RESERVED_NAMES: [&str; 1] = ["add"];

/// What a menu is to become. A field left out stays as it is.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct MenuFields {
    /// The name people see. Required for a new menu.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// What the menu is for, shown to the people who edit it. Never shown to
    /// visitors.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// How many levels its links may nest, from 1 to 16. 9 for a new menu that
    /// does not say. Refused when the menu's links are deeper already.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_depth: Option<i32>,
}

/// What a link is to become. A field left out stays as it is, or takes its
/// default on a new link.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct LinkFields {
    /// The text the link shows. Required for a new link.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Where it leads: a path of this site beginning with one slash, such as
    /// /about, or a whole address beginning with https://, http://, mailto:
    /// or tel:. A new link needs this or a page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Store the path as it is written, though the link has it already: a link that
    /// follows its page leads by the address from then on. Without it a path the link
    /// has, or was written with, changes nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub as_written: Option<bool>,
    /// In place of a path: the id of a page of this site the link leads to,
    /// at whatever address the page has.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<String>,
    /// The id of the link of the same menu it nests under. "" for the top
    /// level.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    /// Its place among the links beside it: a lower weight comes first. 0 when
    /// never set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weight: Option<i32>,
    /// Whether the link is kept in the menu and not shown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hidden: Option<bool>,
    /// The values of the fields this site added to its menu links, by field name.
    /// null takes a value away. A field left out stays as it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fields: Option<serde_json::Map<String, Value>>,
}

/// Why a menu or a link was not changed.
#[derive(Debug)]
pub enum MenuError {
    /// Values were refused; nothing is stored.
    Invalid(Vec<Problem>),
    /// There is no such menu or link here.
    NotFound,
    /// It cannot be changed as things are, and this says why.
    Refused(Box<UiMessage>),
    /// The database failed.
    Failed(anyhow::Error),
}

impl From<anyhow::Error> for MenuError {
    fn from(error: anyhow::Error) -> Self {
        Self::Failed(error)
    }
}

fn problem(field: &'static str, message: UiMessage) -> Problem {
    Problem { field, message }
}

// ---------------------------------------------------------------------------
// Menus
// ---------------------------------------------------------------------------

/// Record one menu write in the audit log.
async fn audit_menu(state: &AppState, user: &UserContext, action: &str, name: &str) {
    state
        .audit_trail()
        .record(
            action,
            "menu",
            name,
            Some(user.id),
            serde_json::json!({ "menu": name }),
        )
        .await;
}

fn label_problem(label: &str) -> Option<Problem> {
    let label = label.trim();
    if label.is_empty() {
        Some(problem("label", UiMessage::new("Label is required.")))
    } else {
        too_long("label", label, LABEL_MAX)
    }
}

fn too_long(field: &'static str, value: &str, max: usize) -> Option<Problem> {
    (value.chars().count() > max).then(|| {
        problem(
            field,
            UiMessage::new("This is at most {max} characters.").arg("max", max.to_string()),
        )
    })
}

/// `field` holds a character the database cannot.
fn unstorable(field: &'static str) -> Problem {
    problem(
        field,
        UiMessage::new("This holds a character that cannot be stored. Type it again."),
    )
}

/// Everything wrong with adding a menu `name` here, each at its own field.
///
/// # Errors
///
/// When the menus cannot be read.
pub async fn create_menu_problems(
    pool: &PgPool,
    name: &str,
    fields: &MenuFields,
) -> Result<Vec<Problem>> {
    let mut problems = Vec::new();
    problems.extend(label_problem(fields.label.as_deref().unwrap_or_default()));
    if !is_valid_machine_name(name) {
        problems.push(problem("machine_name", UiMessage::new(MACHINE_NAME_ERROR)));
    } else if name.len() > NAME_MAX {
        problems.extend(too_long("machine_name", name, NAME_MAX));
    } else if RESERVED_NAMES.contains(&name) || Menu::find(pool, name).await?.is_some() {
        problems.push(name_taken(name));
    }
    problems.extend(description_problem(fields));
    problems.extend(depth_problem(fields));
    Ok(problems)
}

/// Everything wrong with changing a menu by `fields`, each at its own field.
pub fn update_menu_problems(fields: &MenuFields) -> Vec<Problem> {
    let mut problems = Vec::new();
    problems.extend(fields.label.as_deref().and_then(label_problem));
    problems.extend(description_problem(fields));
    problems.extend(depth_problem(fields));
    problems
}

fn depth_problem(fields: &MenuFields) -> Option<Problem> {
    let refused = fields.max_depth?;
    (!(1..=DEPTH_LIMIT).contains(&refused)).then(depth_out_of_range)
}

/// The refusal of a number of levels no menu may have, which a form also gives a
/// value that is no number.
pub fn depth_out_of_range() -> Problem {
    problem(
        "max_depth",
        UiMessage::new("A menu has from 1 to {most} levels.").arg("most", DEPTH_LIMIT.to_string()),
    )
}

/// The refusal of fewer levels than the menu's links have.
fn too_shallow(levels: i32) -> Problem {
    problem(
        "max_depth",
        UiMessage::new(
            "This menu's links are {levels} levels deep. Move the deepest ones up first, or \
             allow {levels} levels or more.",
        )
        .arg("levels", levels.to_string()),
    )
}

fn description_problem(fields: &MenuFields) -> Option<Problem> {
    too_long(
        "description",
        fields.description.as_deref().unwrap_or_default().trim(),
        DESCRIPTION_MAX,
    )
}

fn name_taken(name: &str) -> Problem {
    problem(
        "machine_name",
        UiMessage::new("The machine name '{name}' is taken.").arg("name", name),
    )
}

/// Add a menu to where the request is.
///
/// # Errors
///
/// [`MenuError::Invalid`] when a value is refused, a name in use among them.
pub async fn create_menu(
    state: &AppState,
    user: &UserContext,
    name: &str,
    fields: &MenuFields,
) -> Result<Menu, MenuError> {
    let problems = create_menu_problems(state.db(), name, fields).await?;
    if !problems.is_empty() {
        return Err(MenuError::Invalid(problems));
    }
    let mut menu = Menu::named(name, fields.label.as_deref().unwrap_or_default().trim());
    menu.description = trimmed(&fields.description);
    if let Some(max_depth) = fields.max_depth {
        menu.max_depth = max_depth;
    }
    if !menu.insert(state.db()).await? {
        // Taken between the check and the write.
        return Err(MenuError::Invalid(vec![name_taken(name)]));
    }
    crate::menu::invalidate_config_menus();
    audit_menu(state, user, "create", name).await;
    Ok(menu)
}

fn trimmed(value: &Option<String>) -> String {
    value.as_deref().unwrap_or_default().trim().to_string()
}

/// Change the label, the description and the number of levels of the menu
/// `name` of where the request is.
///
/// # Errors
///
/// [`MenuError::Invalid`] when a value is refused, [`MenuError::NotFound`]
/// when there is no such menu here.
pub async fn update_menu(
    state: &AppState,
    user: &UserContext,
    name: &str,
    fields: &MenuFields,
) -> Result<Menu, MenuError> {
    let Some(mut menu) = Menu::find(state.db(), name).await? else {
        return Err(MenuError::NotFound);
    };
    let problems = update_menu_problems(fields);
    if !problems.is_empty() {
        return Err(MenuError::Invalid(problems));
    }
    if let Some(label) = &fields.label {
        menu.label = label.trim().to_string();
    }
    if fields.description.is_some() {
        menu.description = trimmed(&fields.description);
    }
    match Menu::relabel(
        state.db(),
        name,
        &menu.label,
        &menu.description,
        fields.max_depth,
    )
    .await?
    {
        Relabelled::Done(max_depth) => menu.max_depth = max_depth,
        Relabelled::TooShallow(levels) => {
            return Err(MenuError::Invalid(vec![too_shallow(levels)]));
        }
        Relabelled::NoMenu => return Err(MenuError::NotFound),
    }
    crate::menu::invalidate_config_menus();
    audit_menu(state, user, "update", name).await;
    Ok(menu)
}

// ---------------------------------------------------------------------------
// Entries of plugins
// ---------------------------------------------------------------------------

/// `says` as it is stored: a title trimmed, and nothing for what is as the plugin says.
fn said(says: &EntryOverride) -> EntryOverride {
    EntryOverride {
        title: Some(trimmed(&says.title)).filter(|title| !title.is_empty()),
        weight: says.weight,
        parent: says
            .parent
            .as_deref()
            .map(|parent| parent.trim().to_string()),
        // An entry that can be overridden is one its plugin shows.
        shown: says.shown.filter(|shown| !shown),
    }
}

/// Everything wrong with saying `says` of the entry at `path` of `menu`, each at its own
/// field. To say nothing of it takes away what was said, also of an entry the menu has no
/// more.
///
/// # Errors
///
/// [`MenuError::NotFound`] when the menu has no such entry here, and to take away what was
/// said when it has nothing of it either; [`MenuError::Invalid`] when its plugin keeps it out
/// of menus.
pub fn override_problems(
    state: &AppState,
    menu: &Menu,
    path: &str,
    says: &EntryOverride,
) -> Result<Vec<Problem>, MenuError> {
    let (registry, main) = (state.menu_registry(), MainHasEntries::on(state));
    if entries::offered_at(registry, &menu.name, main, path).is_none() {
        if says.is_empty() {
            return if entries::holds(&menu.settings, path) {
                Ok(Vec::new())
            } else {
                Err(MenuError::NotFound)
            };
        }
        if entries::kept_out(registry, &menu.name, main, path) {
            return Err(MenuError::Invalid(vec![problem(
                "shown",
                UiMessage::new(
                    "The plugin keeps this entry out of menus. Add a link to {path} instead.",
                )
                .arg("path", path),
            )]));
        }
        return Err(MenuError::NotFound);
    }
    let says = said(says);
    let mut problems = Vec::new();
    problems.extend(
        says.title
            .as_deref()
            .and_then(|title| too_long("title", title, entries::TITLE_MAX)),
    );
    if !says.title.as_deref().is_none_or(entries::storable) {
        problems.push(unstorable("title"));
    }
    let refused = entries::parent_refused(
        registry,
        &menu.name,
        main,
        &entries::overrides_in(&menu.settings),
        path,
        says.parent.as_deref(),
        menu.max_depth,
    );
    problems.extend(refused.map(|why| {
        let message = match why {
            ParentRefused::NoEntry => UiMessage::new("Choose an entry of this menu."),
            ParentRefused::UnderItself => {
                UiMessage::new("An entry cannot be under itself or under one of its own.")
            }
            ParentRefused::TooDeep(levels) => UiMessage::new(
                "The menu would be {levels} levels deep there, and it has {most} at the most.",
            )
            .arg("levels", levels.to_string())
            .arg("most", menu.max_depth.min(DEPTH_LIMIT).to_string()),
        };
        problem("parent", message)
    }));
    Ok(problems)
}

/// Say `says`, and nothing else, of the entry a plugin put at `path` in the menu `name` of
/// where the request is. What it says none of is as the plugin has it. The answer is what
/// is stored.
///
/// # Errors
///
/// As [`override_problems`], and [`MenuError::NotFound`] when there is no such menu here.
pub async fn set_override(
    state: &AppState,
    user: &UserContext,
    name: &str,
    path: &str,
    says: &EntryOverride,
) -> Result<EntryOverride, MenuError> {
    let Some(menu) = Menu::find(state.db(), name).await? else {
        return Err(MenuError::NotFound);
    };
    let problems = override_problems(state, &menu, path, says)?;
    if !problems.is_empty() {
        return Err(MenuError::Invalid(problems));
    }
    let stored = said(says);
    // Asked again under the lock: another move may have come between.
    let refused = |menu: &Menu| override_problems(state, menu, path, says).unwrap_or_default();
    match Menu::override_entry(state.db(), name, path, &stored, refused).await? {
        Overridden::Done => {}
        Overridden::Unchanged => return Ok(stored),
        Overridden::Refused(problems) => return Err(MenuError::Invalid(problems)),
        Overridden::NoMenu => return Err(MenuError::NotFound),
    }
    crate::menu::invalidate_config_menus();
    state
        .audit_trail()
        .record(
            "update",
            "menu",
            name,
            Some(user.id),
            json!({ "menu": name, "entry": path, "override": &stored }),
        )
        .await;
    Ok(stored)
}

/// Why the menu `name` cannot be deleted, `None` when it can: it is one every
/// site has, or it has links, or a tile names it, on whatever stage.
async fn in_use<'e, E>(db: E, menu: &Menu) -> Result<Option<UiMessage>>
where
    E: sqlx::PgExecutor<'e>,
{
    if is_standard(&menu.name) {
        return Ok(Some(
            UiMessage::new("{menu} is a menu every site has, so it cannot be deleted.")
                .arg("menu", &menu.label),
        ));
    }
    let MenuUses {
        links,
        stages,
        tiles,
    } = Menu::uses(db, &menu.name).await?;
    if links == 0 && tiles.is_empty() {
        return Ok(None);
    }
    let tile_names = tiles.join(", ");
    let message = if tiles.is_empty() {
        UiMessage::new("{menu} still has {count} link, on this stage: {stages}. Delete it first.")
            .plural(
                "{menu} still has {count} links, on these stages: {stages}. Delete them first.",
                links,
            )
            .arg("stages", stages.join(", "))
    } else if links == 0 {
        UiMessage::new("{menu} is still shown by a tile: {tiles}. Delete the tile first.")
            .arg("tiles", tile_names)
    } else {
        UiMessage::new(
            "{menu} still has {count} link, on this stage: {stages}. It is also shown by a \
             tile: {tiles}. Delete them first.",
        )
        .plural(
            "{menu} still has {count} links, on these stages: {stages}. It is also shown by a \
             tile: {tiles}. Delete them first.",
            links,
        )
        .arg("stages", stages.join(", "))
        .arg("tiles", tile_names)
    };
    Ok(Some(message.arg("menu", &menu.label)))
}

/// The menu `name` of here, and why it cannot be deleted if it cannot.
///
/// # Errors
///
/// [`MenuError::NotFound`] when there is no such menu here.
pub async fn delete_menu_refusal(
    pool: &PgPool,
    name: &str,
) -> Result<(Menu, Option<UiMessage>), MenuError> {
    let Some(menu) = Menu::find(pool, name).await? else {
        return Err(MenuError::NotFound);
    };
    let refusal = in_use(pool, &menu).await?;
    Ok((menu, refusal))
}

/// Delete the menu `name` of where the request is.
///
/// # Errors
///
/// [`MenuError::Refused`] while it has links or a tile names it,
/// [`MenuError::NotFound`] when there is no such menu here.
pub async fn delete_menu(
    state: &AppState,
    user: &UserContext,
    name: &str,
) -> Result<(), MenuError> {
    let pool = state.db();
    let Some(menu) = Menu::find(pool, name).await? else {
        return Err(MenuError::NotFound);
    };
    let mut tx = pool.begin().await.map_err(anyhow::Error::from)?;
    // A link being written holds the record until it is committed, so this
    // waits for it, and one written after waits for this and makes the record
    // again (`menu_link_store::hold_menus`).
    let deleted = sqlx::query("DELETE FROM menu WHERE tenant_id = $1 AND name = $2")
        .bind(crate::tenant_scope::write_tenant())
        .bind(name)
        .execute(&mut *tx)
        .await
        .map_err(anyhow::Error::from)?
        .rows_affected();
    // Read after the delete, so a link committed before it is seen.
    if let Some(refusal) = in_use(&mut *tx, &menu).await? {
        return Err(MenuError::Refused(Box::new(refusal)));
    }
    if deleted == 0 {
        return Err(MenuError::NotFound);
    }
    tx.commit().await.map_err(anyhow::Error::from)?;
    crate::menu::invalidate_config_menus();
    audit_menu(state, user, "delete", name).await;
    Ok(())
}

// ---------------------------------------------------------------------------
// Links
// ---------------------------------------------------------------------------

/// A checked link.
struct Checked {
    title: String,
    /// Where the link is to lead; `None` when that stays as it is.
    leads: Option<Leads>,
    parent_id: Option<Uuid>,
}

/// Whether making `candidate` the parent of `link_id` would create a cycle.
///
/// Walks up from the candidate. Reaching `link_id` means the candidate is a
/// descendant, so the link would become its own ancestor.
async fn would_cycle(pool: &PgPool, link_id: Uuid, candidate: Uuid) -> Result<bool> {
    let mut seen = HashSet::from([link_id]);
    let mut cursor = Some(candidate);
    while let Some(current) = cursor {
        if !seen.insert(current) {
            // The link itself, or a cycle that already existed. Refusing the
            // edit is right either way, and the second is not this request's
            // to repair.
            return Ok(true);
        }
        cursor = MenuLink::find_by_id(pool, current)
            .await?
            .and_then(|row| row.parent_id);
    }
    Ok(false)
}

/// What a person is told of a parent the link may not have.
fn parent_refused(why: ParentProblem) -> Problem {
    problem(
        "parent_id",
        match why {
            ParentProblem::Loop => UiMessage::new(
                "A link cannot be its own ancestor. Choose a parent that is not below this link.",
            ),
            ParentProblem::OtherStage => {
                UiMessage::new("Parent must be on Live or on the link's own stage.")
            }
        },
    )
}

fn path_taken() -> Problem {
    problem(
        "path",
        UiMessage::new("A link with this path is already in this menu."),
    )
}

/// The page a link follows: the one it leads to when it is written with no address of
/// its own.
pub fn page_followed(link: &Item) -> Option<Uuid> {
    link.fields
        .get(WRITTEN)
        .is_none()
        .then(|| target_in(&link.fields))
        .flatten()
}

/// The link `link` is under, of its own menu or of another.
pub fn link_above(link: &Item) -> Option<Uuid> {
    [PARENT, UNDER]
        .iter()
        .find_map(|key| link.fields.get(*key)?.as_str()?.parse().ok())
}

/// The page `link` leads to, by its address or by itself.
pub fn page_led_to(link: &Item) -> Option<Uuid> {
    target_in(&link.fields)
}

/// Those of the pages `ids` that `user` may view, by id: the one answer to whose title
/// a menu's screens may show. Two reads and those of the access batch, however many.
///
/// # Errors
///
/// When the pages cannot be read.
pub async fn pages_shown(
    state: &AppState,
    user: &UserContext,
    ids: &[Uuid],
) -> Result<HashMap<Uuid, Item>> {
    let pages = Item::find_by_ids(state.db(), ids).await?;
    let allowed = state.items().access_batch(&pages, "view", user).await;
    Ok(pages
        .into_iter()
        .zip(allowed)
        .filter(|(_, allowed)| *allowed)
        .map(|(page, _)| (page.id, page))
        .collect())
}

/// The most pages one search offers, and how many titles it reads to find them.
const FOUND_MAX: usize = 20;
const FOUND_READ: i64 = 60;

/// A page a search found.
#[derive(Debug, Clone, Serialize)]
pub struct FoundPage {
    /// The page's id.
    pub id: Uuid,
    /// Its title.
    pub title: String,
    /// Its type and its address, which tell pages of one title apart.
    pub detail: String,
}

/// The first pages of here whose title starts with `typed` and that `user` may view.
/// Nothing says that some were left out: that would tell of pages they may not.
///
/// # Errors
///
/// When the pages cannot be read.
pub async fn find_pages(
    state: &AppState,
    user: &UserContext,
    typed: &str,
) -> Result<Vec<FoundPage>> {
    let typed = typed.trim();
    if typed.is_empty() || typed.len() > crate::search::MAX_QUERY_LENGTH {
        return Ok(Vec::new());
    }
    let items = state.items();
    let group = items.listing_group_predicate(user, None).await;
    let read = items
        .pages_titled(typed, group.as_ref(), FOUND_READ)
        .await?;
    let mut pages = items.filter_viewable(read, user, "view").await;
    pages.truncate(FOUND_MAX);
    let ids: Vec<String> = pages.iter().map(|page| page.id.to_string()).collect();
    let addresses = {
        let stages = [LIVE_STAGE_ID];
        let language = state.default_language();
        UrlAlias::canonical_urls_for_ids(state.db(), &ids, &stages, &language).await
    };
    let found = pages
        .into_iter()
        .map(|page| {
            let kind = state
                .content_types()
                .get(&page.item_type)
                .map_or_else(|| page.item_type.clone(), |t| t.label);
            let address = addresses
                .get(&page.id.to_string())
                .cloned()
                .unwrap_or_else(|| format!("/item/{}", page.id));
            FoundPage {
                id: page.id,
                title: page.title,
                detail: format!("{kind}, {address}"),
            }
        })
        .collect();
    Ok(found)
}

/// Whether `user` may lead a link to the page `id`: one of the site's own content,
/// which they may view.
async fn may_lead_to(state: &AppState, user: &UserContext, id: Uuid) -> Result<bool> {
    let shown = pages_shown(state, user, &[id]).await?;
    Ok(shown
        .get(&id)
        .is_some_and(|page| page.kind == crate::content::kind::CONTENT_CODE))
}

/// The refusal of a page that is none, or none the editor may view. One answer for
/// both, so that it says nothing about a page they may not.
pub fn choose_a_page() -> Problem {
    problem("page", UiMessage::new("Choose a page from the list."))
}

/// Where the page `given` leads the link: nowhere new when it follows that page.
async fn check_page(
    state: &AppState,
    user: &UserContext,
    before: Option<&Item>,
    given: &str,
) -> Result<Result<Option<Leads>, Problem>> {
    let Ok(page) = given.trim().parse::<Uuid>() else {
        return Ok(Err(choose_a_page()));
    };
    if before.and_then(page_followed) == Some(page) {
        return Ok(Ok(None));
    }
    // That its address leads a link to the page already is no reason: it would say which
    // page has the address.
    if may_lead_to(state, user, page).await? {
        return Ok(Ok(Some(Leads::Page(page))));
    }
    Ok(Err(choose_a_page()))
}

/// Check `fields` for a link of `menu_name`: a new one, or `before` as it is
/// to become.
async fn check_link(
    state: &AppState,
    user: &UserContext,
    menu_name: &str,
    before: Option<(&MenuLink, &Item)>,
    fields: &LinkFields,
) -> Result<(Checked, Vec<Problem>)> {
    let pool = state.db();
    let (before, item) = before.unzip();
    let mut problems = Vec::new();
    let title = fields
        .title
        .as_deref()
        .or(before.map(|link| link.title.as_str()))
        .unwrap_or_default()
        .trim()
        .to_string();
    if title.is_empty() {
        problems.push(problem("title", UiMessage::new("Title is required.")));
    }
    problems.extend(too_long("title", &title, LABEL_MAX));
    if !entries::storable(&title) {
        problems.push(unstorable("title"));
    }

    let stored = before.map(|link| link.path.as_str());
    // How a link to a page was written, which it is not drawn with once the page has
    // another address.
    let written = item.and_then(|item| item.fields.get(WRITTEN)?.as_str());
    let as_written = fields.as_written.unwrap_or_default();
    let given = fields.path.as_deref().or(stored).unwrap_or_default();
    let stage = before.map_or(LIVE_STAGE_ID, |link| link.stage_id);
    let leads = if let Some(page) = &fields.page {
        let checked = if fields.path.is_some() {
            Err(problem(
                "page",
                UiMessage::new("A link leads to a page or to a path, not to both."),
            ))
        } else {
            check_page(state, user, item, page).await?
        };
        checked.unwrap_or_else(|refused| {
            problems.push(refused);
            None
        })
    } else if before.is_some()
        && (fields.path.is_none()
            || (!as_written && (stored == Some(given) || written == Some(given))))
    {
        None
    } else {
        match link_path::validate(given) {
            Ok(path) => {
                let holder = MenuLink::find_by_path(pool, &path, menu_name, stage).await?;
                if holder.is_some_and(|holder| before.is_none_or(|link| link.id != holder.id)) {
                    problems.push(path_taken());
                }
                Some(Leads::Written(path))
            }
            Err(message) => {
                problems.push(problem("path", UiMessage::new(message)));
                None
            }
        }
    };

    let stored = before.and_then(|link| link.parent_id);
    let parent_id = match fields.parent_id.as_deref().map(str::trim) {
        None => stored,
        Some("") => None,
        Some(given) => {
            let parent = given.parse::<Uuid>().ok();
            if let Some(parent) = parent.filter(|_| parent != stored) {
                // A parent has to be a link in this menu; anything else would
                // draw the link at the top and say nothing.
                let row = MenuLink::find_by_id(pool, parent)
                    .await?
                    .filter(|row| row.menu_name == menu_name);
                match row {
                    None => problems.push(problem(
                        "parent_id",
                        UiMessage::new("Parent must be a link in this menu."),
                    )),
                    Some(row) if !may_hang_under(stage, row.stage_id) => {
                        problems.push(parent_refused(ParentProblem::OtherStage));
                    }
                    Some(_) => {
                        if let Some(link) = before
                            && would_cycle(pool, link.id, parent).await?
                        {
                            problems.push(parent_refused(ParentProblem::Loop));
                        }
                    }
                }
            } else if parent.is_none() {
                problems.push(problem(
                    "parent_id",
                    UiMessage::new("Parent is not a valid menu link."),
                ));
            }
            parent
        }
    };
    Ok((
        Checked {
            title,
            leads,
            parent_id,
        },
        problems,
    ))
}

/// Everything wrong with writing a link of `menu_name` for `user`, a new one or
/// `before`, with the item it is, as it is to become, each at its own field.
///
/// # Errors
///
/// When the menu's links or the page cannot be read.
pub async fn link_problems(
    state: &AppState,
    user: &UserContext,
    menu_name: &str,
    before: Option<(&MenuLink, &Item)>,
    fields: &LinkFields,
) -> Result<Vec<Problem>> {
    Ok(check_link(state, user, menu_name, before, fields).await?.1)
}

/// What is wrong with a value for a field the site did not add to its links. One with
/// the name of a control of the form, from before there was that control, is the site's
/// too: here is where it is set.
fn unknown_field(state: &AppState, fields: &LinkFields) -> Option<Problem> {
    let more = fields.fields.as_ref().filter(|more| !more.is_empty())?;
    let added = state
        .content_types()
        .get(MENU_LINK_TYPE)
        .map(|content_type| content_type.fields)
        .unwrap_or_default();
    let name = more.keys().find(|name| {
        KERNEL_FIELDS.contains(&name.as_str())
            || !added.iter().any(|field| field.field_name == **name)
    })?;
    Some(problem(
        "fields",
        UiMessage::new("This site's menu links have no field {name} of their own.")
            .arg("name", name),
    ))
}

/// The refusal of a save of a link that has been saved since its editor read it.
fn saved_since() -> MenuError {
    MenuError::Refused(Box::new(UiMessage::new(
        "Somebody else saved this link after you opened it, so nothing was saved. Open the link \
         again to see what it says now.",
    )))
}

/// A failed write, told apart when what failed is that another save took the
/// path, or moved the links above this one meanwhile, or a field's value.
fn write_error(error: anyhow::Error) -> MenuError {
    if let Some(why) = ParentProblem::of_error(&error) {
        return MenuError::Invalid(vec![parent_refused(why)]);
    }
    if let Some(refused) = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<InvalidFieldValues>())
    {
        // Those of the tree are at the parent: its menu allows no more levels, or
        // no more links. One of a field the site added is told as an item's is.
        let problems: Option<Vec<Problem>> = refused
            .0
            .iter()
            .map(|e| {
                let field = match e.field.as_str() {
                    TITLE => "title",
                    LINK => "path",
                    PARENT => "parent_id",
                    WEIGHT => "weight",
                    _ => return None,
                };
                Some(problem(field, e.message.clone().into()))
            })
            .collect();
        return problems.map_or(MenuError::Failed(error), MenuError::Invalid);
    }
    if error.downcast_ref::<PathTaken>().is_some() {
        return MenuError::Invalid(vec![path_taken()]);
    }
    if error.downcast_ref::<RevisionChanged>().is_some() {
        return saved_since();
    }
    MenuError::Failed(error)
}

/// Whether there is a menu `name` for a link to go in. On a site's own host it
/// is one the site has. Elsewhere any machine name will do, and the link makes
/// the menu, which is how the network's administrator could always start one.
///
/// # Errors
///
/// When the menus cannot be read.
pub async fn takes_links(pool: &PgPool, name: &str) -> Result<bool> {
    Ok(Menu::find(pool, name).await?.is_some()
        || (crate::services::people::site().is_none()
            && is_valid_machine_name(name)
            && name.len() <= NAME_MAX
            && !RESERVED_NAMES.contains(&name)))
}

/// Add a link to the menu `menu_name` of where the request is.
///
/// # Errors
///
/// [`MenuError::Invalid`] when a value is refused, [`MenuError::NotFound`]
/// when there is no such menu here.
pub async fn create_link(
    state: &AppState,
    user: &UserContext,
    menu_name: &str,
    fields: &LinkFields,
) -> Result<MenuLink, MenuError> {
    if !takes_links(state.db(), menu_name).await? {
        return Err(MenuError::NotFound);
    }
    let (checked, mut problems) = check_link(state, user, menu_name, None, fields).await?;
    problems.extend(unknown_field(state, fields));
    if !problems.is_empty() {
        return Err(MenuError::Invalid(problems));
    }
    let mut new = NewMenuLink::new(menu_name, &checked.title, Value::Null);
    new.parent = checked.parent_id;
    new.weight = fields.weight.unwrap_or_default().into();
    new.enabled = !fields.hidden.unwrap_or_default();
    new.more = fields.fields.clone().unwrap_or_default();
    new.more.retain(|_, value| !value.is_null());
    let write = LinkWrite {
        leads: checked.leads,
        placed: true,
        make_menu: true,
        ..LinkWrite::default()
    };
    let made = state
        .items()
        .create_link(new, write, user)
        .await
        .map_err(|e| told_at(fields, write_error(e)))?;
    as_drawn(state, made.id).await
}

/// `error`, a refusal of where the link leads told at the page when that is what the
/// caller gave.
fn told_at(fields: &LinkFields, mut error: MenuError) -> MenuError {
    if fields.page.is_some()
        && let MenuError::Invalid(problems) = &mut error
    {
        for problem in problems.iter_mut().filter(|p| p.field == "path") {
            problem.field = "page";
        }
    }
    error
}

/// The link `id` as it is drawn, just written.
async fn as_drawn(state: &AppState, id: Uuid) -> Result<MenuLink, MenuError> {
    MenuLink::find_by_id(state.db(), id)
        .await?
        .ok_or(MenuError::NotFound)
}

/// The link `id` of here, when a person made it and so may change it.
///
/// # Errors
///
/// [`MenuError::NotFound`] when there is no such link here and
/// [`MenuError::Refused`] when a plugin owns it.
pub async fn editable_link(pool: &PgPool, id: Uuid) -> Result<MenuLink, MenuError> {
    match MenuLink::find_by_id(pool, id).await? {
        None => Err(MenuError::NotFound),
        Some(link) if link.plugin != CORE_PLUGIN => Err(MenuError::Refused(Box::new(
            UiMessage::new("This link is the plugin {plugin}'s, which alone changes it.")
                .arg("plugin", &link.plugin),
        ))),
        Some(link) => Ok(link),
    }
}

/// How many times a save that names no revision is made again when another save of
/// the link comes between its read and its write.
const SAVE_ATTEMPTS: usize = 3;

/// Change the link `id` of where the request is, only while it is at `revision`
/// when that is given. It stays in its menu. What `fields` leave out stays as it is
/// stored, whoever saves the link meanwhile.
///
/// # Errors
///
/// [`MenuError::Invalid`] when a value is refused, [`MenuError::Refused`] when it is
/// at another revision, and as [`editable_link`].
pub async fn update_link(
    state: &AppState,
    user: &UserContext,
    id: Uuid,
    fields: &LinkFields,
    revision: Option<Uuid>,
) -> Result<MenuLink, MenuError> {
    for _ in 1..SAVE_ATTEMPTS {
        match try_update(state, user, id, fields, revision).await {
            Err(MenuError::Failed(e)) if revision.is_none() && e.is::<RevisionChanged>() => {}
            Err(MenuError::Failed(e)) => return Err(told_at(fields, write_error(e))),
            done => return done,
        }
    }
    try_update(state, user, id, fields, revision)
        .await
        .map_err(|e| match e {
            MenuError::Failed(e) => told_at(fields, write_error(e)),
            e => e,
        })
}

/// One attempt of [`update_link`]. A failed write is [`MenuError::Failed`], not yet
/// told apart.
async fn try_update(
    state: &AppState,
    user: &UserContext,
    id: Uuid,
    fields: &LinkFields,
    revision: Option<Uuid>,
) -> Result<MenuLink, MenuError> {
    // Before the link: a save between the two is one this is refused for.
    let Some(item) = Item::find_by_id(state.db(), id).await? else {
        return Err(MenuError::NotFound);
    };
    let link = editable_link(state.db(), id).await?;
    let before = Some((&link, &item));
    let (checked, mut problems) = check_link(state, user, &link.menu_name, before, fields).await?;
    problems.extend(unknown_field(state, fields));
    if !problems.is_empty() {
        return Err(MenuError::Invalid(problems));
    }
    if revision.is_some() && item.current_revision_id != revision {
        return Err(saved_since());
    }
    let mut stored = item.fields;
    let placed = checked.parent_id != link.parent_id;
    if placed && let Some(stored) = stored.as_object_mut() {
        match checked.parent_id {
            Some(parent) => stored.insert(PARENT.to_string(), json!(parent)),
            None => stored.remove(PARENT),
        };
    }
    if let (Some(more), Some(stored)) = (&fields.fields, stored.as_object_mut()) {
        for (name, value) in more {
            if value.is_null() {
                stored.remove(name);
            } else {
                stored.insert(name.clone(), value.clone());
            }
        }
    }
    if let Some(weight) = fields.weight.filter(|weight| *weight != link.weight) {
        stored[WEIGHT] = json!(weight);
    }
    let input = UpdateItem {
        title: Some(checked.title),
        status: fields
            .hidden
            .filter(|hidden| *hidden != link.hidden)
            .map(|hidden| i16::from(!hidden)),
        promote: None,
        sticky: None,
        fields: Some(stored),
        log: None,
        stage_id: None,
        author_id: None,
        created: None,
    };
    let write = LinkWrite {
        leads: checked.leads,
        placed,
        as_written: fields.as_written.unwrap_or_default(),
        make_menu: false,
    };
    state
        .items()
        .update_link(id, input, &write, item.current_revision_id, user)
        .await?
        .ok_or(MenuError::NotFound)?;
    as_drawn(state, id).await
}

/// Delete the link `id` of where the request is, the links under it moving up
/// to its own parent.
///
/// # Errors
///
/// As [`editable_link`].
pub async fn delete_link(
    state: &AppState,
    user: &UserContext,
    id: Uuid,
) -> Result<MenuLink, MenuError> {
    let link = editable_link(state.db(), id).await?;
    if !state.items().delete(id, user).await? {
        return Err(MenuError::NotFound);
    }
    Ok(link)
}
