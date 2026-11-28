//! Admin screens for account fields and profile types (B292).
//!
//! `/admin/config/people/fields` manages the fields every account carries
//! (`content::account_field`); `/admin/config/people/profile-types` manages
//! profile types themselves (label, description, shown at registration,
//! required, which roles); `/admin/config/people/profile-types/{type}/fields`
//! manages one profile type's own fields. The three field-list screens are
//! one implementation, parameterized by [`Bundle`], mirroring
//! `routes::admin_content_type`'s field admin (list, add, edit, delete) so a
//! change there (a new field type, say) has one place to make here too.

use axum::extract::{Path, State};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use axum::{Form, Router};
use sqlx::PgPool;
use tower_sessions::Session;

use trovato_sdk::types::FieldDefinition;

use crate::content::field_bundle::AddFieldError;
use crate::content::profile_access::Visibility;
use crate::content::profile_type::CreateProfileTypeError;
use crate::content::submission::PostedForm;
use crate::content::{account_field, profile_type};
use crate::form::{FormElement, ValidationError};
use crate::state::AppState;

use super::admin_form;
use super::helpers::{
    MACHINE_NAME_ERROR, is_valid_machine_name, render_admin_template, render_not_found,
    render_server_error, require_permission,
};

/// The permission every screen here requires, same as content type admin.
const PERMISSION: &str = "administer site";

/// A field bundle an admin screen manages: the account fields, or one named
/// profile type's.
#[derive(Clone)]
enum Bundle {
    Account,
    Type(String),
}

impl Bundle {
    /// The path of this bundle's field list.
    fn fields_path(&self) -> String {
        match self {
            Bundle::Account => "/admin/config/people/fields".to_string(),
            Bundle::Type(t) => format!("/admin/config/people/profile-types/{t}/fields"),
        }
    }

    /// What the field list page calls this bundle.
    fn label(&self) -> String {
        match self {
            Bundle::Account => "every account".to_string(),
            Bundle::Type(t) => profile_type::get(t)
                .map(|p| p.label)
                .unwrap_or_else(|| t.clone()),
        }
    }

    /// The form id its add-field form saves under: distinct per bundle, so
    /// a stale form from one profile type's tab cannot add a field to
    /// another's.
    fn add_form_id(&self) -> String {
        match self {
            Bundle::Account => "people_fields_add".to_string(),
            Bundle::Type(t) => format!("people_fields_add_{t}"),
        }
    }

    fn edit_form_id(&self) -> String {
        match self {
            Bundle::Account => "people_field_edit".to_string(),
            Bundle::Type(t) => format!("people_field_edit_{t}"),
        }
    }

    fn delete_form_id(&self) -> String {
        match self {
            Bundle::Account => "people_field_delete".to_string(),
            Bundle::Type(t) => format!("people_field_delete_{t}"),
        }
    }

    /// This bundle's fields, or `None` for a profile type that does not
    /// exist.
    fn fields(&self) -> Option<Vec<FieldDefinition>> {
        match self {
            Bundle::Account => Some((*account_field::all()).clone()),
            Bundle::Type(t) => profile_type::get(t).map(|p| p.fields),
        }
    }

    async fn add_field(
        &self,
        pool: &PgPool,
        name: &str,
        label: &str,
        field_type: &str,
        category: Option<&str>,
    ) -> Result<(), AddFieldError> {
        match self {
            Bundle::Account => account_field::add_field(pool, name, label, field_type, category).await,
            Bundle::Type(t) => profile_type::add_field(pool, t, name, label, field_type, category).await,
        }
    }

    async fn update_field(
        &self,
        pool: &PgPool,
        name: &str,
        label: &str,
        required: bool,
        cardinality: i32,
    ) -> anyhow::Result<()> {
        match self {
            Bundle::Account => account_field::update_field(pool, name, label, required, cardinality).await,
            Bundle::Type(t) => {
                profile_type::update_field(pool, t, name, label, required, cardinality).await
            }
        }
    }

    async fn set_field_setting(
        &self,
        pool: &PgPool,
        name: &str,
        key: &str,
        value: serde_json::Value,
    ) -> anyhow::Result<()> {
        match self {
            Bundle::Account => account_field::set_field_setting(pool, name, key, value).await,
            Bundle::Type(t) => profile_type::set_field_setting(pool, t, name, key, value).await,
        }
    }

    async fn delete_field(&self, pool: &PgPool, name: &str) -> anyhow::Result<()> {
        match self {
            Bundle::Account => account_field::delete_field(pool, name).await,
            Bundle::Type(t) => profile_type::delete_field(pool, t, name).await,
        }
    }
}

/// The field types the add-field form offers: value and English label.
/// `file` is new here relative to content type fields' own list — an item
/// field admin screen does not offer it because an item takes a file through
/// its own upload widget's separate route; an account or profile field does
/// not have one, so `file` (an avatar, say) is offered here directly.
const FIELD_TYPE_OPTIONS: &[(&str, &str)] = &[
    ("text", "Text (plain)"),
    ("text_long", "Text (long)"),
    ("integer", "Integer"),
    ("float", "Float"),
    ("boolean", "Boolean"),
    ("date", "Date"),
    ("email", "Email"),
    ("file", "File or image"),
    ("record_reference", "Reference"),
    ("category_reference", "Category reference (tags)"),
];

/// The visibility choices a field's edit form offers.
const VISIBILITY_OPTIONS: &[(&str, &str)] = &[
    ("public", "Public: anyone, signed in or not"),
    ("members", "Members only: signed-in visitors"),
    ("private", "Private: only the account's owner and administrators"),
];

fn options(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter()
        .map(|(v, l)| ((*v).to_string(), (*l).to_string()))
        .collect()
}

async fn category_options(state: &AppState) -> Vec<(String, String)> {
    state
        .categories()
        .list_categories()
        .await
        .unwrap_or_else(|e| {
            tracing::warn!(error = %e, "failed to list categories for the field screens");
            Vec::new()
        })
        .into_iter()
        .map(|c| (c.id, c.label))
        .collect()
}

// =============================================================================
// Field list and add
// =============================================================================

#[derive(Debug, Default)]
struct AddFieldFormData {
    name: String,
    label: String,
    field_type: String,
    category: Option<String>,
}

impl AddFieldFormData {
    fn from_posted(posted: &PostedForm) -> Self {
        Self {
            name: posted.get("name").unwrap_or_default().trim().to_string(),
            label: posted.get("label").unwrap_or_default().trim().to_string(),
            field_type: posted.get("field_type").unwrap_or_default().to_string(),
            category: posted.get("category").map(str::to_string),
        }
    }
}

fn add_field_form(bundle: &Bundle, values: &AddFieldFormData, category_options: Vec<(String, String)>) -> crate::form::Form {
    crate::form::Form::new(bundle.add_form_id())
        .action(&bundle.fields_path())
        .element(
            "label",
            FormElement::textfield()
                .title("Label")
                .default_value(values.label.clone())
                .required()
                .attribute("data-machine-name-source", "name")
                .weight(0),
        )
        .element(
            "name",
            FormElement::textfield()
                .title("Machine name")
                .description("Lowercase letters, numbers and underscores only.")
                .default_value(values.name.clone())
                .required()
                .attribute("pattern", "[a-z][a-z0-9_]*")
                .weight(1),
        )
        .element(
            "field_type",
            FormElement::select(options(FIELD_TYPE_OPTIONS))
                .title("Field type")
                .default_value(values.field_type.clone())
                .required()
                .weight(2),
        )
        .element(
            "category",
            FormElement::select(category_options)
                .title("Category")
                .description("Required for a category reference: the field holds tags of this category.")
                .default_value(values.category.clone().unwrap_or_default())
                .weight(3),
        )
        .element("op", FormElement::submit("Add field").weight(10))
}

async fn render_field_list(
    state: &AppState,
    session: &Session,
    user: &crate::models::User,
    bundle: &Bundle,
    values: &AddFieldFormData,
    errors: &[ValidationError],
) -> Response {
    let Some(fields) = bundle.fields() else {
        return render_not_found();
    };
    let form_html = match admin_form::render(
        state,
        session,
        user,
        add_field_form(bundle, values, category_options(state).await),
        errors,
    )
    .await
    {
        Ok(html) => html,
        Err(response) => return response,
    };

    let mut context = tera::Context::new();
    context.insert("bundle_label", &bundle.label());
    context.insert("fields", &fields);
    context.insert("add_field_form", &form_html);
    context.insert("path", &bundle.fields_path());
    if let Bundle::Type(type_name) = bundle {
        context.insert("profile_type", type_name);
    }
    let viewer = super::helpers::user_context_for(state, user).await;
    render_admin_template(state, &viewer, "admin/people-field-list.html", context).await
}

/// GET /admin/config/people/fields
async fn manage_account_fields(State(state): State<AppState>, session: Session) -> Response {
    let user = match require_permission(&state, &session, PERMISSION).await {
        Ok(u) => u,
        Err(r) => return r,
    };
    render_field_list(&state, &session, &user, &Bundle::Account, &AddFieldFormData::default(), &[]).await
}

/// POST /admin/config/people/fields
async fn add_account_field(
    State(state): State<AppState>,
    session: Session,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    add_field_submit(state, session, Bundle::Account, PostedForm(pairs)).await
}

/// GET /admin/config/people/profile-types/{type}/fields
async fn manage_type_fields(
    State(state): State<AppState>,
    session: Session,
    Path(type_name): Path<String>,
) -> Response {
    let user = match require_permission(&state, &session, PERMISSION).await {
        Ok(u) => u,
        Err(r) => return r,
    };
    render_field_list(
        &state,
        &session,
        &user,
        &Bundle::Type(type_name),
        &AddFieldFormData::default(),
        &[],
    )
    .await
}

/// POST /admin/config/people/profile-types/{type}/fields
async fn add_type_field(
    State(state): State<AppState>,
    session: Session,
    Path(type_name): Path<String>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    add_field_submit(state, session, Bundle::Type(type_name), PostedForm(pairs)).await
}

async fn add_field_submit(state: AppState, session: Session, bundle: Bundle, posted: PostedForm) -> Response {
    let user = match require_permission(&state, &session, PERMISSION).await {
        Ok(u) => u,
        Err(r) => return r,
    };
    if bundle.fields().is_none() {
        return render_not_found();
    }
    let form = AddFieldFormData::from_posted(&posted);
    let mut errors = Vec::new();
    if form.label.trim().is_empty() {
        errors.push(ValidationError::field("label", "Label is required."));
    }
    if form.name.trim().is_empty() {
        errors.push(ValidationError::field("name", "Machine name is required."));
    } else if !is_valid_machine_name(&form.name) {
        errors.push(ValidationError::field("name", MACHINE_NAME_ERROR));
    }
    if form.field_type.is_empty() {
        errors.push(ValidationError::field("field_type", "Field type is required."));
    }

    let form_state = match admin_form::check(&state, &session, &user, &posted, &bundle.add_form_id(), errors).await {
        Ok(form_state) => form_state,
        Err(Ok(errors)) => return render_field_list(&state, &session, &user, &bundle, &form, &errors).await,
        Err(Err(response)) => return response,
    };

    match bundle
        .add_field(state.db(), &form.name, &form.label, &form.field_type, form.category.as_deref())
        .await
    {
        Ok(()) => {
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            Redirect::to(&bundle.fields_path()).into_response()
        }
        Err(
            e @ (AddFieldError::DuplicateFieldName { .. }
            | AddFieldError::UnknownFieldType { .. }
            | AddFieldError::CategoryRequired
            | AddFieldError::UnknownCategory { .. }),
        ) => {
            let field = match e {
                AddFieldError::UnknownFieldType { .. } => "field_type",
                AddFieldError::CategoryRequired | AddFieldError::UnknownCategory { .. } => "category",
                _ => "name",
            };
            render_field_list(&state, &session, &user, &bundle, &form, &[ValidationError::field(field, e.to_string())]).await
        }
        Err(e) => {
            tracing::error!(error = %e, "failed to add a people field");
            render_server_error("Failed to add field.")
        }
    }
}

// =============================================================================
// Field edit and delete
// =============================================================================

struct FieldEditValues {
    label: String,
    required: bool,
    cardinality: i32,
    category: Option<String>,
    visibility: Visibility,
}

#[allow(clippy::too_many_arguments)]
fn field_edit_form(
    bundle: &Bundle,
    field_name: &str,
    values: &FieldEditValues,
    category_options: Vec<(String, String)>,
    cancel: String,
) -> crate::form::Form {
    let mut form = crate::form::Form::new(bundle.edit_form_id())
        .action(&format!("{}/{field_name}/edit", bundle.fields_path()))
        .element(
            "label",
            FormElement::textfield().title("Label").default_value(values.label.clone()).required().weight(0),
        );
    if let Some(category) = &values.category {
        let label = category_options
            .iter()
            .find(|(id, _)| id == category)
            .map(|(_, label)| label.clone())
            .unwrap_or_else(|| category.clone());
        form = form.element(
            "category_facts",
            FormElement::markup(format!(
                "<p class=\"form-item__description\">Holds tags of the category <strong>{label}</strong>, fixed since the field was added.</p>"
            ))
            .weight(1),
        );
    }
    form.element(
        "required",
        FormElement::checkbox().title("Required").default_value(values.required).weight(2),
    )
    .element(
        "cardinality",
        FormElement::input("number")
            .title("Number of values")
            .description("1 for a single value, -1 for unlimited.")
            .default_value(values.cardinality.to_string())
            .attribute("min", "-1")
            .weight(3),
    )
    .element(
        "visibility",
        FormElement::select(options(VISIBILITY_OPTIONS))
            .title("Who can see this field")
            .default_value(values.visibility.as_str())
            .required()
            .weight(4),
    )
    .element("op", FormElement::submit("Save").suffix(cancel).weight(10))
}

async fn render_field_edit(
    state: &AppState,
    session: &Session,
    user: &crate::models::User,
    bundle: &Bundle,
    field_name: &str,
    values: Option<FieldEditValues>,
    errors: &[ValidationError],
) -> Response {
    let Some(fields) = bundle.fields() else {
        return render_not_found();
    };
    let Some(field) = fields.iter().find(|f| f.field_name == field_name) else {
        return render_not_found();
    };
    let category = match &field.field_type {
        trovato_sdk::types::FieldType::CategoryReference(c) => Some(c.clone()),
        _ => None,
    };
    let values = values.unwrap_or_else(|| FieldEditValues {
        label: field.label.clone(),
        required: field.required,
        cardinality: field.cardinality,
        category,
        visibility: Visibility::of(field),
    });
    let path = format!("{}/{field_name}/edit", bundle.fields_path());
    let viewer = super::helpers::user_context_for(state, user).await;
    let cancel = format!(
        r#"<a href="{}" class="button button--secondary">Cancel</a>"#,
        bundle.fields_path()
    );
    let form = field_edit_form(bundle, field_name, &values, category_options(state).await, cancel);
    let form_html = match admin_form::render(state, session, user, form, errors).await {
        Ok(html) => html,
        Err(response) => return response,
    };
    let mut context = tera::Context::new();
    context.insert("field", field);
    context.insert("form", &form_html);
    context.insert("path", &path);
    context.insert("fields_path", &bundle.fields_path());
    render_admin_template(state, &viewer, "admin/people-field-edit.html", context).await
}

/// GET /admin/config/people/fields/{field}/edit
async fn edit_account_field_form(
    State(state): State<AppState>,
    session: Session,
    Path(field_name): Path<String>,
) -> Response {
    let user = match require_permission(&state, &session, PERMISSION).await {
        Ok(u) => u,
        Err(r) => return r,
    };
    render_field_edit(&state, &session, &user, &Bundle::Account, &field_name, None, &[]).await
}

/// POST /admin/config/people/fields/{field}/edit
async fn edit_account_field_submit(
    State(state): State<AppState>,
    session: Session,
    Path(field_name): Path<String>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    edit_field_submit(state, session, Bundle::Account, field_name, PostedForm(pairs)).await
}

/// GET /admin/config/people/profile-types/{type}/fields/{field}/edit
async fn edit_type_field_form(
    State(state): State<AppState>,
    session: Session,
    Path((type_name, field_name)): Path<(String, String)>,
) -> Response {
    let user = match require_permission(&state, &session, PERMISSION).await {
        Ok(u) => u,
        Err(r) => return r,
    };
    render_field_edit(&state, &session, &user, &Bundle::Type(type_name), &field_name, None, &[]).await
}

/// POST /admin/config/people/profile-types/{type}/fields/{field}/edit
async fn edit_type_field_submit(
    State(state): State<AppState>,
    session: Session,
    Path((type_name, field_name)): Path<(String, String)>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    edit_field_submit(state, session, Bundle::Type(type_name), field_name, PostedForm(pairs)).await
}

async fn edit_field_submit(
    state: AppState,
    session: Session,
    bundle: Bundle,
    field_name: String,
    posted: PostedForm,
) -> Response {
    let user = match require_permission(&state, &session, PERMISSION).await {
        Ok(u) => u,
        Err(r) => return r,
    };
    let Some(fields) = bundle.fields() else {
        return render_not_found();
    };
    let Some(field) = fields.iter().find(|f| f.field_name == field_name) else {
        return render_not_found();
    };

    let label = posted.get("label").unwrap_or_default().to_string();
    let required = posted.contains("required");
    let visibility = posted
        .get("visibility")
        .and_then(Visibility::parse)
        .unwrap_or(Visibility::Public);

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
    // A category reference field's category is fixed once the field is
    // added (`field_edit_form` shows it as a fact, not a select): changing
    // it would leave values already stored checked against a category that
    // no longer matches what the field claims to hold.
    let category = match &field.field_type {
        trovato_sdk::types::FieldType::CategoryReference(current) => Some(current.clone()),
        _ => None,
    };

    let form_state = match admin_form::check(&state, &session, &user, &posted, &bundle.edit_form_id(), errors).await {
        Ok(form_state) => form_state,
        Err(Ok(errors)) => {
            let values = FieldEditValues { label, required, cardinality, category, visibility };
            return render_field_edit(&state, &session, &user, &bundle, &field_name, Some(values), &errors).await;
        }
        Err(Err(response)) => return response,
    };

    if let Err(e) = bundle
        .set_field_setting(state.db(), &field_name, "visibility", serde_json::Value::String(visibility.as_str().to_string()))
        .await
    {
        tracing::error!(error = %e, "failed to change the field's visibility");
        return render_server_error("Failed to update field.");
    }

    match bundle.update_field(state.db(), &field_name, &label, required, cardinality).await {
        Ok(()) => {
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            Redirect::to(&bundle.fields_path()).into_response()
        }
        Err(e) => {
            tracing::error!(error = %e, "failed to update a people field");
            render_server_error("Failed to update field.")
        }
    }
}

/// GET or POST /admin/config/people/fields/{field}/delete
async fn delete_account_field(
    State(state): State<AppState>,
    session: Session,
    Path(field_name): Path<String>,
    method: axum::http::Method,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    delete_field_dispatch(state, session, Bundle::Account, field_name, method, PostedForm(pairs)).await
}

/// GET or POST /admin/config/people/profile-types/{type}/fields/{field}/delete
async fn delete_type_field(
    State(state): State<AppState>,
    session: Session,
    Path((type_name, field_name)): Path<(String, String)>,
    method: axum::http::Method,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    delete_field_dispatch(state, session, Bundle::Type(type_name), field_name, method, PostedForm(pairs)).await
}

async fn delete_field_dispatch(
    state: AppState,
    session: Session,
    bundle: Bundle,
    field_name: String,
    method: axum::http::Method,
    posted: PostedForm,
) -> Response {
    let user = match require_permission(&state, &session, PERMISSION).await {
        Ok(u) => u,
        Err(r) => return r,
    };
    let Some(fields) = bundle.fields() else {
        return render_not_found();
    };
    let Some(field) = fields.iter().find(|f| f.field_name == field_name) else {
        return render_not_found();
    };

    if method == axum::http::Method::GET {
        let form = crate::form::Form::new(bundle.delete_form_id())
            .action(&format!("{}/{field_name}/delete", bundle.fields_path()))
            .element("op", FormElement::submit("Delete").weight(0));
        let form_html = match admin_form::render(&state, &session, &user, form, &[]).await {
            Ok(html) => html,
            Err(response) => return response,
        };
        let mut context = tera::Context::new();
        context.insert("field", field);
        context.insert("form", &form_html);
        context.insert("fields_path", &bundle.fields_path());
        let viewer = super::helpers::user_context_for(&state, &user).await;
        return render_admin_template(&state, &viewer, "admin/people-field-delete.html", context).await;
    }

    let form_state = match admin_form::check(&state, &session, &user, &posted, &bundle.delete_form_id(), Vec::new()).await {
        Ok(form_state) => form_state,
        Err(Ok(_errors)) => return Redirect::to(&format!("{}/{field_name}/delete", bundle.fields_path())).into_response(),
        Err(Err(response)) => return response,
    };
    match bundle.delete_field(state.db(), &field_name).await {
        Ok(()) => {
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            Redirect::to(&bundle.fields_path()).into_response()
        }
        Err(e) => {
            tracing::error!(error = %e, "failed to delete a people field");
            render_server_error("Failed to delete field.")
        }
    }
}

// =============================================================================
// Profile types: list, add, edit, delete
// =============================================================================

#[derive(Debug, Default)]
struct ProfileTypeFormData {
    type_name: String,
    label: String,
    description: String,
    shown_at_registration: bool,
    required: bool,
    roles: Vec<String>,
}

impl ProfileTypeFormData {
    fn from_posted(posted: &PostedForm) -> Self {
        Self {
            type_name: posted.get("type_name").unwrap_or_default().trim().to_string(),
            label: posted.get("label").unwrap_or_default().trim().to_string(),
            description: posted.get("description").unwrap_or_default().to_string(),
            shown_at_registration: posted.contains("shown_at_registration"),
            required: posted.contains("required"),
            roles: posted
                .0
                .iter()
                .filter(|(k, _)| k == "roles[]" || k == "roles")
                .map(|(_, v)| v.clone())
                .collect(),
        }
    }
}

async fn role_options(state: &AppState) -> Vec<(String, String)> {
    crate::models::Role::list(state.db())
        .await
        .unwrap_or_else(|e| {
            tracing::warn!(error = %e, "failed to list roles for the profile type form");
            Vec::new()
        })
        .into_iter()
        .map(|r| (r.name.clone(), r.name))
        .collect()
}

fn profile_type_form(action: &str, editing: bool, values: &ProfileTypeFormData, role_options: Vec<(String, String)>) -> crate::form::Form {
    let mut type_name = FormElement::textfield()
        .title("Machine name")
        .default_value(values.type_name.clone())
        .required()
        .attribute("pattern", "[a-z][a-z0-9_]*")
        .weight(1);
    if editing {
        type_name = type_name.attribute("readonly", "readonly");
    }
    crate::form::Form::new("profile_type_form")
        .action(action)
        .element(
            "label",
            FormElement::textfield()
                .title("Label")
                .default_value(values.label.clone())
                .required()
                .attribute("data-machine-name-source", "type_name")
                .weight(0),
        )
        .element("type_name", type_name)
        .element(
            "description",
            FormElement::textarea(3).title("Description").default_value(values.description.clone()).weight(2),
        )
        .element(
            "shown_at_registration",
            FormElement::checkbox()
                .title("Shown on the registration form")
                .description("Ask for this profile's fields when a qualifying account registers.")
                .default_value(values.shown_at_registration)
                .weight(3),
        )
        .element(
            "required",
            FormElement::checkbox()
                .title("Required")
                .description("Every qualifying account carries this profile; it cannot be removed.")
                .default_value(values.required)
                .weight(4),
        )
        .element(
            "roles",
            FormElement::checkboxes(role_options)
                .title("Roles")
                .description("Which roles get this profile type. None selected means every role.")
                .default_value(serde_json::json!(values.roles))
                .weight(5),
        )
        .element("op", FormElement::submit("Save").weight(10))
}

async fn render_profile_type_list(state: &AppState, session: &Session, user: &crate::models::User, values: &ProfileTypeFormData, errors: &[ValidationError]) -> Response {
    let form_html = match admin_form::render(
        state,
        session,
        user,
        profile_type_form("/admin/config/people/profile-types", false, values, role_options(state).await),
        errors,
    )
    .await
    {
        Ok(html) => html,
        Err(response) => return response,
    };
    let types = profile_type::all();
    let mut delete_forms = serde_json::Map::new();
    for t in types.iter() {
        let delete_form = crate::form::Form::new("profile_type_delete_form")
            .action(&format!("/admin/config/people/profile-types/{}/delete", t.type_name))
            .element("op", FormElement::submit("Delete").weight(0));
        match admin_form::render(state, session, user, delete_form, &[]).await {
            Ok(html) => {
                delete_forms.insert(t.type_name.clone(), serde_json::Value::String(html));
            }
            Err(response) => return response,
        }
    }

    let mut context = tera::Context::new();
    context.insert("types", &*types);
    context.insert("delete_forms", &delete_forms);
    context.insert("add_form", &form_html);
    context.insert("path", "/admin/config/people/profile-types");
    let viewer = super::helpers::user_context_for(state, user).await;
    render_admin_template(state, &viewer, "admin/profile-type-list.html", context).await
}

/// GET /admin/config/people/profile-types
async fn manage_profile_types(State(state): State<AppState>, session: Session) -> Response {
    let user = match require_permission(&state, &session, PERMISSION).await {
        Ok(u) => u,
        Err(r) => return r,
    };
    render_profile_type_list(&state, &session, &user, &ProfileTypeFormData::default(), &[]).await
}

/// POST /admin/config/people/profile-types
async fn create_profile_type(
    State(state): State<AppState>,
    session: Session,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_permission(&state, &session, PERMISSION).await {
        Ok(u) => u,
        Err(r) => return r,
    };
    let form = ProfileTypeFormData::from_posted(&posted);
    let mut errors = Vec::new();
    if form.label.trim().is_empty() {
        errors.push(ValidationError::field("label", "Label is required."));
    }
    if form.type_name.trim().is_empty() {
        errors.push(ValidationError::field("type_name", "Machine name is required."));
    } else if !is_valid_machine_name(&form.type_name) {
        errors.push(ValidationError::field("type_name", MACHINE_NAME_ERROR));
    }
    let form_state = match admin_form::check(&state, &session, &user, &posted, "profile_type_form", errors).await {
        Ok(form_state) => form_state,
        Err(Ok(errors)) => return render_profile_type_list(&state, &session, &user, &form, &errors).await,
        Err(Err(response)) => return response,
    };
    match profile_type::create(
        state.db(),
        &form.type_name,
        &form.label,
        &form.description,
        form.shown_at_registration,
        form.required,
        form.roles.clone(),
    )
    .await
    {
        Ok(()) => {
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            Redirect::to("/admin/config/people/profile-types").into_response()
        }
        Err(CreateProfileTypeError::AlreadyExists { type_name }) => {
            render_profile_type_list(
                &state,
                &session,
                &user,
                &form,
                &[ValidationError::field(
                    "type_name",
                    format!("A profile type with machine name '{type_name}' already exists."),
                )],
            )
            .await
        }
        Err(e) => {
            tracing::error!(error = %e, "failed to create profile type");
            render_server_error("Failed to create the profile type.")
        }
    }
}

async fn render_profile_type_edit(
    state: &AppState,
    session: &Session,
    user: &crate::models::User,
    type_name: &str,
    values: Option<ProfileTypeFormData>,
    errors: &[ValidationError],
) -> Response {
    let Some(t) = profile_type::get(type_name) else {
        return render_not_found();
    };
    let values = values.unwrap_or_else(|| ProfileTypeFormData {
        type_name: t.type_name.clone(),
        label: t.label.clone(),
        description: t.description.clone(),
        shown_at_registration: t.shown_at_registration,
        required: t.required,
        roles: t.roles.clone(),
    });
    let action = format!("/admin/config/people/profile-types/{type_name}/edit");
    let form = profile_type_form(&action, true, &values, role_options(state).await);
    let form_html = match admin_form::render(state, session, user, form, errors).await {
        Ok(html) => html,
        Err(response) => return response,
    };
    let mut context = tera::Context::new();
    context.insert("profile_type", &t);
    context.insert("form", &form_html);
    context.insert("path", &action);
    let viewer = super::helpers::user_context_for(state, user).await;
    render_admin_template(state, &viewer, "admin/profile-type-edit.html", context).await
}

/// GET /admin/config/people/profile-types/{type}/edit
async fn edit_profile_type_form(
    State(state): State<AppState>,
    session: Session,
    Path(type_name): Path<String>,
) -> Response {
    let user = match require_permission(&state, &session, PERMISSION).await {
        Ok(u) => u,
        Err(r) => return r,
    };
    render_profile_type_edit(&state, &session, &user, &type_name, None, &[]).await
}

/// POST /admin/config/people/profile-types/{type}/edit
async fn edit_profile_type_submit(
    State(state): State<AppState>,
    session: Session,
    Path(type_name): Path<String>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_permission(&state, &session, PERMISSION).await {
        Ok(u) => u,
        Err(r) => return r,
    };
    if profile_type::get(&type_name).is_none() {
        return render_not_found();
    }
    let mut form = ProfileTypeFormData::from_posted(&posted);
    form.type_name = type_name.clone();
    let mut errors = Vec::new();
    if form.label.trim().is_empty() {
        errors.push(ValidationError::field("label", "Label is required."));
    }
    let form_state = match admin_form::check(&state, &session, &user, &posted, "profile_type_form", errors).await {
        Ok(form_state) => form_state,
        Err(Ok(errors)) => return render_profile_type_edit(&state, &session, &user, &type_name, Some(form), &errors).await,
        Err(Err(response)) => return response,
    };
    match profile_type::update(
        state.db(),
        &type_name,
        &form.label,
        &form.description,
        form.shown_at_registration,
        form.required,
        form.roles.clone(),
    )
    .await
    {
        Ok(()) => {
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            Redirect::to("/admin/config/people/profile-types").into_response()
        }
        Err(e) => {
            tracing::error!(error = %e, "failed to update profile type");
            render_server_error("Failed to update the profile type.")
        }
    }
}

/// POST /admin/config/people/profile-types/{type}/delete
async fn delete_profile_type(
    State(state): State<AppState>,
    session: Session,
    Path(type_name): Path<String>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_permission(&state, &session, PERMISSION).await {
        Ok(u) => u,
        Err(r) => return r,
    };
    let form_state = match admin_form::check(&state, &session, &user, &posted, "profile_type_delete_form", Vec::new()).await {
        Ok(form_state) => form_state,
        Err(Ok(_)) => return Redirect::to("/admin/config/people/profile-types").into_response(),
        Err(Err(response)) => return response,
    };
    match profile_type::delete(state.db(), &type_name).await {
        Ok(_) => {
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            Redirect::to("/admin/config/people/profile-types").into_response()
        }
        Err(e) => {
            tracing::error!(error = %e, "failed to delete profile type");
            render_server_error("Failed to delete the profile type.")
        }
    }
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/admin/config/people/fields",
            get(manage_account_fields).post(add_account_field),
        )
        .route(
            "/admin/config/people/fields/{field}/edit",
            get(edit_account_field_form).post(edit_account_field_submit),
        )
        .route(
            "/admin/config/people/fields/{field}/delete",
            get(delete_account_field).post(delete_account_field),
        )
        .route(
            "/admin/config/people/profile-types",
            get(manage_profile_types).post(create_profile_type),
        )
        .route(
            "/admin/config/people/profile-types/{type}/edit",
            get(edit_profile_type_form).post(edit_profile_type_submit),
        )
        .route(
            "/admin/config/people/profile-types/{type}/delete",
            axum::routing::post(delete_profile_type),
        )
        .route(
            "/admin/config/people/profile-types/{type}/fields",
            get(manage_type_fields).post(add_type_field),
        )
        .route(
            "/admin/config/people/profile-types/{type}/fields/{field}/edit",
            get(edit_type_field_form).post(edit_type_field_submit),
        )
        .route(
            "/admin/config/people/profile-types/{type}/fields/{field}/delete",
            get(delete_type_field).post(delete_type_field),
        )
}
