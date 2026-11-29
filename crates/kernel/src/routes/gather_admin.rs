//! Admin routes for gather query management. Every form here goes through
//! `FormService` (`admin_form`): the create and edit form (the builder's
//! controls inside it), the list's filter and sort, and each row's Clone and
//! Delete buttons.

use axum::extract::{Path, State};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Router};
use serde_json::Value;
use tower_sessions::Session;

use crate::content::submission::PostedForm;
use crate::form::{FormElement, ValidationError};
use crate::gather::{
    GatherQuery, GatherService, MAX_ITEMS_PER_PAGE, QueryDefinition, QueryDisplay,
};
use crate::i18n::UiMessage;
use crate::models::User;
use crate::state::AppState;

use super::admin_form::{self, ROW_FORM_ID, RowForm};
use super::admin_list::{self, ListQuery, page_of, sort_rows};
use super::admin_nav::AdminText;
use super::helpers::{
    render_admin_template, render_not_found, render_server_error, require_permission,
};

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

/// The display formats the builder offers. "List of items", not "List": the
/// word alone is also a verb, and a translator could not tell which.
const DISPLAY_FORMAT_OPTIONS: &[(&str, &str)] = &[
    ("table", "Table"),
    ("unformatted", "Unformatted"),
    ("list", "List of items"),
    ("grid", "Grid"),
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

/// The filter operators the builder offers, value and English label.
const BUILDER_OPERATORS: &[(&str, &str)] = &[
    ("equals", "Equals"),
    ("not_equals", "Not equals"),
    ("contains", "Contains"),
    ("not_contains", "Not contains"),
    ("greater_than", "Greater than"),
    ("less_than", "Less than"),
    ("in", "In"),
    ("not_in", "Not in"),
    ("is_null", "Is null"),
    ("is_not_null", "Is not null"),
    ("full_text_search", "Full-text search"),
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
    ("remove", "Remove"),
    ("remove_filter", "Remove filter"),
    ("sort_field_name", "Sort field name"),
    ("sort_direction", "Sort direction"),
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

/// Insert the row-builder option lists into a gather form render's context,
/// alongside `base_table_options` and `display_format_options`: every render
/// of `admin/gather-form.html` needs them, success or redisplayed-with-errors
/// alike.
fn insert_builder_words(context: &mut tera::Context) {
    context.insert("builder_operators", BUILDER_OPERATORS);
    context.insert("builder_join_types", BUILDER_JOIN_TYPES);
    context.insert("builder_sort_directions", BUILDER_SORT_DIRECTIONS);
    context.insert("builder_strings", BUILDER_STRINGS);
}

/// Whether a definition uses a shape the builder has no control for. The
/// builder rebuilds the definition from its controls on save, so it would
/// drop such a shape; it refuses instead.
fn builder_cannot_show(definition: &QueryDefinition) -> bool {
    !definition.filter_groups.is_empty() || definition.aggregation.is_set()
}

// =============================================================================
// Form
// =============================================================================

/// The create and edit gather form.
const GATHER_FORM_ID: &str = "gather_form";

/// What the gather form shows: the submitted values again, or the stored
/// query's.
struct GatherValues<'a> {
    query_id: &'a str,
    label: &'a str,
    description: &'a str,
    /// The definition the builder starts from (its base table).
    definition: &'a QueryDefinition,
    /// The definition and display as the builder's hidden fields hold them.
    definition_json: &'a str,
    display_json: &'a str,
    /// Whether the definition has a shape the builder cannot show; saving is
    /// then off.
    cannot_show: bool,
}

/// The admin page words in the language of the signed-in `user`.
async fn admin_text(state: &AppState, user: &User) -> AdminText {
    let viewer = super::helpers::user_context_for(state, user).await;
    AdminText::for_page(state, &viewer, "/admin/").await
}

/// A heading of the builder, `heading` (English) with the id `id`, opening
/// one of its parts.
fn builder_heading(text: &AdminText, id: &str, heading: &str) -> FormElement {
    FormElement::markup(format!(
        r#"<h2 class="gather-section" id="{id}">{}</h2>"#,
        text.html(heading, &[])
    ))
}

/// A list of rows the builder's script adds and removes (filters, sorts,
/// relationships, includes): its heading, an optional note, the container
/// `{rows}-container` and the button `add-{row}`.
fn builder_rows(
    text: &AdminText,
    rows: &str,
    row: &str,
    heading: &str,
    note: Option<&str>,
    button: &str,
) -> FormElement {
    let note = note
        .map(|n| format!(r#"<p class="description">{}</p>"#, text.html(n, &[])))
        .unwrap_or_default();
    FormElement::markup(format!(
        r#"<div id="{rows}-section">
    <h3>{}</h3>{note}
    <div id="{rows}-container"></div>
    <button type="button" id="add-{row}" class="button button--secondary">{}</button>
</div>"#,
        text.html(heading, &[]),
        text.html(button, &[]),
    ))
}

/// The create (`editing` false) or edit gather form posting to `action`,
/// showing `values`.
///
/// The builder's script (`static/js/gather-builder.js`) finds its controls
/// by id, starts them from `definition_json` and `display_json`, and writes
/// them back there before the form is sent; the handlers read only those
/// two, the id, the label and the description. The rows it adds and removes
/// live in markup containers.
fn gather_form(
    action: &str,
    editing: bool,
    values: &GatherValues<'_>,
    text: &AdminText,
) -> crate::form::Form {
    let json = |v: &str| {
        Value::String(if v.is_empty() {
            "{}".to_string()
        } else {
            v.to_string()
        })
    };
    let mut query_id = FormElement::textfield()
        .title("Query ID")
        .description(
            "Machine name (e.g., \"blog.recent_posts\"). Lowercase letters, numbers, dots, \
             colons, hyphens and underscores. Cannot be changed after creation.",
        )
        .default_value(values.query_id.to_string())
        .required()
        .attribute("pattern", "[a-z0-9_.:-]+")
        .attribute("spellcheck", "false")
        .attribute("autocapitalize", "none")
        .attribute("size", "30")
        .weight(3);
    if editing {
        query_id = query_id.attribute("readonly", "readonly");
    }
    let mut submit = FormElement::submit(if editing {
        "Save changes"
    } else {
        "Create query"
    })
    .weight(100);
    if values.cannot_show {
        submit = submit.disabled();
    }
    let base_table = if values.definition.base_table.is_empty() {
        "item"
    } else {
        values.definition.base_table.as_str()
    };
    // Suggested field names for filters and sorts on content: the item
    // columns, `promote` and `sticky` among them, so a front page gather can
    // list promoted items and a listing can put sticky items first. A JSONB
    // field is still typed as `fields.<name>`.
    let columns: String = [
        "title",
        "type",
        "status",
        "promote",
        "sticky",
        "created",
        "changed",
        "author_id",
        "language",
    ]
    .iter()
    .map(|c| format!(r#"<option value="{c}">"#))
    .collect();
    let checkbox = |title: String, checked: bool, weight: i32| {
        FormElement::checkbox()
            .title(title)
            .default_value(checked)
            .weight(weight)
    };

    let mut form = crate::form::Form::new(GATHER_FORM_ID)
        .action(action)
        .attribute("id", "gather-form")
        .element(
            "definition_json",
            FormElement::hidden()
                .default_value(json(values.definition_json))
                .weight(0),
        )
        .element(
            "display_json",
            FormElement::hidden()
                .default_value(json(values.display_json))
                .weight(1),
        )
        .element("query_id", query_id)
        .element(
            "label",
            FormElement::textfield()
                .title("Label")
                .default_value(values.label.to_string())
                .required()
                .attribute("size", "30")
                .weight(4),
        )
        .element(
            "description",
            FormElement::textarea(2)
                .title("Description")
                .default_value(values.description.to_string())
                .weight(5),
        )
        // The query definition.
        .element(
            "definition_heading",
            builder_heading(text, "gather-definition-heading", "Query definition").weight(10),
        )
        .element(
            "base_table",
            FormElement::select(owned(BASE_TABLE_OPTIONS))
                .title("Base table")
                .description(text.text(
                    "The table the query reads: {tables}.",
                    &[("tables", "item, users, url_alias, role, gather_query")],
                ))
                .default_value(base_table.to_string())
                .required()
                .weight(11),
        )
        .element(
            "item_columns",
            FormElement::markup(format!(
                r#"<datalist id="gather-item-columns">{columns}</datalist>"#
            ))
            .weight(12),
        )
        .element(
            "filters",
            builder_rows(text, "filters", "filter", "Filters", None, "Add filter").weight(13),
        )
        .element(
            "sorts",
            builder_rows(text, "sorts", "sort", "Sort criteria", None, "Add sort").weight(14),
        )
        .element(
            "relationships",
            builder_rows(
                text,
                "relationships",
                "relationship",
                "Relationships (joins)",
                Some("Maximum 3 relationships allowed."),
                "Add relationship",
            )
            .weight(15),
        )
        // How the results are shown.
        .element(
            "display_heading",
            builder_heading(text, "gather-display-heading", "Display configuration").weight(20),
        )
        .element(
            "display_format",
            FormElement::select(owned(DISPLAY_FORMAT_OPTIONS))
                .title("Format")
                .default_value("table")
                .required()
                .weight(21),
        )
        .element(
            "items_per_page",
            FormElement::input("number")
                .title("Items per page")
                .description(
                    "Maximum: 100. Leave blank to use the site's items per page (Site settings).",
                )
                .attribute("min", "1")
                .attribute("max", "100")
                .weight(22),
        )
        .element(
            "empty_text",
            FormElement::textfield()
                .title("Empty text")
                .description(text.text(
                    "Shown when the query finds nothing, such as “{example}”.",
                    &[("example", "No results found.")],
                ))
                .weight(23),
        )
        .element(
            "canonical_url",
            FormElement::textfield()
                .title("Canonical URL")
                .description(text.text(
                    "Optional. When set, pager links and filter form actions use this URL \
                     instead of {path}, for example {example}.",
                    &[("path", "/gather/{query_id}"), ("example", "/conferences")],
                ))
                .attribute("size", "30")
                .attribute("spellcheck", "false")
                .attribute("autocapitalize", "none")
                .weight(24),
        )
        .element(
            "pager",
            FormElement::fieldset()
                .title("Pager")
                .weight(25)
                .child(
                    "pager_enabled",
                    checkbox("Enable pager".to_string(), true, 0),
                )
                .child(
                    "pager_show_count",
                    checkbox("Show result count".to_string(), false, 1),
                )
                .child(
                    "pager_zero_based",
                    checkbox(
                        text.text(
                            "Count {parameter} from 0 (Drupal links)",
                            &[("parameter", "?page=")],
                        ),
                        false,
                        2,
                    ),
                ),
        )
        .element(
            // Shown only for a gather that has a feed (display.feed).
            "feed_settings",
            FormElement::fieldset()
                .title("Feed")
                .description("RSS and Atom alike. Saving keeps the feed's path and title.")
                .attribute("data-feed-settings", "")
                .attribute("hidden", "hidden")
                .weight(26)
                .child(
                    "feed_items",
                    FormElement::input("number")
                        .title("Number of items in the feed")
                        .attribute("min", "1")
                        .attribute("max", "200")
                        .weight(0),
                )
                .child(
                    "feed_full_content",
                    checkbox(
                        "Each entry carries the full text, not only the summary".to_string(),
                        false,
                        1,
                    ),
                ),
        )
        .element(
            "includes",
            builder_rows(
                text,
                "includes",
                "include",
                "Includes (sub-queries)",
                Some(
                    "Nest child query results into parent items. Each include runs a batched \
                     sub-query, matching child rows to parent rows by field.",
                ),
                "Add include",
            )
            .weight(27),
        )
        // A preview of what the query finds.
        .element(
            "preview_heading",
            builder_heading(text, "gather-preview-heading", "Preview").weight(30),
        )
        .element(
            "preview",
            FormElement::markup(format!(
                r#"<div id="preview-panel">
    <button type="button" id="preview-btn" class="button button--secondary">{}</button>
    <div id="preview-results" class="gather-preview-results" aria-live="polite"></div>
</div>"#,
                text.html("Load preview", &[])
            ))
            .weight(31),
        )
        .element("op", submit);
    if values.cannot_show {
        form = form.element(
            "cannot_show",
            FormElement::markup(format!(
                r#"<div class="notice notice--warning" role="status" id="gather-builder-cannot-show">
    <strong class="notice__label">{}</strong>
    {}
</div>"#,
                text.html("Warning:", &[]),
                text.html(
                    "This gather uses filter groups or a summary (group_by, aggregates, having, \
                     distinct), which this builder cannot show. Saving is off here, because \
                     saving would lose them. Change it where it is defined: its config file or \
                     the plugin that installs it.",
                    &[],
                ),
            ))
            .weight(2),
        );
    }
    form
}

/// `list` as the owned option pairs a select element takes.
fn owned(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter()
        .map(|(v, l)| ((*v).to_string(), (*l).to_string()))
        .collect()
}

/// Draw the create (`editing` none) or edit page of the gather form with
/// `values` and `errors`.
async fn render_gather_form(
    state: &AppState,
    session: &Session,
    user: &User,
    editing: Option<&str>,
    values: &GatherValues<'_>,
    errors: &[ValidationError],
) -> Response {
    let (action, path) = match editing {
        Some(id) => (
            format!("/admin/gather/{id}/save"),
            format!("/admin/gather/{id}/edit"),
        ),
        None => (
            "/admin/gather/create".to_string(),
            "/admin/gather/create".to_string(),
        ),
    };
    let text = admin_text(state, user).await;
    let form = match admin_form::render(
        state,
        session,
        user,
        gather_form(&action, editing.is_some(), values, &text),
        errors,
    )
    .await
    {
        Ok(html) => html,
        Err(response) => return response,
    };

    let mut context = tera::Context::new();
    context.insert("form", &form);
    context.insert("editing", &editing.is_some());
    context.insert("label", values.label);
    insert_builder_words(&mut context);
    context.insert("path", &path);
    super::helpers::inject_site_context(state, session, &mut context, "/admin/gather").await;

    render_admin_template(
        state,
        &crate::routes::helpers::get_user_context(session, state).await,
        "admin/gather-form.html",
        context,
    )
    .await
}

/// A problem with the whole form, `message` translated by `text` (its
/// placeholders filled).
fn form_error(text: &AdminText, message: &UiMessage) -> ValidationError {
    ValidationError::form(text.message(message))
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
    let user = match require_permission(&state, &session, "administer site").await {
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

    // Each row's Clone (straight away) and Delete (asks first) buttons.
    let text = admin_text(&state, &user).await;
    let mut rows = Vec::with_capacity(queries.len() * 2);
    for g in &queries {
        rows.push(RowForm {
            action: format!("/admin/gather/{}/clone", g.query_id),
            label: text.text("Clone {name}", &[("name", &g.label)]),
            question: None,
            class: "link-button".to_string(),
            hidden: Vec::new(),
        });
        rows.push(RowForm::delete(
            format!("/admin/gather/{}/delete", g.query_id),
            text.text("Delete {name}", &[("name", &g.label)]),
            text.text("Delete the {name} query?", &[("name", &g.label)]),
        ));
    }
    let row_forms = match admin_form::row_forms(&state, &session, &user, rows).await {
        Ok(forms) => forms,
        Err(response) => return response,
    };
    let (mut clone_forms, mut delete_forms) = (Vec::new(), Vec::new());
    for (i, html) in row_forms.into_iter().enumerate() {
        if i % 2 == 0 {
            clone_forms.push(html);
        } else {
            delete_forms.push(html);
        }
    }

    let view = query.view(total, queries.len(), Some(&sort));
    let list_forms = match admin_list::forms(
        &state,
        &session,
        &user,
        &view,
        "/admin/gather",
        &text.text("Filter gather queries", &[]),
        vec![admin_list::text_filter(
            "Label, ID, table or plugin contains",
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
    context.insert("queries", &queries);
    context.insert("clone_forms", &clone_forms);
    context.insert("delete_forms", &delete_forms);
    context.insert("path", "/admin/gather");
    super::helpers::inject_site_context(&state, &session, &mut context, "/admin/gather").await;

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
    let user = match require_permission(&state, &session, "administer site").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };

    let default_definition = QueryDefinition::default();
    let default_display = QueryDisplay::default();
    let empty_definition = serde_json::to_string(&default_definition).unwrap_or_default();
    let empty_display = serde_json::to_string(&default_display).unwrap_or_default();

    let values = GatherValues {
        query_id: "",
        label: "",
        description: "",
        definition: &default_definition,
        definition_json: &empty_definition,
        display_json: &empty_display,
        cannot_show: false,
    };
    render_gather_form(&state, &session, &user, None, &values, &[]).await
}

/// Handle create gather query form submission.
///
/// POST /admin/gather/create
async fn create_submit(
    State(state): State<AppState>,
    session: Session,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let user = match require_permission(&state, &session, "administer site").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let posted = PostedForm(pairs);
    let text = admin_text(&state, &user).await;

    // Validate basic fields
    let mut errors = Vec::new();

    let query_id = posted
        .get("query_id")
        .unwrap_or_default()
        .trim()
        .to_string();
    let label = posted.get("label").unwrap_or_default().trim().to_string();
    let description = posted.get("description").map(str::to_string);
    let definition_json = posted.get("definition_json").unwrap_or_default();
    let display_json = posted.get("display_json").unwrap_or_default();

    if query_id.is_empty() {
        errors.push(ValidationError::field("query_id", "Query ID is required."));
    } else if !is_valid_query_id(&query_id) {
        errors.push(ValidationError::field(
            "query_id",
            "Query ID must start with a letter and contain only lowercase letters, numbers, hyphens, underscores, dots, and colons.",
        ));
    }

    if label.is_empty() {
        errors.push(ValidationError::field("label", "Label is required."));
    }

    // Check if query ID already exists
    if state.gather().get_query(&query_id).is_some() {
        errors.push(ValidationError::field(
            "query_id",
            text.message(
                &UiMessage::new("A gather query with ID '{id}' already exists.")
                    .arg("id", &query_id),
            ),
        ));
    }

    // Parse definition JSON
    let definition: QueryDefinition = match serde_json::from_str(definition_json) {
        Ok(d) => d,
        Err(e) => {
            errors.push(form_error(
                &text,
                &UiMessage::new("Invalid definition JSON: {error}").arg("error", e.to_string()),
            ));
            QueryDefinition::default()
        }
    };

    // Parse display JSON
    let display: QueryDisplay = match serde_json::from_str(display_json) {
        Ok(d) => d,
        Err(e) => {
            errors.push(form_error(
                &text,
                &UiMessage::new("Invalid display JSON: {error}").arg("error", e.to_string()),
            ));
            QueryDisplay::default()
        }
    };

    // Validate definition
    let definition_errors = GatherService::validate_definition(&definition);
    errors.extend(definition_errors.into_iter().map(ValidationError::form));
    if builder_cannot_show(&definition) {
        errors.push(ValidationError::form(BUILDER_CANNOT_SHOW));
    }

    // Cap items_per_page
    let mut display = display;
    if display
        .items_per_page
        .is_some_and(|n| n > MAX_ITEMS_PER_PAGE)
    {
        display.items_per_page = Some(MAX_ITEMS_PER_PAGE);
    }

    match admin_form::check(&state, &session, &user, &posted, GATHER_FORM_ID, errors).await {
        Ok(()) => {}
        Err(Ok(errors)) => {
            let values = GatherValues {
                query_id: &query_id,
                label: &label,
                description: description.as_deref().unwrap_or_default(),
                definition: &definition,
                definition_json,
                display_json,
                cannot_show: false,
            };
            return render_gather_form(&state, &session, &user, None, &values, &errors).await;
        }
        Err(Err(response)) => return response,
    }

    // Build the query
    let now = chrono::Utc::now().timestamp();
    let query = GatherQuery {
        query_id: query_id.clone(),
        label,
        description: description.filter(|s| !s.trim().is_empty()),
        definition,
        display,
        plugin: "admin".to_string(),
        created: now,
        changed: now,
    };

    match state.gather().register_query(query).await {
        Ok(()) => {
            tracing::info!(query_id = %query_id, "gather query created");
            Redirect::to("/admin/gather").into_response()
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
    let user = match require_permission(&state, &session, "administer site").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };

    let Some(query) = state.gather().get_query(&id) else {
        return render_not_found();
    };

    let definition_json = serde_json::to_string(&query.definition).unwrap_or_default();
    let display_json = serde_json::to_string(&query.display).unwrap_or_default();

    let values = GatherValues {
        query_id: &query.query_id,
        label: &query.label,
        description: query.description.as_deref().unwrap_or_default(),
        definition: &query.definition,
        definition_json: &definition_json,
        display_json: &display_json,
        cannot_show: builder_cannot_show(&query.definition),
    };
    render_gather_form(&state, &session, &user, Some(&id), &values, &[]).await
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
    let user = match require_permission(&state, &session, "administer site").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };

    // Verify the query exists
    let Some(existing) = state.gather().get_query(&id) else {
        return render_not_found();
    };

    let posted = PostedForm(pairs);
    let text = admin_text(&state, &user).await;
    let description = posted.get("description").map(str::to_string);
    let definition_json = posted.get("definition_json").unwrap_or_default();
    let display_json = posted.get("display_json").unwrap_or_default();

    // Validate
    let mut errors = Vec::new();

    let label = posted.get("label").unwrap_or_default().trim().to_string();
    if label.is_empty() {
        errors.push(ValidationError::field("label", "Label is required."));
    }

    // Parse definition JSON
    let definition: QueryDefinition = match serde_json::from_str(definition_json) {
        Ok(d) => d,
        Err(e) => {
            errors.push(form_error(
                &text,
                &UiMessage::new("Invalid definition JSON: {error}").arg("error", e.to_string()),
            ));
            QueryDefinition::default()
        }
    };

    // Parse display JSON, over the stored display: a key the form did not send
    // keeps its stored value (B160). The builder edits only some of a
    // display's keys, so saving a gather there dropped its feed, its routes,
    // its header and footer.
    let display: QueryDisplay = match display_over_stored(&existing.display, display_json) {
        Ok(d) => d,
        Err(e) => {
            errors.push(form_error(
                &text,
                &UiMessage::new("Invalid display JSON: {error}").arg("error", e.to_string()),
            ));
            QueryDisplay::default()
        }
    };

    // Validate definition
    let definition_errors = GatherService::validate_definition(&definition);
    errors.extend(definition_errors.into_iter().map(ValidationError::form));
    // The stored definition counts too: the builder dropped what it could not
    // show before posting, so the submitted one alone would look fine.
    let cannot_show = builder_cannot_show(&existing.definition) || builder_cannot_show(&definition);
    if cannot_show {
        errors.push(ValidationError::form(BUILDER_CANNOT_SHOW));
    }

    // Cap items_per_page
    let mut display = display;
    if display
        .items_per_page
        .is_some_and(|n| n > MAX_ITEMS_PER_PAGE)
    {
        display.items_per_page = Some(MAX_ITEMS_PER_PAGE);
    }

    match admin_form::check(&state, &session, &user, &posted, GATHER_FORM_ID, errors).await {
        Ok(()) => {}
        Err(Ok(errors)) => {
            let values = GatherValues {
                query_id: &id,
                label: &label,
                description: description.as_deref().unwrap_or_default(),
                definition: &definition,
                definition_json,
                display_json,
                cannot_show,
            };
            return render_gather_form(&state, &session, &user, Some(&id), &values, &errors).await;
        }
        Err(Err(response)) => return response,
    }

    // Update the query (preserve original created timestamp and plugin)
    let now = chrono::Utc::now().timestamp();
    let query = GatherQuery {
        query_id: id.clone(),
        label,
        description: description.filter(|s| !s.trim().is_empty()),
        definition,
        display,
        plugin: existing.plugin,
        created: existing.created,
        changed: now,
    };

    match state.gather().register_query(query).await {
        Ok(()) => {
            tracing::info!(query_id = %id, "gather query updated");
            Redirect::to("/admin/gather").into_response()
        }
        Err(e) => {
            tracing::error!(error = %e, "failed to update gather query");
            render_server_error("Failed to update gather query.")
        }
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
        return serde_json::from_value(submitted);
    }
    serde_json::from_value(merged)
}

/// Check a row button's submission (Clone, Delete): `Some(response)` is a
/// refusal to send as is.
async fn refuse_row_post(
    state: &AppState,
    session: &Session,
    user: &User,
    posted: &PostedForm,
) -> Option<Response> {
    match admin_form::check(state, session, user, posted, ROW_FORM_ID, Vec::new()).await {
        Ok(()) => None,
        Err(Ok(_)) => Some(render_not_found()),
        Err(Err(response)) => Some(response),
    }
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
    let user = match require_permission(&state, &session, "administer site").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };

    if let Some(refusal) = refuse_row_post(&state, &session, &user, &PostedForm(pairs)).await {
        return refusal;
    }

    if state.gather().get_query(&id).is_none() {
        return render_not_found();
    }

    let timestamp = chrono::Utc::now().timestamp();
    let new_id = format!("{id}-copy-{timestamp}");

    match state.gather().clone_query(&id, &new_id).await {
        Ok(_) => {
            tracing::info!(source = %id, new_id = %new_id, "gather query cloned");
            Redirect::to("/admin/gather").into_response()
        }
        Err(e) => {
            tracing::error!(error = %e, "failed to clone gather query");
            render_server_error("Failed to clone gather query.")
        }
    }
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
    let user = match require_permission(&state, &session, "administer site").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };

    if let Some(refusal) = refuse_row_post(&state, &session, &user, &PostedForm(pairs)).await {
        return refusal;
    }

    match state.gather().delete_query(&id).await {
        Ok(true) => {
            tracing::info!(query_id = %id, "gather query deleted");
            Redirect::to("/admin/gather").into_response()
        }
        Ok(false) => render_not_found(),
        Err(e) => {
            tracing::error!(error = %e, "failed to delete gather query");
            render_server_error("Failed to delete gather query.")
        }
    }
}

/// Validate a query ID format.
///
/// Must start with a lowercase letter and contain only lowercase letters,
/// numbers, hyphens, underscores, dots, and colons. Matches the HTML
/// pattern `[a-z0-9_.:-]+` used in gather-form.html.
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
        .route("/admin/gather", get(list_queries))
        .route("/admin/gather/create", get(create_form).post(create_submit))
        .route("/admin/gather/{id}/edit", get(edit_form))
        .route("/admin/gather/{id}/save", post(save_submit))
        .route("/admin/gather/{id}/clone", post(clone_query))
        .route("/admin/gather/{id}/delete", post(delete_query))
        .layer(axum::middleware::from_fn(super::admin_confirm::ask_first))
}
