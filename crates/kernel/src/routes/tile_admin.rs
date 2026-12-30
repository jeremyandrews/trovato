//! Admin CRUD routes for the tile (block) subsystem.
//!
//! The screens are one set for every kind of host. On the network host and a
//! single site they ask for `administer site`; on a site's own host they show
//! that site's tiles to a holder of `administer site tiles`
//! ([`tile_edit::permission_here`]). They check with
//! [`crate::services::tile_edit`] and save through the tools of
//! [`crate::tools::tile_ops`].
//!
//! Every form here (add, edit, delete) is built and checked through
//! `FormService` (`routes::admin_form`).

use axum::extract::{Path, State};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use axum::{Form, Router};
use tower_sessions::Session;
use uuid::Uuid;

use crate::content::submission::PostedForm;
use crate::form::{FormElement, ValidationError};
use crate::i18n::UiMessage;
use crate::middleware::language::NO_LANGUAGE;
use crate::models::tile::{
    GATHER_TILE_DEFAULT_ITEMS, SECTION_MENU_DEFAULT_MIN, SECTION_MENU_LEVEL_ERROR,
    TITLE_HEADING_DEFAULT, Tile, gather_tile_hides_title, gather_tile_items,
    gather_tile_route_args, parse_gather_tile_items, parse_section_menu_min, section_menu_settings,
    switcher_languages, tile_title_heading,
};
use crate::models::{Language, Menu, User};
use crate::services::people::site;
use crate::services::tile_edit::{self, DEFAULT_FORMAT, DEFAULT_MENU, TILE_TYPES, TileFields};
use crate::state::AppState;
use crate::tools::ToolError;
use crate::tools::tile_ops::{TILE_CREATE, TILE_DELETE, TILE_UPDATE};

use super::admin_form;
use super::helpers::{
    render_admin_template, render_not_found, render_server_error, require_permission,
};
use super::web_tool;

/// The listing, and where every form here returns.
pub(super) const BASE: &str = "/admin/structure/tiles";

/// The add and edit form.
const TILE_FORM_ID: &str = "tile_form";

/// The delete confirmation form.
const DELETE_FORM_ID: &str = "tile_delete_form";

// -------------------------------------------------------------------------
// Form data
// -------------------------------------------------------------------------

/// What the tile form shows or was sent: each field as typed, so a refused
/// submission is shown again exactly as it came.
#[derive(Debug, Clone, Default)]
struct TileFormData {
    /// The tile's machine name (fixed once the tile exists).
    machine_name: String,
    /// The tile's label.
    label: String,
    /// The region the tile is shown in.
    region: String,
    /// The kind of tile, which decides what its config holds.
    tile_type: String,
    /// A `custom_html` tile's body.
    body: String,
    /// A `custom_html` tile's text format.
    format: String,
    /// A `menu` tile's menu machine name.
    menu_name: String,
    /// How a `menu` tile shows its menu: blank for the menu itself, or one
    /// of the docs displays ([`crate::services::tile::DOCS_DISPLAYS`]).
    menu_display: String,
    /// A `gather_query` tile's query id.
    query_id: String,
    /// A `gather_query` tile's row count, as typed; blank for the default.
    items: String,
    /// Whether a `gather_query` tile runs its gather with the arguments of
    /// the gather route page it is shown on.
    route_args: bool,
    /// Whether a `gather_query` tile leaves its title out when its gather has
    /// no rows.
    hide_title_when_empty: bool,
    /// The heading the tile's title is: `h2`, `h3`, `h4`, or `none` for a
    /// tile that shows no title.
    title_heading: String,
    /// A `search_form` tile's visible label. Blank for "Search".
    search_label: String,
    /// A `search_form` tile's placeholder text. Blank for "Search…".
    search_placeholder: String,
    /// The languages ticked for a `language_switcher` tile, by code; none for
    /// every language.
    languages: Vec<String>,
    /// A `section_menu` tile's deepest heading level, as chosen: "2" or "3".
    section_levels: String,
    /// A `section_menu` tile's fewest sections, as typed; blank for the
    /// default.
    section_min: String,
    /// The tile's weight in its region, as typed.
    weight: String,
    /// Whether the tile is active.
    status: bool,
    /// "Show to" from the form: "" (everyone), "anonymous" or "authenticated".
    audience: String,
    /// Comma-separated content-type machine names (B186): blank for "every
    /// page", else only a page showing an item of one of these types. Typed
    /// so on the network's form; a site's own form has a box for each type.
    item_types: String,
}

/// The choices the tile form offers, by name: value and English label,
/// translated by the select template.
const TILE_CHOICES: &[(&str, &[(&str, &str)])] = &[
    (
        "menu_display_options",
        &[
            ("", "The menu"),
            ("main_nav", "Navigation bar"),
            ("footer_nav", "Row of links"),
            ("social_nav", "Social icons"),
            ("legal_nav", "Small print"),
            ("utility_nav", "Top bar links"),
            ("account_nav", "Account links"),
            ("docs_tree", "Docs tree"),
            ("docs_pager", "Previous and next links"),
            ("page_contents", "On this page"),
        ],
    ),
    (
        "section_levels_options",
        &[
            ("2", "Second level headings"),
            ("3", "Second and third level headings"),
        ],
    ),
    (
        "title_heading_options",
        &[
            ("h2", "Heading 2"),
            ("h3", "Heading 3"),
            ("h4", "Heading 4"),
            ("none", "No title"),
        ],
    ),
    (
        "audience_options",
        &[
            ("", "Everyone"),
            ("anonymous", "Anonymous visitors only"),
            ("authenticated", "Signed-in users only"),
        ],
    ),
];

/// The options of the choice list `key` in [`TILE_CHOICES`], for a select.
fn choices(key: &str) -> Vec<(String, String)> {
    TILE_CHOICES
        .iter()
        .find(|(name, _)| *name == key)
        .map(|(_, options)| {
            options
                .iter()
                .map(|(value, label)| ((*value).to_string(), (*label).to_string()))
                .collect()
        })
        .unwrap_or_default()
}

/// `options`, and, when `stored` is a value they lack, that one too, marked
/// with `why`: what a tile already has stays chosen until somebody chooses
/// another.
fn keeping(
    mut options: Vec<(String, String)>,
    stored: &str,
    why: impl Fn(&str) -> String,
) -> Vec<(String, String)> {
    if !stored.is_empty() && !options.iter().any(|(value, _)| value == stored) {
        options.push((stored.to_string(), why(stored)));
    }
    options
}

/// The regions the tile form offers: the regions the active theme declares,
/// by label, then `stored`, the tile's own, when the theme does not declare
/// it, so editing a tile placed under another theme keeps its place.
fn region_choices(state: &AppState, stored: &str) -> Vec<(String, String)> {
    let regions = state.theme().front_regions(tile_edit::tenant_here());
    keeping(
        regions.into_iter().map(|r| (r.name, r.label)).collect(),
        stored,
        |region| format!("{region} (not shown by this theme)"),
    )
}

/// The content type machine names in the form's `item_types` text:
/// comma-separated, blank entries dropped.
fn split_item_types(typed: &str) -> Vec<String> {
    typed
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .collect()
}

/// The languages a `language_switcher` tile can choose, by name: the
/// network's, in its order, without "no language", then each of `chosen` the
/// network lacks, marked, so saving a tile that names one keeps it.
async fn language_choices(state: &AppState, chosen: &[String]) -> Vec<(String, String)> {
    let named = Language::list_all(state.db()).await.unwrap_or_else(|e| {
        tracing::warn!(error = %e, "failed to read the languages' names");
        Vec::new()
    });
    let mut options: Vec<(String, String)> = state
        .known_languages()
        .iter()
        .filter(|code| *code != NO_LANGUAGE)
        .map(|code| {
            let label = named
                .iter()
                .find(|language| language.id == *code)
                .map_or(code, |language| &language.label);
            (code.clone(), label.clone())
        })
        .collect();
    for code in chosen {
        if !options.iter().any(|(offered, _)| offered == code) {
            options.push((code.clone(), format!("{code} (not a language here)")));
        }
    }
    options
}

impl TileFormData {
    /// The form's values for a new tile: an active custom HTML tile in the
    /// sidebar, the gather default row count. A theme without a sidebar offers
    /// its first region, and somebody who may not use the default text format
    /// the first one they may.
    fn for_new_tile(state: &AppState, viewer: &crate::tap::UserContext) -> Self {
        let first = |options: Vec<String>, wanted: &str| {
            if options.iter().any(|option| option == wanted) {
                return wanted.to_string();
            }
            options.into_iter().next().unwrap_or_default()
        };
        let regions = state.theme().front_regions(tile_edit::tenant_here());
        let formats = tile_edit::formats(viewer);
        Self {
            region: first(regions.into_iter().map(|r| r.name).collect(), "sidebar"),
            tile_type: "custom_html".to_string(),
            format: first(
                formats.into_iter().map(|(f, _)| f).collect(),
                DEFAULT_FORMAT,
            ),
            menu_name: DEFAULT_MENU.to_string(),
            items: GATHER_TILE_DEFAULT_ITEMS.to_string(),
            title_heading: "h2".to_string(),
            section_levels: "2".to_string(),
            section_min: SECTION_MENU_DEFAULT_MIN.to_string(),
            weight: "0".to_string(),
            status: true,
            ..Self::default()
        }
    }

    /// The form's values for `tile` as stored.
    fn from_tile(tile: &Tile) -> Self {
        let config = |key: &str, default: &str| {
            tile.config
                .get(key)
                .and_then(|v| v.as_str())
                .unwrap_or(default)
                .to_string()
        };
        let section_menu = section_menu_settings(&tile.config).unwrap_or_default();
        Self {
            machine_name: tile.machine_name.clone(),
            label: tile.label.clone(),
            region: tile.region.clone(),
            tile_type: tile.tile_type.clone(),
            body: config("body", ""),
            format: config("format", DEFAULT_FORMAT),
            menu_name: config("menu_name", DEFAULT_MENU),
            menu_display: config("display", ""),
            query_id: config("query_id", ""),
            items: gather_tile_items(&tile.config)
                .unwrap_or(GATHER_TILE_DEFAULT_ITEMS)
                .to_string(),
            route_args: gather_tile_route_args(&tile.config),
            hide_title_when_empty: gather_tile_hides_title(&tile.config),
            title_heading: match tile_title_heading(&tile.config) {
                Ok(None) => "none".to_string(),
                level => format!("h{}", level.ok().flatten().unwrap_or(TITLE_HEADING_DEFAULT)),
            },
            search_label: config("label", ""),
            search_placeholder: config("placeholder", ""),
            languages: switcher_languages(&tile.config).unwrap_or_default(),
            section_levels: section_menu.max_level.to_string(),
            section_min: section_menu.min_sections.to_string(),
            weight: tile.weight.to_string(),
            status: tile.status == 1,
            audience: tile
                .visibility
                .get("audience")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            item_types: tile_edit::item_types_of(&tile.visibility).join(", "),
        }
    }

    /// What the tile form posted.
    fn from_posted(posted: &PostedForm) -> Self {
        let value = |name: &str| posted.get(name).unwrap_or_default().to_string();
        Self {
            machine_name: value("machine_name"),
            label: value("label"),
            region: value("region"),
            tile_type: value("tile_type"),
            body: value("body"),
            format: value("format"),
            menu_name: value("menu_name"),
            menu_display: value("menu_display"),
            query_id: value("query_id"),
            items: value("items"),
            route_args: posted.get("route_args").is_some(),
            hide_title_when_empty: posted.get("hide_title_when_empty").is_some(),
            title_heading: value("title_heading"),
            search_label: value("search_label"),
            search_placeholder: value("search_placeholder"),
            languages: posted
                .checkbox_values("languages")
                .into_iter()
                .map(str::to_string)
                .collect(),
            section_levels: value("section_levels"),
            section_min: value("section_min"),
            weight: value("weight"),
            status: posted.get("status").is_some(),
            audience: value("audience"),
            item_types: if site().is_some() {
                posted.checkbox_values("item_types").join(", ")
            } else {
                value("item_types")
            },
        }
    }

    /// The change the form asks for, in the fields of the type it chose, and
    /// an error at each number that is not one. `editing` is the tile being
    /// edited: a field its form did not send, as a browser does not send one
    /// it was shown disabled, stays as it is.
    fn fields(
        &self,
        posted: &PostedForm,
        editing: Option<&Tile>,
    ) -> (TileFields, Vec<ValidationError>) {
        let mut errors = Vec::new();
        let sent = |name: &str, value: &str| posted.get(name).map(|_| value.to_string());
        let or_default = |name: &str, value: &str, default: &str| {
            sent(name, if value.is_empty() { default } else { value })
        };
        let mut fields = TileFields {
            label: Some(self.label.clone()),
            region: Some(self.region.clone()),
            title_heading: sent("title_heading", &self.title_heading),
            tile_type: sent("tile_type", &self.tile_type),
            active: Some(self.status),
            audience: Some(self.audience.trim().to_string()),
            item_types: Some(split_item_types(&self.item_types)),
            ..TileFields::default()
        };
        let mut number = |field: &str, read: Result<u32, &'static str>| {
            read.map_err(|message| errors.push(ValidationError::field(field, message)))
                .ok()
        };
        match fields
            .tile_type
            .as_deref()
            .or(editing.map(|tile| tile.tile_type.as_str()))
            .unwrap_or_default()
        {
            "custom_html" => {
                fields.body = sent("body", &self.body);
                fields.format = or_default("format", &self.format, DEFAULT_FORMAT);
            }
            "menu" => {
                fields.menu_name = or_default("menu_name", &self.menu_name, DEFAULT_MENU);
                fields.menu_display = Some(self.menu_display.clone());
            }
            "gather_query" => {
                fields.query_id = Some(self.query_id.trim().to_string());
                fields.items = number("items", parse_gather_tile_items(&self.items));
                fields.route_args = Some(self.route_args);
                fields.hide_title_when_empty = Some(self.hide_title_when_empty);
            }
            "search_form" => {
                fields.search_label = Some(self.search_label.clone());
                fields.search_placeholder = Some(self.search_placeholder.clone());
            }
            "section_menu" => {
                fields.section_levels = number(
                    "section_levels",
                    match self.section_levels.trim() {
                        "" | "2" => Ok(2),
                        "3" => Ok(3),
                        _ => Err(SECTION_MENU_LEVEL_ERROR),
                    },
                );
                fields.section_min =
                    number("section_min", parse_section_menu_min(&self.section_min));
            }
            "language_switcher" => fields.languages = Some(self.languages.clone()),
            _ => {}
        }
        let weight = self.weight.trim();
        fields.weight = if weight.is_empty() {
            Some(0)
        } else {
            weight
                .parse()
                .map_err(|_| {
                    errors.push(ValidationError::field(
                        "weight",
                        "Weight must be a whole number.",
                    ));
                })
                .ok()
        };
        (fields, errors)
    }
}

/// The form's fields in the order it shows them, which the errors above it
/// follow.
const FIELD_ORDER: [&str; 21] = [
    "machine_name",
    "label",
    "title_heading",
    "region",
    "tile_type",
    "body",
    "format",
    "menu_name",
    "menu_display",
    "query_id",
    "items",
    "route_args",
    "hide_title_when_empty",
    "search_label",
    "search_placeholder",
    "languages",
    "section_levels",
    "section_min",
    "audience",
    "item_types",
    "weight",
];

/// `errors` with the `problems` of the change, in the order of the form.
fn in_form_order(
    mut errors: Vec<ValidationError>,
    problems: Vec<tile_edit::Problem>,
    words: impl Fn(&UiMessage) -> String,
) -> Vec<ValidationError> {
    errors.extend(
        problems
            .into_iter()
            .map(|problem| ValidationError::field(problem.field, words(&problem.message))),
    );
    errors.sort_by_key(|error| {
        FIELD_ORDER
            .iter()
            .position(|field| error.field.as_deref() == Some(*field))
    });
    errors
}

/// The errors a tool's refusal is on the form, for one that arose after the
/// form's own check (another save took the machine name); `None` when it is
/// not the form's to show.
fn refused_at(error: &ToolError) -> Option<Vec<ValidationError>> {
    if let ToolError::InvalidInput { pointer, message } = error
        && let Some(field) = FIELD_ORDER
            .iter()
            .find(|field| pointer.strip_prefix('/') == Some(**field))
    {
        return Some(vec![ValidationError::field(*field, message.clone())]);
    }
    web_tool::form_errors(error)
}

// -------------------------------------------------------------------------
// Forms
// -------------------------------------------------------------------------

/// The opening of the group of fields one tile type has: admin-helpers.js
/// shows only the chosen type's group (`fields-<type>`); without JavaScript
/// every group is shown.
fn group_start(tile_type: &str) -> String {
    format!(r#"<div id="fields-{tile_type}" class="tile-type-fields">"#)
}

/// The close of a [`group_start`] group.
const GROUP_END: &str = "</div>";

/// A tile type whose only setting is a line of explanation: its group, the
/// words translated for this page.
fn description_group(tile_type: &str, html: &str) -> FormElement {
    FormElement::markup(format!(
        r#"{}<p class="description">{html}</p>{GROUP_END}"#,
        group_start(tile_type)
    ))
}

/// The AI chat settings page the chat tile's note leads to.
const AI_CHAT_PATH: &str = "/admin/system/ai-chat";

/// The add and edit form, showing `values`. `editing` is the tile being
/// edited, `None` for a new one. A tile whose text format `user` may not use
/// shows its body, format and type as they are stored, not to be changed.
async fn tile_form(
    state: &AppState,
    user: &User,
    editing: Option<&Tile>,
    values: &TileFormData,
) -> crate::form::Form {
    let action = match editing {
        Some(tile) => format!("{BASE}/{}/edit", tile.id),
        None => format!("{BASE}/add"),
    };
    let viewer = super::helpers::user_context_for(state, user).await;
    let text = super::admin_nav::AdminText::for_page(state, &viewer, &action).await;
    let stored = editing.map(TileFormData::from_tile).unwrap_or_default();
    let kept = editing.is_some_and(|tile| tile_edit::text_is_kept(&viewer, tile));
    let mut values = values.clone();
    if kept {
        values.tile_type = stored.tile_type.clone();
        values.body = stored.body.clone();
        values.format = stored.format.clone();
    }
    // A setting's stored value is the tile's own only while it has the type.
    let of_type = |tile_type: &str, value: &str| {
        if stored.tile_type == tile_type {
            value.to_string()
        } else {
            String::new()
        }
    };
    let not_offered = |value: &str| text.plain("{value} (not offered here)", &[("value", value)]);
    let region_options = region_choices(state, &stored.region);
    let type_options = keeping(
        tile_edit::tile_types(state)
            .await
            .into_iter()
            .map(|(value, label)| (value.to_string(), text.plain(label, &[])))
            .collect(),
        &stored.tile_type,
        |value| {
            let label = TILE_TYPES
                .iter()
                .find(|(known, _)| *known == value)
                .map_or_else(|| value.to_string(), |(_, label)| text.plain(label, &[]));
            not_offered(&label)
        },
    );
    let format_options = keeping(
        tile_edit::formats(&viewer),
        &of_type("custom_html", &stored.format),
        |value| {
            crate::content::text_format::get(value)
                .map_or_else(|| not_offered(value), |format| format.name)
        },
    );
    let menus = Menu::list(state.db()).await.unwrap_or_else(|e| {
        tracing::warn!(error = %e, "failed to read the menus");
        Vec::new()
    });
    let menu_options = keeping(
        menus
            .into_iter()
            .map(|menu| {
                let label = format!("{} ({})", menu.label, menu.name);
                (menu.name, label)
            })
            .collect(),
        &of_type("menu", &stored.menu_name),
        not_offered,
    );
    let gather_options = keeping(
        tile_edit::gathers(state)
            .into_iter()
            .map(|(id, label)| {
                let label = format!("{label} ({id})");
                (id, label)
            })
            .collect(),
        &of_type("gather_query", &stored.query_id),
        not_offered,
    );
    let language_options = language_choices(state, &stored.languages).await;
    let item_types = if site().is_some() {
        let options = split_item_types(&stored.item_types)
            .iter()
            .fold(tile_edit::content_types(state), |options, stored| {
                keeping(options, stored, not_offered)
            });
        FormElement::checkboxes(options)
            .description(
                "Show only on a page showing an item of one of these types. None ticked means every page.",
            )
            .default_value(serde_json::json!(split_item_types(&values.item_types)))
            .data_options()
    } else {
        FormElement::textfield()
            .description(
                "Show only on a page showing an item of one of these types, such as \
                 article, recipe. Blank for every page.",
            )
            .default_value(values.item_types.clone())
            .attribute("spellcheck", "false")
            .attribute("autocapitalize", "none")
    };
    let mut machine_name = FormElement::textfield()
        .title("Machine name")
        .description("Lowercase letters, numbers, and underscores only")
        .default_value(values.machine_name.clone())
        .required()
        .attribute("pattern", "[a-z0-9_]+")
        .attribute("spellcheck", "false")
        .attribute("autocapitalize", "none")
        .weight(0);
    if editing.is_some() {
        machine_name = machine_name.attribute("readonly", "readonly");
    }
    let mut tile_type = FormElement::select(type_options)
        .title("Type")
        .default_value(values.tile_type.clone())
        .required()
        .data_options()
        .weight(4);
    let mut body = FormElement::textarea(8)
        .title("Body")
        .default_value(values.body.clone())
        .prefix(group_start("custom_html"))
        .weight(5);
    let mut format = FormElement::select(format_options)
        .title("Text format")
        .default_value(values.format.clone())
        .required()
        .data_options()
        .suffix(GROUP_END)
        .weight(6);
    if kept {
        tile_type = tile_type
            .description("The type stays as it is, because the body does.")
            .disabled();
        body = body
            .description(
                "The body and its text format are read only: the format is one you may not use. You can change everything else, and the tile keeps them.",
            )
            .attribute("readonly", "readonly");
        format = format.disabled();
    }
    crate::form::Form::new(TILE_FORM_ID)
        .action(action)
        .element("machine_name", machine_name)
        .element(
            "label",
            FormElement::textfield()
                .title("Label")
                .default_value(values.label.clone())
                .required()
                .weight(1),
        )
        .element(
            "title_heading",
            FormElement::select(choices("title_heading_options"))
                .title("Title heading")
                .description(
                    "The heading level the label is shown at, so the page's headings follow one another in order. The title looks the same at every level.",
                )
                .default_value(values.title_heading.clone())
                .weight(2),
        )
        .element(
            "region",
            FormElement::select(region_options)
                .title("Region")
                .default_value(values.region.clone())
                .required()
                .weight(3),
        )
        .element("tile_type", tile_type)
        .element("body", body)
        .element("format", format)
        .element(
            "menu_name",
            FormElement::select(menu_options)
                .title("Menu")
                .description("The menu to show. A menu with no links shows nothing.")
                .default_value(values.menu_name.clone())
                .required()
                .data_options()
                .prefix(group_start("menu"))
                .weight(7),
        )
        .element(
            "menu_display",
            FormElement::select(choices("menu_display_options"))
                .title("Show as")
                .description(
                    "The docs displays show only on a page the menu links to: the menu as a tree with that page marked, links to the pages before and after it, or a list of its headings. From the navigation bar to the account links, a menu shows as the theme shows its standard ones: without a box, and with its title for screen readers only.",
                )
                .default_value(values.menu_display.clone())
                .suffix(GROUP_END)
                .weight(8),
        )
        .element(
            "query_id",
            FormElement::select(gather_options)
                .title("Gather")
                .description("The gather whose rows the tile lists. Each visitor sees the rows they may see.")
                .default_value(values.query_id.clone())
                .data_options()
                .prefix(group_start("gather_query"))
                .weight(9),
        )
        .element(
            "items",
            FormElement::input("number")
                .title("Items")
                .description("How many of the gather's rows the tile lists, from 1 to 50.")
                .default_value(values.items.clone())
                .attribute("min", "1")
                .attribute("max", "50")
                .attribute("step", "1")
                .weight(10),
        )
        .element(
            "route_args",
            FormElement::checkbox()
                .title("Use the page's route arguments")
                .description(
                    "On a gather route page, such as /trips/2031/05, run the gather with that page's arguments.",
                )
                .default_value(values.route_args)
                .weight(11),
        )
        .element(
            "hide_title_when_empty",
            FormElement::checkbox()
                .title("Hide the title when there is nothing to list")
                .description("Leaves the tile's title out while its gather has no rows.")
                .default_value(values.hide_title_when_empty)
                .suffix(GROUP_END)
                .weight(12),
        )
        .element(
            "search_label",
            FormElement::textfield()
                .title("Label")
                .description("The visible label above the search box. \"Search\" when blank.")
                .default_value(values.search_label.clone())
                .prefix(group_start("search_form"))
                .weight(13),
        )
        .element(
            "search_placeholder",
            FormElement::textfield()
                .title("Placeholder")
                .description(
                    "Placeholder text shown inside the empty search box. \"Search…\" when blank.",
                )
                .default_value(values.search_placeholder.clone())
                .suffix(GROUP_END)
                .weight(14),
        )
        .element(
            "chat_note",
            description_group("chat", &{
                let note = text.html(
                    "The chat widget will be rendered in this region. Its settings are on the AI chat page.",
                    &[],
                );
                // No link where the AI chat page does not exist.
                if super::admin_nav::path_exists_here(AI_CHAT_PATH) {
                    format!(
                        r#"{note} <a href="{AI_CHAT_PATH}">{}</a>"#,
                        text.html("Configure AI chat", &[])
                    )
                } else {
                    note
                }
            })
            .weight(15),
        )
        .element(
            "languages",
            FormElement::checkboxes(language_options)
                .title("Languages")
                .description(
                    "One link for each language ticked, to this same page in that language. None ticked means every language. The language being read is always shown, and the tile is hidden when only one is left.",
                )
                .default_value(serde_json::json!(values.languages))
                .data_options()
                .prefix(group_start("language_switcher"))
                .suffix(GROUP_END)
                .weight(16),
        )
        .element(
            "user_login_note",
            description_group(
                "user_login",
                &text.html(
                    "The login form, for visitors who are not signed in. It signs in through the login page and returns to the page the visitor was on. Not shown to signed-in users or on the login page.",
                    &[],
                ),
            )
            .weight(17),
        )
        .element(
            "section_levels",
            FormElement::select(choices("section_levels_options"))
                .title("Headings")
                .description(
                    "A menu of the sections of the page it is shown on, each a link to its heading, the one being read marked. It needs no menu of its own. Place it in the Sticky bar region to keep it in view as the page scrolls, or in any other region.",
                )
                .default_value(values.section_levels.clone())
                .prefix(group_start("section_menu"))
                .weight(18),
        )
        .element(
            "section_min",
            FormElement::input("number")
                .title("Fewest sections")
                .description("A page with fewer sections than this shows no menu. From 1 to 50.")
                .default_value(values.section_min.clone())
                .attribute("min", "1")
                .attribute("max", "50")
                .attribute("step", "1")
                .suffix(GROUP_END)
                .weight(19),
        )
        .element(
            "audience",
            FormElement::select(choices("audience_options"))
                .title("Show to")
                .description("Who may see this tile, regardless of its other visibility rules.")
                .default_value(values.audience.clone())
                .required()
                .weight(20),
        )
        .element(
            "item_types",
            item_types.title("Content types").weight(21),
        )
        .element(
            "weight",
            FormElement::input("number")
                .title("Weight")
                .default_value(values.weight.clone())
                .weight(22),
        )
        .element(
            "status",
            FormElement::checkbox()
                .title("Active")
                .default_value(values.status)
                .weight(23),
        )
        .element(
            "op",
            FormElement::submit("Save")
                .suffix(format!(
                    r#"<a href="{BASE}" class="button button--secondary">{}</a>"#,
                    text.html("Cancel", &[])
                ))
                .weight(25),
        )
}

/// Show the tile form with `values` and `errors`.
/// Where the translations of `tile` are, on a site that translates. Whoever is
/// on these screens may translate it: the rule of a tile item is the permission
/// that opens them ([`crate::access::tile`]).
fn translations_of(state: &AppState, tile: &Tile) -> Option<String> {
    let item = tile.placed.as_ref()?.tile_id;
    super::translation_home::offered(state).then(|| super::translation_home::languages_path(item))
}

/// The page of the add and the edit form.
async fn render_tile_form(
    state: &AppState,
    session: &Session,
    user: &User,
    editing: Option<&Tile>,
    values: &TileFormData,
    errors: &[ValidationError],
) -> Response {
    let form = tile_form(state, user, editing, values).await;
    let path = form.action.clone();
    let form_html = match admin_form::render(state, session, user, form, errors).await {
        Ok(html) => html,
        Err(response) => return response,
    };
    let viewer = super::helpers::user_context_for(state, user).await;
    let mut context = tera::Context::new();
    context.insert("form", &form_html);
    context.insert("editing", &editing.is_some());
    context.insert("label", &values.label);
    if let Some(translations) = editing.and_then(|tile| translations_of(state, tile)) {
        let tabs = serde_json::json!([
            { "title": "Edit", "path": &path, "active": true },
            { "title": "Translate", "path": translations, "active": false },
        ]);
        context.insert("local_tasks", &tabs);
    }
    context.insert("path", &path);
    render_admin_template(state, &viewer, "admin/tile-form.html", context).await
}

// -------------------------------------------------------------------------
// Handlers
// -------------------------------------------------------------------------

/// List all tiles.
///
/// GET /admin/structure/tiles
async fn list_tiles(
    State(state): State<AppState>,
    session: Session,
    axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Response {
    let user = match require_permission(&state, &session, tile_edit::permission_here()).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };

    // Tiles keep their render order (region, then weight), so the listing
    // is filtered and paged but has no sort.
    let query = super::admin_list::ListQuery::from_params(&params);
    let tiles: Vec<Tile> = Tile::list_all(state.db())
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|t| query.matches(&[&t.label, &t.machine_name, &t.tile_type, &t.region]))
        .collect();
    let total = i64::try_from(tiles.len()).unwrap_or(i64::MAX);
    let tiles = super::admin_list::page_of(&tiles, &query);

    // Group tiles by region
    let mut by_region: std::collections::BTreeMap<String, Vec<&Tile>> =
        std::collections::BTreeMap::new();
    for tile in &tiles {
        by_region.entry(tile.region.clone()).or_default().push(tile);
    }

    let list = query.view(total, tiles.len(), None);
    let forms = match super::admin_list::render_forms(
        &state,
        &session,
        &user,
        &list,
        BASE,
        "Filter tiles",
        "Label, machine name, type or region contains",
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
    context.insert("tiles", &tiles);
    context.insert("by_region", &by_region);
    let translations: std::collections::BTreeMap<String, String> = tiles
        .iter()
        .filter_map(|tile| Some((tile.id.to_string(), translations_of(&state, tile)?)))
        .collect();
    context.insert("translations", &translations);
    // Regions the active theme does not declare: their tiles are kept and
    // drawn again under a theme that does.
    let declared = state.theme().front_regions(tile_edit::tenant_here());
    let undeclared: Vec<&str> = by_region
        .keys()
        .map(String::as_str)
        .filter(|name| !declared.iter().any(|r| r.name == *name))
        .collect();
    context.insert("undeclared_regions", &undeclared);
    context.insert("path", BASE);

    render_admin_template(
        &state,
        &crate::routes::helpers::get_user_context(&session, &state).await,
        "admin/tiles.html",
        context,
    )
    .await
}

/// Show add tile form.
///
/// GET /admin/structure/tiles/add
async fn add_tile_form(State(state): State<AppState>, session: Session) -> Response {
    let user = match require_permission(&state, &session, tile_edit::permission_here()).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let viewer = super::helpers::user_context_for(&state, &user).await;
    let values = TileFormData::for_new_tile(&state, &viewer);
    render_tile_form(&state, &session, &user, None, &values, &[]).await
}

/// Save the form `posted` with `values`: check it, then add the tile, or
/// change `editing`, through the tile tools.
async fn save_tile(
    state: &AppState,
    session: &Session,
    user: &User,
    editing: Option<&Tile>,
    posted: &PostedForm,
    values: &TileFormData,
) -> Response {
    let viewer = super::helpers::user_context_for(state, user).await;
    let (fields, errors) = values.fields(posted, editing);
    let problems = match editing {
        Some(tile) => tile_edit::update_problems(state, &viewer, tile, &fields).await,
        None => tile_edit::create_problems(state, &viewer, &values.machine_name, &fields).await,
    };
    let errors = match problems {
        Ok(problems) => {
            let text = super::admin_nav::AdminText::for_page(state, &viewer, BASE).await;
            let locale = state.locale().map(|l| &**l);
            in_form_order(errors, problems, |message| message.text(locale, &text.lang))
        }
        Err(e) => {
            tracing::error!(error = %e, "failed to check a tile");
            return render_server_error("Failed to save the tile.");
        }
    };
    let form_state =
        match admin_form::check(state, session, user, posted, TILE_FORM_ID, errors).await {
            Ok(form_state) => form_state,
            Err(Ok(errors)) => {
                return render_tile_form(state, session, user, editing, values, &errors).await;
            }
            Err(Err(response)) => return response,
        };
    let mut input = serde_json::json!(fields);
    let tool = match editing {
        Some(tile) => {
            input["id"] = serde_json::json!(tile.id);
            TILE_UPDATE
        }
        None => {
            input["machine_name"] = serde_json::json!(values.machine_name);
            TILE_CREATE
        }
    };
    match web_tool::run(state, user.id, tool, input).await {
        Ok(_) => {
            admin_form::submitted(state, user, &form_state, posted).await;
            Redirect::to(BASE).into_response()
        }
        Err(ToolError::NotFound { .. }) => render_not_found(),
        Err(error) => match refused_at(&error) {
            Some(errors) => render_tile_form(state, session, user, editing, values, &errors).await,
            None => {
                tracing::error!(error = %error, "failed to save a tile");
                web_tool::failure(&error, "Failed to save the tile.")
            }
        },
    }
}

/// Handle add tile form submission.
///
/// POST /admin/structure/tiles/add
async fn add_tile_submit(
    State(state): State<AppState>,
    session: Session,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_permission(&state, &session, tile_edit::permission_here()).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let values = TileFormData::from_posted(&posted);
    save_tile(&state, &session, &user, None, &posted, &values).await
}

/// Show edit tile form.
///
/// GET /admin/structure/tiles/{id}/edit
async fn edit_tile_form(
    State(state): State<AppState>,
    session: Session,
    Path(tile_id): Path<Uuid>,
) -> Response {
    let user = match require_permission(&state, &session, tile_edit::permission_here()).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let Some(tile) = Tile::find_by_id(state.db(), tile_id).await.ok().flatten() else {
        return render_not_found();
    };
    render_tile_form(
        &state,
        &session,
        &user,
        Some(&tile),
        &TileFormData::from_tile(&tile),
        &[],
    )
    .await
}

/// Handle edit tile form submission.
///
/// POST /admin/structure/tiles/{id}/edit
async fn edit_tile_submit(
    State(state): State<AppState>,
    session: Session,
    Path(tile_id): Path<Uuid>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_permission(&state, &session, tile_edit::permission_here()).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let Some(tile) = Tile::find_by_id(state.db(), tile_id).await.ok().flatten() else {
        return render_not_found();
    };
    let mut values = TileFormData::from_posted(&posted);
    // The machine name is fixed once the tile exists: show the stored one.
    values.machine_name = tile.machine_name.clone();
    save_tile(&state, &session, &user, Some(&tile), &posted, &values).await
}

/// The delete confirmation form for the tile `tile_id`.
fn delete_form_for(tile_id: Uuid) -> crate::form::Form {
    crate::form::Form::new(DELETE_FORM_ID)
        .action(format!("{BASE}/{tile_id}/delete"))
        .element(
            "op",
            FormElement::submit("Delete")
                .attribute("class", "button--danger")
                .weight(10),
        )
}

/// Ask before deleting a tile.
///
/// GET /admin/structure/tiles/{id}/delete
async fn delete_tile_form(
    State(state): State<AppState>,
    session: Session,
    Path(tile_id): Path<Uuid>,
) -> Response {
    let user = match require_permission(&state, &session, tile_edit::permission_here()).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let Some(tile) = Tile::find_by_id(state.db(), tile_id).await.ok().flatten() else {
        return render_not_found();
    };
    let form_html =
        match admin_form::render(&state, &session, &user, delete_form_for(tile_id), &[]).await {
            Ok(html) => html,
            Err(response) => return response,
        };
    let viewer = super::helpers::user_context_for(&state, &user).await;
    let mut context = tera::Context::new();
    context.insert("label", &tile.label);
    context.insert("form", &form_html);
    context.insert("path", &format!("{BASE}/{tile_id}/delete"));
    render_admin_template(&state, &viewer, "admin/tile-delete.html", context).await
}

/// Delete a tile.
///
/// POST /admin/structure/tiles/{id}/delete
async fn delete_tile(
    State(state): State<AppState>,
    session: Session,
    Path(tile_id): Path<Uuid>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_permission(&state, &session, tile_edit::permission_here()).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    if !matches!(Tile::find_by_id(state.db(), tile_id).await, Ok(Some(_))) {
        return render_not_found();
    }
    let form_state =
        match admin_form::check(&state, &session, &user, &posted, DELETE_FORM_ID, Vec::new()).await
        {
            Ok(form_state) => form_state,
            Err(Ok(errors)) => return super::admin_form::refused(&errors),
            Err(Err(response)) => return response,
        };

    let input = serde_json::json!({ "id": tile_id });
    match web_tool::run(&state, user.id, TILE_DELETE, input).await {
        Ok(_) => {
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            Redirect::to(BASE).into_response()
        }
        Err(ToolError::NotFound { .. }) => render_not_found(),
        Err(error) => {
            tracing::error!(error = %error, "failed to delete tile");
            web_tool::failure(&error, "Failed to delete tile.")
        }
    }
}

/// Create the tile admin router.
pub fn router() -> Router<AppState> {
    Router::new()
        .route(BASE, get(list_tiles))
        .route(
            "/admin/structure/tiles/add",
            get(add_tile_form).post(add_tile_submit),
        )
        .route(
            "/admin/structure/tiles/{id}/edit",
            get(edit_tile_form).post(edit_tile_submit),
        )
        .route(
            "/admin/structure/tiles/{id}/delete",
            get(delete_tile_form).post(delete_tile),
        )
        .layer(axum::middleware::from_fn(super::admin_confirm::ask_first))
}
