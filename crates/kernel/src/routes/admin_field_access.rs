//! The Field access tab of a content type (B531):
//! `/admin/structure/types/{type}/access`.
//!
//! One table says, for each field of the type, who may see it and who may
//! change it: a first column "Anyone who can see the item" (ticked means open,
//! today's behaviour) and one column per role. A limit is stored on the field
//! (`content::field_limits`), who passes it is the permission
//! `view field <type> <field>` or `edit field <type> <field>` on each role, so
//! the grants show on the permission grid under "Field access". The kernel
//! enforces both in `ItemService::field_access_decisions_for`, beside any
//! plugin's votes. The rules are the kernel's rather than a plugin's: a screen
//! backed by a plugin variable would put a security rule behind a plugin that
//! is off by default.
//!
//! The table's boxes are drawn by the template and join the pipeline form
//! through their `form` attribute, as the permission grid's do. Without
//! JavaScript every box submits and the server decides: a ticked "Anyone"
//! makes the operation open whatever roles are ticked.
//!
//! Rules by role inside a group (the item block of `tap_field_access`) are not
//! on this screen; a follow up adds a second table for group roles.

use std::collections::{BTreeMap, HashSet};

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use axum::{Form, Router};
use serde::Serialize;
use tower_sessions::Session;
use uuid::Uuid;

use super::admin_form::{self, FieldError};
use super::flash;
use super::helpers::{
    render_admin_template, render_not_found, render_server_error, require_permission,
};
use crate::content::field_limits::{self, FieldLimits};
use crate::content::submission::PostedForm;
use crate::form::Form as PipelineForm;
use crate::state::AppState;

const FORM_ID: &str = "field_access_form";
const OPERATIONS: [&str; 2] = ["view", "edit"];

/// The routes of the tab.
pub fn router() -> Router<AppState> {
    Router::new().route("/admin/structure/types/{type}/access", get(show).post(save))
}

/// One role as a column.
struct RoleColumn {
    id: Uuid,
    name: String,
    /// The permissions it holds now.
    held: HashSet<String>,
}

/// What one row says: the operation is open, or limited to these roles.
#[derive(Clone)]
struct Choice {
    anyone: bool,
    roles: HashSet<Uuid>,
}

/// The choices of a whole type, by (field, operation).
type Choices = BTreeMap<(String, &'static str), Choice>;

fn anyone_name(field: &str, op: &str) -> String {
    format!("any__{field}__{op}")
}

fn role_name(role: Uuid, field: &str, op: &str) -> String {
    format!("role__{role}__{field}__{op}")
}

/// The element id of the box named `name`: one rule for the box and for the
/// error that points at it.
fn box_id(name: &str) -> String {
    name.replace("__", "-")
}

/// The choices as stored: limits on the fields, grants on the roles.
fn stored_choices(
    type_name: &str,
    fields: &[trovato_sdk::types::FieldDefinition],
    roles: &[RoleColumn],
) -> Choices {
    let mut out = Choices::new();
    for field in fields {
        let limits = FieldLimits::from_settings(&field.settings);
        for op in OPERATIONS {
            let permission = field_limits::permission(op, type_name, &field.field_name);
            out.insert(
                (field.field_name.clone(), op),
                Choice {
                    anyone: !limits.limits(op),
                    roles: roles
                        .iter()
                        .filter(|r| r.held.contains(&permission))
                        .map(|r| r.id)
                        .collect(),
                },
            );
        }
    }
    out
}

/// The choices as posted. A ticked "Anyone" wins over the roles.
fn posted_choices(
    posted: &PostedForm,
    fields: &[trovato_sdk::types::FieldDefinition],
    roles: &[RoleColumn],
    stored: &Choices,
) -> Choices {
    let mut out = Choices::new();
    for field in fields {
        for op in OPERATIONS {
            let key = (field.field_name.clone(), op);
            let anyone = posted.contains(&anyone_name(&field.field_name, op));
            // The browser does not post the boxes a ticked "Anyone" disabled,
            // so a row left open keeps what is stored: a page shown again
            // after a refusal must not lose it.
            let ticked = if anyone {
                stored
                    .get(&key)
                    .map(|c| c.roles.clone())
                    .unwrap_or_default()
            } else {
                roles
                    .iter()
                    .filter(|r| posted.contains(&role_name(r.id, &field.field_name, op)))
                    .map(|r| r.id)
                    .collect()
            };
            out.insert(
                key,
                Choice {
                    anyone,
                    roles: ticked,
                },
            );
        }
    }
    out
}

/// A role ticked to change a limited field that it may not see is refused:
/// the problem per box, tied to it.
fn problems(
    fields: &[trovato_sdk::types::FieldDefinition],
    roles: &[RoleColumn],
    choices: &Choices,
) -> Vec<FieldError> {
    let mut errors = Vec::new();
    for field in fields {
        let (Some(view), Some(edit)) = (
            choices.get(&(field.field_name.clone(), "view")),
            choices.get(&(field.field_name.clone(), "edit")),
        ) else {
            continue;
        };
        // Open change on a field only some roles see would let a role change
        // what it cannot see.
        if edit.anyone && !view.anyone {
            errors.push(FieldError::on(
                &box_id(&anyone_name(&field.field_name, "edit")),
                crate::i18n::UiMessage::new(
                    "Anyone who can see the item may change {field}, but only some roles can \
                     see it. Limit who may change it, or let anyone see it.",
                )
                .arg("field", field.label.clone())
                .error(),
            ));
            continue;
        }
        if view.anyone || edit.anyone {
            continue;
        }
        for role in roles {
            if edit.roles.contains(&role.id) && !view.roles.contains(&role.id) {
                errors.push(FieldError::on(
                    &box_id(&role_name(role.id, &field.field_name, "edit")),
                    crate::i18n::UiMessage::new(
                        "{role} may change {field} but not see it. Tick see for {role} too, or \
                         untick change.",
                    )
                    .arg("role", role.name.clone())
                    .arg("field", field.label.clone())
                    .error(),
                ));
            }
        }
    }
    errors
}

#[derive(Serialize)]
struct Cell {
    id: String,
    name: String,
    role: String,
    checked: bool,
}

#[derive(Serialize)]
struct Row {
    key: String,
    label: String,
    verb: &'static str,
    anyone_id: String,
    anyone_name: String,
    anyone: bool,
    cells: Vec<Cell>,
}

#[derive(Serialize)]
struct Summary {
    label: String,
    verb: &'static str,
    who: String,
}

async fn roles_with_grants(state: &AppState) -> anyhow::Result<Vec<RoleColumn>> {
    let mut out = Vec::new();
    for role in state.roles().list().await? {
        let held = state
            .roles()
            .get_permissions(role.id)
            .await?
            .into_iter()
            .collect();
        out.push(RoleColumn {
            id: role.id,
            name: role.name,
            held,
        });
    }
    Ok(out)
}

/// What the page shows: the choices in the boxes, the roles as columns, the
/// problems and the status.
struct View<'a> {
    choices: &'a Choices,
    roles: &'a [RoleColumn],
    errors: &'a [FieldError],
    status: StatusCode,
}

/// The page, its table showing `view`.
async fn render(
    state: &AppState,
    session: &Session,
    user: &crate::models::User,
    type_name: &str,
    view: View<'_>,
) -> Response {
    let View {
        choices,
        roles,
        errors,
        status,
    } = view;
    let Some(content_type) = state.content_types().get(type_name) else {
        return render_not_found();
    };
    let mut rows = Vec::new();
    let mut summary = Vec::new();
    let mut inputs: Vec<String> = Vec::new();
    let mut form = PipelineForm::new(FORM_ID)
        .action(format!("/admin/structure/types/{type_name}/access"))
        .element("op", crate::form::FormElement::submit("Save").weight(10));
    form.libraries.push("form_states".to_string());
    for field in &content_type.fields {
        for (op, verb) in [("view", "see"), ("edit", "change")] {
            let Some(choice) = choices.get(&(field.field_name.clone(), op)) else {
                continue;
            };
            let any = anyone_name(&field.field_name, op);
            inputs.push(any.clone());
            let cells = roles
                .iter()
                .map(|r| {
                    let name = role_name(r.id, &field.field_name, op);
                    inputs.push(name.clone());
                    Cell {
                        id: box_id(&name),
                        name,
                        role: r.name.clone(),
                        checked: choice.roles.contains(&r.id),
                    }
                })
                .collect();
            if !choice.anyone {
                let names: Vec<&str> = roles
                    .iter()
                    .filter(|r| choice.roles.contains(&r.id))
                    .map(|r| r.name.as_str())
                    .collect();
                summary.push(Summary {
                    label: field.label.clone(),
                    verb: if op == "view" { "seen" } else { "changed" },
                    who: names.join(", "),
                });
            }
            rows.push(Row {
                key: format!("{}-{op}", field.field_name),
                label: field.label.clone(),
                verb,
                anyone_id: box_id(&any),
                anyone_name: any,
                anyone: choice.anyone,
                cells,
            });
        }
    }
    for name in inputs {
        form = form.associated_input(name);
    }
    let form_html = match admin_form::render(state, session, user, form, &[]).await {
        Ok(html) => html,
        Err(response) => return response,
    };
    let viewer = super::helpers::user_context_for(state, user).await;
    let mut context = tera::Context::new();
    context.insert("content_type", &content_type);
    context.insert("rows", &rows);
    context.insert(
        "roles",
        &roles.iter().map(|r| r.name.clone()).collect::<Vec<_>>(),
    );
    context.insert("summary", &summary);
    context.insert("errors", errors);
    context.insert("form", &form_html);
    context.insert("form_id", FORM_ID);
    context.insert(
        "path",
        &format!("/admin/structure/types/{type_name}/access"),
    );
    let mut response =
        render_admin_template(state, &viewer, "admin/field-access.html", context).await;
    if response.status() == StatusCode::OK {
        *response.status_mut() = status;
    }
    response
}

/// GET /admin/structure/types/{type}/access
async fn show(
    State(state): State<AppState>,
    session: Session,
    Path(type_name): Path<String>,
) -> Response {
    let user = match require_permission(&state, &session, "administer site").await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let Some(content_type) = state.content_types().get(&type_name) else {
        return render_not_found();
    };
    let roles = match roles_with_grants(&state).await {
        Ok(roles) => roles,
        Err(e) => {
            tracing::error!(error = %e, "failed to read the roles");
            return render_server_error("The roles could not be loaded.");
        }
    };
    let choices = stored_choices(&type_name, &content_type.fields, &roles);
    render(
        &state,
        &session,
        &user,
        &type_name,
        View {
            choices: &choices,
            roles: &roles,
            errors: &[],
            status: StatusCode::OK,
        },
    )
    .await
}

/// POST /admin/structure/types/{type}/access
async fn save(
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
    let form_state =
        match admin_form::check(&state, &session, &user, &posted, FORM_ID, Vec::new()).await {
            Ok(form_state) => form_state,
            Err(Ok(errors)) => return admin_form::refused(&errors),
            Err(Err(response)) => return response,
        };
    let Some(content_type) = state.content_types().get(&type_name) else {
        return render_not_found();
    };
    let roles = match roles_with_grants(&state).await {
        Ok(roles) => roles,
        Err(e) => {
            tracing::error!(error = %e, "failed to read the roles");
            return render_server_error("The roles could not be loaded.");
        }
    };
    let fields = &content_type.fields;
    let before = stored_choices(&type_name, fields, &roles);
    let choices = posted_choices(&posted, fields, &roles, &before);
    let editor = super::helpers::user_context_for(&state, &user).await;
    let mut errors = problems(fields, &roles, &choices);
    // A delegated editor may give only the access they hold themselves, so a
    // row they cannot grant is refused, not saved with the roles ignored.
    if !state.permissions().is_administrator(&user).await {
        for field in fields {
            for op in OPERATIONS {
                let key = (field.field_name.clone(), op);
                let (Some(choice), Some(stored)) = (choices.get(&key), before.get(&key)) else {
                    continue;
                };
                let permission = field_limits::permission(op, &type_name, &field.field_name);
                if choice.anyone
                    || editor.can(&permission)
                    || (!stored.anyone && stored.roles == choice.roles)
                {
                    continue;
                }
                errors.push(FieldError::on(
                    &box_id(&anyone_name(&field.field_name, op)),
                    crate::i18n::UiMessage::new(
                        "You cannot choose who may {verb} {field}, because you do not have that \
                         access yourself.",
                    )
                    .arg(
                        "verb",
                        if op == "view" { "see" } else { "change" }.to_string(),
                    )
                    .arg("field", field.label.clone())
                    .error(),
                ));
            }
        }
    }
    if !errors.is_empty() {
        return render(
            &state,
            &session,
            &user,
            &type_name,
            View {
                choices: &choices,
                roles: &roles,
                errors: &errors,
                status: StatusCode::UNPROCESSABLE_ENTITY,
            },
        )
        .await;
    }

    // The grants of every limited row come first: a field is limited only once
    // the roles that may pass the limit hold their grants, and a failure
    // leaves the limits as they were. An open row's grants are left alone.
    let mut grants_failed = false;
    for ((field, op), choice) in &choices {
        if choice.anyone {
            continue;
        }
        let permission = field_limits::permission(op, &type_name, field);
        for role in &roles {
            let want = choice.roles.contains(&role.id);
            let held = role.held.contains(&permission);
            let result = if want && !held {
                state.roles().add_permission(role.id, &permission).await
            } else if !want && held {
                state.roles().remove_permission(role.id, &permission).await
            } else {
                Ok(())
            };
            if let Err(e) = result {
                tracing::error!(error = %e, role_id = %role.id, "failed to change a field grant");
                grants_failed = true;
            }
        }
    }
    if grants_failed {
        return render_server_error(
            "Some of the roles could not be changed. Nothing was limited. Open the page again to see what was saved.",
        );
    }

    // The limits, one write for the type.
    let limits: Vec<(String, FieldLimits)> = fields
        .iter()
        .map(|f| {
            let limited = |op| {
                choices
                    .get(&(f.field_name.clone(), op))
                    .is_some_and(|c| !c.anyone)
            };
            (
                f.field_name.clone(),
                FieldLimits {
                    view: limited("view"),
                    edit: limited("edit"),
                },
            )
        })
        .collect();
    if let Err(e) = state
        .content_types()
        .set_field_limits(&type_name, &limits)
        .await
    {
        tracing::error!(error = %e, content_type = %type_name, "failed to save field limits");
        return render_server_error("The field access could not be saved.");
    }

    // A decision cached under the old limits goes now, on every server.
    state.items().flush_field_access_cache();
    crate::cache::generation::bump(crate::cache::generation::CacheKind::FieldAccess);

    // The search vector leaves out a field limited to see. A type with any such
    // field is rebuilt on every save, so a rebuild that failed once is repaired
    // by saving again.
    let touches_view = limits.iter().any(|(_, l)| l.view)
        || fields
            .iter()
            .any(|f| FieldLimits::from_settings(&f.settings).view);
    if touches_view && let Err(e) = state.search().reindex_bundle(&type_name).await {
        tracing::error!(error = %e, content_type = %type_name, "failed to reindex after field limits");
        return render_server_error(
            "The limits were saved, but the search index could not be rebuilt. Save again to retry.",
        );
    }
    admin_form::submitted(&state, &user, &form_state, &posted).await;
    tracing::info!(log_type = "config", user_id = %user.id, content_type = %type_name, "field access changed");
    flash::set(
        &session,
        flash::Level::Status,
        "The field access was saved.",
    )
    .await;
    Redirect::to(&format!("/admin/structure/types/{type_name}/access")).into_response()
}
