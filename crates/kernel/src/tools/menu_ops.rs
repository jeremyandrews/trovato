//! The menu tools (BG100): list, read, add, change and delete a menu, add, change and
//! delete a link in one, and say how an entry a plugin put in one looks.
//!
//! Each acts on the menus of where it is called. On the network host and on a
//! single site those are the network's, for a holder of `administer menus`; on
//! a site's own host they are that site's own, for a holder of `administer
//! site menus`. None has an input that names a site, and a menu or a link of
//! anywhere else is none at all.
//!
//! What they check and write is [`crate::services::menu_edit`]. The menu
//! screens (`routes::admin_menu`) save through these tools.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::builtin::{internal, write_error};
use super::definition::{Description, Effect, Tool, ToolContext};
use super::error::ToolError;
use super::registry::{Registry, RegistryError};
use crate::menu::entries::{self, EntryOverride, MainHasEntries, Shown};
use crate::models::stage::LIVE_STAGE_ID;
use crate::models::{Item, Menu, MenuLink};
use crate::services::menu_edit::{self, CORE_PLUGIN, LinkFields, MenuError, MenuFields};
use crate::services::site_menu::{ADMINISTER_MENUS, ADMINISTER_SITE_MENUS};
use crate::services::tile_edit::Problem;

/// The name of the list.
pub const MENU_LIST: &str = "menu_list";
/// The name of the read of one menu and its links.
pub const MENU_GET: &str = "menu_get";
/// The name of the add.
pub const MENU_CREATE: &str = "menu_create";
/// The name of the change.
pub const MENU_UPDATE: &str = "menu_update";
/// The name of the delete.
pub const MENU_DELETE: &str = "menu_delete";
/// The name of the add of a link.
pub const MENU_LINK_CREATE: &str = "menu_link_create";
/// The name of the change of a link.
pub const MENU_LINK_UPDATE: &str = "menu_link_update";
/// The name of the delete of a link.
pub const MENU_LINK_DELETE: &str = "menu_link_delete";

/// The name of the change of an entry a plugin put in a menu.
pub const MENU_OVERRIDE_SET: &str = "menu_override_set";

/// Register the menu tools.
pub(super) fn register(registry: &mut Registry) -> Result<(), RegistryError> {
    registry.register(menu_list())?;
    registry.register(menu_get())?;
    registry.register(menu_create())?;
    registry.register(menu_update())?;
    registry.register(menu_delete())?;
    registry.register(menu_link_create())?;
    registry.register(menu_link_update())?;
    registry.register(menu_link_delete())?;
    registry.register(menu_override_set())?;
    Ok(())
}

/// The refusal of a change with something wrong with it. More than one
/// problem is one `pointer (code): message` segment each, as the item field
/// check answers.
fn refused(problems: &[Problem]) -> ToolError {
    let message = |problem: &Problem| problem.message.text(None, "en");
    match problems {
        [] => ToolError::invalid("", "nothing to save"),
        [only] => ToolError::invalid(format!("/{}", only.field), message(only)),
        [first, ..] => ToolError::invalid(
            format!("/{}", first.field),
            problems
                .iter()
                .map(|problem| format!("/{} (invalid): {}", problem.field, message(problem)))
                .collect::<Vec<_>>()
                .join("; "),
        ),
    }
}

/// `error` as a tool answers it; `missing` is what was not found.
fn menu_error(error: MenuError, missing: &str) -> ToolError {
    match error {
        MenuError::Invalid(problems) => refused(&problems),
        MenuError::NotFound => ToolError::not_found(missing),
        MenuError::Refused(why) => ToolError::conflict(why.text(None, "en"), None),
        // A gate of the item the link is.
        MenuError::Failed(e) => write_error(e),
    }
}

const NO_MENU: &str = "no such menu";
const NO_LINK: &str = "no such menu link";
const NO_ENTRY: &str = "no such menu, or no such entry of a plugin in it";

/// One menu.
#[derive(Debug, Serialize, JsonSchema)]
struct MenuOutput {
    /// Its machine name, which its links and tiles name; it never changes.
    name: String,
    /// The name people see.
    label: String,
    /// What it is for.
    description: String,
    /// How many levels its links may nest.
    max_depth: i32,
}

impl From<Menu> for MenuOutput {
    fn from(menu: Menu) -> Self {
        Self {
            name: menu.name,
            label: menu.label,
            description: menu.description,
            max_depth: menu.max_depth,
        }
    }
}

/// One link.
#[derive(Debug, Serialize, JsonSchema)]
struct LinkOutput {
    /// The link's id.
    id: Uuid,
    /// The menu it is in.
    menu_name: String,
    /// The text it shows.
    title: String,
    /// Where it leads.
    path: String,
    /// The link it nests under; absent at the top level.
    #[serde(skip_serializing_if = "Option::is_none")]
    parent_id: Option<Uuid>,
    /// Its place among the links beside it: a lower weight comes first.
    weight: i32,
    /// Whether it is kept and not shown.
    hidden: bool,
    /// Whether it can be changed: false for a link a plugin owns.
    editable: bool,
}

impl From<MenuLink> for LinkOutput {
    fn from(link: MenuLink) -> Self {
        Self {
            editable: link.plugin == CORE_PLUGIN,
            id: link.id,
            menu_name: link.menu_name,
            title: link.title,
            path: link.path,
            parent_id: link.parent_id,
            weight: link.weight,
            hidden: link.hidden,
        }
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ListInput {}

#[derive(Debug, Serialize, JsonSchema)]
struct ListOutput {
    /// The menus: the ones every site has, then the others by label.
    menus: Vec<MenuOutput>,
}

fn menu_list() -> Tool {
    Tool::new(
        MENU_LIST,
        "List the menus",
        "Every menu of this site, with links or without, with its label and what it is for. A \
         tile of the type menu shows one; menu_get reads its links.",
        Effect::Read,
        ADMINISTER_MENUS,
        |ctx: ToolContext, _input: ListInput| async move {
            let menus = Menu::list(ctx.state.db()).await.map_err(internal)?;
            Ok(ListOutput {
                menus: menus.into_iter().map(MenuOutput::from).collect(),
            })
        },
    )
    .on_a_site(ADMINISTER_SITE_MENUS)
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct NameInput {
    /// The menu's machine name.
    name: String,
}

#[derive(Debug, Serialize, JsonSchema)]
struct GetOutput {
    #[serde(flatten)]
    menu: MenuOutput,
    /// Its links on the live site, by weight and then title.
    links: Vec<LinkOutput>,
    /// The entries plugins put in it, each after the one it is under. On a site without
    /// links in `main`, visitors see these there.
    entries: Vec<EntryOutput>,
    /// What this site says of entries it cannot change now, for example because their plugin
    /// is off or gone. It counts again as soon as the site can.
    unused_overrides: Vec<OverrideOutput>,
}

/// One entry a plugin put in a menu, as it is drawn.
#[derive(Debug, Serialize, JsonSchema)]
struct EntryOutput {
    /// The path its plugin registered, which names it.
    path: String,
    /// The plugin.
    plugin: String,
    /// The text it shows.
    title: String,
    /// The path of the entry it is under, "" at the top level; absent when that is an entry
    /// this site cannot change, which is not in this list.
    #[serde(skip_serializing_if = "Option::is_none")]
    parent: Option<String>,
    /// Its place among the entries beside it: a lower weight comes first.
    weight: i32,
    /// Whether it is drawn, for who may open its page and those above it: false for one that
    /// is hidden, and for one under an entry that is not drawn.
    shown: bool,
    /// What this site says of it; absent when all is as the plugin says.
    #[serde(rename = "override", skip_serializing_if = "Option::is_none")]
    says: Option<EntryOverride>,
}

/// What this site says of one entry.
#[derive(Debug, Serialize, JsonSchema)]
struct OverrideOutput {
    /// The path of the entry.
    path: String,
    /// What is said of it; absent when all is as the plugin says.
    #[serde(rename = "override", skip_serializing_if = "Option::is_none")]
    says: Option<EntryOverride>,
}

fn menu_get() -> Tool {
    Tool::new(
        MENU_GET,
        "Read a menu",
        "One menu of this site and its links on the live site: each link's text, where it leads, \
         the link it nests under, its weight and whether it is hidden. Also the entries plugins \
         put in it, which menu_override_set renames, moves and hides.",
        Effect::Read,
        ADMINISTER_MENUS,
        |ctx: ToolContext, input: NameInput| async move {
            let pool = ctx.state.db();
            let menu = Menu::find(pool, &input.name)
                .await
                .map_err(internal)?
                .ok_or_else(|| ToolError::not_found(NO_MENU))?;
            let links = MenuLink::find_by_menu_and_stage(pool, &menu.name, LIVE_STAGE_ID)
                .await
                .map_err(internal)?;
            let (registry, main) = (ctx.state.menu_registry(), MainHasEntries::on(&ctx.state));
            let overrides = entries::overrides_in(&menu.settings);
            let listed = entries::entries_of(registry, &menu.name, main, &overrides);
            let entries = listed
                .iter()
                .map(|entry| EntryOutput {
                    path: entry.plugin_says.path.clone(),
                    plugin: entry.plugin_says.plugin.clone(),
                    title: entry.title.clone(),
                    parent: match entry.parent.as_deref() {
                        None => Some(String::new()),
                        Some(parent) => entries::listed(&listed, parent)
                            .map(|above| above.plugin_says.path.clone()),
                    },
                    weight: entry.weight,
                    shown: entry.shown == Shown::Yes,
                    says: Some(entry.says.clone()).filter(|says| !says.is_empty()),
                })
                .collect();
            let unused_overrides = entries::unused(registry, &menu.name, main, &overrides)
                .into_iter()
                .map(|(path, says)| OverrideOutput {
                    path: path.to_string(),
                    says: Some(says.clone()),
                })
                .collect();
            Ok(GetOutput {
                menu: menu.into(),
                links: links.into_iter().map(LinkOutput::from).collect(),
                entries,
                unused_overrides,
            })
        },
    )
    .on_a_site(ADMINISTER_SITE_MENUS)
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct MenuInput {
    /// The menu's machine name: lowercase letters, digits and underscores. It
    /// never changes.
    name: String,
    #[serde(flatten)]
    fields: MenuFields,
}

fn menu_create() -> Tool {
    Tool::new(
        MENU_CREATE,
        "Add a menu",
        "Add an empty menu to this site. The machine name and the label are required. Visitors \
         see it once it has links (menu_link_create) and a tile of the type menu shows it \
         (tile_create).",
        Effect::Write,
        ADMINISTER_MENUS,
        |ctx: ToolContext, input: MenuInput| async move {
            menu_edit::create_menu(&ctx.state, &ctx.user, &input.name, &input.fields)
                .await
                .map(MenuOutput::from)
                .map_err(|e| menu_error(e, NO_MENU))
        },
    )
    .on_a_site(ADMINISTER_SITE_MENUS)
    .with_describe(|ctx: ToolContext, input: MenuInput| async move {
        // A change that could only be refused never waits for a reviewer.
        let problems = menu_edit::create_menu_problems(ctx.state.db(), &input.name, &input.fields)
            .await
            .map_err(internal)?;
        if !problems.is_empty() {
            return Err(refused(&problems));
        }
        Ok(Description {
            summary: format!(
                "Add the menu \"{}\".",
                input.fields.label.as_deref().unwrap_or_default().trim()
            ),
            details: serde_json::to_value(&input).map_err(ToolError::internal)?,
        })
    })
}

/// The menu `name` of here.
async fn find_menu(ctx: &ToolContext, name: &str) -> Result<Menu, ToolError> {
    Menu::find(ctx.state.db(), name)
        .await
        .map_err(internal)?
        .ok_or_else(|| ToolError::not_found(NO_MENU))
}

fn menu_update() -> Tool {
    Tool::new(
        MENU_UPDATE,
        "Change a menu",
        "Change the label, the description or the number of levels of a menu of this site. A \
         field left out stays as it is. The machine name never changes.",
        Effect::Write,
        ADMINISTER_MENUS,
        |ctx: ToolContext, input: MenuInput| async move {
            menu_edit::update_menu(&ctx.state, &ctx.user, &input.name, &input.fields)
                .await
                .map(MenuOutput::from)
                .map_err(|e| menu_error(e, NO_MENU))
        },
    )
    .idempotent(true)
    .on_a_site(ADMINISTER_SITE_MENUS)
    .with_describe(|ctx: ToolContext, input: MenuInput| async move {
        let menu = find_menu(&ctx, &input.name).await?;
        let problems = menu_edit::update_menu_problems(&input.fields);
        if !problems.is_empty() {
            return Err(refused(&problems));
        }
        Ok(Description {
            summary: format!("Change the menu \"{}\".", menu.label),
            details: serde_json::to_value(&input).map_err(ToolError::internal)?,
        })
    })
}

fn menu_delete() -> Tool {
    Tool::new(
        MENU_DELETE,
        "Delete a menu",
        "Delete a menu of this site. Refused while it has a link, on the live site or on a \
         stage, and while a tile shows it; the refusal says which. The menus every site has \
         cannot be deleted.",
        Effect::Destructive,
        ADMINISTER_MENUS,
        |ctx: ToolContext, input: NameInput| async move {
            menu_edit::delete_menu(&ctx.state, &ctx.user, &input.name)
                .await
                .map_err(|e| menu_error(e, NO_MENU))?;
            Ok(NameOutput { name: input.name })
        },
    )
    .on_a_site(ADMINISTER_SITE_MENUS)
    .with_describe(|ctx: ToolContext, input: NameInput| async move {
        let (menu, refusal) = menu_edit::delete_menu_refusal(ctx.state.db(), &input.name)
            .await
            .map_err(|e| menu_error(e, NO_MENU))?;
        if let Some(why) = refusal {
            return Err(menu_error(MenuError::Refused(Box::new(why)), NO_MENU));
        }
        Ok(Description {
            summary: format!("Delete the menu \"{}\".", menu.label),
            details: serde_json::json!({ "name": menu.name }),
        })
    })
}

#[derive(Debug, Serialize, JsonSchema)]
struct NameOutput {
    /// The machine name of the menu that is gone.
    name: String,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct LinkCreateInput {
    /// The machine name of the menu the link goes in.
    menu_name: String,
    #[serde(flatten)]
    fields: LinkFields,
}

fn menu_link_create() -> Tool {
    Tool::new(
        MENU_LINK_CREATE,
        "Add a menu link",
        "Add a link to a menu of this site, on the live site. A title is required, and a path or \
         a page. The path is a path of this site beginning with one slash, or a whole address \
         beginning with https://, http://, mailto: or tel:. The link follows a page at \
         whatever address it has.",
        Effect::Write,
        ADMINISTER_MENUS,
        |ctx: ToolContext, input: LinkCreateInput| async move {
            menu_edit::create_link(&ctx.state, &ctx.user, &input.menu_name, &input.fields)
                .await
                .map(LinkOutput::from)
                .map_err(|e| menu_error(e, NO_MENU))
        },
    )
    .on_a_site(ADMINISTER_SITE_MENUS)
    .with_describe(|ctx: ToolContext, input: LinkCreateInput| async move {
        let pool = ctx.state.db();
        if !menu_edit::takes_links(pool, &input.menu_name)
            .await
            .map_err(internal)?
        {
            return Err(ToolError::not_found(NO_MENU));
        }
        let problems =
            menu_edit::link_problems(&ctx.state, &ctx.user, &input.menu_name, None, &input.fields)
                .await
                .map_err(internal)?;
        if !problems.is_empty() {
            return Err(refused(&problems));
        }
        let leads = match &input.fields.page {
            Some(page) => format!("the page {}", page.trim()),
            None => input
                .fields
                .path
                .as_deref()
                .unwrap_or_default()
                .trim()
                .to_string(),
        };
        Ok(Description {
            summary: format!(
                "Add the link \"{}\" to {leads} in the menu {}.",
                input.fields.title.as_deref().unwrap_or_default().trim(),
                input.menu_name,
            ),
            details: serde_json::to_value(&input).map_err(ToolError::internal)?,
        })
    })
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct LinkUpdateInput {
    /// The link's id.
    id: Uuid,
    #[serde(flatten)]
    fields: LinkFields,
    /// The revision the change was decided on: refused when the link was saved
    /// since. Left out, the change is made to the link as it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    revision: Option<Uuid>,
}

fn menu_link_update() -> Tool {
    Tool::new(
        MENU_LINK_UPDATE,
        "Change a menu link",
        "Change a link in a menu of this site: its text, where it leads, the link it nests \
         under, its weight, whether it is hidden, or a field this site added. A field left out \
         stays as it is, and so does where the link leads when the path is the one it has \
         already, unless as_written is true. The link \
         stays in its menu. A link a plugin owns cannot be changed.",
        Effect::Write,
        ADMINISTER_MENUS,
        |ctx: ToolContext, input: LinkUpdateInput| async move {
            menu_edit::update_link(
                &ctx.state,
                &ctx.user,
                input.id,
                &input.fields,
                input.revision,
            )
            .await
            .map(LinkOutput::from)
            .map_err(|e| menu_error(e, NO_LINK))
        },
    )
    .idempotent(true)
    .on_a_site(ADMINISTER_SITE_MENUS)
    .with_describe(|ctx: ToolContext, input: LinkUpdateInput| async move {
        let pool = ctx.state.db();
        let link = menu_edit::editable_link(pool, input.id)
            .await
            .map_err(|e| menu_error(e, NO_LINK))?;
        let item = Item::find_by_id(pool, input.id)
            .await
            .map_err(internal)?
            .ok_or_else(|| ToolError::not_found(NO_LINK))?;
        let before = Some((&link, &item));
        let problems = menu_edit::link_problems(
            &ctx.state,
            &ctx.user,
            &link.menu_name,
            before,
            &input.fields,
        )
        .await
        .map_err(internal)?;
        if !problems.is_empty() {
            return Err(refused(&problems));
        }
        Ok(Description {
            summary: format!(
                "Change the link \"{}\" in the menu {}.",
                link.title, link.menu_name
            ),
            details: serde_json::to_value(&input).map_err(ToolError::internal)?,
        })
    })
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct OverrideInput {
    /// The machine name of the menu the entry is in: main or account.
    menu_name: String,
    /// The path of the entry as menu_get gives it.
    path: String,
    /// The text it shows, the same in every language. Left out or "", as the plugin says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    /// Its place among the entries beside it: a lower weight comes first. Left out, as the
    /// plugin says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    weight: Option<i32>,
    /// The path of the entry of the same menu it is to be under, or "" for the top level.
    /// Left out, as the plugin says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    parent: Option<String>,
    /// false to keep it and what is under it out of the menu. Left out or true, as the
    /// plugin says: an entry a plugin keeps out of menus is not put in one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    shown: Option<bool>,
}

impl OverrideInput {
    fn says(&self) -> EntryOverride {
        EntryOverride {
            title: self.title.clone(),
            weight: self.weight,
            parent: self.parent.clone(),
            shown: self.shown,
        }
    }
}

fn menu_override_set() -> Tool {
    Tool::new(
        MENU_OVERRIDE_SET,
        "Rename, move or hide an entry of a plugin",
        "Say how an entry a plugin put in a menu of this site looks: its text, its weight, the \
         entry it is under, whether it is shown. This states all of it: what is left out is as \
         the plugin says, and with nothing but the path everything is. The page behind the \
         entry stays as it is, and so does who may open it.",
        Effect::Write,
        ADMINISTER_MENUS,
        |ctx: ToolContext, input: OverrideInput| async move {
            let (menu, path) = (&input.menu_name, &input.path);
            let stored = menu_edit::set_override(&ctx.state, &ctx.user, menu, path, &input.says())
                .await
                .map_err(|e| menu_error(e, NO_ENTRY))?;
            Ok(OverrideOutput {
                path: input.path,
                says: Some(stored).filter(|says| !says.is_empty()),
            })
        },
    )
    .idempotent(true)
    .on_a_site(ADMINISTER_SITE_MENUS)
    .with_describe(|ctx: ToolContext, input: OverrideInput| async move {
        let menu = Menu::find(ctx.state.db(), &input.menu_name)
            .await
            .map_err(internal)?
            .ok_or_else(|| ToolError::not_found(NO_ENTRY))?;
        let says = input.says();
        let problems = menu_edit::override_problems(&ctx.state, &menu, &input.path, &says)
            .map_err(|e| menu_error(e, NO_ENTRY))?;
        if !problems.is_empty() {
            return Err(refused(&problems));
        }
        let what = if says.is_empty() {
            "Show as its plugin says"
        } else {
            "Change"
        };
        Ok(Description {
            summary: format!(
                "{what}: the entry {} in the menu {}.",
                input.path, menu.label
            ),
            details: serde_json::to_value(&input).map_err(ToolError::internal)?,
        })
    })
}

#[derive(Debug, Deserialize, JsonSchema)]
struct LinkIdInput {
    /// The link's id.
    id: Uuid,
}

#[derive(Debug, Serialize, JsonSchema)]
struct LinkDeleteOutput {
    /// The id of the link that is gone.
    id: Uuid,
}

fn menu_link_delete() -> Tool {
    Tool::new(
        MENU_LINK_DELETE,
        "Delete a menu link",
        "Delete a link from a menu of this site. The links under it move up to its own parent. \
         A link a plugin owns cannot be deleted. To hide a link and keep it, change it to \
         hidden true instead.",
        Effect::Destructive,
        ADMINISTER_MENUS,
        |ctx: ToolContext, input: LinkIdInput| async move {
            menu_edit::delete_link(&ctx.state, &ctx.user, input.id)
                .await
                .map_err(|e| menu_error(e, NO_LINK))?;
            Ok(LinkDeleteOutput { id: input.id })
        },
    )
    .on_a_site(ADMINISTER_SITE_MENUS)
    .with_describe(|ctx: ToolContext, input: LinkIdInput| async move {
        let link = menu_edit::editable_link(ctx.state.db(), input.id)
            .await
            .map_err(|e| menu_error(e, NO_LINK))?;
        Ok(Description {
            summary: format!(
                "Delete the link \"{}\" from the menu {}.",
                link.title, link.menu_name
            ),
            details: serde_json::json!({
                "id": link.id,
                "menu_name": link.menu_name,
                "path": link.path,
            }),
        })
    })
}
