//! Admin CRUD routes for the tile (block) subsystem. Every form here goes
//! through `FormService` (`admin_form`): the add and edit form, the list's
//! filter, and each row's Delete button.

use axum::extract::{Path, State};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Router};
use tower_sessions::Session;
use uuid::Uuid;

use crate::content::submission::PostedForm;
use crate::form::{FormElement, ValidationError};
use crate::models::User;
use crate::models::tile::{
    CreateTile, GATHER_TILE_DEFAULT_ITEMS, Tile, UpdateTile, gather_tile_items,
    parse_gather_tile_items,
};
use crate::state::AppState;

use super::admin_form::{self, ROW_FORM_ID, RowForm};
use super::admin_list;
use super::admin_nav::AdminText;
use super::helpers::{
    is_valid_machine_name, render_admin_template, render_error, render_not_found,
    render_server_error, require_permission,
};

/// The add and edit form.
const TILE_FORM_ID: &str = "tile_form";

// -------------------------------------------------------------------------
// Form data
// -------------------------------------------------------------------------

/// What the add and edit form holds, as typed.
#[derive(Debug, Clone, Default)]
struct TileValues {
    machine_name: String,
    label: String,
    region: String,
    tile_type: String,
    body: String,
    format: String,
    menu_name: String,
    query_id: String,
    /// A `gather_query` tile's row count, as typed; blank for the default.
    items: String,
    /// The weight as typed; blank for 0.
    weight: String,
    /// Whether the tile is active.
    status: bool,
    /// "Show to": "" (everyone), "anonymous" or "authenticated".
    audience: String,
    /// Comma-separated content-type machine names (B186): blank for "every
    /// page", else only a page showing an item of one of these types.
    item_types: String,
}

/// The choices the tile form offers, by field name: value and English
/// label, translated by the select template.
const TILE_CHOICES: &[(&str, &[(&str, &str)])] = &[
    (
        "region_options",
        &[
            ("sidebar", "Sidebar"),
            ("header", "Header"),
            ("footer", "Footer"),
            ("content_top", "Content top"),
            ("content_bottom", "Content bottom"),
        ],
    ),
    (
        "tile_type_options",
        &[
            ("custom_html", "Custom HTML"),
            ("menu", "Menu"),
            ("gather_query", "Gather query"),
            ("chat", "Chat"),
            ("language_switcher", "Language switcher"),
        ],
    ),
    (
        "format_options",
        &[
            ("filtered_html", "Filtered HTML"),
            ("full_html", "Full HTML"),
            ("plain_text", "Plain text"),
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

/// The choices [`TILE_CHOICES`] names `key`, as a select's options.
fn choices(key: &str) -> Vec<(String, String)> {
    TILE_CHOICES
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, options)| {
            options
                .iter()
                .map(|(v, l)| ((*v).to_string(), (*l).to_string()))
                .collect()
        })
        .unwrap_or_default()
}

/// Put the tile form's choices in `context` (see [`TILE_CHOICES`]), for a
/// test that draws the page template on its own.
#[cfg(test)]
pub(crate) fn insert_choices(context: &mut tera::Context) {
    for (key, options) in TILE_CHOICES {
        context.insert(*key, options);
    }
}

/// The `audience` values the tile form's select may post, besides "" for
/// "Everyone".
pub(crate) const AUDIENCE_VALUES: [&str; 2] = ["anonymous", "authenticated"];

/// Why an `audience` value was refused, worded for whoever set it.
const AUDIENCE_ERROR: &str =
    "Show to must be Everyone, Anonymous visitors only, or Signed-in users only.";

/// Why an `item_types` value was refused, worded for whoever set it.
const ITEM_TYPES_ERROR: &str = "Content types must be a comma-separated list of machine names (lowercase letters, numbers, and underscores).";

/// The content-type machine names typed into the form's `item_types` field:
/// comma-separated, blank entries dropped. Blank input is the empty list —
/// "every page" (B186, [`crate::models::tile::Tile::is_visible`]'s
/// `item_types` rule absent).
///
/// # Errors
///
/// [`ITEM_TYPES_ERROR`] when an entry is not a valid machine name.
fn parse_item_types(typed: &str) -> Result<Vec<String>, &'static str> {
    typed
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            is_valid_machine_name(s)
                .then(|| s.to_string())
                .ok_or(ITEM_TYPES_ERROR)
        })
        .collect()
}

impl TileValues {
    /// A new tile's values.
    fn blank() -> Self {
        Self {
            region: "sidebar".to_string(),
            tile_type: "custom_html".to_string(),
            format: "filtered_html".to_string(),
            menu_name: "main".to_string(),
            items: GATHER_TILE_DEFAULT_ITEMS.to_string(),
            weight: "0".to_string(),
            status: true,
            ..Self::default()
        }
    }

    /// A stored tile's values.
    fn of(tile: &Tile) -> Self {
        let config = |key: &str, default: &str| {
            tile.config
                .get(key)
                .and_then(|v| v.as_str())
                .unwrap_or(default)
                .to_string()
        };
        Self {
            machine_name: tile.machine_name.clone(),
            label: tile.label.clone(),
            region: tile.region.clone(),
            tile_type: tile.tile_type.clone(),
            body: config("body", ""),
            format: config("format", "filtered_html"),
            menu_name: config("menu_name", "main"),
            query_id: config("query_id", ""),
            items: gather_tile_items(&tile.config)
                .unwrap_or(GATHER_TILE_DEFAULT_ITEMS)
                .to_string(),
            weight: tile.weight.to_string(),
            status: tile.status == 1,
            audience: tile
                .visibility
                .get("audience")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            item_types: tile
                .visibility
                .get("item_types")
                .and_then(|v| v.as_array())
                .map(|types| {
                    types
                        .iter()
                        .filter_map(|v| v.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default(),
        }
    }

    /// The submitted values.
    fn read(posted: &PostedForm) -> Self {
        let get = |name: &str| posted.get(name).unwrap_or_default().to_string();
        Self {
            machine_name: get("machine_name"),
            label: get("label"),
            region: get("region"),
            tile_type: get("tile_type"),
            body: get("body"),
            format: get("format"),
            menu_name: get("menu_name"),
            query_id: get("query_id"),
            items: get("items"),
            weight: get("weight"),
            status: posted.contains("status"),
            audience: get("audience"),
            item_types: get("item_types"),
        }
    }

    /// The weight typed, 0 when left blank.
    ///
    /// Fails with a message for the form's user when it is not a number.
    fn weight(&self) -> Result<i32, &'static str> {
        let typed = self.weight.trim();
        if typed.is_empty() {
            return Ok(0);
        }
        typed.parse().map_err(|_| "Weight must be a whole number.")
    }

    /// Build the type-specific config JSON from form data.
    ///
    /// Fails with a message for the form's user when a value is out of range.
    fn build_config(&self) -> Result<serde_json::Value, &'static str> {
        let or = |value: &str, default: &str| {
            if value.is_empty() {
                default.to_string()
            } else {
                value.to_string()
            }
        };
        Ok(match self.tile_type.as_str() {
            "custom_html" => serde_json::json!({
                "body": self.body,
                "format": or(&self.format, "filtered_html"),
            }),
            "menu" => serde_json::json!({
                "menu_name": or(&self.menu_name, "main"),
            }),
            "gather_query" => serde_json::json!({
                "query_id": self.query_id,
                "items": parse_gather_tile_items(&self.items)?,
            }),
            "chat" => serde_json::json!({}),
            "language_switcher" => serde_json::json!({}),
            _ => serde_json::json!({}),
        })
    }

    /// `existing` (a tile's current `visibility`, `{}` for a new tile) with
    /// `audience` and `item_types` set from the form, or removed when left
    /// blank ("Everyone" / every page).
    ///
    /// Any other keys (`paths`, `paths_exclude`, `roles`) a config import may
    /// have set are left alone, so saving this form can never silently drop a
    /// visibility rule the form has no control for.
    fn merge_visibility(
        &self,
        existing: &serde_json::Value,
    ) -> Result<serde_json::Value, &'static str> {
        let audience = self.audience.trim();
        if !audience.is_empty() && !AUDIENCE_VALUES.contains(&audience) {
            return Err(AUDIENCE_ERROR);
        }
        let item_types = parse_item_types(&self.item_types)?;

        let mut value = existing.as_object().cloned().unwrap_or_default();
        if audience.is_empty() {
            value.remove("audience");
        } else {
            value.insert(
                "audience".to_string(),
                serde_json::Value::String(audience.to_string()),
            );
        }
        if item_types.is_empty() {
            value.remove("item_types");
        } else {
            value.insert(
                "item_types".to_string(),
                serde_json::Value::Array(
                    item_types
                        .into_iter()
                        .map(serde_json::Value::String)
                        .collect(),
                ),
            );
        }
        Ok(serde_json::Value::Object(value))
    }
}

/// The words the tile form builds in Rust with a placeholder or markup in
/// them: [`AdminText`] on a page, plain English in a unit test.
trait Words {
    /// `source` translated as plain text, placeholders filled from `args`.
    fn text(&self, source: &str, args: &[(&str, &str)]) -> String;
    /// `source` translated and escaped, placeholders filled from `args`.
    fn html(&self, source: &str, args: &[(&str, &str)]) -> String;
}

impl Words for AdminText {
    fn text(&self, source: &str, args: &[(&str, &str)]) -> String {
        AdminText::text(self, source, args)
    }
    fn html(&self, source: &str, args: &[(&str, &str)]) -> String {
        AdminText::html(self, source, args)
    }
}

/// One tile type's settings: a wrapper `form-states.js` shows only while
/// that type is chosen. Without JavaScript every type's settings show.
fn type_fields(tile_type: &str, weight: i32, fields: Vec<(&str, FormElement)>) -> FormElement {
    let mut wrapper = FormElement::container()
        .attribute("data-visible-when-field", "tile_type")
        .attribute("data-visible-when-equals", tile_type)
        .weight(weight);
    for (name, field) in fields {
        wrapper = wrapper.child(name, field);
    }
    wrapper
}

/// The add and edit form at `action`, holding `values`. Words with an
/// example or a link in them arrive translated through `text`.
fn tile_form(
    action: &str,
    editing: bool,
    values: &TileValues,
    text: &impl Words,
) -> crate::form::Form {
    let plain = |e: FormElement| {
        e.attribute("spellcheck", "false")
            .attribute("autocapitalize", "none")
    };
    let or = |value: &str, default: &str| {
        if value.is_empty() {
            default.to_string()
        } else {
            value.to_string()
        }
    };
    let mut machine_name = plain(FormElement::textfield())
        .title("Machine name")
        .description("Lowercase letters, numbers, and underscores only")
        .default_value(values.machine_name.clone())
        .attribute("size", "30")
        .attribute("pattern", "[a-z0-9_]+")
        .required()
        .weight(0);
    if editing {
        machine_name = machine_name.attribute("readonly", "readonly");
    }
    crate::form::Form::new(TILE_FORM_ID)
        .action(action)
        .element("machine_name", machine_name)
        .element(
            "label",
            FormElement::textfield()
                .title("Label")
                .default_value(values.label.clone())
                .attribute("size", "30")
                .required()
                .weight(1),
        )
        .element(
            "region",
            FormElement::select(choices("region_options"))
                .title("Region")
                .default_value(or(&values.region, "sidebar"))
                .required()
                .weight(2),
        )
        .element(
            "tile_type",
            FormElement::select(choices("tile_type_options"))
                .title("Type")
                .default_value(or(&values.tile_type, "custom_html"))
                .required()
                .weight(3),
        )
        .element(
            "fields_custom_html",
            type_fields(
                "custom_html",
                4,
                vec![
                    (
                        "body",
                        FormElement::textarea(8)
                            .title("Body")
                            .default_value(values.body.clone())
                            .weight(0),
                    ),
                    (
                        "format",
                        FormElement::select(choices("format_options"))
                            .title("Text format")
                            .default_value(or(&values.format, "filtered_html"))
                            .required()
                            .weight(1),
                    ),
                ],
            ),
        )
        .element(
            "fields_menu",
            type_fields(
                "menu",
                5,
                vec![(
                    "menu_name",
                    plain(FormElement::textfield())
                        .title("Menu")
                        .description(text.text(
                            "The machine name of the menu to show, such as {example}.",
                            &[("example", "main")],
                        ))
                        .default_value(or(&values.menu_name, "main"))
                        .attribute("size", "20"),
                )],
            ),
        )
        .element(
            "fields_gather_query",
            type_fields(
                "gather_query",
                6,
                vec![
                    (
                        "query_id",
                        plain(FormElement::textfield())
                            .title("Query ID")
                            .description(text.text(
                                "The ID of the gather query to list, such as {example}.",
                                &[("example", "blog_listing")],
                            ))
                            .default_value(values.query_id.clone())
                            .attribute("size", "30")
                            .weight(0),
                    ),
                    (
                        "items",
                        FormElement::input("number")
                            .title("Items")
                            .description("How many of the gather's rows the tile lists, from 1 to 50.")
                            .default_value(or(&values.items, "5"))
                            .attribute("min", "1")
                            .attribute("max", "50")
                            .attribute("step", "1")
                            .weight(1),
                    ),
                ],
            ),
        )
        .element(
            "fields_chat",
            type_fields(
                "chat",
                7,
                vec![(
                    "chat_note",
                    FormElement::markup(format!(
                        r#"<p class="description">{} <a href="/admin/system/ai-chat">{}</a></p>"#,
                        text.html(
                            "The chat widget will be rendered in this region. Its settings are on the AI chat page.",
                            &[],
                        ),
                        text.html("Configure AI chat", &[]),
                    )),
                )],
            ),
        )
        .element(
            "fields_language_switcher",
            type_fields(
                "language_switcher",
                8,
                vec![(
                    "language_switcher_note",
                    FormElement::markup(format!(
                        r#"<p class="description">{}</p>"#,
                        text.html(
                            "One link per enabled language, to this same page in that language. Hidden automatically on a site with only one language.",
                            &[],
                        ),
                    )),
                )],
            ),
        )
        .element(
            "audience",
            FormElement::select(choices("audience_options"))
                .title("Show to")
                .description("Who may see this tile, regardless of its other visibility rules.")
                .default_value(values.audience.clone())
                .required()
                .weight(9),
        )
        .element(
            "item_types",
            plain(FormElement::textfield())
                .title("Content types")
                .description(text.text(
                    "Show only on a page showing an item of one of these types, such as {example}. Blank for every page.",
                    &[("example", "article, recipe")],
                ))
                .default_value(values.item_types.clone())
                .attribute("size", "30")
                .weight(10),
        )
        .element(
            "weight",
            FormElement::input("number")
                .title("Weight")
                .default_value(or(&values.weight, "0"))
                .weight(11),
        )
        .element(
            "status",
            FormElement::checkbox()
                .title("Active")
                .default_value(values.status)
                .weight(12),
        )
        .element("op", FormElement::submit("Save").weight(20))
}

/// Draw the add (`tile_id` none) or edit page with `values` and `errors`.
async fn render_tile_form(
    state: &AppState,
    session: &Session,
    user: &User,
    tile_id: Option<Uuid>,
    values: &TileValues,
    errors: &[ValidationError],
) -> Response {
    let action = match tile_id {
        Some(id) => format!("/admin/structure/tiles/{id}/edit"),
        None => "/admin/structure/tiles/add".to_string(),
    };
    let viewer = crate::routes::helpers::get_user_context(session, state).await;
    let text = AdminText::for_page(state, &viewer, "/admin/").await;
    let form = tile_form(&action, tile_id.is_some(), values, &text);
    let form = match admin_form::render(state, session, user, form, errors).await {
        Ok(html) => html,
        Err(response) => return response,
    };
    let mut context = tera::Context::new();
    context.insert("form", &form);
    context.insert("editing", &tile_id.is_some());
    context.insert("label", &values.label);
    context.insert("path", &action);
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
    let user = match require_permission(&state, &session, "administer site").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };

    // Tiles keep their render order (region, then weight), so the listing
    // is filtered and paged but has no sort.
    let query = admin_list::ListQuery::from_params(&params);
    let tiles: Vec<Tile> = Tile::list_all(state.db())
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|t| query.matches(&[&t.label, &t.machine_name, &t.tile_type, &t.region]))
        .collect();
    let total = i64::try_from(tiles.len()).unwrap_or(i64::MAX);
    let tiles = admin_list::page_of(&tiles, &query);

    let viewer = crate::routes::helpers::get_user_context(&session, &state).await;
    let text = AdminText::for_page(&state, &viewer, "/admin/").await;
    let rows = tiles
        .iter()
        .map(|t| {
            RowForm::delete(
                format!("/admin/structure/tiles/{}/delete", t.id),
                text.text("Delete {name}", &[("name", &t.label)]),
                text.text("Delete this tile?", &[]),
            )
        })
        .collect();
    let row_forms = match admin_form::row_forms(&state, &session, &user, rows).await {
        Ok(forms) => forms,
        Err(response) => return response,
    };
    let view = query.view(total, tiles.len(), None);
    let list_forms = match admin_list::forms(
        &state,
        &session,
        &user,
        &view,
        "/admin/structure/tiles",
        &text.text("Filter tiles", &[]),
        vec![admin_list::text_filter(
            "Label, machine name, type or region contains",
            &view.q,
        )],
    )
    .await
    {
        Ok(forms) => forms,
        Err(response) => return response,
    };

    let mut context = tera::Context::new();
    context.insert("list", &view);
    context.insert("list_forms", &list_forms);
    context.insert("tiles", &tiles);
    context.insert("row_forms", &row_forms);
    context.insert("path", "/admin/structure/tiles");

    render_admin_template(&state, &viewer, "admin/tiles.html", context).await
}

/// Show add tile form.
///
/// GET /admin/structure/tiles/add
async fn add_tile_form(State(state): State<AppState>, session: Session) -> Response {
    let user = match require_permission(&state, &session, "administer site").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    render_tile_form(&state, &session, &user, None, &TileValues::blank(), &[]).await
}

/// Handle add tile form submission.
///
/// POST /admin/structure/tiles/add
async fn add_tile_submit(
    State(state): State<AppState>,
    session: Session,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let user = match require_permission(&state, &session, "administer site").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let posted = PostedForm(pairs);
    let values = TileValues::read(&posted);
    match admin_form::check(&state, &session, &user, &posted, TILE_FORM_ID, Vec::new()).await {
        Ok(()) => {}
        Err(Ok(errors)) => {
            return render_tile_form(&state, &session, &user, None, &values, &errors).await;
        }
        Err(Err(response)) => return response,
    }

    if !is_valid_machine_name(&values.machine_name) {
        return render_error(
            "Invalid machine name. Use only lowercase letters, numbers, and underscores.",
        );
    }

    let config = match values.build_config() {
        Ok(config) => config,
        Err(message) => return render_error(message),
    };
    let visibility = match values.merge_visibility(&serde_json::json!({})) {
        Ok(visibility) => visibility,
        Err(message) => return render_error(message),
    };
    let weight = match values.weight() {
        Ok(weight) => weight,
        Err(message) => return render_error(message),
    };
    let input = CreateTile {
        machine_name: values.machine_name.clone(),
        label: values.label.clone(),
        region: Some(values.region.clone()),
        tile_type: Some(values.tile_type.clone()),
        config: Some(config),
        visibility: Some(visibility),
        weight: Some(weight),
        status: Some(if values.status { 1 } else { 0 }),
        plugin: None,
        stage_id: None,
    };

    match state.tiles().create(input).await {
        Ok(_) => Redirect::to("/admin/structure/tiles").into_response(),
        Err(e) => {
            tracing::error!(error = %e, "failed to create tile");
            render_server_error("Failed to create tile.")
        }
    }
}

/// Show edit tile form.
///
/// GET /admin/structure/tiles/{id}/edit
async fn edit_tile_form(
    State(state): State<AppState>,
    session: Session,
    Path(tile_id): Path<Uuid>,
) -> Response {
    let user = match require_permission(&state, &session, "administer site").await {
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
        Some(tile_id),
        &TileValues::of(&tile),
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
    let user = match require_permission(&state, &session, "administer site").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let posted = PostedForm(pairs);
    let values = TileValues::read(&posted);
    match admin_form::check(&state, &session, &user, &posted, TILE_FORM_ID, Vec::new()).await {
        Ok(()) => {}
        Err(Ok(errors)) => {
            return render_tile_form(&state, &session, &user, Some(tile_id), &values, &errors)
                .await;
        }
        Err(Err(response)) => return response,
    }

    let Some(tile) = Tile::find_by_id(state.db(), tile_id).await.ok().flatten() else {
        return render_not_found();
    };

    let config = match values.build_config() {
        Ok(config) => config,
        Err(message) => return render_error(message),
    };
    let visibility = match values.merge_visibility(&tile.visibility) {
        Ok(visibility) => visibility,
        Err(message) => return render_error(message),
    };
    let weight = match values.weight() {
        Ok(weight) => weight,
        Err(message) => return render_error(message),
    };
    let input = UpdateTile {
        label: Some(values.label.clone()),
        region: Some(values.region.clone()),
        tile_type: Some(values.tile_type.clone()),
        config: Some(config),
        visibility: Some(visibility),
        weight: Some(weight),
        status: Some(if values.status { 1 } else { 0 }),
        plugin: None,
        stage_id: None,
    };

    match state.tiles().update(tile_id, input).await {
        Ok(_) => Redirect::to("/admin/structure/tiles").into_response(),
        Err(e) => {
            tracing::error!(error = %e, "failed to update tile");
            render_server_error("Failed to update tile.")
        }
    }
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
    let user = match require_permission(&state, &session, "administer site").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let posted = PostedForm(pairs);
    match admin_form::check(&state, &session, &user, &posted, ROW_FORM_ID, Vec::new()).await {
        Ok(()) => {}
        Err(Ok(_)) => return render_not_found(),
        Err(Err(response)) => return response,
    }

    match state.tiles().delete(tile_id).await {
        Ok(true) => Redirect::to("/admin/structure/tiles").into_response(),
        Ok(false) => render_not_found(),
        Err(e) => {
            tracing::error!(error = %e, "failed to delete tile");
            render_server_error("Failed to delete tile.")
        }
    }
}

/// Create the tile admin router.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/admin/structure/tiles", get(list_tiles))
        .route(
            "/admin/structure/tiles/add",
            get(add_tile_form).post(add_tile_submit),
        )
        .route(
            "/admin/structure/tiles/{id}/edit",
            get(edit_tile_form).post(edit_tile_submit),
        )
        .route("/admin/structure/tiles/{id}/delete", post(delete_tile))
        .layer(axum::middleware::from_fn(super::admin_confirm::ask_first))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// The source words, untranslated.
    struct English;

    impl Words for English {
        fn text(&self, source: &str, args: &[(&str, &str)]) -> String {
            let args: Vec<(String, String)> = args
                .iter()
                .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
                .collect();
            crate::i18n::translate(None, "en", &crate::i18n::Message::new(source), &args)
        }
        fn html(&self, source: &str, args: &[(&str, &str)]) -> String {
            crate::i18n::ui_html(None, "en", source, args)
        }
    }

    /// The form as the admin form templates draw it, in English.
    fn drawn(values: &TileValues) -> String {
        let templates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../templates");
        let engine =
            crate::theme::ThemeEngine::new(&[templates], None, Default::default()).unwrap();
        let form = tile_form("/admin/structure/tiles/add", false, values, &English);
        engine.render_form_with_errors(&form, &[]).unwrap()
    }

    /// "Show to" with no stored audience (a new tile) has Everyone chosen,
    /// and offers no second blank choice.
    #[test]
    fn the_audience_select_chooses_everyone_without_a_stored_value() {
        let html = drawn(&TileValues::blank());
        assert!(
            html.contains(r#"<option value="" selected>Everyone</option>"#),
            "{html}"
        );
        assert_eq!(html.matches(r#"<option value="""#).count(), 1, "{html}");
    }

    /// Each type's settings are wrapped for `form-states.js`, which shows
    /// only the chosen type's.
    #[test]
    fn each_types_settings_show_only_for_that_type() {
        let html = drawn(&TileValues::blank());
        for tile_type in [
            "custom_html",
            "menu",
            "gather_query",
            "chat",
            "language_switcher",
        ] {
            assert!(
                html.contains(&format!(r#"data-visible-when-equals="{tile_type}""#)),
                "{tile_type}: {html}"
            );
        }
        assert!(html.contains("form-states.js"), "{html}");
    }
}
