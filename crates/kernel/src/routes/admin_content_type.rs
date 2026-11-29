//! Admin routes for content type management. Every form here goes through
//! `FormService` (`admin_form`): the add and edit content type form, the add
//! and edit field forms, each field's Delete button, and the search settings
//! page's forms and buttons.

use axum::extract::{Path, State};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Json, Router};
use serde_json::Value;
use tower_sessions::Session;

use crate::content::submission::PostedForm;
use crate::content::{AddFieldError, CreateContentTypeError};
use crate::form::{FormElement, ValidationError};
use crate::models::User;
use crate::search::SearchSwitches;
use crate::state::AppState;

use super::admin_form::{self, ROW_FORM_ID, RowForm};
use super::admin_nav::AdminText;
use super::helpers::{
    MACHINE_NAME_ERROR, html_escape, is_valid_machine_name, render_admin_template,
    render_not_found, render_server_error, require_permission,
};

// =============================================================================
// Form data
// =============================================================================

/// The add and edit content type form.
const CONTENT_TYPE_FORM_ID: &str = "content_type_form";

/// The edit field form.
const FIELD_EDIT_FORM_ID: &str = "field_edit_form";

/// The search settings page's form that gives a field a weight.
const SEARCH_WEIGHT_FORM_ID: &str = "search_weight_form";

/// The add field form of the content type `type_name`. Its id names the
/// type: the add field AJAX callback reads the type back from the saved
/// state ([`handle_ajax_add_field`]).
fn add_field_form_id(type_name: &str) -> String {
    format!("manage_fields_{type_name}")
}

/// The field types the add-field form offers: value and English label,
/// translated by the select template.
const FIELD_TYPE_OPTIONS: &[(&str, &str)] = &[
    ("text", "Text (plain)"),
    ("text_long", "Text (long)"),
    ("integer", "Integer"),
    ("float", "Float"),
    ("boolean", "Boolean"),
    ("date", "Date"),
    ("email", "Email"),
    ("record_reference", "Reference"),
    ("category_reference", "Category reference (tags)"),
];

/// The preview choices of a content type: value and English label,
/// translated by the select template. Each label says what it means on its
/// own, so none needs a translation context.
const PREVIEW_OPTIONS: &[(&str, &str)] = &[
    ("disabled", "No preview"),
    ("optional", "Preview offered"),
    ("required", "Preview required before saving"),
];

/// The choices of the comment settings fieldset, value and label.
const COMMENT_MODE_OPTIONS: &[(&str, &str)] = &[
    ("open", "Open"),
    ("closed", "Closed: shown, no new comments"),
    ("hidden", "Hidden: not shown, no new comments"),
];
const COMMENT_THREADING_OPTIONS: &[(&str, &str)] = &[
    (
        "threaded",
        "Threaded: replies under the comment they answer",
    ),
    ("flat", "Flat: every comment in date order"),
];
const COMMENT_ORDER_OPTIONS: &[(&str, &str)] =
    &[("oldest", "Oldest first"), ("newest", "Newest first")];

/// The weights the search settings page offers a field: value and English
/// label. A is the title's alone.
const SEARCH_WEIGHT_OPTIONS: &[(&str, &str)] = &[
    ("B", "B - High priority"),
    ("C", "C - Normal priority"),
    ("D", "D - Low priority"),
];

/// `list` as the owned option pairs a select element takes.
fn owned(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter()
        .map(|(v, l)| ((*v).to_string(), (*l).to_string()))
        .collect()
}

/// The admin page words in the language of the signed-in `user`.
async fn admin_text(state: &AppState, user: &User) -> AdminText {
    let viewer = super::helpers::user_context_for(state, user).await;
    AdminText::for_page(state, &viewer, "/admin/").await
}

/// Content type form data, as posted.
#[derive(Debug)]
struct ContentTypeFormData {
    label: String,
    machine_name: String,
    description: Option<String>,
    title_label: Option<String>,
    published_default: Option<String>,
    revision_default: Option<String>,
    promote_default: Option<String>,
    sticky_default: Option<String>,
    moderation: Option<String>,
    preview_mode: Option<String>,
    comment_mode: Option<String>,
    comment_threading: Option<String>,
    comment_order: Option<String>,
    comment_per_page: Option<String>,
}

/// The per-type defaults the content type form edits, by settings key. Each
/// is a checkbox, stored as a boolean in the type's `settings`.
const DEFAULT_SWITCHES: &[&str] = &[
    "published_default",
    "revision_default",
    "promote_default",
    "sticky_default",
    // Content moderation (`content::moderation`): Draft, Published and
    // Archived, with a permission per transition.
    "moderation",
];

impl ContentTypeFormData {
    /// The submission `posted` carries.
    fn from_posted(posted: &PostedForm) -> Self {
        let opt = |name: &str| posted.get(name).map(str::to_string);
        Self {
            label: posted.get("label").unwrap_or_default().to_string(),
            machine_name: posted.get("machine_name").unwrap_or_default().to_string(),
            description: opt("description"),
            title_label: opt("title_label"),
            published_default: opt("published_default"),
            revision_default: opt("revision_default"),
            promote_default: opt("promote_default"),
            sticky_default: opt("sticky_default"),
            moderation: opt("moderation"),
            preview_mode: opt("preview_mode"),
            comment_mode: opt("comment_mode"),
            comment_threading: opt("comment_threading"),
            comment_order: opt("comment_order"),
            comment_per_page: opt("comment_per_page"),
        }
    }

    /// Whether the checkbox for settings key `key` was checked.
    fn switch(&self, key: &str) -> bool {
        match key {
            "published_default" => self.published_default.is_some(),
            "revision_default" => self.revision_default.is_some(),
            "promote_default" => self.promote_default.is_some(),
            "sticky_default" => self.sticky_default.is_some(),
            "moderation" => self.moderation.is_some(),
            _ => false,
        }
    }

    /// The settings this submission stores, merged into what the type holds.
    fn settings(&self) -> Value {
        let mut settings = serde_json::Map::new();
        settings.insert(
            "title_label".to_string(),
            Value::from(
                self.title_label
                    .clone()
                    .unwrap_or_else(|| "Title".to_string()),
            ),
        );
        for key in DEFAULT_SWITCHES {
            settings.insert((*key).to_string(), Value::Bool(self.switch(key)));
        }
        settings.insert(
            crate::content::preview::SETTING.to_string(),
            Value::from(self.preview_mode().as_str()),
        );
        for (key, value) in self.comment_settings().to_settings() {
            settings.insert(key.to_string(), value);
        }
        Value::Object(settings)
    }

    /// The preview mode this submission asks for; an unknown value is the
    /// default.
    fn preview_mode(&self) -> crate::content::preview::PreviewMode {
        crate::content::preview::PreviewMode::parse(self.preview_mode.as_deref())
    }

    /// The comment settings this submission asks for; anything unrecognised
    /// is the default.
    fn comment_settings(&self) -> crate::content::comment_settings::CommentSettings {
        use crate::content::comment_settings::{CommentMode, CommentSettings};
        CommentSettings {
            mode: CommentMode::parse(self.comment_mode.as_deref()),
            threaded: self.comment_threading.as_deref() != Some("flat"),
            newest_first: self.comment_order.as_deref() == Some("newest"),
            per_page: CommentSettings::clamp_per_page(
                self.comment_per_page
                    .as_deref()
                    .and_then(|v| v.trim().parse().ok()),
            ),
        }
    }

    /// The values to show this submission again with.
    fn values(&self) -> Value {
        let mut values = serde_json::json!({
            "label": self.label,
            "machine_name": self.machine_name,
            "description": self.description,
            "title_label": self.title_label,
        });
        for key in DEFAULT_SWITCHES {
            values[*key] = Value::Bool(self.switch(key));
        }
        values[crate::content::preview::SETTING] = Value::from(self.preview_mode().as_str());
        for (key, value) in self.comment_settings().to_settings() {
            values[key] = value;
        }
        values
    }
}

/// The add (`editing` false) or edit content type form posting to `action`,
/// showing `values` (the keys [`ContentTypeFormData::values`] writes).
fn content_type_form(
    action: &str,
    editing: bool,
    values: &Value,
    text: &AdminText,
) -> crate::form::Form {
    let value = |key: &str, default: &str| -> String {
        values
            .get(key)
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty())
            .unwrap_or(default)
            .to_string()
    };
    let switch = |key: &str| values.get(key).and_then(Value::as_bool).unwrap_or(false);
    // Every choice has a value, the stored one or the default: no empty one.
    let select = |key: &str, title: &str, options: &[(&str, &str)], default: &str| {
        FormElement::select(owned(options))
            .title(title)
            .default_value(value(key, default))
            .required()
    };
    let checkbox = |key: &str, title: &str| {
        FormElement::checkbox()
            .title(title)
            .default_value(switch(key))
    };

    let mut machine_name = FormElement::textfield()
        .title("Machine name")
        .description(
            "A unique machine-readable name. Can only contain lowercase letters, numbers, and \
             underscores.",
        )
        .default_value(value("machine_name", ""))
        .required()
        .attribute("pattern", "[a-z][a-z0-9_]*")
        .attribute("spellcheck", "false")
        .attribute("autocapitalize", "none")
        .attribute("size", "30")
        .weight(1);
    if editing {
        machine_name = machine_name.attribute("readonly", "readonly");
    }
    let per_page = values
        .get("comment_per_page")
        .filter(|v| !v.is_null())
        .cloned()
        .unwrap_or_else(|| Value::from(50));

    crate::form::Form::new(CONTENT_TYPE_FORM_ID)
        .action(action)
        .attribute("id", "content-type-form")
        .element(
            "label",
            FormElement::textfield()
                .title("Name")
                .description("The human-readable name of this content type.")
                .default_value(value("label", ""))
                .required()
                .attribute("size", "30")
                .attribute("data-machine-name-source", "machine_name")
                .weight(0),
        )
        .element("machine_name", machine_name)
        .element(
            "description",
            FormElement::textarea(3)
                .title("Description")
                .description(
                    "Describe this content type. The text will be displayed on the content type \
                     administration page.",
                )
                .default_value(value("description", ""))
                .weight(2),
        )
        .element(
            "submission_settings",
            FormElement::fieldset()
                .title("Submission form settings")
                .weight(3)
                .child(
                    "title_label",
                    FormElement::textfield()
                        .title("Title field label")
                        .default_value(value("title_label", "Title"))
                        .attribute("size", "30"),
                ),
        )
        .element(
            "preview_settings",
            FormElement::fieldset()
                .title("Preview before submitting")
                .weight(4)
                .child(
                    "preview_mode",
                    select("preview_mode", "Preview", PREVIEW_OPTIONS, "optional").description(
                        "Whether the item form offers a Preview button, and whether an item must \
                         be previewed before it can be saved.",
                    ),
                ),
        )
        .element(
            "comment_settings",
            FormElement::fieldset()
                .title("Comment settings")
                .weight(5)
                .child(
                    "comment_mode",
                    select("comment_mode", "Comments", COMMENT_MODE_OPTIONS, "open")
                        .description(
                            "Open: readers with permission may comment. Closed: existing \
                             comments are shown and no new ones are taken. Hidden: no comments \
                             are shown and none are taken.",
                        )
                        .weight(0),
                )
                .child(
                    "comment_threading",
                    select(
                        "comment_threading",
                        "Display mode",
                        COMMENT_THREADING_OPTIONS,
                        "threaded",
                    )
                    .weight(1),
                )
                .child(
                    "comment_order",
                    select(
                        "comment_order",
                        "Display order",
                        COMMENT_ORDER_OPTIONS,
                        "oldest",
                    )
                    .description(
                        "In threaded mode this orders the threads; replies stay under the \
                         comment they answer, in the order they were written.",
                    )
                    .weight(2),
                )
                .child(
                    "comment_per_page",
                    FormElement::input("number")
                        .title("Comments per page")
                        .default_value(per_page)
                        .attribute("min", "1")
                        .attribute("max", "300")
                        .weight(3),
                ),
        )
        .element(
            "publishing_options",
            FormElement::fieldset()
                .title("Publishing options")
                .weight(6)
                .child(
                    "published_default",
                    checkbox("published_default", "Published by default").weight(0),
                )
                .child(
                    "revision_default",
                    checkbox("revision_default", "Create new revision by default").weight(1),
                )
                .child(
                    "promote_default",
                    checkbox("promote_default", "Promoted to front page by default").weight(2),
                )
                .child(
                    "sticky_default",
                    checkbox("sticky_default", "Sticky at top of lists by default").weight(3),
                )
                .child(
                    "moderation",
                    checkbox("moderation", "Moderate content of this type")
                        .description(text.text(
                            "Items move between Draft, Published and Archived by transitions \
                             each role is granted ({permission}). A draft saved over a \
                             published item waits beside it: visitors keep seeing the published \
                             version until the draft is published.",
                            &[("permission", "use editorial transition …")],
                        ))
                        .weight(4),
                ),
        )
        .element("op", FormElement::submit("Save content type").weight(10))
}

/// Draw the add (`editing` none) or edit content type page with `values`
/// and `errors`.
async fn render_content_type_form(
    state: &AppState,
    session: &Session,
    user: &User,
    editing: Option<&str>,
    values: &Value,
    errors: &[ValidationError],
) -> Response {
    let action = match editing {
        Some(type_name) => format!("/admin/structure/types/{type_name}/edit"),
        None => "/admin/structure/types/add".to_string(),
    };
    let text = admin_text(state, user).await;
    let form = match admin_form::render(
        state,
        session,
        user,
        content_type_form(&action, editing.is_some(), values, &text),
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
    context.insert(
        "label",
        values
            .get("label")
            .and_then(Value::as_str)
            .unwrap_or_default(),
    );
    context.insert("path", &action);
    render_admin_template(
        state,
        &crate::routes::helpers::get_user_context(session, state).await,
        "admin/content-type-form.html",
        context,
    )
    .await
}

/// The add field form's values, as posted or empty.
#[derive(Debug, Default)]
struct AddFieldValues {
    label: String,
    name: String,
    field_type: String,
    category: String,
}

impl AddFieldValues {
    /// The values `posted` carries, trimmed.
    fn from_posted(posted: &PostedForm) -> Self {
        let get = |name: &str| posted.get(name).unwrap_or_default().trim().to_string();
        Self {
            label: get("label"),
            name: get("name"),
            field_type: get("field_type"),
            category: get("category"),
        }
    }
}

/// The add field form of the content type `type_name`, holding `values`.
/// `categories` are the category select's choices.
fn add_field_form(
    type_name: &str,
    values: &AddFieldValues,
    categories: Vec<(String, String)>,
) -> crate::form::Form {
    crate::form::Form::new(add_field_form_id(type_name))
        .action(format!("/admin/structure/types/{type_name}/fields/add"))
        .attribute("id", "add-field-form")
        .element(
            "label",
            FormElement::textfield()
                .title("Label")
                .default_value(values.label.clone())
                .required()
                .attribute("data-machine-name-source", "name")
                .attribute("data-machine-name-prefix", "field_")
                .attribute("data-machine-name-max", "32")
                .weight(0),
        )
        .element(
            "name",
            FormElement::textfield()
                .title("Machine name")
                .default_value(values.name.clone())
                .required()
                .attribute("pattern", "[a-z][a-z0-9_]*")
                .attribute("spellcheck", "false")
                .attribute("autocapitalize", "none")
                .weight(1),
        )
        .element(
            "field_type",
            FormElement::select(owned(FIELD_TYPE_OPTIONS))
                .title("Type")
                .default_value(values.field_type.clone())
                .required()
                .weight(2),
        )
        .element(
            "category",
            FormElement::select(categories)
                .title("Category")
                .description(
                    "Required for a category reference: the field holds tags of this category.",
                )
                .default_value(values.category.clone())
                .weight(3),
        )
        .element(
            "op",
            // With script, the button adds the field in place
            // (`handle_ajax_add_field`); without, the form posts.
            FormElement::submit("Add field")
                .attribute("data-ajax-trigger", "add_field")
                .attribute("data-ajax-wrapper", "#fields-wrapper")
                .weight(10),
        )
}

// =============================================================================
// Content Type Management
// =============================================================================

/// List all content types.
///
/// GET /admin/structure/types
async fn list_content_types(State(state): State<AppState>, session: Session) -> Response {
    if let Err(redirect) = require_permission(&state, &session, "administer site").await {
        return redirect;
    }

    let content_types = state.content_types().list_all().await;

    let mut context = tera::Context::new();
    context.insert("content_types", &content_types);
    context.insert("path", "/admin/structure/types");

    render_admin_template(
        &state,
        &crate::routes::helpers::get_user_context(&session, &state).await,
        "admin/content-types.html",
        context,
    )
    .await
}

/// Show add content type form.
///
/// GET /admin/structure/types/add
async fn add_content_type_form(State(state): State<AppState>, session: Session) -> Response {
    let user = match require_permission(&state, &session, "administer site").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    render_content_type_form(&state, &session, &user, None, &serde_json::json!({}), &[]).await
}

/// Handle add content type form submission.
///
/// POST /admin/structure/types/add
async fn add_content_type_submit(
    State(state): State<AppState>,
    session: Session,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let user = match require_permission(&state, &session, "administer site").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let posted = PostedForm(pairs);
    let form = ContentTypeFormData::from_posted(&posted);

    // Validate
    let mut errors = Vec::new();

    if form.label.trim().is_empty() {
        errors.push(ValidationError::field("label", "Name is required."));
    }

    if form.machine_name.trim().is_empty() {
        errors.push(ValidationError::field(
            "machine_name",
            "Machine name is required.",
        ));
    } else if !is_valid_machine_name(&form.machine_name) {
        errors.push(ValidationError::field("machine_name", MACHINE_NAME_ERROR));
    }

    // Check if machine name already exists. The cache answers the common
    // case; `create` refuses a name only the database knows.
    if state.content_types().get(&form.machine_name).is_some() {
        errors.push(ValidationError::field(
            "machine_name",
            CreateContentTypeError::AlreadyExists {
                machine_name: form.machine_name.clone(),
            }
            .to_string(),
        ));
    }

    match admin_form::check(
        &state,
        &session,
        &user,
        &posted,
        CONTENT_TYPE_FORM_ID,
        errors,
    )
    .await
    {
        Ok(()) => {}
        Err(Ok(errors)) => {
            return render_content_type_form(
                &state,
                &session,
                &user,
                None,
                &form.values(),
                &errors,
            )
            .await;
        }
        Err(Err(response)) => return response,
    }

    // Create the content type
    let settings = form.settings();

    match state
        .content_types()
        .create(
            &form.machine_name,
            &form.label,
            form.description.as_deref(),
            settings,
        )
        .await
    {
        Ok(()) => {
            tracing::info!(machine_name = %form.machine_name, "content type created");
            Redirect::to("/admin/structure/types").into_response()
        }
        Err(e @ CreateContentTypeError::AlreadyExists { .. }) => {
            render_content_type_form(
                &state,
                &session,
                &user,
                None,
                &form.values(),
                &[ValidationError::field("machine_name", e.to_string())],
            )
            .await
        }
        Err(CreateContentTypeError::Other(e)) => {
            tracing::error!(error = %e, "failed to create content type");
            render_server_error("Failed to create content type.")
        }
    }
}

/// The values the edit form shows for the stored `content_type`.
async fn stored_values(
    state: &AppState,
    content_type: &trovato_sdk::types::ContentTypeDefinition,
) -> Value {
    // Load the database model to access settings (not available on ContentTypeDefinition)
    let db_type = crate::models::ItemType::find_by_type(state.db(), &content_type.machine_name)
        .await
        .ok()
        .flatten();
    let title_label = db_type
        .as_ref()
        .and_then(|it| it.title_label.as_deref())
        .unwrap_or("Title");
    let mut values = serde_json::json!({
        "label": content_type.label,
        "machine_name": content_type.machine_name,
        "description": content_type.description,
        "title_label": title_label,
    });
    for key in DEFAULT_SWITCHES {
        values[*key] = Value::Bool(
            db_type
                .as_ref()
                .and_then(|it| it.settings.get(*key))
                .and_then(Value::as_bool)
                .unwrap_or(false),
        );
    }
    values[crate::content::preview::SETTING] = Value::from(
        crate::content::preview::PreviewMode::of(db_type.as_ref().map(|it| &it.settings)).as_str(),
    );
    for (key, value) in crate::content::comment_settings::CommentSettings::of(
        db_type.as_ref().map(|it| &it.settings),
    )
    .to_settings()
    {
        values[key] = value;
    }
    values
}

/// Show edit content type form.
///
/// GET /admin/structure/types/{type}/edit
async fn edit_content_type_form(
    State(state): State<AppState>,
    session: Session,
    Path(type_name): Path<String>,
) -> Response {
    let user = match require_permission(&state, &session, "administer site").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };

    let Some(content_type) = state.content_types().get(&type_name) else {
        return render_not_found();
    };

    let values = stored_values(&state, &content_type).await;
    render_content_type_form(&state, &session, &user, Some(&type_name), &values, &[]).await
}

/// Handle edit content type form submission.
///
/// POST /admin/structure/types/{type}/edit
async fn edit_content_type_submit(
    State(state): State<AppState>,
    session: Session,
    Path(type_name): Path<String>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let user = match require_permission(&state, &session, "administer site").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };

    let Some(_content_type) = state.content_types().get(&type_name) else {
        return render_not_found();
    };

    let posted = PostedForm(pairs);
    let form = ContentTypeFormData::from_posted(&posted);

    // Validate
    let mut errors = Vec::new();

    if form.label.trim().is_empty() {
        errors.push(ValidationError::field("label", "Name is required."));
    }

    match admin_form::check(
        &state,
        &session,
        &user,
        &posted,
        CONTENT_TYPE_FORM_ID,
        errors,
    )
    .await
    {
        Ok(()) => {}
        Err(Ok(errors)) => {
            return render_content_type_form(
                &state,
                &session,
                &user,
                Some(&type_name),
                &form.values(),
                &errors,
            )
            .await;
        }
        Err(Err(response)) => return response,
    }

    // Update the content type
    let settings = form.settings();

    match state
        .content_types()
        .update(
            &type_name,
            &form.label,
            form.description.as_deref(),
            settings,
        )
        .await
    {
        Ok(_) => {
            tracing::info!(machine_name = %type_name, "content type updated");
            Redirect::to("/admin/structure/types").into_response()
        }
        Err(e) => {
            tracing::error!(error = %e, "failed to update content type");
            render_server_error("Failed to update content type.")
        }
    }
}

/// Show manage fields page.
///
/// GET /admin/structure/types/{type}/fields
async fn manage_fields(
    State(state): State<AppState>,
    session: Session,
    Path(type_name): Path<String>,
) -> Response {
    let user = match require_permission(&state, &session, "administer site").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    render_field_list(
        &state,
        &session,
        &user,
        &type_name,
        &AddFieldValues::default(),
        &[],
    )
    .await
}

/// The manage fields page of `type_name`: its fields, each with a Delete
/// button, and the add field form holding `values` with `errors`, so a
/// refused add does not make the person type it again.
async fn render_field_list(
    state: &AppState,
    session: &Session,
    user: &User,
    type_name: &str,
    values: &AddFieldValues,
    errors: &[ValidationError],
) -> Response {
    let Some(content_type) = state.content_types().get(type_name) else {
        return render_not_found();
    };

    let text = admin_text(state, user).await;
    let rows = content_type
        .fields
        .iter()
        .map(|field| {
            RowForm::delete(
                format!(
                    "/admin/structure/types/{type_name}/fields/{}/delete",
                    field.field_name
                ),
                text.text("Delete {name}", &[("name", &field.label)]),
                text.text(
                    "Are you sure you want to delete the {name} field?",
                    &[("name", &field.label)],
                ),
            )
        })
        .collect();
    let row_forms = match admin_form::row_forms(state, session, user, rows).await {
        Ok(forms) => forms,
        Err(response) => return response,
    };
    let add_form = match admin_form::render(
        state,
        session,
        user,
        add_field_form(type_name, values, category_options(state).await),
        errors,
    )
    .await
    {
        Ok(html) => html,
        Err(response) => return response,
    };

    let mut context = tera::Context::new();
    context.insert("content_type", &content_type);
    context.insert("fields", &content_type.fields);
    context.insert("row_forms", &row_forms);
    context.insert("add_field_form", &add_form);
    context.insert(
        "path",
        &format!("/admin/structure/types/{type_name}/fields"),
    );

    render_admin_template(
        state,
        &crate::routes::helpers::get_user_context(session, state).await,
        "admin/field-list.html",
        context,
    )
    .await
}

/// Every category, for the category select a category reference field needs.
async fn categories(state: &AppState) -> Vec<crate::models::Category> {
    state
        .categories()
        .list_categories()
        .await
        .unwrap_or_else(|e| {
            tracing::warn!(error = %e, "failed to list categories for the field screens");
            Vec::new()
        })
}

/// The category select's choices: id and label. The labels are the site's
/// data.
async fn category_options(state: &AppState) -> Vec<(String, String)> {
    categories(state)
        .await
        .into_iter()
        .map(|c| (c.id, c.label))
        .collect()
}

/// Add a field to a content type.
///
/// POST /admin/structure/types/{type}/fields/add
async fn add_field(
    State(state): State<AppState>,
    session: Session,
    Path(type_name): Path<String>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let user = match require_permission(&state, &session, "administer site").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };

    let Some(_content_type) = state.content_types().get(&type_name) else {
        return render_not_found();
    };

    let posted = PostedForm(pairs);
    let values = AddFieldValues::from_posted(&posted);

    // Validate
    let mut errors = Vec::new();

    if values.label.is_empty() {
        errors.push(ValidationError::field("label", "Label is required."));
    }

    if values.name.is_empty() {
        errors.push(ValidationError::field("name", "Machine name is required."));
    } else if !is_valid_machine_name(&values.name) {
        errors.push(ValidationError::field("name", MACHINE_NAME_ERROR));
    }

    if values.field_type.is_empty() {
        errors.push(ValidationError::field(
            "field_type",
            "Field type is required.",
        ));
    }

    match admin_form::check(
        &state,
        &session,
        &user,
        &posted,
        &add_field_form_id(&type_name),
        errors,
    )
    .await
    {
        Ok(()) => {}
        Err(Ok(errors)) => {
            return render_field_list(&state, &session, &user, &type_name, &values, &errors).await;
        }
        Err(Err(response)) => return response,
    }

    // Add the field
    match state
        .content_types()
        .add_field_in_category(
            &type_name,
            &values.name,
            &values.label,
            &values.field_type,
            posted.get("category"),
        )
        .await
    {
        Ok(_) => {
            tracing::info!(
                content_type = %type_name,
                field = %values.name,
                "field added"
            );
            Redirect::to(&format!("/admin/structure/types/{type_name}/fields")).into_response()
        }
        // The ones the person at the screen can fix are shown to them. The
        // registry owns the wording, so it is not written out again here.
        Err(
            e @ (AddFieldError::DuplicateFieldName { .. }
            | AddFieldError::UnknownFieldType { .. }
            | AddFieldError::CategoryRequired
            | AddFieldError::UnknownCategory { .. }),
        ) => {
            let field = match e {
                AddFieldError::UnknownFieldType { .. } => "field_type",
                AddFieldError::CategoryRequired | AddFieldError::UnknownCategory { .. } => {
                    "category"
                }
                _ => "name",
            };
            render_field_list(
                &state,
                &session,
                &user,
                &type_name,
                &values,
                &[ValidationError::field(field, e.to_string())],
            )
            .await
        }
        Err(e) => {
            tracing::error!(error = %e, "failed to add field");
            render_server_error("Failed to add field.")
        }
    }
}

// =============================================================================
// Field Edit / Delete
// =============================================================================

/// The category a field holds tags of, when it is a category reference.
fn field_category(field: &trovato_sdk::types::FieldDefinition) -> Option<&str> {
    match &field.field_type {
        trovato_sdk::types::FieldType::CategoryReference(category) => Some(category),
        _ => None,
    }
}

/// A field type's English name, as the `field_type_label` template filter
/// gives it: the name of its variant.
fn field_type_label(field_type: &trovato_sdk::types::FieldType) -> String {
    match serde_json::to_value(field_type) {
        Ok(Value::String(name)) => name,
        Ok(Value::Object(map)) => map
            .keys()
            .next()
            .cloned()
            .unwrap_or_else(|| "Unknown".to_string()),
        _ => "Unknown".to_string(),
    }
}

/// The edit form of `field` on the content type `type_name`. `category` is
/// the category a category reference field shows chosen (`None` for any
/// other field) and `categories` its select's choices.
fn field_edit_form(
    type_name: &str,
    field: &trovato_sdk::types::FieldDefinition,
    category: Option<&str>,
    categories: Vec<(String, String)>,
    text: &AdminText,
) -> crate::form::Form {
    // What this field is and cannot become: facts, not fields.
    let facts = format!(
        r#"<dl class="field-facts">
    <div class="field-facts__row">
        <dt>{machine_name}</dt>
        <dd><code>{name}</code></dd>
        <dd class="description">{name_fixed}</dd>
    </div>
    <div class="field-facts__row">
        <dt>{field_type}</dt>
        <dd><code>{type_label}</code></dd>
        <dd class="description">{type_fixed}</dd>
    </div>
</dl>"#,
        machine_name = text.html("Machine name", &[]),
        name = crate::i18n::data_html(&field.field_name),
        name_fixed = text.html("Machine names cannot be changed after creation.", &[]),
        field_type = text.html("Field type", &[]),
        type_label = text.html(&field_type_label(&field.field_type), &[]),
        type_fixed = text.html("Field types cannot be changed after creation.", &[]),
    );
    let mut form = crate::form::Form::new(FIELD_EDIT_FORM_ID)
        .action(format!(
            "/admin/structure/types/{type_name}/fields/{}/edit",
            field.field_name
        ))
        .attribute("id", "field-edit-form")
        .element(
            "label",
            FormElement::textfield()
                .title("Label")
                .default_value(field.label.clone())
                .required()
                .attribute("size", "30")
                .weight(0),
        )
        .element("facts", FormElement::markup(facts).weight(1))
        .element(
            "required",
            FormElement::checkbox()
                .title("Required")
                .description(
                    "If checked, this field must be filled in when creating or editing content.",
                )
                .default_value(field.required)
                .weight(3),
        )
        .element(
            "cardinality",
            FormElement::input("number")
                .title("Number of values")
                .description(
                    "Maximum number of values. Use 1 for a single value, -1 for unlimited.",
                )
                .default_value(field.cardinality)
                .attribute("min", "-1")
                .weight(4),
        )
        .element("op", FormElement::submit("Save").weight(10));
    if let Some(category) = category {
        form = form.element(
            "category",
            FormElement::select(categories)
                .title("Category")
                .description(
                    "The field holds tags of this category. Values already saved are not \
                     changed; the next save of the field is checked against the category chosen \
                     here.",
                )
                .default_value(category.to_string())
                .required()
                .weight(2),
        );
    }
    form
}

/// Draw the edit page of `field` on `type_name`, showing `category` chosen
/// (a category reference field's) and `errors`.
async fn render_field_edit(
    state: &AppState,
    session: &Session,
    user: &User,
    type_name: &str,
    field: &trovato_sdk::types::FieldDefinition,
    category: Option<&str>,
    errors: &[ValidationError],
) -> Response {
    let text = admin_text(state, user).await;
    let form = match admin_form::render(
        state,
        session,
        user,
        field_edit_form(
            type_name,
            field,
            category,
            category_options(state).await,
            &text,
        ),
        errors,
    )
    .await
    {
        Ok(html) => html,
        Err(response) => return response,
    };
    let mut context = tera::Context::new();
    context.insert("type_name", type_name);
    context.insert("field", field);
    context.insert("form", &form);
    context.insert(
        "path",
        &format!(
            "/admin/structure/types/{type_name}/fields/{}/edit",
            field.field_name
        ),
    );

    render_admin_template(
        state,
        &crate::routes::helpers::get_user_context(session, state).await,
        "admin/field-edit.html",
        context,
    )
    .await
}

/// Show field edit form.
///
/// GET /admin/structure/types/{type}/fields/{field}/edit
async fn edit_field_form(
    State(state): State<AppState>,
    session: Session,
    Path((type_name, field_name)): Path<(String, String)>,
) -> Response {
    let user = match require_permission(&state, &session, "administer site").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };

    let Some(content_type) = state.content_types().get(&type_name) else {
        return render_not_found();
    };

    let Some(field) = content_type
        .fields
        .iter()
        .find(|f| f.field_name == field_name)
    else {
        return render_not_found();
    };

    render_field_edit(
        &state,
        &session,
        &user,
        &type_name,
        field,
        field_category(field),
        &[],
    )
    .await
}

/// Handle field edit form submission.
///
/// POST /admin/structure/types/{type}/fields/{field}/edit
async fn edit_field_submit(
    State(state): State<AppState>,
    session: Session,
    Path((type_name, field_name)): Path<(String, String)>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let user = match require_permission(&state, &session, "administer site").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };

    let Some(content_type) = state.content_types().get(&type_name) else {
        return render_not_found();
    };

    let Some(field) = content_type
        .fields
        .iter()
        .find(|f| f.field_name == field_name)
    else {
        return render_not_found();
    };

    let posted = PostedForm(pairs);
    let label = posted.get("label").unwrap_or_default().to_string();
    let required = posted.contains("required");

    // Validate
    let mut errors = Vec::new();

    if label.trim().is_empty() {
        errors.push(ValidationError::field("label", "Label is required."));
    }

    let cardinality = match posted.get("cardinality").map(str::trim) {
        None | Some("") => Some(1),
        Some(raw) => raw.parse::<i32>().ok(),
    };
    let cardinality = match cardinality {
        Some(n) if n != 0 && n >= -1 => n,
        other => {
            errors.push(ValidationError::field(
                "cardinality",
                "Number of values must be 1 or more, or -1 for unlimited.",
            ));
            other.unwrap_or(1)
        }
    };

    // A category reference keeps a category: the one chosen, which must exist.
    let category = match field_category(field) {
        Some(current) => {
            let chosen = posted.get("category").map(str::trim).unwrap_or(current);
            if chosen.is_empty() {
                errors.push(ValidationError::field(
                    "category",
                    AddFieldError::CategoryRequired.to_string(),
                ));
            } else if !categories(&state).await.iter().any(|c| c.id == chosen) {
                errors.push(ValidationError::field(
                    "category",
                    AddFieldError::UnknownCategory {
                        category: chosen.to_string(),
                    }
                    .to_string(),
                ));
            }
            Some(chosen.to_string())
        }
        None => None,
    };

    match admin_form::check(&state, &session, &user, &posted, FIELD_EDIT_FORM_ID, errors).await {
        Ok(()) => {}
        Err(Ok(errors)) => {
            // The field as submitted, to show it again.
            let mut edited_field = field.clone();
            edited_field.label = label;
            edited_field.required = required;
            edited_field.cardinality = cardinality;
            return render_field_edit(
                &state,
                &session,
                &user,
                &type_name,
                &edited_field,
                category.as_deref(),
                &errors,
            )
            .await;
        }
        Err(Err(response)) => return response,
    }

    if let Some(category) = category.as_deref()
        && let Err(e) = state
            .content_types()
            .set_field_category(&type_name, &field_name, category)
            .await
    {
        tracing::error!(error = %e, "failed to change the field's category");
        return render_server_error("Failed to update field.");
    }

    match state
        .content_types()
        .update_field(&type_name, &field_name, &label, required, cardinality)
        .await
    {
        Ok(_) => {
            tracing::info!(
                content_type = %type_name,
                field = %field_name,
                required = %required,
                "field updated"
            );
            Redirect::to(&format!("/admin/structure/types/{type_name}/fields")).into_response()
        }
        Err(e) => {
            tracing::error!(error = %e, "failed to update field");
            render_server_error("Failed to update field.")
        }
    }
}

/// Check a row button's submission (a field's Delete, a search weight's
/// Remove, Reindex): `Some(response)` is a refusal to send as is.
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

/// Handle field deletion.
///
/// POST /admin/structure/types/{type}/fields/{field}/delete
async fn delete_field_submit(
    State(state): State<AppState>,
    session: Session,
    Path((type_name, field_name)): Path<(String, String)>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let user = match require_permission(&state, &session, "administer site").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };

    if let Some(refusal) = refuse_row_post(&state, &session, &user, &PostedForm(pairs)).await {
        return refusal;
    }

    let Some(_content_type) = state.content_types().get(&type_name) else {
        return render_not_found();
    };

    match state
        .content_types()
        .delete_field(&type_name, &field_name)
        .await
    {
        Ok(_) => {
            tracing::info!(
                content_type = %type_name,
                field = %field_name,
                "field deleted"
            );
            Redirect::to(&format!("/admin/structure/types/{type_name}/fields")).into_response()
        }
        Err(e) => {
            tracing::error!(error = %e, "failed to delete field");
            render_server_error("Failed to delete field.")
        }
    }
}

// =============================================================================
// Search Configuration
// =============================================================================

/// The form id of the search switches form.
const SEARCH_SWITCHES_FORM_ID: &str = "search_switches_form";

/// A content type's search switches as stored, defaults when it has none.
async fn stored_search_switches(state: &AppState, type_name: &str) -> SearchSwitches {
    match crate::models::ItemType::find_by_type(state.db(), type_name).await {
        Ok(Some(row)) => SearchSwitches::from_settings(&row.settings),
        Ok(None) => SearchSwitches::default(),
        Err(e) => {
            tracing::warn!(error = %e, content_type = %type_name, "failed to read search switches");
            SearchSwitches::default()
        }
    }
}

/// The two checkboxes, through the kernel's form pipeline.
fn search_switches_form(type_name: &str, switches: SearchSwitches) -> crate::form::Form {
    crate::form::Form::new(SEARCH_SWITCHES_FORM_ID)
        .action(format!("/admin/structure/types/{type_name}/search"))
        .element(
            "include",
            FormElement::checkbox()
                .title("Include this content type in search")
                .description(
                    "Unchecked, no item of this type is found by site search, in the browser \
                     index or on the server.",
                )
                .default_value(switches.include)
                .weight(0),
        )
        .element(
            "comments",
            FormElement::checkbox()
                .title("Include comments in search")
                .description(
                    "Unchecked, an item of this type is no longer found by words that appear \
                     only in its published comments.",
                )
                .default_value(switches.comments)
                .weight(1),
        )
        .element("op", FormElement::submit("Save search settings").weight(10))
}

/// The form that gives one of `unweighted` (field name and label) a weight,
/// showing `chosen` (field name and weight).
fn search_weight_form(
    type_name: &str,
    unweighted: Vec<(String, String)>,
    chosen: (&str, &str),
) -> crate::form::Form {
    let weight = if chosen.1.is_empty() { "C" } else { chosen.1 };
    crate::form::Form::new(SEARCH_WEIGHT_FORM_ID)
        .action(format!("/admin/structure/types/{type_name}/search/add"))
        .element(
            "field_name",
            FormElement::select(unweighted)
                .title("Field")
                .default_value(chosen.0.to_string())
                .required()
                .weight(0),
        )
        .element(
            "weight",
            FormElement::select(owned(SEARCH_WEIGHT_OPTIONS))
                .title("Weight")
                .default_value(weight.to_string())
                .required()
                .weight(1),
        )
        .element("op", FormElement::submit("Set weight").weight(10))
}

/// Manage search field configuration for a content type.
///
/// GET /admin/structure/types/{type}/search
async fn manage_search_config(
    State(state): State<AppState>,
    session: Session,
    Path(type_name): Path<String>,
) -> Response {
    let user = match require_permission(&state, &session, "administer site").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let switches = stored_search_switches(&state, &type_name).await;
    render_search_config(
        &state,
        &session,
        &user,
        &type_name,
        switches,
        SearchErrors::None,
    )
    .await
}

/// Which of the search settings page's forms a refused submission was, with
/// its problems and what it held.
enum SearchErrors<'a> {
    /// Nothing refused.
    None,
    /// The switches form.
    Switches(&'a [ValidationError]),
    /// The weight form, with the field and weight it asked for.
    Weight(&'a [ValidationError], (&'a str, &'a str)),
}

/// The search settings page, its switches form showing `switches`, and the
/// form `errors` names showing its problems.
async fn render_search_config(
    state: &AppState,
    session: &Session,
    user: &User,
    type_name: &str,
    switches: SearchSwitches,
    errors: SearchErrors<'_>,
) -> Response {
    let Some(content_type) = state.content_types().get(type_name) else {
        return render_not_found();
    };

    let switch_errors = match errors {
        SearchErrors::Switches(errors) => errors,
        _ => &[],
    };
    let switches_form = match admin_form::render(
        state,
        session,
        user,
        search_switches_form(type_name, switches),
        switch_errors,
    )
    .await
    {
        Ok(html) => html,
        Err(response) => return response,
    };
    let flash: Option<String> = session.remove(SEARCH_SWITCHES_FLASH).await.ok().flatten();

    // Get current search configs
    let search_configs = match state.search().list_field_configs(type_name).await {
        Ok(configs) => configs,
        Err(e) => {
            tracing::error!(error = %e, "failed to list search configs");
            vec![]
        }
    };

    // Build a map of field_name -> weight for easy template access
    let config_map: std::collections::HashMap<String, char> = search_configs
        .iter()
        .map(|c| (c.field_name.clone(), c.weight))
        .collect();

    // Every text field is searched whether or not it has a weight here; the
    // page says so rather than calling it "not indexed".
    let text_fields: Vec<&str> = content_type
        .fields
        .iter()
        .filter(|f| crate::search::is_text_field(&f.field_type))
        .map(|f| f.field_name.as_str())
        .collect();

    // Each weighted field's Remove button, then Reindex: one row form each.
    let text = admin_text(state, user).await;
    let weighted: Vec<&trovato_sdk::types::FieldDefinition> = content_type
        .fields
        .iter()
        .filter(|f| config_map.contains_key(&f.field_name))
        .collect();
    let mut rows: Vec<RowForm> = weighted
        .iter()
        .map(|field| {
            RowForm::delete(
                format!(
                    "/admin/structure/types/{type_name}/search/{}/delete",
                    field.field_name
                ),
                text.text("Remove the weight of {name}", &[("name", &field.label)]),
                text.text(
                    "Remove the search weight of {name}? It is searched at the default weight \
                     until you set another.",
                    &[("name", &field.label)],
                ),
            )
            .class("link-button")
        })
        .collect();
    rows.push(
        RowForm::delete(
            format!("/admin/structure/types/{type_name}/search/reindex"),
            text.text(
                "Reindex all {type} content",
                &[("type", &content_type.label)],
            ),
            text.text(
                "This will update the search index for all {type} content. Continue?",
                &[("type", &content_type.label)],
            ),
        )
        .class("button button--secondary"),
    );
    let mut row_forms = match admin_form::row_forms(state, session, user, rows).await {
        Ok(forms) => forms,
        Err(response) => return response,
    };
    let reindex_form = row_forms.pop().unwrap_or_default();
    let remove_forms: std::collections::HashMap<&str, String> = weighted
        .iter()
        .map(|f| f.field_name.as_str())
        .zip(row_forms)
        .collect();

    // The weight form, for a type with fields: the fields with no weight yet.
    let weight_form = if content_type.fields.is_empty() {
        String::new()
    } else {
        let unweighted = content_type
            .fields
            .iter()
            .filter(|f| !config_map.contains_key(&f.field_name))
            .map(|f| (f.field_name.clone(), f.label.clone()))
            .collect();
        let (weight_errors, chosen) = match errors {
            SearchErrors::Weight(errors, chosen) => (errors, chosen),
            _ => (&[][..], ("", "C")),
        };
        match admin_form::render(
            state,
            session,
            user,
            search_weight_form(type_name, unweighted, chosen),
            weight_errors,
        )
        .await
        {
            Ok(html) => html,
            Err(response) => return response,
        }
    };

    let mut context = tera::Context::new();
    context.insert("content_type", &content_type);
    context.insert("fields", &content_type.fields);
    context.insert("search_configs", &config_map);
    context.insert("text_fields", &text_fields);
    context.insert("switches_form", &switches_form);
    context.insert("remove_forms", &remove_forms);
    context.insert("weight_form", &weight_form);
    context.insert("reindex_form", &reindex_form);
    context.insert("flash", &flash);
    context.insert(
        "path",
        &format!("/admin/structure/types/{type_name}/search"),
    );

    let viewer = super::helpers::user_context_for(state, user).await;
    render_admin_template(state, &viewer, "admin/search-config.html", context).await
}

/// Where the save confirmation waits for the redirect.
const SEARCH_SWITCHES_FLASH: &str = "search_switches_flash";

/// Save a content type's two search switches.
///
/// POST /admin/structure/types/{type}/search
///
/// Stores them in the type's `settings` (merged, so nothing else there
/// changes), recomputes the type's full text vectors so `/search` follows at
/// once, and queues every item of the type for the Pagefind index, which the
/// next cron run updates.
async fn save_search_switches(
    State(state): State<AppState>,
    session: Session,
    Path(type_name): Path<String>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_permission(&state, &session, "administer site").await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let Some(content_type) = state.content_types().get(&type_name) else {
        return render_not_found();
    };
    let wanted = SearchSwitches {
        include: posted.contains("include"),
        comments: posted.contains("comments"),
    };
    match admin_form::check(
        &state,
        &session,
        &user,
        &posted,
        SEARCH_SWITCHES_FORM_ID,
        Vec::new(),
    )
    .await
    {
        Ok(()) => {}
        Err(Ok(errors)) => {
            return render_search_config(
                &state,
                &session,
                &user,
                &type_name,
                wanted,
                SearchErrors::Switches(&errors),
            )
            .await;
        }
        Err(Err(response)) => return response,
    }

    let patch = serde_json::json!({ SearchSwitches::SETTINGS_KEY: wanted });
    if let Err(e) = state
        .content_types()
        .update(
            &type_name,
            &content_type.label,
            Some(content_type.description.as_str()),
            patch,
        )
        .await
    {
        tracing::error!(error = %e, content_type = %type_name, "failed to save search switches");
        return render_server_error("The search settings could not be saved.");
    }
    if let Err(e) = state.search().reindex_bundle(&type_name).await {
        tracing::error!(error = %e, content_type = %type_name, "failed to reindex after search switches");
    }
    // Every page of the type may change, or leave the index: queue them all.
    if let Err(e) =
        crate::search::index_queue::enqueue_type(state.db(), &type_name, "type_settings").await
    {
        tracing::error!(error = %e, content_type = %type_name, "failed to queue the type for the search index");
    }

    tracing::info!(
        log_type = "config",
        user_id = %user.id,
        content_type = %type_name,
        include = wanted.include,
        comments = wanted.comments,
        "search switches changed"
    );
    let _ = session
        .insert(
            SEARCH_SWITCHES_FLASH,
            "The search settings were saved. The search index is rebuilt at the next cron run.",
        )
        .await;
    Redirect::to(&format!("/admin/structure/types/{type_name}/search")).into_response()
}

/// Add or update a search field configuration.
///
/// POST /admin/structure/types/{type}/search/add
async fn add_search_config(
    State(state): State<AppState>,
    session: Session,
    Path(type_name): Path<String>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let user = match require_permission(&state, &session, "administer site").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };

    let Some(_content_type) = state.content_types().get(&type_name) else {
        return render_not_found();
    };

    let posted = PostedForm(pairs);
    let field_name = posted.get("field_name").unwrap_or_default().trim();
    let weight_raw = posted.get("weight").unwrap_or_default().trim();

    // Validate
    let mut errors = Vec::new();
    if field_name.is_empty() {
        errors.push(ValidationError::field("field_name", "Field is required."));
    }
    let weight = weight_raw.chars().next().unwrap_or('C');
    if !['A', 'B', 'C', 'D'].contains(&weight) {
        errors.push(ValidationError::field(
            "weight",
            "Invalid weight. Must be A, B, C, or D.",
        ));
    }

    match admin_form::check(
        &state,
        &session,
        &user,
        &posted,
        SEARCH_WEIGHT_FORM_ID,
        errors,
    )
    .await
    {
        Ok(()) => {}
        Err(Ok(errors)) => {
            let switches = stored_search_switches(&state, &type_name).await;
            return render_search_config(
                &state,
                &session,
                &user,
                &type_name,
                switches,
                SearchErrors::Weight(&errors, (field_name, weight_raw)),
            )
            .await;
        }
        Err(Err(response)) => return response,
    }

    // Configure the field
    match state
        .search()
        .configure_field(&type_name, field_name, weight)
        .await
    {
        Ok(_) => {
            tracing::info!(
                content_type = %type_name,
                field = %field_name,
                weight = %weight,
                "search field configured"
            );
            Redirect::to(&format!("/admin/structure/types/{type_name}/search")).into_response()
        }
        Err(e) => {
            tracing::error!(error = %e, "failed to configure search field");
            render_server_error("Failed to configure search field.")
        }
    }
}

/// Remove a search field configuration.
///
/// POST /admin/structure/types/{type}/search/{field}/delete
async fn remove_search_config(
    State(state): State<AppState>,
    session: Session,
    Path((type_name, field_name)): Path<(String, String)>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let user = match require_permission(&state, &session, "administer site").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };

    if let Some(refusal) = refuse_row_post(&state, &session, &user, &PostedForm(pairs)).await {
        return refusal;
    }

    let Some(_content_type) = state.content_types().get(&type_name) else {
        return render_not_found();
    };

    match state
        .search()
        .remove_field_config(&type_name, &field_name)
        .await
    {
        Ok(_) => {
            tracing::info!(
                content_type = %type_name,
                field = %field_name,
                "search field config removed"
            );
            Redirect::to(&format!("/admin/structure/types/{type_name}/search")).into_response()
        }
        Err(e) => {
            tracing::error!(error = %e, "failed to remove search field config");
            render_server_error("Failed to remove search field configuration.")
        }
    }
}

/// Reindex all content of a specific type.
///
/// POST /admin/structure/types/{type}/search/reindex
async fn reindex_content_type(
    State(state): State<AppState>,
    session: Session,
    Path(type_name): Path<String>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let user = match require_permission(&state, &session, "administer site").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };

    if let Some(refusal) = refuse_row_post(&state, &session, &user, &PostedForm(pairs)).await {
        return refusal;
    }

    let Some(_content_type) = state.content_types().get(&type_name) else {
        return render_not_found();
    };

    match state.search().reindex_bundle(&type_name).await {
        Ok(count) => {
            tracing::info!(
                content_type = %type_name,
                count = %count,
                "content type reindexed"
            );
            Redirect::to(&format!("/admin/structure/types/{type_name}/search")).into_response()
        }
        Err(e) => {
            tracing::error!(error = %e, "failed to reindex content type");
            render_server_error("Failed to reindex content.")
        }
    }
}

// =============================================================================
// AJAX Handler
// =============================================================================

/// Handle AJAX add_field trigger for manage_fields forms.
pub(crate) async fn handle_ajax_add_field(
    state: &AppState,
    request: &crate::form::AjaxRequest,
    lang: &str,
) -> Response {
    use crate::form::{AjaxCommand, AjaxResponse};

    // Load form state to get the content type name
    let form_state = match state.forms().load_state(&request.form_build_id).await {
        Ok(Some(fs)) => fs,
        Ok(None) => {
            return Json(
                AjaxResponse::new().alert("Form session expired. Please reload the page."),
            )
            .into_response();
        }
        Err(e) => {
            tracing::error!(error = %e, "failed to load form state");
            return Json(AjaxResponse::new().alert("An error occurred. Please try again."))
                .into_response();
        }
    };

    // Extract content type name from form_id (format: "manage_fields_{type}")
    let type_name = form_state
        .form_id
        .strip_prefix("manage_fields_")
        .unwrap_or(&form_state.form_id);

    // Get field values from request
    let label = request
        .values
        .get("label")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    let name = request
        .values
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    let field_type = request
        .values
        .get("field_type")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    let category = request.values.get("category").and_then(|v| v.as_str());

    // Validate
    if label.is_empty() {
        return Json(AjaxResponse::new().alert("Label is required.")).into_response();
    }
    if name.is_empty() {
        return Json(AjaxResponse::new().alert("Machine name is required.")).into_response();
    }
    if !is_valid_machine_name(name) {
        return Json(AjaxResponse::new().alert(MACHINE_NAME_ERROR)).into_response();
    }
    if field_type.is_empty() {
        return Json(AjaxResponse::new().alert("Field type is required.")).into_response();
    }

    // Add the field
    match state
        .content_types()
        .add_field_in_category(type_name, name, label, field_type, category)
        .await
    {
        Ok(()) => {}
        // Same user-fixable refusals as the form post, same wording: the
        // registry owns the message.
        Err(
            e @ (AddFieldError::DuplicateFieldName { .. }
            | AddFieldError::UnknownFieldType { .. }
            | AddFieldError::CategoryRequired
            | AddFieldError::UnknownCategory { .. }),
        ) => {
            return Json(AjaxResponse::new().alert(e.to_string())).into_response();
        }
        Err(e) => {
            tracing::error!(error = %e, "failed to add field via AJAX");
            return Json(AjaxResponse::new().alert("Failed to add field.")).into_response();
        }
    }

    tracing::info!(content_type = %type_name, field = %name, "field added via AJAX");

    // The new row, as `admin/field-list.html` draws one, in the viewer's
    // admin language. Strings are stripped of i18n markers: this HTML never
    // passes through a template.
    if let Some(locale) = state.locale() {
        locale.ensure_loaded(lang).await;
    }
    let tr = |source: &str, args: &[(String, String)]| {
        crate::i18n::strip_markers(&crate::i18n::translate(
            state.locale().map(|l| l.as_ref()),
            lang,
            &crate::i18n::Message::new(source),
            args,
        ))
    };
    let row_html = format!(
        r#"<tr data-field="{name_esc}">
            <th scope="row">{label_esc}</th>
            <td><code>{name_esc}</code></td>
            <td>{type_esc}</td>
            <td>{no}</td>
            <td class="operations">
                <a href="/admin/structure/types/{ct_esc}/fields/{name_esc}/edit">{edit}</a>
            </td>
        </tr>"#,
        name_esc = html_escape(name),
        label_esc = html_escape(label),
        type_esc = html_escape(field_type),
        ct_esc = html_escape(type_name),
        no = html_escape(&tr("No", &[])),
        edit = html_escape(&tr(
            "Edit {name}",
            &[("name".to_string(), label.to_string())]
        )),
    );

    // Return AJAX response to append row and reset form
    Json(
        AjaxResponse::new()
            .append("#fields-tbody", row_html)
            .invoke("Trovato.resetAddFieldForm", serde_json::json!({}))
            .command(AjaxCommand::Remove {
                selector: "#no-fields-message".to_string(),
            }),
    )
    .into_response()
}

// =============================================================================
// Router
// =============================================================================

/// Build the content type admin router.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/admin/structure/types", get(list_content_types))
        .route(
            "/admin/structure/types/add",
            get(add_content_type_form).post(add_content_type_submit),
        )
        .route(
            "/admin/structure/types/{type}/edit",
            get(edit_content_type_form).post(edit_content_type_submit),
        )
        .route("/admin/structure/types/{type}/fields", get(manage_fields))
        .route("/admin/structure/types/{type}/fields/add", post(add_field))
        .route(
            "/admin/structure/types/{type}/fields/{field}/edit",
            get(edit_field_form).post(edit_field_submit),
        )
        .route(
            "/admin/structure/types/{type}/fields/{field}/delete",
            post(delete_field_submit),
        )
        .route(
            "/admin/structure/types/{type}/search",
            get(manage_search_config).post(save_search_switches),
        )
        .route(
            "/admin/structure/types/{type}/search/add",
            post(add_search_config),
        )
        .route(
            "/admin/structure/types/{type}/search/{field}/delete",
            post(remove_search_config),
        )
        .route(
            "/admin/structure/types/{type}/search/reindex",
            post(reindex_content_type),
        )
}
