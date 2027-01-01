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
//! Whoever may administer the type on this host opens it
//! (`services::type_admin`). On a site's own host that is that site's own types
//! only, and the columns are that site's own roles, without `owner` and
//! `system` ([`roles_with_grants`], B660).
//!
//! The save is the tool `field_access_set` (`tools::content_type_ops`, B624a),
//! called through [`web_tool::run`](super::web_tool::run): this file parses the
//! form, shows the rules' problems at their boxes ([`access_problems`], the
//! same check the tool makes) and renders the outcome. It is the worked
//! example of "Adding an admin write" in `docs/design/tools-coverage.md`.
//!
//! The table's boxes are drawn by the template and join the pipeline form
//! through their `form` attribute, as the permission grid's do. Without
//! JavaScript every box submits and the server decides: a ticked "Anyone"
//! makes the operation open whatever roles are ticked.
//!
//! Rules by role inside a group (the item block of `tap_field_access`) are not
//! on this screen; a follow up adds a second table for group roles.

use crate::routes::routing::{Erase as _, get};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::{Form, Router};
use serde::Serialize;
use tower_sessions::Session;
use uuid::Uuid;

use super::admin_content_type::require_type_admin;
use super::admin_form::{self, FieldError};
use super::flash;
use super::helpers::{render_admin_template, render_not_found, render_server_error};
use crate::content::submission::PostedForm;
use crate::form::Form as PipelineForm;
use crate::services::people;
use crate::state::AppState;
use crate::tools::content_type_ops::{
    AccessProblem, AccessRule, AccessRules, FIELD_ACCESS_SET, FieldAccessRule, FieldAccessSetInput,
    OPERATIONS, Operation, RoleGrants, access_problems, limited_fields, roles_with_grants,
    stored_rules,
};

const FORM_ID: &str = "field_access_form";

/// The routes of the tab.
pub fn router() -> Router<AppState> {
    Router::new().route(
        "/admin/structure/types/{type}/access",
        get(show).post(save.erased()),
    )
}

fn anyone_name(field: &str, op: &str) -> String {
    format!("any__{field}__{op}")
}

fn role_name(role: Uuid, field: &str, op: &str) -> String {
    format!("role__{role}__{field}__{op}")
}

/// Whether the form ticks a box of a role that is none of `roles`: one of the
/// network or of another site, or one deleted since the page was opened.
fn names_another_role(posted: &PostedForm, roles: &[RoleGrants]) -> bool {
    posted.0.iter().any(|(name, _)| {
        name.strip_prefix("role__")
            .and_then(|rest| rest.split("__").next())
            .is_some_and(|id| !roles.iter().any(|r| r.id.to_string() == id))
    })
}

/// The element id of the box named `name`: one rule for the box and for the
/// error that points at it.
fn box_id(name: &str) -> String {
    name.replace("__", "-")
}

/// The choices as posted. A ticked "Anyone" wins over the roles.
fn posted_choices(
    posted: &PostedForm,
    fields: &[trovato_sdk::types::FieldDefinition],
    roles: &[RoleGrants],
    stored: &AccessRules,
) -> AccessRules {
    let mut out = AccessRules::new();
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
                AccessRule {
                    anyone,
                    roles: ticked,
                },
            );
        }
    }
    out
}

/// Each problem of the rules as the error at its box.
fn problems(
    fields: &[trovato_sdk::types::FieldDefinition],
    roles: &[RoleGrants],
    found: &[AccessProblem],
) -> Vec<FieldError> {
    let label = |name: &str| {
        fields
            .iter()
            .find(|f| f.field_name == name)
            .map_or_else(|| name.to_string(), |f| f.label.clone())
    };
    found
        .iter()
        .map(|problem| match problem {
            // Open change on a field only some roles see would let a role
            // change what it cannot see.
            AccessProblem::OpenChangeOfLimitedField { field } => FieldError::on(
                &box_id(&anyone_name(field, "edit")),
                crate::i18n::UiMessage::new(
                    "Anyone who can see the item may change {field}, but only some roles can \
                     see it. Limit who may change it, or let anyone see it.",
                )
                .arg("field", label(field))
                .error(),
            ),
            AccessProblem::ChangeWithoutSee { field, role } => {
                let role_label = roles
                    .iter()
                    .find(|r| r.id == *role)
                    .map_or_else(|| role.to_string(), |r| r.name.clone());
                FieldError::on(
                    &box_id(&role_name(*role, field, "edit")),
                    crate::i18n::UiMessage::new(
                        "{role} may change {field} but not see it. Tick see for {role} too, or \
                         untick change.",
                    )
                    .arg("role", role_label)
                    .arg("field", label(field))
                    .error(),
                )
            }
            // A delegated editor may give only the access they hold themselves.
            AccessProblem::NotHeld { field, operation } => FieldError::on(
                &box_id(&anyone_name(field, operation)),
                crate::i18n::UiMessage::new(
                    "You cannot choose who may {verb} {field}, because you do not have that \
                     access yourself.",
                )
                .arg(
                    "verb",
                    if *operation == "view" {
                        "see"
                    } else {
                        "change"
                    }
                    .to_string(),
                )
                .arg("field", label(field))
                .error(),
            ),
        })
        .collect()
}

/// The tool's input for the rules the form posted: every row of the table.
fn tool_input(type_name: &str, choices: &AccessRules) -> FieldAccessSetInput {
    FieldAccessSetInput {
        content_type: type_name.to_string(),
        rules: choices
            .iter()
            .map(|((field, op), choice)| FieldAccessRule {
                field: field.clone(),
                operation: if *op == "view" {
                    Operation::View
                } else {
                    Operation::Edit
                },
                anyone: choice.anyone,
                roles: if choice.anyone {
                    Vec::new()
                } else {
                    let mut roles: Vec<Uuid> = choice.roles.iter().copied().collect();
                    roles.sort();
                    roles
                },
            })
            .collect(),
    }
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

/// What the page shows: the choices in the boxes, the roles as columns, the
/// problems and the status.
struct View<'a> {
    choices: &'a AccessRules,
    roles: &'a [RoleGrants],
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
    context.insert("on_site", &people::site().is_some());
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
    let user = match require_type_admin(&state, &session, Some(&type_name)).await {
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
    let choices = stored_rules(&type_name, &limited_fields(&state, &content_type), &roles);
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
    let user = match require_type_admin(&state, &session, Some(&type_name)).await {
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
    let fields = &limited_fields(&state, &content_type);
    let before = stored_rules(&type_name, fields, &roles);
    let choices = posted_choices(&posted, fields, &roles, &before);
    // The tool makes the same check; asking it here first puts each problem
    // at its box rather than in one message.
    let editor = super::helpers::user_context_for(&state, &user).await;
    let found = access_problems(&type_name, fields, &roles, &choices, &before, &editor);
    let mut errors = problems(fields, &roles, &found);
    // Dropped in silence, such a box would leave its row to fewer people than
    // the form says. The network's screen has always ignored one.
    if people::site().is_some() && names_another_role(&posted, &roles) {
        errors.push(FieldError::form("There is no such role on this site."));
    }
    let refuse = |errors: Vec<FieldError>| {
        let (state, session, user, type_name, choices, roles) =
            (&state, &session, &user, &type_name, &choices, &roles);
        async move {
            render(
                state,
                session,
                user,
                type_name,
                View {
                    choices,
                    roles,
                    errors: &errors,
                    status: StatusCode::UNPROCESSABLE_ENTITY,
                },
            )
            .await
        }
    };
    if !errors.is_empty() {
        return refuse(errors).await;
    }

    let input = match serde_json::to_value(tool_input(&type_name, &choices)) {
        Ok(input) => input,
        Err(e) => {
            tracing::error!(error = %e, "failed to build the field access input");
            return render_server_error("The field access could not be saved.");
        }
    };
    let output = match super::web_tool::run(&state, user.id, FIELD_ACCESS_SET, input).await {
        Ok(output) => output,
        // A rule broken between the check above and the save (a role
        // deleted, a grant changed): the page again, with the tool's words.
        Err(crate::tools::ToolError::InvalidInput { message, .. }) => {
            return refuse(vec![FieldError::form(message)]).await;
        }
        Err(error @ crate::tools::ToolError::Internal) => {
            return super::web_tool::failure(
                &error,
                "The field access could not be saved. Open the page again to see what was saved.",
            );
        }
        Err(error) => {
            return super::web_tool::refusal(&error, "You cannot change the field access.");
        }
    };
    if output.get("reindexed") == Some(&serde_json::Value::Bool(false)) {
        return render_server_error(
            "The limits were saved, but the search index could not be rebuilt. Save again to retry.",
        );
    }
    admin_form::submitted(&state, &user, &form_state, &posted).await;
    flash::set(
        &session,
        flash::Level::Status,
        "The field access was saved.",
    )
    .await;
    Redirect::to(&format!("/admin/structure/types/{type_name}/access")).into_response()
}
