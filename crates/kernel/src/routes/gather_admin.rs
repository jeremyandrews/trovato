//! Admin routes for gather query management.
//!
//! Every form here (the query editor, the listing's clone buttons, delete)
//! is built and checked through `FormService` (`routes::admin_form`).

use crate::routes::routing::{Erase as _, get, post};
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Redirect, Response};
use axum::{Form, Router};
use tower_sessions::Session;

use crate::content::submission::PostedForm;
use crate::form::{FormElement, ValidationError};
use crate::gather::field_index::UnindexedField;
use crate::gather::{
    GatherQuery, GatherService, MAX_ITEMS_PER_PAGE, QueryDefinition, QueryDisplay, Standing,
};
use crate::models::User;
use crate::state::AppState;
use crate::tools::gather_ops::GATHER_RESTORE;

use super::admin_form;
use super::admin_list::{ListQuery, page_of, sort_rows};
use super::helpers::{
    render_admin_template, render_not_found, render_server_error, require_permission,
};

/// Require `administer site` on the network host and a single site, and on a
/// site's own host `administer site gathers`, which opens every gather the site
/// serves. One it does not serve is not in the registry a handler reads
/// (`GatherService::get_query`), and a change of a shipped one makes the site's
/// own copy.
async fn require_gather_admin(state: &AppState, session: &Session) -> Result<User, Response> {
    let permission = if crate::tenant_scope::site_host_tenant().is_some() {
        "administer site gathers"
    } else {
        "administer site"
    };
    require_permission(state, session, permission).await
}

/// Whether the form offers "Copy to new sites": on the main site of a network.
fn offers_copies(state: &AppState) -> bool {
    super::live::is_host_mode(state) && crate::tenant_scope::site_host_tenant().is_none()
}

/// The listing, and where every form here returns.
const BASE: &str = "/admin/gather";

/// The query editor (create and edit). Its id is the one
/// `static/js/gather-builder.js` finds the form by, to write the builder's
/// state into the hidden fields before the form is sent.
const QUERY_FORM_ID: &str = "gather-form";

/// The listing's one form behind every row's Clone button: each button
/// belongs to it (`form=`) and posts to its own query's clone address
/// (`formaction`).
const CLONE_FORM_ID: &str = "gather_clone_form";

/// The delete confirmation form.
const DELETE_FORM_ID: &str = "gather_delete_form";

/// The form that puts a changed gather back as shipped.
const RESTORE_FORM_ID: &str = "gather_restore_form";

// =============================================================================
// What the builder can show
// =============================================================================

/// The base tables the builder offers: table name and English label,
/// translated by the select macro.
const BASE_TABLE_OPTIONS: &[(&str, &str)] = &[
    ("item", "Content"),
    ("users", "Users"),
    ("url_alias", "URL aliases"),
    ("role", "Roles"),
    ("gather_query", "Gather queries"),
];

/// Why the builder will not save a definition it cannot show.
const BUILDER_CANNOT_SHOW: &str = "This gather uses filter groups or a summary \
    (group_by, aggregates, having, distinct), which this builder cannot show. Saving \
    it here would lose them, so it is not saved. Change it where it is defined: its \
    config file or the plugin that installs it.";

// -------------------------------------------------------------------------
// Row-builder words (B253)
// -------------------------------------------------------------------------
//
// `static/js/gather-builder.js` builds the filter, sort, relationship and
// include rows at runtime: an option list, a placeholder, an aria-label, a
// button, a preview message. None of those words live in the script as a
// literal; each is English here, named the same as the script reads it from
// the `gather-i18n` data block `templates/admin/gather-form.html` renders,
// and `t()` translates when the template builds that block (the mechanism
// `templates/admin/ai-provider-form.html`'s `ai-operations` block already
// uses for `static/js/ai-admin.js`).

/// The filter operators the builder offers: value, English label, the
/// option group it is placed under (also translated), and whether it only
/// works on the `item` table (`semantic_similarity` compares against item
/// embeddings; there is nothing to compare on any other table). Every
/// [`crate::gather::types::FilterOperator`] the query engine accepts appears
/// here except `custom`, which a plugin defines and the builder cannot
/// enumerate: a filter using it is kept verbatim and shown read only
/// (`gather-builder.js`), never rewritten on save.
const BUILDER_OPERATORS: &[(&str, &str, &str, bool)] = &[
    ("equals", "Equals", "Equality", false),
    ("not_equals", "Not equals", "Equality", false),
    ("is_null", "Is empty", "Equality", false),
    ("is_not_null", "Is not empty", "Equality", false),
    ("greater_than", "Greater than", "Compare", false),
    ("less_than", "Less than", "Compare", false),
    ("greater_or_equal", "At least", "Compare", false),
    ("less_or_equal", "At most", "Compare", false),
    ("contains", "Contains", "Text", false),
    ("starts_with", "Starts with", "Text", false),
    ("ends_with", "Ends with", "Text", false),
    ("in", "In", "Lists", false),
    ("not_in", "Not in", "Lists", false),
    ("has_tag", "Has this tag", "Tags", false),
    ("has_any_tag", "Has any of these tags", "Tags", false),
    ("has_all_tags", "Has all of these tags", "Tags", false),
    (
        "has_tag_or_descendants",
        "Has tag or a child of it",
        "Tags",
        false,
    ),
    ("full_text_search", "Full-text search", "Search", false),
    ("semantic_similarity", "Semantic similarity", "Search", true),
    (
        "exists",
        "A matching related row exists",
        "Related rows",
        false,
    ),
    (
        "not_exists",
        "No matching related row exists",
        "Related rows",
        false,
    ),
];

/// The relationship join types the builder offers.
const BUILDER_JOIN_TYPES: &[(&str, &str)] = &[
    ("inner", "Inner join"),
    ("left", "Left join"),
    ("right", "Right join"),
];

/// The sort directions the builder offers.
const BUILDER_SORT_DIRECTIONS: &[(&str, &str)] = &[("asc", "Ascending"), ("desc", "Descending")];

/// Every other word the builder's script puts on the page. `{name}`
/// placeholders in a value are filled by the script itself at the point it
/// knows the number (a status code, a count), the same convention `t()`
/// placeholders use everywhere else.
const BUILDER_STRINGS: &[(&str, &str)] = &[
    ("field_name", "Field name"),
    ("filter_field_name", "Filter field name"),
    ("filter_operator", "Filter operator"),
    ("value", "Value"),
    ("filter_value", "Filter value"),
    ("value_source", "Value source"),
    ("value_source_fixed", "Fixed value"),
    ("value_source_current_item", "This item (id)"),
    ("value_source_current_item_field", "A field of this item"),
    ("value_source_url_arg", "A URL argument"),
    ("value_source_current_user", "Current user"),
    ("value_source_current_time", "Current time"),
    ("value_source_current_date", "Current date"),
    ("item_field_name", "Item field name"),
    (
        "item_field_name_example",
        "Item field name (e.g., field_tags)",
    ),
    ("url_arg_name", "URL argument name"),
    ("url_arg_name_example", "URL argument name (e.g., cat)"),
    (
        "fixed_value_hint",
        "A literal value. For “In” and “Has any or all of these tags”, one value per line or comma separated.",
    ),
    (
        "reserved_keyword_error",
        "“{keyword}” cannot be stored as a fixed value: that exact spelling always reads as the matching value source above. Choose that source instead, or use different wording.",
    ),
    (
        "item_only_operator_error",
        "“{operator}” works only when the base table is Content (item). Choose another operator, or set the base table back to Content.",
    ),
    (
        "unknown_operator_option",
        "Not shown by this builder ({operator})",
    ),
    (
        "unknown_filter_note",
        "This filter uses an operator or value this builder cannot show. It is kept as stored; remove it if you no longer need it, or change it where the gather is defined.",
    ),
    ("remove", "Remove"),
    ("remove_filter", "Remove filter"),
    ("sort_field_name", "Sort field name"),
    ("sort_direction", "Sort direction"),
    ("sort_as_listed", "In the order listed"),
    ("remove_sort", "Remove sort"),
    ("join_type", "Join type"),
    ("target_table", "Target table"),
    ("local_field", "Local field"),
    ("foreign_field", "Foreign field"),
    ("name_alias", "Name (alias)"),
    ("relationship_name", "Relationship name"),
    ("remove_relationship", "Remove relationship"),
    (
        "max_relationships_reached",
        "Maximum of {max} relationships reached",
    ),
    (
        "max_joins_reached",
        "Maximum of {max} joined relationships reached. Further relationships can only be of the kind “Only when a matching row exists”.",
    ),
    (
        "max_exists_reached",
        "Maximum of {max} relationships of the kind “Only when a matching row exists” reached.",
    ),
    ("relationship_mode", "Relationship kind"),
    ("mode_join", "Join"),
    ("mode_exists", "Only when a matching row exists"),
    ("joins_from", "Joins from"),
    ("other_table", "Another table (type its name)"),
    ("other_table_name", "Name of the other table"),
    ("filter_table", "Filter table"),
    ("sort_table", "Sort table"),
    ("related_rows_field", "Related rows to check"),
    ("add_condition", "Add condition"),
    ("conditions_heading", "Conditions on the related rows"),
    (
        "exists_nesting_limit",
        "Relationships of the kind “Only when a matching row exists” nest at most {max} deep.",
    ),
    ("include_name", "Include name"),
    ("parent_field_example", "Parent field (e.g., id)"),
    ("parent_field", "Parent field"),
    ("child_field_example", "Child field (e.g., fields.story_id)"),
    ("child_field", "Child field"),
    ("child_base_table", "Child base table"),
    ("child_item_type_optional", "Child item type (optional)"),
    ("child_item_type", "Child item type"),
    ("singular_label", "Singular (single object, not array)"),
    ("limit", "Limit (default: 1000)"),
    ("include_limit", "Include limit"),
    ("remove_include", "Remove include"),
    ("loading", "Loading..."),
    ("loading_preview", "Loading preview..."),
    ("load_preview", "Load preview"),
    ("invalid_response", "Invalid response from server."),
    ("preview_failed", "Preview failed ({status})"),
    (
        "network_error",
        "Network error. Please check your connection.",
    ),
    ("no_results_found", "No results found."),
    ("showing_results", "Showing {shown} of {total} results."),
];

/// Insert the row-builder option lists into a gather form render's context:
/// every render of `admin/gather-form.html` needs them, success or
/// redisplayed-with-errors alike.
fn insert_builder_words(context: &mut tera::Context) {
    context.insert("builder_operators", BUILDER_OPERATORS);
    context.insert("builder_join_types", BUILDER_JOIN_TYPES);
    context.insert("builder_sort_directions", BUILDER_SORT_DIRECTIONS);
    context.insert("builder_strings", BUILDER_STRINGS);
}

/// One table a gather relationship may reach, as the builder's table select
/// reads it: the name, and the columns a gather may read (`None`: every one).
#[derive(serde::Serialize)]
struct JoinableTableChoice {
    /// The table name.
    table: String,
    /// The allowed columns, when the registration lists them.
    columns: Option<Vec<String>>,
}

/// `value` as JSON that is safe inside a `<script type="application/json">`
/// block: `<` is written as `<`, so no text can close the block.
fn script_json<T: serde::Serialize + ?Sized>(value: &T) -> String {
    serde_json::to_string(value)
        .unwrap_or_else(|_| "[]".to_string())
        .replace('<', "\\u003c")
}

/// The tables a relationship may reach, for the builder's table select.
///
/// The engine's registry has no listing, so this asks it about each table the
/// database has (`joinable_table` honours the denylist and carries the column
/// allowlist). A table registered but not yet created is not offered; the
/// select's free text fallback still reaches it.
async fn joinable_tables(state: &AppState) -> Vec<JoinableTableChoice> {
    let names: Vec<String> = sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables \
         WHERE table_schema = current_schema() AND table_type = 'BASE TABLE' \
         ORDER BY table_name",
    )
    .fetch_all(state.db())
    .await
    .unwrap_or_else(|e| {
        tracing::warn!(error = %e, "could not list tables for the gather builder");
        Vec::new()
    });
    names
        .into_iter()
        .filter_map(|name| {
            let registered = crate::gather::joinable_table(&name)?;
            Some(JoinableTableChoice {
                columns: registered.columns.clone(),
                table: name,
            })
        })
        .collect()
}

/// Whether a definition uses a shape the builder has no control for. The
/// builder rebuilds the definition from its controls on save, so it would
/// drop such a shape; it refuses instead.
fn builder_cannot_show(definition: &QueryDefinition) -> bool {
    !definition.filter_groups.is_empty() || definition.aggregation.is_set()
}

// =============================================================================
// The query editor
// =============================================================================

/// What the query editor shows or was sent, each as typed.
struct QueryFormValues {
    /// The query's machine name (fixed once the query exists).
    query_id: String,
    /// The query's label.
    label: String,
    /// The query's description.
    description: String,
    /// The definition as JSON, which the builder script reads and writes.
    definition_json: String,
    /// The display as JSON, which the builder script reads and writes.
    display_json: String,
    /// Whether each new site is given a copy.
    template: bool,
}

impl QueryFormValues {
    /// What the query editor posted, the id and label trimmed.
    fn from_posted(posted: &PostedForm) -> Self {
        let value = |name: &str| posted.get(name).unwrap_or_default().to_string();
        Self {
            query_id: value("query_id").trim().to_string(),
            label: value("label").trim().to_string(),
            description: value("description"),
            definition_json: value("definition_json"),
            display_json: value("display_json"),
            template: posted.get("template").is_some_and(|v| !v.is_empty()),
        }
    }

    /// The description to store: `None` when left blank.
    fn stored_description(&self) -> Option<String> {
        Some(self.description.clone()).filter(|s| !s.trim().is_empty())
    }
}

/// One showing of the query editor, besides its field values.
struct EditorPage<'a> {
    /// The id of the query being edited; `None` when creating one.
    editing: Option<&'a str>,
    /// The fields' values.
    values: &'a QueryFormValues,
    /// The definition the builder's base table select starts from.
    definition: &'a QueryDefinition,
    /// Whether the query uses a shape the builder cannot show, which turns
    /// saving off ([`builder_cannot_show`]).
    cannot_show: bool,
    /// Fields the query filters or sorts on that no index serves (B207).
    unindexed: &'a [UnindexedField],
}

/// The builder's own controls (`admin/gather-builder.html`), in the page's
/// language: the part of the query editor its script drives. `None` (logged)
/// when the template fails to render.
fn builder_html(
    state: &AppState,
    text: &super::admin_nav::AdminText,
    page: &EditorPage<'_>,
) -> Option<String> {
    let mut context = tera::Context::new();
    context.insert("base_table_options", BASE_TABLE_OPTIONS);
    context.insert("spread_options", &spread_options());
    context.insert("row_options", &row_options(&page.values.display_json));
    context.insert("definition", page.definition);
    context.insert("unindexed_fields", page.unindexed);
    text.scope(|| {
        state
            .theme()
            .tera()
            .render("admin/gather-builder.html", &context)
    })
    .map_err(|e| tracing::error!(error = %e, "failed to render the gather builder"))
    .ok()
}

/// The spreads the builder offers, `(name, label)`, in the registry's
/// order: every kernel spread but the one older `custom` formats read as.
fn spread_options() -> Vec<(String, String)> {
    crate::display::spread::all()
        .iter()
        .filter(|s| s.offered())
        .map(|s| (s.name().to_string(), s.label().to_string()))
        .collect()
}

/// How each row may be drawn, `(value, label)`: as the spread chooses,
/// as the gather's fields through their looks, or through a lens the site draws
/// with. The lens the display `stored` names, as JSON, is among them.
fn row_options(stored: &str) -> Vec<(String, String)> {
    let mut lenses = crate::display::lens::offered_lens_names();
    let stored: serde_json::Value = serde_json::from_str(stored).unwrap_or_default();
    lenses.extend(
        stored["row"]["lens"]
            .as_str()
            .filter(|name| crate::display::lens::is_lens_name(name))
            .map(str::to_string),
    );
    let mut options = vec![
        (String::new(), "As the spread draws it".to_string()),
        (
            "fields".to_string(),
            "Its values, one per field".to_string(),
        ),
    ];
    options.extend(
        lenses
            .into_iter()
            .map(|lens| (format!("lens:{lens}"), format!("Through a lens: {lens}"))),
    );
    options
}

/// The input name prefix of a spread's settings in the query editor.
fn spread_prefix(name: &str) -> String {
    format!("spread.{name}.")
}

/// `element` and its children renamed under `prefix`.
fn prefixed(mut element: FormElement, prefix: &str) -> FormElement {
    element.children = std::mem::take(&mut element.children)
        .into_iter()
        .map(|(name, child)| (format!("{prefix}{name}"), prefixed(child, prefix)))
        .collect();
    element
}

/// The settings form of every spread the builder offers, generated from
/// each spread's settings schema (`settings_schema::form::build_form`), its
/// inputs named `spread.<name>.<setting path>`. Only the chosen spread's is
/// shown (`gather-builder.js`); the others are hidden and not read.
fn spread_settings_element(display_json: &str) -> FormElement {
    let display: Option<QueryDisplay> = serde_json::from_str(display_json).ok();
    let current = display
        .as_ref()
        .map(|d| match &d.layout.spread {
            Some(spread) => spread.name.clone(),
            None => crate::display::spread::spread_for_format(&d.format).to_string(),
        })
        .unwrap_or_else(|| crate::display::spread::TABLE.to_string());
    let tokens = crate::theme::tokens::ThemeTokens::default();
    let ctx = crate::settings_schema::ValidationContext::new(&tokens);
    let mut container = FormElement::container().weight(7);
    for spread in crate::display::spread::all().iter().filter(|s| s.offered()) {
        let stored = display
            .as_ref()
            .and_then(|d| d.layout.spread.as_ref())
            .filter(|c| c.name == spread.name())
            .map(|c| c.settings.clone())
            .unwrap_or(serde_json::Value::Null);
        let values = spread.schema().read(&stored, &ctx, "gather builder");
        let form = crate::settings_schema::form::build_form(
            spread.schema(),
            &values,
            &ctx,
            "spread_settings",
            "",
        );
        let prefix = spread_prefix(spread.name());
        let mut fieldset = FormElement::fieldset()
            .title(format!("{} settings", spread.label()))
            .attribute("data-spread-settings", spread.name().to_string());
        if spread.name() != current {
            fieldset = fieldset.attribute("hidden", "hidden");
        }
        for (name, element) in form.elements {
            fieldset = fieldset.child(format!("{prefix}{name}"), prefixed(element, &prefix));
        }
        container = container.child(format!("spread_settings_{}", spread.name()), fieldset);
    }
    container
}

/// The chosen spread's settings as the query editor posted them, checked
/// strictly against its schema, into `display`; then the display's spread,
/// row and wrapper checked and `format` written to match the spread
/// (`display::spread::validate_display`). Each refusal is placed beside its
/// control.
fn read_spread_settings(
    posted: &PostedForm,
    display: &mut QueryDisplay,
    query_id: &str,
    definition: &QueryDefinition,
) -> Vec<ValidationError> {
    let mut errors = Vec::new();
    let tokens = crate::theme::tokens::ThemeTokens::default();
    if let Some(choice) = display.layout.spread.clone() {
        let Some(spread) = crate::display::spread::find(&choice.name).filter(|s| s.offered())
        else {
            return vec![ValidationError::form(format!(
                "Spread '{}' does not exist.",
                choice.name
            ))];
        };
        let prefix = spread_prefix(spread.name());
        let pairs: Vec<(String, String)> = posted
            .0
            .iter()
            .filter_map(|(k, v)| k.strip_prefix(&prefix).map(|k| (k.to_string(), v.clone())))
            .collect();
        // Settings come from the form when it was posted; a display posted
        // without it (an older script) keeps the settings it carries.
        if !pairs.is_empty() {
            let current = choice.settings.as_object().cloned().unwrap_or_default();
            let ctx = crate::settings_schema::ValidationContext::new(&tokens);
            match crate::settings_schema::form::values_from_post(
                spread.schema(),
                &PostedForm(pairs),
                &current,
                &ctx,
            ) {
                Ok(settings) => {
                    display.layout.spread = Some(crate::gather::SpreadChoice {
                        name: choice.name.clone(),
                        settings: serde_json::Value::Object(settings),
                    });
                }
                Err(problems) => {
                    return problems
                        .iter()
                        .map(|e| {
                            ValidationError::field(
                                format!(
                                    "{prefix}{}",
                                    crate::settings_schema::form::input_name(&e.path)
                                ),
                                e.message.clone(),
                            )
                        })
                        .collect();
                }
            }
        }
    }
    let query = GatherQuery {
        query_id: query_id.to_string(),
        label: String::new(),
        description: None,
        definition: definition.clone(),
        display: display.clone(),
        plugin: String::new(),
        created: 0,
        changed: 0,
    };
    errors.extend(
        crate::display::spread::validate_display(display, &query, &tokens)
            .into_iter()
            .map(ValidationError::form),
    );
    errors
}

/// The query editor form for `page`.
fn query_form(
    text: &super::admin_nav::AdminText,
    page: &EditorPage<'_>,
    builder: String,
    offers_copies: bool,
) -> crate::form::Form {
    let action = match page.editing {
        Some(id) => format!("{BASE}/{id}/save"),
        None => format!("{BASE}/create"),
    };
    let values = page.values;
    let mut query_id = FormElement::textfield()
        .title("Query ID")
        .description(
            "Machine name (e.g., \"site.recent_posts\"). Lowercase letters, numbers, dots, \
             colons, hyphens and underscores. Cannot be changed after creation.",
        )
        .default_value(values.query_id.clone())
        .required()
        .attribute("pattern", "[a-z0-9_.:-]+")
        .attribute("spellcheck", "false")
        .attribute("autocapitalize", "none")
        .weight(3);
    if page.editing.is_some() {
        query_id = query_id.attribute("readonly", "readonly");
    }
    let mut submit = FormElement::submit(if page.editing.is_some() {
        "Save changes"
    } else {
        "Create query"
    })
    .suffix(format!(
        r#"<a href="{BASE}" class="button button--secondary">{}</a>"#,
        text.html("Cancel", &[])
    ))
    .weight(10);
    if page.cannot_show {
        submit = submit.disabled();
    }
    let mut form = crate::form::Form::new(QUERY_FORM_ID)
        .action(action)
        .element(
            "definition_json",
            FormElement::hidden()
                .default_value(values.definition_json.clone())
                .weight(0),
        )
        .element(
            "display_json",
            FormElement::hidden()
                .default_value(values.display_json.clone())
                .weight(1),
        )
        .element("query_id", query_id)
        .element(
            "label",
            FormElement::textfield()
                .title("Label")
                .default_value(values.label.clone())
                .required()
                .weight(4),
        )
        .element(
            "description",
            FormElement::textarea(2)
                .title("Description")
                .default_value(values.description.clone())
                .weight(5),
        )
        .element("builder", FormElement::markup(builder).weight(6))
        .element(
            "spread_settings",
            spread_settings_element(&values.display_json),
        )
        .element("op", submit);
    if offers_copies {
        form = form.element(
            "template",
            FormElement::checkbox()
                .title("Copy to new sites")
                .description(
                    "Each site made from now on starts with its own copy of this gather. \
                     Sites that exist already are not changed.",
                )
                .default_value(if values.template { "1" } else { "" })
                .weight(8),
        );
    }
    if page.cannot_show {
        form = form.element(
            "cannot_show",
            FormElement::markup(format!(
                r#"<div class="notice notice--warning" role="status" id="gather-builder-cannot-show"><strong class="notice__label">{}</strong> {}</div>"#,
                text.html("Warning:", &[]),
                text.html(
                    "This gather uses filter groups or a summary (group_by, aggregates, having, distinct), which this builder cannot show. Saving is off here, because saving would lose them. Change it where it is defined: its config file or the plugin that installs it.",
                    &[]
                )
            ))
            .weight(2),
        );
    }
    form
}

/// Show the query editor for `page` with `errors`.
async fn render_editor(
    state: &AppState,
    session: &Session,
    user: &User,
    page: &EditorPage<'_>,
    errors: &[ValidationError],
) -> Response {
    let path = match page.editing {
        Some(id) => format!("{BASE}/{id}/edit"),
        None => format!("{BASE}/create"),
    };
    let viewer = super::helpers::user_context_for(state, user).await;
    let text = super::admin_nav::AdminText::for_page(state, &viewer, &path).await;
    let Some(builder) = builder_html(state, &text, page) else {
        return render_server_error("The form could not be displayed.");
    };
    let form = query_form(&text, page, builder, offers_copies(state));
    let form_html = match admin_form::render(state, session, user, form, errors).await {
        Ok(html) => html,
        Err(response) => return response,
    };
    let mut context = tera::Context::new();
    context.insert("form", &form_html);
    context.insert("editing", &page.editing.is_some());
    context.insert(
        "restore",
        &page
            .editing
            .filter(|id| state.gather().standing(id) == Some(Standing::Changed)),
    );
    context.insert("label", &page.values.label);
    insert_builder_words(&mut context);
    context.insert(
        "builder_tables_json",
        &script_json(&joinable_tables(state).await),
    );
    let messages: Vec<&str> = errors.iter().map(|e| e.message.as_str()).collect();
    context.insert("builder_errors_json", &script_json(&messages));
    context.insert("path", &path);
    super::helpers::inject_site_context(state, session, &mut context, BASE).await;
    render_admin_template(state, &viewer, "admin/gather-form.html", context).await
}

/// The definition and display the query editor posted, and every problem
/// with them. `stored` is the query being edited, whose display the posted
/// one is laid over ([`display_over_stored`]) and whose definition counts
/// for [`builder_cannot_show`].
fn read_query(
    values: &QueryFormValues,
    stored: Option<&GatherQuery>,
) -> (QueryDefinition, QueryDisplay, Vec<ValidationError>) {
    let mut errors = Vec::new();
    let definition: QueryDefinition = match serde_json::from_str(&values.definition_json) {
        Ok(d) => d,
        Err(e) => {
            errors.push(ValidationError::form(format!(
                "Invalid definition JSON: {e}"
            )));
            QueryDefinition::default()
        }
    };
    // Over the stored display when editing: a key the form did not send keeps
    // its stored value (B160). The builder edits only some of a display's
    // keys, so saving a gather there dropped its feed, its routes, its header
    // and footer.
    let display = match stored {
        Some(stored) => display_over_stored(&stored.display, &values.display_json),
        None => {
            serde_json::from_str(&values.display_json).and_then(QueryDisplay::from_value_strict)
        }
    };
    let mut display: QueryDisplay = match display {
        Ok(d) => d,
        Err(e) => {
            errors.push(ValidationError::form(format!("Invalid display JSON: {e}")));
            QueryDisplay::default()
        }
    };
    unformatted_as_plain_list(&values.display_json, &mut display);
    // The builder has no control for `cell_width` and carries the stored one:
    // saved as it is read (the full content width for one that cannot be),
    // rather than refused where nothing on the page could mend it.
    if let Some(stored) = stored
        && let Some(width) = &stored.display.layout.cell_width
        && display.layout.cell_width.as_ref() == Some(width)
    {
        let mut edited = stored.clone();
        edited.definition = definition.clone();
        edited.display = display.clone();
        let spread = crate::display::spread::effective(&edited).spread;
        let read = crate::display::spread::stored_cell_width(spread, Some(width), &stored.query_id);
        display.layout.cell_width = Some(read.into());
    }
    errors.extend(
        GatherService::validate_definition(&definition)
            .into_iter()
            .map(ValidationError::form),
    );
    errors.extend(
        GatherService::ranked_provider_errors(&definition)
            .into_iter()
            .map(ValidationError::form),
    );
    // The stored definition counts too: the builder dropped what it could not
    // show before posting, so the submitted one alone would look fine.
    if stored.is_some_and(|q| builder_cannot_show(&q.definition))
        || builder_cannot_show(&definition)
    {
        errors.push(ValidationError::form(BUILDER_CANNOT_SHOW));
    }
    if display
        .items_per_page
        .is_some_and(|n| n > MAX_ITEMS_PER_PAGE)
    {
        display.items_per_page = Some(MAX_ITEMS_PER_PAGE);
    }
    (definition, display, errors)
}

/// A feed path of `display` that the feed of another gather this site serves
/// already declares, or whose derived Atom path another's already derives:
/// refused here, naming that gather, rather than skipped by the router at the next
/// start. Another site's gathers are never compared with, and so never named.
fn feed_path_errors(
    state: &AppState,
    query_id: &str,
    display: &QueryDisplay,
) -> Vec<ValidationError> {
    // Most saves declare no feed: nothing to compare, so the registry is not
    // copied for them.
    if display.feed.is_none() {
        return Vec::new();
    }
    let audiences = state.gather().audiences();
    GatherService::feed_path_refusals(
        query_id,
        display,
        audiences.of(crate::tenant_scope::write_tenant()),
    )
    .into_iter()
    .map(ValidationError::form)
    .collect()
}

// =============================================================================
// Handlers
// =============================================================================

/// The gather listing's sortable columns. The list is sorted in memory, so
/// the second value is only the key's name.
const GATHER_SORTS: &[(&str, &str)] = &[
    ("label", "label"),
    ("id", "id"),
    ("table", "table"),
    ("plugin", "plugin"),
];

/// List all gather queries.
///
/// GET /admin/gather
async fn list_queries(
    State(state): State<AppState>,
    session: Session,
    axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Response {
    let user = match require_gather_admin(&state, &session).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };

    // A small list held in memory: filtered, sorted and paged here.
    let query = ListQuery::from_params(&params);
    let sort = query.sort(GATHER_SORTS, ("label", false));
    let mut queries: Vec<GatherQuery> = state
        .gather()
        .list_queries()
        .into_iter()
        .filter(|g| query.matches(&[&g.label, &g.query_id, &g.definition.base_table, &g.plugin]))
        .collect();
    // Ties (and the unsorted map's order) settle on the id.
    queries.sort_by(|a, b| a.query_id.cmp(&b.query_id));
    sort_rows(
        &mut queries,
        &sort,
        &[
            ("label", |g: &GatherQuery| g.label.clone()),
            ("id", |g: &GatherQuery| g.query_id.clone()),
            ("table", |g: &GatherQuery| g.definition.base_table.clone()),
            ("plugin", |g: &GatherQuery| g.plugin.clone()),
        ],
    );
    let total = i64::try_from(queries.len()).unwrap_or(i64::MAX);
    let queries = page_of(&queries, &query);

    // The rows' Clone buttons belong to this one form; a page with no rows
    // has none to build.
    let clone_form = if queries.is_empty() {
        String::new()
    } else {
        let form = crate::form::Form::new(CLONE_FORM_ID).action(BASE);
        match admin_form::render(&state, &session, &user, form, &[]).await {
            Ok(html) => html,
            Err(response) => return response,
        }
    };

    let list = query.view(total, queries.len(), Some(&sort));
    let forms = match super::admin_list::render_forms(
        &state,
        &session,
        &user,
        &list,
        BASE,
        "Filter gather queries",
        "Label, ID, table or plugin contains",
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
    context.insert("queries", &queries);
    let of_standing = |standing: Standing| -> Vec<&str> {
        queries
            .iter()
            .map(|query| query.query_id.as_str())
            .filter(|id| state.gather().standing(id) == Some(standing))
            .collect()
    };
    context.insert("changed", &of_standing(Standing::Changed));
    context.insert("own", &of_standing(Standing::Own));
    context.insert("clone_form", &clone_form);
    context.insert("clone_form_id", CLONE_FORM_ID);
    context.insert("path", BASE);
    super::helpers::inject_site_context(&state, &session, &mut context, BASE).await;

    render_admin_template(
        &state,
        &crate::routes::helpers::get_user_context(&session, &state).await,
        "admin/gather-list.html",
        context,
    )
    .await
}

/// Show create gather query form.
///
/// GET /admin/gather/create
async fn create_form(State(state): State<AppState>, session: Session) -> Response {
    let user = match require_gather_admin(&state, &session).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };

    let definition = QueryDefinition::default();
    let values = QueryFormValues {
        query_id: String::new(),
        label: String::new(),
        description: String::new(),
        definition_json: serde_json::to_string(&definition).unwrap_or_default(),
        display_json: serde_json::to_string(&QueryDisplay::default()).unwrap_or_default(),
        template: true,
    };
    let page = EditorPage {
        editing: None,
        values: &values,
        definition: &definition,
        cannot_show: false,
        unindexed: &[],
    };
    render_editor(&state, &session, &user, &page, &[]).await
}

/// Handle create gather query form submission.
///
/// POST /admin/gather/create
async fn create_submit(
    State(state): State<AppState>,
    session: Session,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_gather_admin(&state, &session).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let values = QueryFormValues::from_posted(&posted);

    let mut errors = Vec::new();
    if values.query_id.is_empty() {
        errors.push(ValidationError::field("query_id", "Query ID is required."));
    } else if !is_valid_query_id(&values.query_id) {
        errors.push(ValidationError::field(
            "query_id",
            "Query ID must start with a letter and contain only lowercase letters, numbers, hyphens, underscores, dots, and colons.",
        ));
    }
    if values.label.is_empty() {
        errors.push(ValidationError::field("label", "Label is required."));
    }
    // One the site has and does not show (its plugin is off here) is taken too.
    if state.gather().standing(&values.query_id).is_some() {
        errors.push(ValidationError::field(
            "query_id",
            format!(
                "A gather query with ID '{}' already exists.",
                values.query_id
            ),
        ));
    }
    let (definition, mut display, query_errors) = read_query(&values, None);
    errors.extend(query_errors);
    errors.extend(read_spread_settings(
        &posted,
        &mut display,
        &values.query_id,
        &definition,
    ));
    errors.extend(
        state
            .gather()
            .record_field_errors(&definition)
            .into_iter()
            .map(ValidationError::form),
    );
    errors.extend(feed_path_errors(&state, &values.query_id, &display));

    let form_state =
        match admin_form::check(&state, &session, &user, &posted, QUERY_FORM_ID, errors).await {
            Ok(form_state) => form_state,
            Err(Ok(errors)) => {
                let page = EditorPage {
                    editing: None,
                    values: &values,
                    definition: &definition,
                    cannot_show: false,
                    unindexed: &[],
                };
                return render_editor(&state, &session, &user, &page, &errors).await;
            }
            Err(Err(response)) => return response,
        };

    let now = chrono::Utc::now().timestamp();
    let query = GatherQuery {
        query_id: values.query_id.clone(),
        label: values.label.clone(),
        description: values.stored_description(),
        definition,
        display,
        plugin: crate::plugin::names::ADMIN.to_string(),
        created: now,
        changed: now,
    };

    let template = offers_copies(&state).then_some(values.template);
    match state.gather().register_query_as(query, template).await {
        Ok(()) => {
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            tracing::info!(query_id = %values.query_id, "gather query created");
            // A field this gather filters or sorts on is now marked unless it
            // says otherwise (B207): build its index.
            state.reconcile_field_indexes();
            Redirect::to(BASE).into_response()
        }
        Err(e) => {
            tracing::error!(error = %e, "failed to create gather query");
            render_server_error("Failed to create gather query.")
        }
    }
}

/// Show edit gather query form.
///
/// GET /admin/gather/{id}/edit
async fn edit_form(
    State(state): State<AppState>,
    session: Session,
    Path(id): Path<String>,
) -> Response {
    let user = match require_gather_admin(&state, &session).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };

    let Some(query) = state.gather().get_query(&id) else {
        return render_not_found();
    };

    // Fields this gather filters or sorts on that no index serves (B207).
    let unindexed = crate::gather::field_index::unindexed_fields(
        state.db(),
        state.content_types(),
        state.gather(),
        &query.definition,
    )
    .await;
    let values = QueryFormValues {
        query_id: query.query_id.clone(),
        label: query.label.clone(),
        description: query.description.clone().unwrap_or_default(),
        definition_json: serde_json::to_string(&query.definition).unwrap_or_default(),
        display_json: serde_json::to_string(&query.display).unwrap_or_default(),
        template: state.gather().is_template(&id),
    };
    let page = EditorPage {
        editing: Some(&id),
        values: &values,
        definition: &query.definition,
        cannot_show: builder_cannot_show(&query.definition),
        unindexed: &unindexed,
    };
    render_editor(&state, &session, &user, &page, &[]).await
}

/// Handle edit gather query form submission.
///
/// POST /admin/gather/{id}/save
async fn save_submit(
    State(state): State<AppState>,
    session: Session,
    Path(id): Path<String>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_gather_admin(&state, &session).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };

    let Some(existing) = state.gather().get_query(&id) else {
        return render_not_found();
    };

    let mut values = QueryFormValues::from_posted(&posted);
    // The id is fixed once the query exists: show the stored one.
    values.query_id = id.clone();
    let mut errors = Vec::new();
    if values.label.is_empty() {
        errors.push(ValidationError::field("label", "Label is required."));
    }
    let (definition, mut display, query_errors) = read_query(&values, Some(&existing));
    errors.extend(query_errors);
    errors.extend(read_spread_settings(
        &posted,
        &mut display,
        &id,
        &definition,
    ));
    errors.extend(
        state
            .gather()
            .record_field_errors(&definition)
            .into_iter()
            .map(ValidationError::form),
    );
    errors.extend(feed_path_errors(&state, &id, &display));

    let form_state =
        match admin_form::check(&state, &session, &user, &posted, QUERY_FORM_ID, errors).await {
            Ok(form_state) => form_state,
            Err(Ok(errors)) => {
                let page = EditorPage {
                    editing: Some(&id),
                    values: &values,
                    definition: &definition,
                    cannot_show: builder_cannot_show(&existing.definition)
                        || builder_cannot_show(&definition),
                    unindexed: &[],
                };
                return render_editor(&state, &session, &user, &page, &errors).await;
            }
            Err(Err(response)) => return response,
        };

    // Update the query (preserve original created timestamp and plugin)
    let now = chrono::Utc::now().timestamp();
    let query = GatherQuery {
        query_id: id.clone(),
        label: values.label.clone(),
        description: values.stored_description(),
        definition,
        display,
        plugin: existing.plugin,
        created: existing.created,
        changed: now,
    };

    let template = offers_copies(&state).then_some(values.template);
    match state.gather().register_query_as(query, template).await {
        Ok(()) => {
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            tracing::info!(query_id = %id, "gather query updated");
            state.reconcile_field_indexes();
            Redirect::to(BASE).into_response()
        }
        Err(e) => {
            tracing::error!(error = %e, "failed to update gather query");
            render_server_error("Failed to update gather query.")
        }
    }
}

/// "Unformatted", which an older builder offered and no release could
/// save, posted without a spread: the `list` spread with style `plain`
/// (`docs/design/display.md`, section 4). `format` itself already reads it
/// as `list`.
fn unformatted_as_plain_list(submitted_json: &str, display: &mut QueryDisplay) {
    let Ok(submitted) = serde_json::from_str::<serde_json::Value>(submitted_json) else {
        return;
    };
    let unformatted =
        submitted.get("format").and_then(serde_json::Value::as_str) == Some("unformatted");
    if unformatted
        && submitted
            .get("spread")
            .is_none_or(serde_json::Value::is_null)
    {
        display.layout.spread = Some(crate::gather::SpreadChoice {
            name: crate::display::spread::LIST.to_string(),
            settings: serde_json::json!({ "style": "plain" }),
        });
    }
}

/// The display a save submits, laid over the stored one: each top-level key the
/// submitted JSON object carries replaces the stored key, and every key it
/// leaves out keeps its stored value.
///
/// So a form that edits some of a display's keys (the gather builder edits
/// format, page size, empty text, canonical URL, pager and feed settings) cannot
/// erase the others (routes, a feed it never showed, header and footer) by not
/// knowing them. A key sent as `null` is cleared.
fn display_over_stored(
    stored: &QueryDisplay,
    submitted_json: &str,
) -> Result<QueryDisplay, serde_json::Error> {
    let submitted: serde_json::Value = serde_json::from_str(submitted_json)?;
    let mut merged = serde_json::to_value(stored)?;
    if let (Some(merged), Some(submitted)) = (merged.as_object_mut(), submitted.as_object()) {
        for (key, value) in submitted {
            merged.insert(key.clone(), value.clone());
        }
    } else {
        // Not an object: let deserialization say what is wrong with it.
        return QueryDisplay::from_value_strict(submitted);
    }
    QueryDisplay::from_value_strict(merged)
}

/// Clone a gather query.
///
/// POST /admin/gather/{id}/clone
async fn clone_query(
    State(state): State<AppState>,
    session: Session,
    Path(id): Path<String>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_gather_admin(&state, &session).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let form_state = match admin_form::check(
        &state,
        &session,
        &user,
        &posted,
        CLONE_FORM_ID,
        Vec::new(),
    )
    .await
    {
        Ok(form_state) => form_state,
        Err(Ok(errors)) => return super::admin_form::refused(&errors),
        Err(Err(response)) => return response,
    };

    if state.gather().get_query(&id).is_none() {
        return render_not_found();
    }

    let timestamp = chrono::Utc::now().timestamp();
    let new_id = format!("{id}-copy-{timestamp}");

    match state.gather().clone_query(&id, &new_id).await {
        Ok(_) => {
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            tracing::info!(source = %id, new_id = %new_id, "gather query cloned");
            Redirect::to(BASE).into_response()
        }
        Err(e) => {
            tracing::error!(error = %e, "failed to clone gather query");
            render_server_error("Failed to clone gather query.")
        }
    }
}

/// The gather `id` when this site made it. A shipped one is not its to delete,
/// and a changed one is put back.
fn deletable(state: &AppState, id: &str) -> Option<GatherQuery> {
    let gathers = state.gather();
    gathers
        .get_query(id)
        .filter(|_| gathers.standing(id) == Some(Standing::Own))
}

/// The delete confirmation form for the query `id`.
fn delete_form_for(id: &str) -> crate::form::Form {
    crate::form::Form::new(DELETE_FORM_ID)
        .action(format!("{BASE}/{id}/delete"))
        .element(
            "op",
            FormElement::submit("Delete")
                .attribute("class", "button--danger")
                .weight(10),
        )
}

/// Ask before deleting a gather query.
///
/// GET /admin/gather/{id}/delete
async fn delete_form(
    State(state): State<AppState>,
    session: Session,
    Path(id): Path<String>,
) -> Response {
    let user = match require_gather_admin(&state, &session).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let Some(query) = deletable(&state, &id) else {
        return render_not_found();
    };
    let form_html =
        match admin_form::render(&state, &session, &user, delete_form_for(&id), &[]).await {
            Ok(html) => html,
            Err(response) => return response,
        };
    let viewer = super::helpers::user_context_for(&state, &user).await;
    let mut context = tera::Context::new();
    context.insert("label", &query.label);
    context.insert("form", &form_html);
    context.insert("path", &format!("{BASE}/{id}/delete"));
    render_admin_template(&state, &viewer, "admin/gather-delete.html", context).await
}

/// Delete a gather query.
///
/// POST /admin/gather/{id}/delete
async fn delete_query(
    State(state): State<AppState>,
    session: Session,
    Path(id): Path<String>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_gather_admin(&state, &session).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let form_state =
        match admin_form::check(&state, &session, &user, &posted, DELETE_FORM_ID, Vec::new()).await
        {
            Ok(form_state) => form_state,
            Err(Ok(errors)) => return super::admin_form::refused(&errors),
            Err(Err(response)) => return response,
        };

    if deletable(&state, &id).is_none() {
        return render_not_found();
    }
    match state.gather().delete_query(&id).await {
        Ok(true) => {
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            tracing::info!(query_id = %id, "gather query deleted");
            Redirect::to(BASE).into_response()
        }
        Ok(false) => render_not_found(),
        Err(e) => {
            tracing::error!(error = %e, "failed to delete gather query");
            render_server_error("Failed to delete gather query.")
        }
    }
}

/// The address of the page that puts the gather `id` back.
fn restore_path(id: &str) -> String {
    format!("{BASE}/{id}/restore")
}

/// Ask before putting a changed gather back as shipped.
///
/// GET /admin/gather/{id}/restore
async fn restore_form(
    State(state): State<AppState>,
    session: Session,
    Path(id): Path<String>,
) -> Response {
    let user = match require_gather_admin(&state, &session).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let gathers = state.gather();
    let Some((own, shipped)) = gathers
        .get_query(&id)
        .and_then(|_| gathers.copy_and_shipped(&id))
    else {
        return render_not_found();
    };
    let taken = gathers.address_taken(crate::tenant_scope::write_tenant(), &shipped);
    let path = restore_path(&id);
    let form = crate::form::Form::new(RESTORE_FORM_ID)
        .action(path.clone())
        .element(
            "op",
            FormElement::submit("Put back as shipped")
                .attribute("class", "button--danger")
                .weight(10),
        );
    let form_html = match admin_form::render(&state, &session, &user, form, &[]).await {
        Ok(html) => html,
        Err(response) => return response,
    };
    let addresses = |query: &GatherQuery| -> Vec<String> {
        query
            .display
            .routes
            .iter()
            .map(|route| route.path.clone())
            .chain(query.display.canonical_url.clone())
            .chain(super::feed::served_paths(query))
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect()
    };
    let before = addresses(&own);
    let after = addresses(&shipped);
    let gone: Vec<&String> = before.iter().filter(|a| !after.contains(a)).collect();
    let viewer = super::helpers::user_context_for(&state, &user).await;
    let mut context = tera::Context::new();
    context.insert("query_id", &id);
    context.insert("label", &own.label);
    context.insert("shipped_label", &shipped.label);
    context.insert("addresses", &after);
    context.insert("addresses_gone", &gone);
    if let Some(taken) = &taken {
        context.insert("taken_path", &taken.path);
        context.insert("taken_by", &taken.other);
    }
    context.insert("form", &form_html);
    context.insert("path", &path);
    render_admin_template(&state, &viewer, "admin/gather-restore.html", context).await
}

/// Put a changed gather back as shipped, through the tool
/// [`GATHER_RESTORE`].
///
/// POST /admin/gather/{id}/restore
async fn restore_submit(
    State(state): State<AppState>,
    session: Session,
    Path(id): Path<String>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_gather_admin(&state, &session).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let form_state = match admin_form::check(
        &state,
        &session,
        &user,
        &posted,
        RESTORE_FORM_ID,
        Vec::new(),
    )
    .await
    {
        Ok(form_state) => form_state,
        Err(Ok(errors)) => return super::admin_form::refused(&errors),
        Err(Err(response)) => return response,
    };
    if let Err(error) = super::web_tool::run(
        &state,
        user.id,
        GATHER_RESTORE,
        serde_json::json!({ "query_id": id }),
    )
    .await
    {
        return match error {
            crate::tools::ToolError::Internal => {
                super::web_tool::failure(&error, "The gather could not be put back.")
            }
            error => super::web_tool::refusal(&error, "You cannot put this gather back."),
        };
    }
    admin_form::submitted(&state, &user, &form_state, &posted).await;
    super::flash::set(
        &session,
        super::flash::Level::Status,
        "The gather is as shipped again.",
    )
    .await;
    Redirect::to(&format!("{BASE}/{id}/edit")).into_response()
}

/// Validate a query ID format.
///
/// Must start with a lowercase letter and contain only lowercase letters,
/// numbers, hyphens, underscores, dots, and colons. Matches the HTML
/// pattern `[a-z0-9_.:-]+` the query editor's `query_id` field carries.
fn is_valid_query_id(id: &str) -> bool {
    if id.is_empty() {
        return false;
    }

    let mut chars = id.chars();

    // First character must be lowercase letter
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_lowercase() {
        return false;
    }

    // Remaining characters: lowercase letters, digits, hyphens, underscores, dots, colons
    chars.all(|c| {
        c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_' || c == '.' || c == ':'
    })
}

// =============================================================================
// Router
// =============================================================================

/// Create the gather admin router.
pub fn router() -> Router<AppState> {
    Router::new()
        .route(BASE, get(list_queries))
        .route(
            "/admin/gather/create",
            get(create_form).post(create_submit.erased()),
        )
        .route("/admin/gather/{id}/edit", get(edit_form))
        .route("/admin/gather/{id}/save", post(save_submit))
        .route("/admin/gather/{id}/clone", post(clone_query))
        .route(
            "/admin/gather/{id}/delete",
            get(delete_form).post(delete_query.erased()),
        )
        .route(
            "/admin/gather/{id}/restore",
            get(restore_form).post(restore_submit.erased()),
        )
        .layer(axum::middleware::from_fn(super::admin_confirm::ask_first))
}
