//! Admin routes for user, role, and permission management.

use crate::routes::routing::{Erase as _, get, post};
use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse, Redirect, Response};
use axum::{Form, Router};
use tower_sessions::Session;

use crate::content::submission::PostedForm;
use crate::form::{FormElement, ValidationError};
use crate::models::role::well_known::{ANONYMOUS_ROLE_ID, AUTHENTICATED_ROLE_ID};
use crate::models::{CreateUser, UpdateUser, User};
use crate::services::people::{self, Authority, may_act_on};
use crate::services::permission_grid::{GridPermission, grid_permissions};
use crate::services::site_roles;
use crate::state::AppState;
use crate::tools::{ToolError, role_ops};

use super::admin_form;
use super::admin_list::{ListQuery, PER_PAGE};
use super::helpers::{
    admin_user_context, build_local_tasks, last_administrator_refusal, render_admin_template,
    render_error, render_forbidden, render_not_found, render_server_error, require_permission,
    validate_password, validate_username,
};
use super::web_tool;

/// The add and edit user form.
const USER_FORM_ID: &str = "user_form";
/// The confirmation that deletes a user.
const USER_DELETE_FORM_ID: &str = "user_delete_form";
/// The account cancellation form, with its cancellation methods.
const USER_CANCEL_FORM_ID: &str = "user_cancel_form";
/// The form that clears an account's sign in lock: on the account's page,
/// and once on the list, for the button of every locked row.
const USER_UNLOCK_FORM_ID: &str = "user_unlock_form";
/// The form that takes an account's second factor off.
const USER_FACTOR_FORM_ID: &str = "user_second_factor_reset_form";
/// The form that mails an account of a site a password reset.
const USER_RESET_FORM_ID: &str = "user_password_reset_form";
/// The add and edit role form.
const ROLE_FORM_ID: &str = "role_form";
/// The confirmation that deletes a role.
const ROLE_DELETE_FORM_ID: &str = "role_delete_form";
/// The permission grid. Its checkboxes stay in the grid's table and join the
/// form through their `form` attribute.
const PERMISSIONS_FORM_ID: &str = "permissions_form";

/// What the user form shows: the account's fields as stored, or as posted
/// when the form comes back with errors. `roles` are the ids of the roles
/// ticked.
#[derive(Debug, Default)]
struct UserValues {
    name: String,
    mail: String,
    display_name: String,
    status: bool,
    notify: bool,
    roles: Vec<String>,
}

impl UserValues {
    /// The values a user form posted.
    ///
    /// Role membership comes as `role_{role_id}` keys. These values only show
    /// the form again: its checkboxes are the site's own roles, so a key naming
    /// no role checks nothing, and a save reads membership against the role
    /// list ([`plan_role_membership`]).
    fn posted(posted: &PostedForm) -> Self {
        Self {
            name: posted.get("name").unwrap_or_default().to_string(),
            // Trimmed here, so the duplicate check and the save see the
            // same address.
            mail: posted.get("mail").unwrap_or_default().trim().to_string(),
            display_name: posted
                .get("display_name")
                .unwrap_or_default()
                .trim()
                .to_string(),
            status: posted.contains("status"),
            notify: posted.contains("notify"),
            roles: posted
                .0
                .iter()
                .filter_map(|(key, _)| key.strip_prefix("role_"))
                .filter_map(|id| id.parse::<uuid::Uuid>().ok())
                .map(|id| id.to_string())
                .collect(),
        }
    }
}

/// The posted fields as a map, for the role checkboxes
/// ([`plan_role_membership`]) and the permission grid, which look keys up by
/// name.
fn posted_map(posted: &PostedForm) -> std::collections::HashMap<String, String> {
    posted.0.iter().cloned().collect()
}

/// One role in the listing.
///
/// Not the `Role` row: the counts are what the screen is for, and a template that
/// has to ask for them one at a time is a template doing queries.
#[derive(Debug, serde::Serialize)]
struct RoleRow {
    id: uuid::Uuid,
    /// The machine name: fixed, what everything refers to the role by.
    machine_name: String,
    /// The label: what a person reads, and the one thing the edit form changes.
    name: String,
    /// How many users hold the role. Deleting it removes these assignments.
    members: i64,
    /// How many permissions it grants.
    permissions: usize,
    /// Whether the role gives every permission.
    is_admin: bool,
    /// Whether whoever holds it must have a second factor.
    requires_second_factor: bool,
    /// Whether this is one of the two roles the kernel depends on by id, or
    /// on a site's own host one of the roles every site has.
    built_in: bool,
    /// Whether the person looking may change its label.
    can_edit: bool,
    /// Whether they may delete it.
    can_delete: bool,
    /// On a site's own host, why they may not (see `admin/roles.html`).
    kept: Option<&'static str>,
    /// Where its permissions are shown.
    permissions_url: String,
}

/// The permission grid's page.
const PERMISSIONS_PATH: &str = "/admin/people/permissions";

/// The page that shows what the role `id` may do: the grid of every role, or
/// on a site's own host the page of that one role.
fn permissions_url(id: uuid::Uuid) -> String {
    if people::site().is_some() {
        format!("{PERMISSIONS_PATH}?role={id}")
    } else {
        PERMISSIONS_PATH.to_string()
    }
}

// =============================================================================
// User Management
// =============================================================================

/// Session key for the warning the user list shows after an administrator
/// creates an account an access rule blocks.
const ACCESS_RULE_WARNING_KEY: &str = "admin_user_access_rule_warning";
/// Session key for what the list or an account's page says was just done.
const PEOPLE_NOTICE_KEY: &str = "admin_people_notice";

/// The people listing's sortable columns: key and SQL.
const USER_SORTS: &[(&str, &str)] = &[
    ("name", super::admin_list::natural!("lower(name)")),
    ("email", super::admin_list::natural!("lower(mail)")),
    ("status", "status"),
];

/// List users, a page at a time, filtered by name or email address.
///
/// GET /admin/people
async fn list_users(
    State(state): State<AppState>,
    session: Session,
    axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Response {
    let user = match require_permission(&state, &session, people::permission_here()).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };

    let query = ListQuery::from_params(&params);
    let sort = query.sort(USER_SORTS, ("name", false));
    let like = query.like();
    // The role and status filters, as Drupal's people list has them. The
    // anonymous and authenticated roles are everyone's, so they filter
    // nothing and are not offered.
    // On a site's own host they are the site's own roles.
    let roles: Vec<crate::models::Role> = state
        .roles()
        .offered()
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|r| r.id != ANONYMOUS_ROLE_ID && r.id != AUTHENTICATED_ROLE_ID)
        .collect();
    let role_filter = params
        .get("role")
        .and_then(|r| uuid::Uuid::parse_str(r).ok())
        .filter(|r| roles.iter().any(|role| role.id == *r));
    let status_filter = params
        .get("status")
        .and_then(|s| s.parse::<i16>().ok())
        .filter(|s| *s == 0 || *s == 1);

    let (users, total) = match state
        .users()
        .admin_page(
            like.as_deref(),
            role_filter,
            status_filter,
            &sort.order_by(),
            PER_PAGE,
            query.offset(),
        )
        .await
    {
        Ok(page) => page,
        Err(e) => {
            tracing::error!(error = %e, "failed to list users");
            return render_server_error("Failed to load users.");
        }
    };
    // Each listed account's roles, in one query, for the Roles column.
    let ids: Vec<uuid::Uuid> = users.iter().map(|u| u.id).collect();
    let mut user_roles: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();
    // The anonymous and authenticated roles are everyone's and not shown:
    // only the labels of `roles`, which leaves those two out by id, are kept
    // (a label names one role), so renaming either still hides it.
    let shown: std::collections::HashSet<&str> = roles.iter().map(|r| r.name.as_str()).collect();
    if !ids.is_empty() {
        for (id, name) in state
            .roles()
            .labels_for(&ids, &roles)
            .await
            .unwrap_or_default()
        {
            if shown.contains(name.as_str()) {
                user_roles.entry(id.to_string()).or_default().push(name);
            }
        }
    }

    let list = query.view(total, users.len(), Some(&sort));
    let role_options: Vec<(String, String)> = roles
        .iter()
        .map(|r| (r.id.to_string(), r.name.clone()))
        .collect();
    let status_options = vec![
        ("1".to_string(), "Active".to_string()),
        ("0".to_string(), "Blocked".to_string()),
    ];
    let forms = match super::admin_list::render_forms(
        &state,
        &session,
        &user,
        &list,
        "/admin/people",
        "Filter users",
        "Name or email contains",
        vec![
            (
                "role",
                FormElement::select(role_options)
                    .data_options()
                    .title("Role")
                    .placeholder("- Any -")
                    .default_value(role_filter.map(|r| r.to_string()).unwrap_or_default()),
            ),
            (
                "status",
                FormElement::select(status_options)
                    .title("Status")
                    .placeholder("- Any -")
                    .default_value(status_filter.map(|s| s.to_string()).unwrap_or_default()),
            ),
        ],
    )
    .await
    {
        Ok(forms) => forms,
        Err(response) => return response,
    };
    let warning: Option<String> = session.remove(ACCESS_RULE_WARNING_KEY).await.ok().flatten();
    let notice: Option<String> = session.remove(PEOPLE_NOTICE_KEY).await.ok().flatten();
    let locked_until = locked_until(&state, &users).await;

    let mut context = tera::Context::new();
    if !locked_until.is_empty() {
        // One form for every locked row's button, which names its account by
        // `formaction`.
        let form = crate::form::Form::new(USER_UNLOCK_FORM_ID).action("/admin/people");
        match admin_form::render(&state, &session, &user, form, &[]).await {
            Ok(html) => context.insert("unlock_form", &html),
            Err(response) => return response,
        }
    }
    context.insert("locked_until", &locked_until);
    context.insert("notice", &notice);
    context.insert("warning", &warning);
    context.insert("users", &users);
    // Each row's state, as every listing shows one (`ListState`).
    let states: std::collections::HashMap<String, super::admin_list::StateView> = users
        .iter()
        .map(|u| {
            (
                u.id.to_string(),
                super::admin_list::ListState::of_account(u.status).view(),
            )
        })
        .collect();
    context.insert("states", &states);
    context.insert("user_roles", &user_roles);
    context.insert("list", &list);
    forms.insert_into(&mut context);
    context.insert("path", "/admin/people");

    render_admin_template(
        &state,
        &crate::routes::helpers::get_user_context(&session, &state).await,
        "admin/users.html",
        context,
    )
    .await
}

/// When the sign in lock of each locked account among `users` ends, a Unix
/// time by account id. Redis holds the locks: when it cannot be read the
/// page is shown without them.
async fn locked_until(state: &AppState, users: &[User]) -> std::collections::HashMap<String, i64> {
    let now = chrono::Utc::now().timestamp();
    match state.lockout().account_locks(users).await {
        Ok(locks) => locks
            .into_iter()
            .map(|(id, seconds)| {
                let seconds = i64::try_from(seconds).unwrap_or(i64::MAX);
                (id.to_string(), now.saturating_add(seconds))
            })
            .collect(),
        Err(e) => {
            tracing::warn!(error = %e, "failed to read the sign in locks");
            std::collections::HashMap::new()
        }
    }
}

/// A Cancel link back to `href`, styled as the secondary button beside a
/// form's own, in `user`'s admin language.
async fn cancel_link(state: &AppState, user: &User, href: &str, label: &str) -> String {
    let viewer = super::helpers::user_context_for(state, user).await;
    let text = super::admin_nav::AdminText::for_page(state, &viewer, href).await;
    format!(
        r#"<a href="{}" class="button button--secondary">{}</a>"#,
        tera::escape_html(href),
        text.html(label, &[])
    )
}

/// The add and edit user form, showing `values`. `editing` is the account
/// being edited, `None` on the add form; `roles` are every role, each a
/// checkbox. `links` are the translated links the form carries: the Cancel
/// link beside the button, the link to the permissions above the roles, and
/// on the edit form the link to the cancellation page under the button.
fn user_form(
    editing: Option<uuid::Uuid>,
    values: &UserValues,
    roles: &[crate::models::Role],
    links: UserFormLinks,
    min_length: &str,
) -> crate::form::Form {
    let action = match editing {
        Some(id) => format!("/admin/people/{id}/edit"),
        None => "/admin/people/add".to_string(),
    };
    let mut password = FormElement::password()
        .title("Password")
        .description(if editing.is_some() {
            format!("Leave blank to keep the current password. Minimum {min_length} characters.")
        } else {
            format!("Minimum {min_length} characters.")
        })
        .attribute("autocomplete", "new-password")
        .attribute("minlength", min_length)
        .weight(3);
    if editing.is_none() {
        password = password.required();
    }
    let mut status = FormElement::fieldset()
        .title("Status and permissions")
        .weight(4)
        .child(
            "status",
            FormElement::checkbox()
                .title("Active")
                .description("Blocked users cannot log in.")
                .default_value(values.status)
                .weight(0),
        );
    if editing.is_none() {
        status = status.child(
            "notify",
            FormElement::checkbox()
                .title("Notify user of new account")
                .description(
                    "Mails the new user a welcome message with a one-time link to sign in and \
                     choose their own password.",
                )
                .default_value(values.notify)
                .weight(2),
        );
    }
    let mut form = crate::form::Form::new(USER_FORM_ID)
        .action(action)
        .element(
            "name",
            FormElement::textfield()
                .title("Username")
                .description("The unique username for this account.")
                .default_value(values.name.clone())
                .required()
                .attribute("autocomplete", "username")
                .attribute("spellcheck", "false")
                .attribute("autocapitalize", "none")
                .weight(0),
        )
        .element(
            "display_name",
            FormElement::textfield()
                .title("Display name")
                .description(
                    "Shown to readers in place of the username (item bylines, comments, \
                     feeds). Leave blank to show the username.",
                )
                .default_value(values.display_name.clone())
                .attribute("maxlength", "255")
                .weight(1),
        )
        .element(
            "mail",
            FormElement::input("email")
                .title("Email")
                .description("Without an address this account cannot reset its password by email.")
                .default_value(values.mail.clone())
                .attribute("autocomplete", "email")
                .attribute("spellcheck", "false")
                .weight(2),
        )
        .element("password", password)
        .element("status_and_permissions", status);
    // Role membership. The checkbox key carries the role id; the server
    // iterates its own role list and reads each key back, so an unknown key
    // names nothing.
    if !roles.is_empty() {
        let mut fieldset = FormElement::fieldset()
            .title("Roles")
            .description("A role grants its permissions to every user who holds it.")
            .weight(5);
        fieldset = fieldset.child(
            "see_permissions",
            FormElement::markup(links.see_permissions).weight(0),
        );
        for (weight, role) in (1..).zip(roles) {
            let id = role.id.to_string();
            fieldset = fieldset.child(
                format!("role_{id}"),
                FormElement::checkbox()
                    .title(role.name.clone())
                    .default_value(values.roles.contains(&id))
                    .weight(weight),
            );
        }
        form = form.element("roles", fieldset);
    }
    form = form.element(
        "op",
        FormElement::submit(if editing.is_some() {
            "Save changes"
        } else {
            "Create user"
        })
        .suffix(links.cancel)
        .weight(10),
    );
    if editing.is_some() {
        form = form.element(
            "cancel_account",
            FormElement::markup(links.cancel_account).weight(11),
        );
    }
    form
}

/// The links the user form carries, already translated: see [`user_form`].
struct UserFormLinks {
    cancel: String,
    see_permissions: String,
    cancel_account: String,
}

/// The add or edit user page (`editing` the account edited), its form showing
/// `values` and `errors`.
async fn render_user_form(
    state: &AppState,
    session: &Session,
    actor: &User,
    editing: Option<uuid::Uuid>,
    values: &UserValues,
    errors: &[ValidationError],
) -> Response {
    let roles = state.roles().offered().await.unwrap_or_default();
    let viewer = super::helpers::user_context_for(state, actor).await;
    let path = match editing {
        Some(id) => format!("/admin/people/{id}/edit"),
        None => "/admin/people/add".to_string(),
    };
    let text = super::admin_nav::AdminText::for_page(state, &viewer, &path).await;
    let links = UserFormLinks {
        cancel: cancel_link(state, actor, "/admin/people", "Cancel").await,
        see_permissions: format!(
            r#"<p><a href="{PERMISSIONS_PATH}">{}</a></p>"#,
            text.html("See the permissions", &[])
        ),
        cancel_account: match editing {
            Some(id) => format!(
                r#"<p class="user-form__cancel-account"><a href="/admin/people/{id}/cancel">{}</a></p>"#,
                text.html("Cancel account", &[])
            ),
            None => String::new(),
        },
    };
    let min_length = super::helpers::password_minlength(state).await;
    let form = user_form(editing, values, &roles, links, &min_length);
    let form_html = match admin_form::render(state, session, actor, form, errors).await {
        Ok(html) => html,
        Err(response) => return response,
    };

    let mut context = tera::Context::new();
    context.insert("form", &form_html);
    context.insert("editing", &editing.is_some());
    context.insert("user_name", &values.name);
    context.insert("path", &path);
    if let Some(id) = editing {
        if let Err(response) =
            add_sign_in_card(state, session, &viewer, &text, actor, id, &mut context).await
        {
            return response;
        }
        // Local task tabs for user edit pages (hardcoded + plugin-registered)
        context.insert(
            "local_tasks",
            &build_local_tasks(
                state,
                "/admin/people/:id",
                &path,
                Some(&id.to_string()),
                vec![serde_json::json!({"title": "Edit", "path": &path, "active": true})],
            ),
        );
    }
    render_admin_template(state, &viewer, "admin/user-form.html", context).await
}

/// Put the "Sign in" card of the account `id` in `context`: until when its
/// sign in is locked, with the form that unlocks it, on a site's own host the
/// form that mails it a password reset, and for an account with a second
/// factor or passkeys the form that takes them off.
async fn add_sign_in_card(
    state: &AppState,
    session: &Session,
    viewer: &crate::tap::UserContext,
    text: &super::admin_nav::AdminText,
    actor: &User,
    id: uuid::Uuid,
    context: &mut tera::Context,
) -> Result<(), Response> {
    let notice: Option<String> = session.remove(PEOPLE_NOTICE_KEY).await.ok().flatten();
    context.insert("notice", &notice);
    let Some(account) = state
        .users()
        .find_by_id(id)
        .await
        .ok()
        .flatten()
        .filter(|account| !account.is_service())
    else {
        return Ok(());
    };
    if let Some(until) = locked_until(state, std::slice::from_ref(&account))
        .await
        .get(&id.to_string())
    {
        let form = crate::form::Form::new(USER_UNLOCK_FORM_ID)
            .action(format!("/admin/people/{id}/unlock"))
            .element(
                "op",
                FormElement::submit("Unlock")
                    .attribute("class", "button--primary")
                    .weight(10),
            );
        let html = admin_form::render_in(state, session, viewer, text, form, &[]).await?;
        context.insert("unlock_form", &html);
        context.insert("locked_until", until);
    }
    if people::site().is_some() && account.mail_address().is_some() {
        let form = crate::form::Form::new(USER_RESET_FORM_ID)
            .action(format!("/admin/people/{id}/password-reset"))
            .element(
                "op",
                FormElement::submit("Send password reset")
                    .attribute("class", "button--secondary")
                    .weight(10),
            );
        let html = admin_form::render_in(state, session, viewer, text, form, &[]).await?;
        context.insert("reset_form", &html);
    }
    // One's own is turned off at `/user/two-factor`, with a code.
    if actor.id != id {
        add_factor_reset(state, session, viewer, text, id, context).await?;
    }
    Ok(())
}

/// Put the form that takes the second factor off the account `id` in
/// `context`, when there is something to take.
async fn add_factor_reset(
    state: &AppState,
    session: &Session,
    viewer: &crate::tap::UserContext,
    text: &super::admin_nav::AdminText,
    id: uuid::Uuid,
    context: &mut tera::Context,
) -> Result<(), Response> {
    let failed = |e: anyhow::Error| {
        tracing::error!(error = %e, user_id = %id, "failed to read an account's second factor");
        render_server_error("Could not read how this account signs in.")
    };
    let factor = crate::services::second_factor::is_on(state.db(), id)
        .await
        .map_err(failed)?;
    let passkeys =
        crate::models::webauthn_credential::WebauthnCredential::count_for_user(state.db(), id)
            .await
            .map_err(failed)?;
    if !factor && passkeys == 0 {
        return Ok(());
    }
    let mut form = crate::form::Form::new(USER_FACTOR_FORM_ID)
        .action(format!("/admin/people/{id}/second-factor/reset"));
    if !factor {
        // Only passkeys: removing them is all there is to ask.
        form = form.element("remove_passkeys", FormElement::hidden().default_value("1"));
    } else if passkeys > 0 {
        form = form.element(
            "remove_passkeys",
            FormElement::checkbox()
                .title("Remove their passkeys too")
                .description(
                    "For a lost or stolen device. Without a password or another way in, they \
                     need a password reset before they can sign in again.",
                )
                .default_value(false)
                .weight(0),
        );
    }
    let form = form.element(
        "op",
        FormElement::submit(if factor {
            "Reset second factor"
        } else {
            "Remove passkeys"
        })
        .attribute("class", "button--danger")
        .weight(10),
    );
    let html = admin_form::render_in(state, session, viewer, text, form, &[]).await?;
    context.insert("factor_form", &html);
    context.insert("has_factor", &factor);
    context.insert("passkey_count", &passkeys);
    Ok(())
}

/// Show add user form.
///
/// GET /admin/people/add
async fn add_user_form(State(state): State<AppState>, session: Session) -> Response {
    let user = match require_permission(&state, &session, people::permission_here()).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    render_user_form(&state, &session, &user, None, &UserValues::default(), &[]).await
}

/// `source` with `args` filled in, in `admin`'s admin language (the site's
/// default without one, for `trovato user create`): a message built in Rust
/// that carries a value is translated before the value goes in, since the
/// form templates look a message up by its words and a filled in one matches
/// nothing in a catalog. The language is looked up only when such a message
/// is needed.
async fn words(
    state: &AppState,
    admin: Option<&crate::models::User>,
    source: &str,
    args: &[(&str, &str)],
) -> String {
    let lang = match admin {
        Some(user) => {
            let prefs = super::admin_nav::Preferences::load(state.db(), user.id).await;
            super::admin_nav::admin_language(state, &prefs)
        }
        None => state.default_language(),
    };
    args.iter()
        .fold(crate::i18n::UiMessage::new(source), |m, (k, v)| {
            m.arg(k, *v)
        })
        .text(state.locale().map(|l| &**l), &lang)
}

/// Everything wrong with a new account, in the words the "Add user" form uses:
/// empty when it may be created.
///
/// The one set of rules for an account an administrator creates, on this form
/// and with `trovato user create`. A name is required; an email address is
/// not (an account with none logs in by name, and anything that would mail it
/// simply does not), but when one is given it may not belong to another
/// account (compared case-insensitively). `display_name` is checked by
/// [`super::helpers::validate_display_name`] but never compared against other
/// accounts: it names nobody. A `password` of `None` is an account created
/// with no password at all (`--no-password`); `Some` is checked by
/// [`validate_password`]. Messages that name a value are in `admin`'s admin
/// language.
pub async fn new_account_problems(
    state: &AppState,
    admin: Option<&crate::models::User>,
    name: &str,
    mail: &str,
    display_name: &str,
    password: Option<&str>,
) -> Vec<ValidationError> {
    // The address is saved trimmed, so it is checked trimmed.
    let mail = mail.trim();
    let mut errors = Vec::new();

    if name.trim().is_empty() {
        errors.push(ValidationError::field("name", "Username is required."));
    } else if let Err(msg) = validate_username(name.trim()) {
        errors.push(ValidationError::field("name", msg));
    }

    if let Err(msg) = super::helpers::validate_display_name(display_name.trim()) {
        errors.push(ValidationError::field("display_name", msg));
    }

    if let Some(password) = password
        && let Err(msg) = validate_password(state, password).await
    {
        errors.push(ValidationError::field("password", msg));
    }

    // Check if username already exists. An empty value is already refused
    // above, and would otherwise match the anonymous account's empty mail.
    if !name.trim().is_empty()
        && let Ok(Some(_)) = state.users().find_by_name(name).await
    {
        errors.push(ValidationError::field(
            "name",
            words(
                state,
                admin,
                "Username '{name}' is already taken.",
                &[("name", name)],
            )
            .await,
        ));
    }

    // Check if email already exists
    if !mail.is_empty()
        && let Ok(Some(_)) = state.users().find_by_mail(mail).await
    {
        errors.push(ValidationError::field(
            "mail",
            words(
                state,
                admin,
                "Email '{mail}' is already in use.",
                &[("mail", mail)],
            )
            .await,
        ));
    }

    errors
}

/// What to tell the administrator who just created the account `name` when an
/// access rule (B108) blocks its name or address, or `None`.
///
/// Access rules warn here rather than refuse: an administrator may knowingly
/// create an account the public registration form would turn away.
pub async fn access_rule_warning(state: &AppState, name: &str, mail: &str) -> Option<String> {
    let blocked = crate::services::access_rule::blocked_types(
        state.db(),
        Some(name.trim()),
        Some(mail.trim()).filter(|m| !m.is_empty()),
        None,
    )
    .await;
    if blocked.is_empty() {
        return None;
    }
    let types: Vec<&str> = blocked
        .iter()
        .map(|t| match t {
            crate::services::access_rule::RuleType::Username => "username",
            crate::services::access_rule::RuleType::Email => "email address",
            crate::services::access_rule::RuleType::Host => "address",
        })
        .collect();
    Some(format!(
        "User {} was created, but an access rule blocks its {}: it could not have registered itself, and cannot sign in until the rule is changed.",
        name.trim(),
        types.join(" and "),
    ))
}

/// Handle add user form submission.
///
/// POST /admin/people/add
async fn add_user_submit(
    State(state): State<AppState>,
    session: Session,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let current_user = match require_permission(&state, &session, people::permission_here()).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };

    let values = UserValues::posted(&posted);
    let submitted_roles = posted_map(&posted);
    let password = posted.get("password").unwrap_or_default().to_string();
    let errors = new_account_problems(
        &state,
        Some(&current_user),
        &values.name,
        &values.mail,
        &values.display_name,
        Some(password.as_str()),
    )
    .await;
    let form_state = match admin_form::check(
        &state,
        &session,
        &current_user,
        &posted,
        USER_FORM_ID,
        errors,
    )
    .await
    {
        Ok(form_state) => form_state,
        Err(Ok(errors)) => {
            return render_user_form(&state, &session, &current_user, None, &values, &errors).await;
        }
        Err(Err(response)) => return response,
    };

    // Create the user
    let input = CreateUser {
        name: values.name.clone(),
        password: password.clone(),
        // Trimmed: a whitespace-only address is "no address" exactly as an
        // empty one is, everywhere else that reads `mail` (`User::mail_address`,
        // `User::find_by_mail`), and the stored value must agree or it would
        // collide on the unique index no other blank account does.
        mail: values.mail.trim().to_string(),
        display_name: values.display_name.clone(),
    };

    let user_ctx = admin_user_context(&state, &current_user).await;
    // The account, its roles and every event recording them commit together:
    // when any part cannot be written, no account is created.
    let created = async {
        // Hashed before BEGIN: Argon2 takes a while, and a pooled connection
        // must not sit idle in a transaction meanwhile.
        let pass = crate::models::user::stored_password(&input.password)?;
        let plan = plan_role_membership(
            &state,
            &current_user,
            uuid::Uuid::nil(),
            true,
            &submitted_roles,
        )
        .await?;
        let mut tx = state.db().begin().await?;
        let user = state
            .users()
            .create_in(&mut tx, input, &pass, 1, &user_ctx, "admin")
            .await?;
        let changed = apply_role_membership_in(&state, &mut tx, user.id, &plan).await?;
        tx.commit().await?;
        anyhow::Ok((user, changed))
    }
    .await;
    match created {
        Ok((user, changed)) => {
            state.users().created_with_status(&user, 1, &user_ctx).await;
            membership_committed(&state, user.id, &changed).await;
            members_changed(&state);
            admin_form::submitted(&state, &current_user, &form_state, &posted).await;
            tracing::info!(name = %values.name, "user created");
            if values.notify && !state.account_mail_unavailable() {
                // After the answer, as every kernel mail is: the request does
                // not wait on the mail server.
                // In the site's front end theme, as before: a spawned task
                // does not inherit the request's render scope.
                tokio::spawn(crate::tenant_scope::within(
                    crate::tenant_scope::current(),
                    crate::theme::in_render_scope(
                        crate::theme::current_site_scope(),
                        send_welcome_mail(state.clone(), user.clone()),
                    ),
                ));
            }
            if let Some(message) = access_rule_warning(&state, &values.name, &values.mail).await {
                let _ = session.insert(ACCESS_RULE_WARNING_KEY, message).await;
            }
            Redirect::to("/admin/people").into_response()
        }
        Err(e) => {
            tracing::error!(error = %e, "failed to create user");
            render_server_error("Failed to create user.")
        }
    }
}

/// Mail `user` the welcome an administrator's "Notify user of new account"
/// asks for: who made the account, and a one-time link to sign in and set a
/// password (a password reset token, which is what that link is).
///
/// Queued, the link made when it is sent. Without a mail transport the link
/// is only logged at debug level, as the password reset's is.
async fn send_welcome_mail(state: AppState, user: User) {
    let Some(address) = user.mail_address() else {
        // Nothing on file to notify: the account was created with no address,
        // so no sign in link is made for it either.
        return;
    };
    let Some(email_service) = state.email() else {
        // No mail transport: make the link and log it, as the password reset
        // does, so a site without SMTP can still hand it over.
        match crate::models::PasswordResetToken::create(state.db(), user.id).await {
            Ok((_, token)) => tracing::debug!(
                user_id = %user.id,
                reset_url = format!("/user/password-reset/{token}"),
                "welcome mail not sent: no mail transport is configured"
            ),
            Err(e) => tracing::error!(
                error = %e,
                user_id = %user.id,
                "welcome mail: failed to create the sign in link"
            ),
        }
        return;
    };
    let site_name = crate::models::SiteConfig::site_name_here(state.db())
        .await
        .unwrap_or_default();
    let subject = format!("An administrator created an account for you at {site_name}");
    let action_url = format!(
        "{}/user/password-reset/{}",
        state.mail_base_url(),
        crate::services::email::SECRET_MARKER
    );
    let mut context = tera::Context::new();
    context.insert("site_name", &site_name);
    context.insert("username", &user.name);
    context.insert("action_url", &action_url);
    context.insert("subject", &subject);
    let (html, text) = match crate::services::email_templates::render(
        state.theme().tera(),
        "admin_created_account",
        &context,
    ) {
        Ok(parts) => parts,
        Err(e) => {
            tracing::error!(error = %e, "failed to render the welcome email");
            return;
        }
    };
    // The link is made when the mail is sent, as the password reset's is.
    let message =
        crate::services::email::NewMail::account("admin_created_account", address, &subject, &text)
            .html(html)
            .secret(crate::services::email::MailSecret::PasswordReset { user_id: user.id })
            .dedupe(format!("admin-created-account:{}", user.id));
    match email_service.queue_now(message).await {
        Ok(_) => tracing::info!(user_id = %user.id, "welcome mail queued"),
        Err(e) => {
            tracing::error!(error = %e, user_id = %user.id, "failed to queue the welcome mail");
        }
    }
}

/// Show edit user form.
///
/// GET /admin/people/{id}/edit
async fn edit_user_form(
    State(state): State<AppState>,
    session: Session,
    Path(user_id): Path<uuid::Uuid>,
) -> Response {
    let current_user = match require_permission(&state, &session, people::permission_here()).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };

    let Some(target_user) = state.users().find_by_id(user_id).await.ok().flatten() else {
        return render_not_found();
    };

    // Not shown a form they could not submit.
    if !may_act_on(&state, &current_user, &target_user).await {
        return render_forbidden("You may not edit an account holding permissions you do not.");
    }

    let held: Vec<String> = state
        .roles()
        .held(user_id)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|id| id.to_string())
        .collect();
    let values = UserValues {
        name: target_user.name.clone(),
        mail: target_user.mail.clone(),
        display_name: target_user.display_name.clone(),
        status: target_user.status == 1,
        notify: false,
        roles: held,
    };
    render_user_form(&state, &session, &current_user, Some(user_id), &values, &[]).await
}

/// Handle edit user form submission.
///
/// POST /admin/people/{id}/edit
async fn edit_user_submit(
    State(state): State<AppState>,
    session: Session,
    Path(user_id): Path<uuid::Uuid>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let current_user = match require_permission(&state, &session, people::permission_here()).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };

    let values = UserValues::posted(&posted);
    let submitted_roles = posted_map(&posted);
    let password = posted.get("password").unwrap_or_default().to_string();
    let existing_user = state.users().find_by_id(user_id).await.ok().flatten();

    // Validate
    let mut errors = Vec::new();
    if let Some(existing_user) = &existing_user {
        if values.name.trim().is_empty() {
            errors.push(ValidationError::field("name", "Username is required."));
        } else if let Err(msg) = validate_username(values.name.trim()) {
            errors.push(ValidationError::field("name", msg));
        }

        // Check if new username is taken by someone else
        if values.name != existing_user.name
            && let Ok(Some(_)) = state.users().find_by_name(&values.name).await
        {
            errors.push(ValidationError::field(
                "name",
                words(
                    &state,
                    Some(&current_user),
                    "Username '{name}' is already taken.",
                    &[("name", &values.name)],
                )
                .await,
            ));
        }

        // Check if new email is taken by someone else
        if values.mail != existing_user.mail
            && let Ok(Some(_)) = state.users().find_by_mail(&values.mail).await
        {
            errors.push(ValidationError::field(
                "mail",
                words(
                    &state,
                    Some(&current_user),
                    "Email '{mail}' is already in use.",
                    &[("mail", &values.mail)],
                )
                .await,
            ));
        }

        // Validate password if provided
        if !password.is_empty()
            && let Err(msg) = validate_password(&state, &password).await
        {
            errors.push(ValidationError::field("password", msg));
        }

        if let Err(msg) = super::helpers::validate_display_name(&values.display_name) {
            errors.push(ValidationError::field("display_name", msg));
        }
    }

    // The token is checked first, as it always was; the problems with the
    // values are shown only once the refusals below have had their say.
    let checked = admin_form::check(
        &state,
        &session,
        &current_user,
        &posted,
        USER_FORM_ID,
        errors,
    )
    .await;
    if let Err(Err(response)) = checked {
        return response;
    }

    let Some(existing_user) = existing_user else {
        return render_not_found();
    };

    // Before anything is validated or written: nothing about an account the
    // actor may not act on changes, roles and password included.
    if !may_act_on(&state, &current_user, &existing_user).await {
        tracing::warn!(
            actor = %current_user.id,
            target = %user_id,
            "refused an account edit beyond the actor's own permissions"
        );
        return render_forbidden("You may not edit an account holding permissions you do not.");
    }

    // A service account (`system`, `deleted user`) is not edited into a person:
    // the model refuses to unblock it, give it a password or take its role, and
    // the form says so before it tries.
    if existing_user.is_service() {
        return render_error(
            "A service account cannot be unblocked, given a password, or have its roles changed.",
        );
    }

    let status_after: i16 = if values.status { 1 } else { 0 };

    let form_state = match checked {
        Ok(form_state) => form_state,
        Err(Ok(errors)) => {
            return render_user_form(
                &state,
                &session,
                &current_user,
                Some(user_id),
                &values,
                &errors,
            )
            .await;
        }
        Err(Err(response)) => return response,
    };

    // Update the user
    let input = UpdateUser {
        name: Some(values.name.clone()),
        // Trimmed: see the create path's own comment on this.
        mail: Some(values.mail.trim().to_string()),
        status: Some(status_after),
        timezone: None,
        language: None,
        data: None,
        display_name: Some(values.display_name.clone()),
        data_retention_days: None,
    };

    let user_ctx = admin_user_context(&state, &current_user).await;
    let admin_user_id = current_user.id;
    let blocking = existing_user.is_active() && status_after == 0;
    let new_password = Some(password.as_str()).filter(|p| !p.is_empty());

    // Everything the form changes, and every event recording it, commits in
    // one transaction: the account's fields, its roles, its password and, for
    // a block, the deletion of its API tokens. When any part cannot be
    // written, nothing changes and the request reports the failure.
    let saved = async {
        // Hashed before BEGIN: Argon2 takes a while, and a pooled connection
        // must not sit idle in a transaction meanwhile.
        let hashed = new_password
            .map(crate::models::user::hash_password)
            .transpose()?;
        // Setting the password the account already has keeps its age.
        let same_password = match new_password {
            Some(password) => {
                crate::models::User::has_password(state.db(), user_id, password).await?
            }
            None => false,
        };
        let plan =
            plan_role_membership(&state, &current_user, user_id, false, &submitted_roles).await?;
        let mut tx = state.db().begin().await?;
        // Taken before the account's row, as a deletion takes it, so the two
        // wait for each other. What this saves is refused by the guards of
        // the statements that block and demote.
        crate::services::site_roles::OwnerGuard::begin(&mut tx).await?;
        let Some(updated) = state
            .users()
            .update_in(&mut tx, user_id, input, &user_ctx)
            .await?
        else {
            return anyhow::Ok(None);
        };
        let changed = apply_role_membership_in(&state, &mut tx, user_id, &plan).await?;
        let password_set = match hashed {
            Some(hashed) => {
                state
                    .users()
                    .update_password_in(
                        &mut tx,
                        user_id,
                        &hashed,
                        same_password,
                        &user_ctx,
                        "admin",
                    )
                    .await?
            }
            None => false,
        };
        // Blocked: nothing the account held may keep working, its API tokens
        // included.
        let tokens = if blocking {
            Some(
                crate::services::api_token::revoke_all_for_user_in(
                    &state,
                    &mut tx,
                    user_id,
                    Some(admin_user_id),
                    "account_blocked",
                )
                .await?,
            )
        } else {
            None
        };
        tx.commit().await?;
        anyhow::Ok(Some((updated, changed, password_set, tokens)))
    }
    .await;

    let (updated, changed, password_set, tokens) = match saved {
        Ok(Some(saved)) => saved,
        Ok(None) => return render_not_found(),
        Err(e) => {
            if let Some(refusal) = last_administrator_refusal(&e) {
                return refusal;
            }
            tracing::error!(error = %e, user_id = %user_id, "failed to update user");
            return render_server_error("Failed to update user.");
        }
    };

    // Committed: now what cannot roll back.
    state.users().updated(&updated, &user_ctx).await;
    membership_committed(&state, user_id, &changed).await;
    if !changed.is_empty() {
        members_changed(&state);
    }
    admin_form::submitted(&state, &current_user, &form_state, &posted).await;
    if password_set {
        state
            .users()
            .password_updated(user_id, &user_ctx, "admin")
            .await;
    }
    if let Some(n) = tokens {
        tracing::info!(
            user_id = %user_id,
            admin = %admin_user_id,
            tokens = n,
            "blocked account's API tokens deleted"
        );
    }

    let own_device = session
        .get::<uuid::Uuid>(crate::services::session_registry::SESSION_DEVICE_ID)
        .await
        .ok()
        .flatten();
    if blocking {
        // Blocked: every session ends.
        crate::services::session_registry::end_user_sessions(
            &state,
            user_id,
            None,
            Some(admin_user_id),
            "account_blocked",
        )
        .await;
    } else if password_set {
        // A password set by an administrator ends the account's
        // sessions. When the administrator set their own, the device
        // they did it from is kept, as a self-service change keeps it.
        let keep = if user_id == admin_user_id {
            own_device
        } else {
            None
        };
        crate::services::session_registry::end_user_sessions(
            &state,
            user_id,
            keep,
            Some(admin_user_id),
            "password_set_by_admin",
        )
        .await;
    }

    // An administrator who changed their own account rotates their
    // session id, so a copy of the pre-change cookie stops working.
    if user_id == admin_user_id
        && let Err(e) = session.cycle_id().await
    {
        tracing::warn!(error = %e, "failed to rotate session after self-privilege change");
    }

    tracing::info!(user_id = %user_id, "user updated");
    Redirect::to("/admin/people").into_response()
}

/// The account `user_id` the actor may delete, or the refusal: the anonymous
/// account, the actor's own, and one holding permissions the actor does not
/// are never deleted here.
async fn deletable_user(
    state: &AppState,
    actor: &User,
    user_id: uuid::Uuid,
) -> Result<User, Response> {
    // Prevent deleting yourself
    if user_id == actor.id {
        return Err(render_error("Cannot delete your own account."));
    }

    let target_user = found_target(state.users().find_by_id(user_id).await, user_id)?;

    // A service account (`system`, `deleted user`) is not deleted by hand: the
    // kernel needs it to own background work and kept content.
    if target_user.is_service() {
        return Err(render_error("Cannot delete a service account."));
    }

    if !may_act_on(state, actor, &target_user).await {
        tracing::warn!(
            actor = %actor.id,
            target = %user_id,
            "refused an account deletion beyond the actor's own permissions"
        );
        return Err(render_forbidden(
            "You may not delete an account holding permissions you do not.",
        ));
    }
    Ok(target_user)
}

/// The account `user_id` a delete or cancel page acts on, from its lookup:
/// 404 when there is no such account (deleted meanwhile, or never there), and
/// a logged 500 when the database could not say.
// The refusal is the page's own response, returned as `deletable_user` and
// `cancel_refusal` return theirs; boxing it would only be unboxed there.
#[allow(clippy::result_large_err)]
fn found_target(
    lookup: anyhow::Result<Option<User>>,
    user_id: uuid::Uuid,
) -> Result<User, Response> {
    match lookup {
        Ok(Some(user)) => Ok(user),
        Ok(None) => Err(render_not_found()),
        Err(e) => {
            tracing::error!(error = %e, user_id = %user_id, "failed to load the account acted on");
            Err(render_server_error("Could not load the account."))
        }
    }
}

/// The form that deletes the account `user_id`, with a Cancel link back to
/// the list.
fn user_delete_form(user_id: uuid::Uuid, cancel: String) -> crate::form::Form {
    crate::form::Form::new(USER_DELETE_FORM_ID)
        .action(format!("/admin/people/{user_id}/delete"))
        .element(
            "release_anonymous",
            FormElement::checkbox()
                .title("Keep this person's posts and comments on the site, without their name")
                .description(
                    "Leave this unticked to delete them with the account. Content whose type \
                     does not allow release is deleted either way.",
                )
                .default_value(false)
                .weight(0),
        )
        .element(
            "op",
            FormElement::submit("Delete")
                .attribute("class", "button--danger")
                .suffix(cancel)
                .weight(10),
        )
}

/// Confirm deleting a user.
///
/// GET /admin/people/{id}/delete
async fn delete_user_form(
    State(state): State<AppState>,
    session: Session,
    Path(user_id): Path<uuid::Uuid>,
) -> Response {
    let current_user = match require_permission(&state, &session, people::permission_here()).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let target_user = match deletable_user(&state, &current_user, user_id).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let cancel = cancel_link(&state, &current_user, "/admin/people", "Cancel").await;
    let form_html = match admin_form::render(
        &state,
        &session,
        &current_user,
        user_delete_form(user_id, cancel),
        &[],
    )
    .await
    {
        Ok(html) => html,
        Err(response) => return response,
    };
    let viewer = super::helpers::user_context_for(&state, &current_user).await;
    let mut context = tera::Context::new();
    let counts = match crate::services::user_erasure::preview(state.db(), user_id).await {
        Ok(counts) => counts,
        Err(e) => {
            tracing::error!(error = %e, user_id = %user_id, "failed to count the content affected by deletion");
            return render_server_error("Could not count the content affected by deletion.");
        }
    };
    // The account can be deleted after `deletable_user` loaded it, by another
    // administrator acting on it at once: the page then answers as
    // `deletable_user` does for an account that is not there.
    let release = match state.users().release_preview(user_id).await {
        Ok(Some(release)) => release,
        Ok(None) => return render_not_found(),
        Err(e) => {
            tracing::error!(error = %e, user_id = %user_id, "failed to count the content that could be released");
            return render_server_error("Could not count the content that could be released.");
        }
    };
    context.insert("release", &release);
    context.insert("impact", &counts);
    context.insert("account", &serde_json::json!({ "name": target_user.name }));
    context.insert("form", &form_html);
    context.insert("path", "/admin/people");
    render_admin_template(&state, &viewer, "admin/user-delete.html", context).await
}

/// Delete a user.
///
/// POST /admin/people/{id}/delete
async fn delete_user(
    State(state): State<AppState>,
    session: Session,
    Path(user_id): Path<uuid::Uuid>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let current_user = match require_permission(&state, &session, people::permission_here()).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };

    let form_state = match admin_form::check(
        &state,
        &session,
        &current_user,
        &posted,
        USER_DELETE_FORM_ID,
        Vec::new(),
    )
    .await
    {
        Ok(form_state) => form_state,
        Err(Ok(errors)) => return super::admin_form::refused(&errors),
        Err(Err(response)) => return response,
    };

    if let Err(refusal) = deletable_user(&state, &current_user, user_id).await {
        return refusal;
    }

    let user_ctx = admin_user_context(&state, &current_user).await;
    // Every session of the deleted account ends inside `delete`, as it does
    // for a self-service deletion (`routes::user_delete`).
    let deleted = if posted.get("release_anonymous").is_some() {
        state
            .users()
            .delete_releasing(user_id, &user_ctx, state.session_registry())
            .await
    } else {
        state
            .users()
            .delete(user_id, &user_ctx, state.session_registry())
            .await
    };
    match deleted {
        Ok(true) => {
            admin_form::submitted(&state, &current_user, &form_state, &posted).await;
            tracing::info!(user_id = %user_id, "user deleted");
            Redirect::to("/admin/people").into_response()
        }
        Ok(false) => render_not_found(),
        Err(e) => {
            if let Some(refusal) = last_administrator_refusal(&e) {
                return refusal;
            }
            tracing::error!(error = %e, "failed to delete user");
            render_server_error("Failed to delete user.")
        }
    }
}

/// Clear an account's sign in lock.
///
/// POST /admin/people/{id}/unlock
async fn unlock_user(
    State(state): State<AppState>,
    session: Session,
    Path(user_id): Path<uuid::Uuid>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let (actor, form_state) =
        match account_action(&state, &session, &posted, USER_UNLOCK_FORM_ID).await {
            Ok(checked) => checked,
            Err(response) => return response,
        };
    let output = match web_tool::run(
        &state,
        actor.id,
        crate::tools::user_ops::USER_UNLOCK,
        serde_json::json!({ "id": user_id }),
    )
    .await
    {
        Ok(output) => output,
        Err(e) => {
            return web_tool::refusal(
                &e,
                "You may not unlock an account holding permissions you do not.",
            );
        }
    };
    admin_form::submitted(&state, &actor, &form_state, &posted).await;
    let name = account_name(&state, user_id).await;
    let said = if output["was_locked"] == true {
        "{name} can sign in again."
    } else {
        "{name} was not locked."
    };
    let notice = words(&state, Some(&actor), said, &[("name", &name)]).await;
    let _ = session.insert(PEOPLE_NOTICE_KEY, notice).await;
    // Back to where the button was.
    if posted.get("from") == Some("list") {
        Redirect::to("/admin/people").into_response()
    } else {
        Redirect::to(&format!("/admin/people/{user_id}/edit")).into_response()
    }
}

/// Mail an account of the site the link that sets a new password: on a
/// site's own host only.
///
/// POST /admin/people/{id}/password-reset
async fn send_password_reset(
    State(state): State<AppState>,
    session: Session,
    Path(user_id): Path<uuid::Uuid>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let (actor, form_state) =
        match account_action(&state, &session, &posted, USER_RESET_FORM_ID).await {
            Ok(checked) => checked,
            Err(response) => return response,
        };
    let output = match web_tool::run(
        &state,
        actor.id,
        crate::tools::user_ops::USER_PASSWORD_RESET_SEND,
        serde_json::json!({ "id": user_id }),
    )
    .await
    {
        Ok(output) => output,
        Err(e) => {
            return web_tool::refusal(
                &e,
                "You may not reset the password of an account holding permissions you do not.",
            );
        }
    };
    admin_form::submitted(&state, &actor, &form_state, &posted).await;
    let name = account_name(&state, user_id).await;
    let said = if output["queued"] == true {
        "A password reset link is on its way to {name}."
    } else {
        "A password reset link was sent to {name} a moment ago."
    };
    let notice = words(&state, Some(&actor), said, &[("name", &name)]).await;
    let _ = session.insert(PEOPLE_NOTICE_KEY, notice).await;
    Redirect::to(&format!("/admin/people/{user_id}/edit")).into_response()
}

/// Take an account's second factor off, and its passkeys when asked.
///
/// POST /admin/people/{id}/second-factor/reset
async fn reset_second_factor(
    State(state): State<AppState>,
    session: Session,
    Path(user_id): Path<uuid::Uuid>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let (actor, form_state) =
        match account_action(&state, &session, &posted, USER_FACTOR_FORM_ID).await {
            Ok(checked) => checked,
            Err(response) => return response,
        };
    let input = serde_json::json!({
        "id": user_id,
        "remove_passkeys": posted.get("remove_passkeys").is_some(),
    });
    let tool = crate::tools::user_ops::USER_SECOND_FACTOR_RESET;
    let output = match web_tool::run(&state, actor.id, tool, input).await {
        Ok(output) => output,
        Err(e) => {
            return web_tool::refusal(
                &e,
                "You may not reset the second factor of an account holding permissions you do not.",
            );
        }
    };
    admin_form::submitted(&state, &actor, &form_state, &posted).await;
    let name = account_name(&state, user_id).await;
    let passkeys = output["passkeys_removed"].as_u64().unwrap_or(0) > 0;
    let said = match (output["had_factor"] == true, passkeys) {
        (true, false) => "The second factor of {name} was reset and their sessions ended.",
        (true, true) => {
            "The second factor and the passkeys of {name} were removed and their sessions ended."
        }
        (false, true) => "The passkeys of {name} were removed and their sessions ended.",
        (false, false) => "{name} has no second factor. Nothing was changed.",
    };
    let notice = words(&state, Some(&actor), said, &[("name", &name)]).await;
    let _ = session.insert(PEOPLE_NOTICE_KEY, notice).await;
    Redirect::to(&format!("/admin/people/{user_id}/edit")).into_response()
}

/// Who posted `form_id`, one of the forms that act on an account at once,
/// and its checked state; or the refusal.
async fn account_action(
    state: &AppState,
    session: &Session,
    posted: &PostedForm,
    form_id: &str,
) -> Result<(User, crate::form::FormState), Response> {
    let actor = require_permission(state, session, people::permission_here()).await?;
    match admin_form::check(state, session, &actor, posted, form_id, Vec::new()).await {
        Ok(form_state) => Ok((actor, form_state)),
        Err(Ok(errors)) => Err(admin_form::refused(&errors)),
        Err(Err(response)) => Err(response),
    }
}

/// The username of the account `id`, for a message about it.
async fn account_name(state: &AppState, id: uuid::Uuid) -> String {
    state
        .users()
        .find_by_id(id)
        .await
        .ok()
        .flatten()
        .map(|user| user.name)
        .unwrap_or_default()
}

// =============================================================================
// Account cancellation
// =============================================================================

/// How an account is cancelled: Drupal's four cancellation methods, each a
/// function a site used (B156). Deleting outright was the only one there was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelMethod {
    /// Block the account and keep its content as it is.
    Block,
    /// Block the account and unpublish its items and comments.
    BlockUnpublish,
    /// Delete the account and give its content to the anonymous author.
    Reassign,
    /// Delete the account and its items and comments.
    Delete,
}

impl CancelMethod {
    /// Every method, in the order the form offers them.
    pub const ALL: [Self; 4] = [
        Self::Block,
        Self::BlockUnpublish,
        Self::Reassign,
        Self::Delete,
    ];

    /// The form value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Block => "block",
            Self::BlockUnpublish => "block_unpublish",
            Self::Reassign => "reassign",
            Self::Delete => "delete",
        }
    }

    /// The method a form value names.
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|m| m.as_str() == value)
    }

    /// What the form says the method does.
    fn label(self) -> &'static str {
        match self {
            Self::Block => "Disable the account and keep its content.",
            Self::BlockUnpublish => "Disable the account and unpublish its content.",
            Self::Reassign => {
                "Delete the account and make its content belong to the Anonymous user."
            }
            Self::Delete => "Delete the account and its content.",
        }
    }
}

/// Who may cancel `target`, answered as the refusal when they may not: the
/// same rule the edit and delete routes apply.
async fn cancel_refusal(
    state: &AppState,
    session: &Session,
    target_id: uuid::Uuid,
) -> Result<(User, User), Response> {
    let actor = require_permission(state, session, people::permission_here()).await?;
    // A service account (`system`, `deleted user`) is not a person who could
    // be cancelled: blocking it changes nothing, and unpublishing or
    // reassigning what it holds would undo what the kernel keeps there.
    let target = found_target(state.users().find_by_id(target_id).await, target_id)?;
    if target.is_service() {
        return Err(render_not_found());
    }
    if !may_act_on(state, &actor, &target).await {
        return Err(render_forbidden(
            "You may not cancel an account holding permissions you do not.",
        ));
    }
    Ok((actor, target))
}

/// GET /admin/people/{id}/cancel (and `/user/{id}/cancel`, its older
/// address): the confirmation, with the cancellation methods.
///
/// One's own account is cancelled through `/user/delete`, which asks for the
/// password again; this page sends its own owner there.
async fn cancel_form(
    State(state): State<AppState>,
    session: Session,
    Path(user_id): Path<uuid::Uuid>,
) -> Response {
    if let Some(me) = super::helpers::session_user(&state, &session).await
        && me.id == user_id
    {
        return Redirect::to("/user/delete").into_response();
    }
    let (actor, target) = match cancel_refusal(&state, &session, user_id).await {
        Ok(pair) => pair,
        Err(refusal) => return refusal,
    };
    render_cancel_form(&state, &session, &actor, &target, &[]).await
}

async fn render_cancel_form(
    state: &AppState,
    session: &Session,
    actor: &User,
    target: &User,
    errors: &[ValidationError],
) -> Response {
    let methods: Vec<(String, String)> = CancelMethod::ALL
        .iter()
        .map(|m| (m.as_str().to_string(), m.label().to_string()))
        .collect();
    let keep = format!("/admin/people/{}/edit", target.id);
    let form = crate::form::Form::new(USER_CANCEL_FORM_ID)
        // An admin address, so the form is drawn with the admin form
        // templates (the theme engine chooses them by the action).
        .action(format!("/admin/people/{}/cancel", target.id))
        .element(
            "method",
            FormElement::radio(methods)
                .title("When cancelling the account")
                .default_value(CancelMethod::Block.as_str())
                .weight(0),
        )
        .element(
            "op",
            FormElement::submit("Cancel account")
                .attribute("class", "button--danger")
                .suffix(cancel_link(state, actor, &keep, "Keep the account").await)
                .weight(10),
        );
    let form_html = match admin_form::render(state, session, actor, form, errors).await {
        Ok(html) => html,
        Err(response) => return response,
    };
    let mut context = tera::Context::new();
    context.insert(
        "account",
        &serde_json::json!({ "id": target.id, "name": target.name }),
    );
    context.insert("form", &form_html);
    // Placed under People, where the user edit form that links here lives.
    context.insert("path", "/admin/people");
    render_admin_template(
        state,
        &super::helpers::user_context_for(state, actor).await,
        "admin/user-cancel.html",
        context,
    )
    .await
}

/// POST /admin/people/{id}/cancel (or `/user/{id}/cancel`): cancel the
/// account by the chosen method.
async fn cancel_submit(
    State(state): State<AppState>,
    session: Session,
    Path(user_id): Path<uuid::Uuid>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let (actor, target) = match cancel_refusal(&state, &session, user_id).await {
        Ok(pair) => pair,
        Err(refusal) => return refusal,
    };
    let method = CancelMethod::parse(posted.get("method").unwrap_or_default().trim());
    let errors = if method.is_none() {
        vec![ValidationError::field(
            "method",
            "Choose how to cancel the account.",
        )]
    } else {
        Vec::new()
    };
    let checked = admin_form::check(
        &state,
        &session,
        &actor,
        &posted,
        USER_CANCEL_FORM_ID,
        errors,
    )
    .await;
    if let Err(Err(response)) = checked {
        return response;
    }
    if actor.id == target.id {
        return render_error("Cancel your own account from your account page.");
    }
    let form_state = match checked {
        Ok(form_state) => form_state,
        Err(Ok(errors)) => {
            return render_cancel_form(&state, &session, &actor, &target, &errors).await;
        }
        Err(Err(response)) => return response,
    };
    let Some(method) = method else {
        return render_not_found();
    };
    let acting = admin_user_context(&state, &actor).await;
    match cancel_account(&state, &target, method, &acting).await {
        Ok(()) => {
            admin_form::submitted(&state, &actor, &form_state, &posted).await;
            let message = match method {
                CancelMethod::Block | CancelMethod::BlockUnpublish => {
                    format!("{} has been disabled.", target.name)
                }
                CancelMethod::Reassign | CancelMethod::Delete => {
                    format!("{} has been deleted.", target.name)
                }
            };
            let _ = session.insert(ACCESS_RULE_WARNING_KEY, message).await;
            Redirect::to("/admin/people").into_response()
        }
        Err(e) => {
            if let Some(refusal) = last_administrator_refusal(&e) {
                return refusal;
            }
            tracing::error!(error = %e, user_id = %target.id, method = method.as_str(), "account cancellation failed");
            render_server_error("The account could not be cancelled.")
        }
    }
}

/// GET /user/{id}/cancel: [`cancel_form`] at the older address, a page
/// outside `/admin`, where an id that is not a UUID (an old Drupal
/// `/user/<uid>/cancel` link) is a page that does not exist.
async fn cancel_form_page(
    state: State<AppState>,
    session: Session,
    super::helpers::PageId(user_id): super::helpers::PageId<uuid::Uuid>,
) -> Response {
    cancel_form(state, session, Path(user_id)).await
}

/// Cancel `target` by `method`, through the user, item and comment services
/// so every write keeps its taps, audit rows and side effects. Every session
/// of the account ends whichever method is used.
pub async fn cancel_account(
    state: &AppState,
    target: &User,
    method: CancelMethod,
    acting: &crate::tap::UserContext,
) -> anyhow::Result<()> {
    match method {
        CancelMethod::Block | CancelMethod::BlockUnpublish => {
            state
                .users()
                .update(
                    target.id,
                    UpdateUser {
                        status: Some(0),
                        ..Default::default()
                    },
                    acting,
                )
                .await?;
            if method == CancelMethod::BlockUnpublish {
                for item in crate::models::Item::list_owned_by(state.db(), target.id).await? {
                    if item.status != 0 {
                        let unpublish = crate::models::UpdateItem {
                            author_id: None,
                            created: None,
                            stage_id: None,
                            title: None,
                            status: Some(0),
                            fields: None,
                            promote: None,
                            sticky: None,
                            log: Some(format!("Account {} cancelled", target.name)),
                        };
                        state.items().update(item.id, unpublish, acting).await?;
                    }
                }
                for comment in crate::models::Comment::list_by_author(state.db(), target.id).await?
                {
                    if comment.status != 0 {
                        let unpublish = crate::models::UpdateComment {
                            body: None,
                            body_format: None,
                            status: Some(0),
                            subject: None,
                        };
                        state
                            .comments()
                            .update(comment.id, unpublish, acting)
                            .await?;
                    }
                }
            }
            // A blocked account keeps its row, so its sessions are ended here;
            // the deleting methods end them inside `UserService::delete`.
            if let Err(e) = state
                .session_registry()
                .revoke_all_except(target.id, None)
                .await
            {
                tracing::error!(error = %e, user_id = %target.id, "failed to end a cancelled account's sessions");
            }
        }
        CancelMethod::Reassign | CancelMethod::Delete => {
            state
                .users()
                .delete_account(
                    target.id,
                    acting,
                    state.session_registry(),
                    method == CancelMethod::Reassign,
                    false,
                )
                .await?;
        }
    }
    Ok(())
}

// =============================================================================
// Role Management
// =============================================================================

/// The page a refused role change is, by what the tool said of it.
fn role_refusal(error: &ToolError, failed: &str) -> Response {
    match error {
        ToolError::InvalidInput { message, .. } => render_error(message),
        // The tools of a role say why in words, not as a permission's name.
        ToolError::Forbidden { permission } => render_forbidden(permission),
        ToolError::Internal | ToolError::ProposalRequired => render_server_error(failed),
        _ => web_tool::refusal(error, failed),
    }
}

/// What a role tool said is wrong, as the role form's errors.
async fn role_form_errors(
    state: &AppState,
    user: &User,
    problems: &[(&'static str, crate::i18n::UiMessage)],
) -> Vec<ValidationError> {
    let mut errors = Vec::with_capacity(problems.len());
    for (property, problem) in problems {
        let args: Vec<(&str, &str)> = problem
            .args
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        // The form calls the label `name`.
        let field = if *property == "label" {
            "name"
        } else {
            property
        };
        errors.push(ValidationError::field(
            field,
            words(state, Some(user), &problem.s, &args).await,
        ));
    }
    errors
}

/// List all roles.
///
/// GET /admin/people/roles
async fn list_roles(State(state): State<AppState>, session: Session) -> Response {
    let user = match require_permission(&state, &session, people::permission_here()).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let on_site = people::site().is_some();

    // Members and permissions per role. Deleting a role removes its assignments
    // (`user_roles.role_id` is ON DELETE CASCADE), so the count belongs on the
    // screen that offers the delete rather than in the surprise afterwards.
    let loaded = async {
        anyhow::Ok((
            role_ops::list(&state).await?,
            Authority::of(&state, &user).await?,
        ))
    }
    .await;
    let (roles, authority) = match loaded {
        Ok(loaded) => loaded,
        Err(e) => {
            tracing::error!(error = %e, "failed to list roles");
            return render_server_error("Failed to load roles.");
        }
    };
    let rows: Vec<RoleRow> = roles
        .into_iter()
        .map(|role| {
            // The tools refuse the same: this only says so before they are
            // asked.
            let (built_in, can_edit, kept) = if on_site {
                let built_in = site_roles::kept_role(&role.machine_name).is_some();
                let covered = matches!(authority, Authority::Unrestricted)
                    || (!site_roles::holds_everything(&role.machine_name)
                        && authority.covers(&role.permissions));
                let read_only = site_roles::refuse_read_only(&role.machine_name).is_err();
                let kept = if read_only {
                    Some("read_only")
                } else if !covered {
                    Some("not_covered")
                } else if built_in {
                    Some("every_site")
                } else {
                    None
                };
                (built_in, covered && !read_only, kept)
            } else {
                let built_in = role.id == ANONYMOUS_ROLE_ID || role.id == AUTHENTICATED_ROLE_ID;
                (built_in, true, None)
            };
            let kept = kept.or_else(|| {
                (role.requires_factor_by_hand && !built_in && !role_ops::may_set_factor(&authority))
                    .then_some("requires_factor")
            });
            RoleRow {
                id: role.id,
                permissions_url: permissions_url(role.id),
                machine_name: role.machine_name,
                name: role.label,
                members: role.members,
                permissions: role.permissions.len(),
                is_admin: role.is_admin.unwrap_or(false),
                requires_second_factor: role.requires_second_factor,
                built_in,
                can_edit,
                can_delete: !built_in && can_edit && kept != Some("requires_factor"),
                kept,
            }
        })
        .collect();

    let mut context = tera::Context::new();
    context.insert("roles", &rows);
    context.insert("on_site", &on_site);
    context.insert("anonymous_role_id", &ANONYMOUS_ROLE_ID.to_string());
    context.insert("authenticated_role_id", &AUTHENTICATED_ROLE_ID.to_string());
    context.insert("path", "/admin/people/roles");

    render_admin_template(
        &state,
        &crate::routes::helpers::get_user_context(&session, &state).await,
        "admin/roles.html",
        context,
    )
    .await
}

/// The machine name on the role form: a field on the add form (left empty, it
/// is made from the label), and on the edit form text only, because a machine
/// name is fixed when the role is created.
/// `shown` and `note` are the edit form's two sentences, already translated
/// (the machine name goes in before the first is looked up).
fn machine_name_element(editing: bool, machine_name: &str, shown: &str, note: &str) -> FormElement {
    if editing {
        let escape = super::helpers::html_escape;
        FormElement::markup(format!(
            "<p><strong>{}</strong><br><small>{}</small></p>",
            escape(shown),
            escape(note)
        ))
        .weight(1)
    } else {
        FormElement::textfield()
            .title("Machine name")
            .description(
                "Lowercase letters, digits and underscores. It names the role for good and \
                 cannot be changed. Left empty, it is made from the label.",
            )
            .default_value(machine_name.to_string())
            .weight(1)
    }
}

/// The second factor setting as the role form shows it (B353).
#[derive(Debug, Clone, Copy)]
enum FactorBox {
    /// The role is `anonymous`, which nobody signs in as: no box.
    Absent,
    /// The person may change it. `shown` is what is stored, carried by the
    /// form, so that one opened before somebody else changed the setting does
    /// not change it back.
    Open { ticked: bool, shown: bool },
    /// They may not: it shows what is stored.
    Shut(bool),
}

impl FactorBox {
    /// The box of a role for `authority`: `role`, or a new one, whose box
    /// starts as a new role is made when nobody says (B676), ticked.
    fn of(authority: &Authority, role: Option<&crate::models::Role>) -> Self {
        // A new role's machine name is none of the built in ones, which exist.
        let stored = role.map_or_else(
            || crate::models::role::requires_factor_by_default("", false, false),
            crate::models::Role::requires_factor,
        );
        if role.is_some_and(role_ops::is_anonymous) {
            Self::Absent
        } else if role_ops::may_set_factor(authority) {
            Self::Open {
                ticked: stored,
                shown: stored,
            }
        } else {
            Self::Shut(stored)
        }
    }

    /// What a submission changes it to: nothing, unless the person may change
    /// it and did.
    fn posted(self, posted: &PostedForm) -> Option<bool> {
        let Self::Open { shown, .. } = self else {
            return None;
        };
        let ticked = posted.contains(REQUIRES_FACTOR);
        let shown = posted.get(FACTOR_SHOWN).map_or(shown, |was| was == "1");
        (ticked != shown).then_some(ticked)
    }

    /// The box again after a refused submission, as it was sent.
    fn resent(self, posted: Option<bool>) -> Self {
        match (self, posted) {
            (Self::Open { shown, .. }, Some(ticked)) => Self::Open { ticked, shown },
            (kept, _) => kept,
        }
    }

    fn element(self) -> Option<FormElement> {
        let (ticked, shut) = match self {
            Self::Absent => return None,
            Self::Open { ticked, .. } => (ticked, false),
            Self::Shut(ticked) => (ticked, true),
        };
        let element = FormElement::checkbox()
            .title("Requires a second factor")
            .description(
                "Applies the next time each person signs in. People signed in now are not \
                 affected until then.",
            )
            .default_value(ticked)
            .weight(3);
        Some(if shut { element.disabled() } else { element })
    }
}

/// The input of the second factor setting.
const REQUIRES_FACTOR: &str = "requires_second_factor";

/// The hidden input that says what [`REQUIRES_FACTOR`] was when the form was
/// opened.
const FACTOR_SHOWN: &str = "requires_second_factor_shown";

/// The add and edit role form, showing `name`. `editing` is the role being
/// edited, `None` on the add form; `cancel` is the Cancel link beside the
/// button.
fn role_form(
    editing: Option<uuid::Uuid>,
    name: &str,
    is_admin: bool,
    factor: FactorBox,
    machine_name: &str,
    machine_words: (&str, &str),
    cancel: String,
) -> crate::form::Form {
    let action = match editing {
        Some(id) => format!("/admin/people/roles/{id}/edit"),
        None => "/admin/people/roles/add".to_string(),
    };
    let form = crate::form::Form::new(ROLE_FORM_ID)
        .action(action)
        .element(
            "name",
            FormElement::textfield()
                .title("Label")
                .description(
                    "What people read. It can be changed at any time; nothing refers to a \
                     role by its label.",
                )
                .default_value(name.to_string())
                .required()
                .weight(0),
        )
        .element(
            "machine_name",
            machine_name_element(
                editing.is_some(),
                machine_name,
                machine_words.0,
                machine_words.1,
            ),
        );
    // The every permission setting is the network's: a site's form has none.
    let form = if people::site().is_some() {
        form
    } else {
        form.element(
            "is_admin",
            FormElement::checkbox()
                .title("Administrator role: has every permission")
                .description(
                    "A user holding this role passes every permission check, whatever the \
                     permission grid says. Only an administrator can change this, and the \
                     site must always keep an active user holding such a role.",
                )
                .default_value(is_admin)
                .weight(2),
        )
    };
    let form = match factor.element() {
        Some(element) => form.element(REQUIRES_FACTOR, element),
        None => form,
    };
    let form = match factor {
        FactorBox::Open { shown, .. } => form.element(
            FACTOR_SHOWN,
            FormElement::hidden().default_value(if shown { "1" } else { "0" }),
        ),
        FactorBox::Absent | FactorBox::Shut(_) => form,
    };
    form.element(
        "op",
        FormElement::submit(if editing.is_some() {
            "Save changes"
        } else {
            "Create role"
        })
        .suffix(cancel)
        .weight(10),
    )
}

/// The add or edit role page (`editing` the role edited), its form showing
/// `name`, the every permission and second factor settings, and `errors`. The edit page lists the role's permissions under it. On the edit
/// page `machine_name` is the stored one, never what was posted.
async fn render_role_form(
    state: &AppState,
    session: &Session,
    actor: &User,
    editing: Option<uuid::Uuid>,
    name: &str,
    (is_admin, factor): (bool, FactorBox),
    machine_name: &str,
    errors: &[ValidationError],
) -> Response {
    // The edit form's two sentences about the fixed machine name.
    let shown = words(
        state,
        Some(actor),
        "Machine name: {name}",
        &[("name", machine_name)],
    )
    .await;
    let note = words(
        state,
        Some(actor),
        "Everything that refers to this role (group rules, limits, budgets, config files) uses this name. It cannot be changed.",
        &[],
    )
    .await;
    let path = match editing {
        Some(id) => format!("/admin/people/roles/{id}/edit"),
        None => "/admin/people/roles/add".to_string(),
    };
    let cancel = cancel_link(state, actor, "/admin/people/roles", "Cancel").await;
    let form_html = match admin_form::render(
        state,
        session,
        actor,
        role_form(
            editing,
            name,
            is_admin,
            factor,
            machine_name,
            (&shown, &note),
            cancel,
        ),
        errors,
    )
    .await
    {
        Ok(html) => html,
        Err(response) => return response,
    };
    let mut context = tera::Context::new();
    context.insert("form", &form_html);
    context.insert("editing", &editing.is_some());
    context.insert("role_name", name);
    if !matches!(factor, FactorBox::Absent) {
        // What people can set up here, when it is not everything.
        let factors = match role_ops::FactorSetup::here(state) {
            role_ops::FactorSetup::App => None,
            role_ops::FactorSetup::PasskeysOnly => Some("passkeys_only"),
            role_ops::FactorSetup::Impossible => Some("impossible"),
        };
        context.insert("factor_warning", &factors);
        context.insert("factor_shut", &matches!(factor, FactorBox::Shut(_)));
    }
    if let Some(id) = editing {
        let permissions = state.roles().get_permissions(id).await.unwrap_or_default();
        context.insert("role_permissions", &permissions);
        context.insert("permissions_url", &permissions_url(id));
    }
    context.insert("on_site", &people::site().is_some());
    context.insert("path", &path);
    render_admin_template(
        state,
        &super::helpers::user_context_for(state, actor).await,
        "admin/role-form.html",
        context,
    )
    .await
}

/// Show add role form.
///
/// GET /admin/people/roles/add
async fn add_role_form(State(state): State<AppState>, session: Session) -> Response {
    let user = match require_permission(&state, &session, people::permission_here()).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let factor = match Authority::of(&state, &user).await {
        Ok(authority) => FactorBox::of(&authority, None),
        Err(e) => {
            tracing::error!(error = %e, "failed to load the permissions of the person adding a role");
            return render_server_error("Failed to load the form.");
        }
    };
    let settings = (false, factor);
    render_role_form(&state, &session, &user, None, "", settings, "", &[]).await
}

/// Handle add role form submission.
///
/// POST /admin/people/roles/add
async fn add_role_submit(
    State(state): State<AppState>,
    session: Session,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_permission(&state, &session, people::permission_here()).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let name = posted.get("name").unwrap_or_default().to_string();
    let is_admin = posted.contains("is_admin");
    // The machine name is typed, or made from the label when left empty.
    let machine_name = role_ops::new_machine_name(posted.get("machine_name"), &name);

    let factor = match Authority::of(&state, &user).await {
        Ok(authority) => FactorBox::of(&authority, None),
        Err(e) => {
            tracing::error!(error = %e, "failed to load the permissions of the person adding a role");
            return render_server_error("Failed to create role.");
        }
    };
    let asked = factor.posted(&posted);
    let requires_factor = asked == Some(true);
    let factor = factor.resent(asked);

    let problems = match role_ops::create_problems(&state, &name, &machine_name).await {
        Ok(mut problems) => {
            if requires_factor {
                problems.extend(role_ops::factor_problem(&state, None));
            }
            problems
        }
        Err(e) => {
            tracing::error!(error = %e, "failed to read the roles");
            return render_server_error("Failed to create role.");
        }
    };
    let errors = role_form_errors(&state, &user, &problems).await;
    let form_state =
        match admin_form::check(&state, &session, &user, &posted, ROLE_FORM_ID, errors).await {
            Ok(form_state) => form_state,
            Err(Ok(errors)) => {
                return render_role_form(
                    &state,
                    &session,
                    &user,
                    None,
                    &name,
                    (is_admin, factor),
                    &machine_name,
                    &errors,
                )
                .await;
            }
            Err(Err(response)) => return response,
        };

    let mut input = serde_json::json!({ "label": name, "machine_name": machine_name });
    // Only an administrator may make a role give every permission: otherwise
    // `administer users` would be a way to become one. A site's form never
    // asks.
    if is_admin && people::site().is_none() && state.permissions().is_administrator(&user).await {
        input["is_admin"] = serde_json::json!(true);
    }
    // Left as the box started, the role gets what a new role gets.
    if let Some(wanted) = asked {
        input[REQUIRES_FACTOR] = serde_json::json!(wanted);
    }
    match web_tool::run(&state, user.id, role_ops::ROLE_CREATE, input).await {
        Ok(_) => {
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            tracing::info!(name = %name, "role created");
            Redirect::to("/admin/people/roles").into_response()
        }
        Err(e) => role_refusal(&e, "Failed to create role."),
    }
}

/// Show edit role form.
///
/// GET /admin/people/roles/{id}/edit
async fn edit_role_form(
    State(state): State<AppState>,
    session: Session,
    Path(role_id): Path<uuid::Uuid>,
) -> Response {
    let user = match require_permission(&state, &session, people::permission_here()).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let (role, factor) = match editable_role(&state, &user, role_id).await {
        Ok(editable) => editable,
        Err(e) => return role_refusal(&e, "Failed to load the role."),
    };

    render_role_form(
        &state,
        &session,
        &user,
        Some(role_id),
        &role.name,
        (role.is_admin, factor),
        &role.machine_name,
        &[],
    )
    .await
}

/// The role `role_id` when `user` may change its label, and its second factor
/// setting as they are shown it.
async fn editable_role(
    state: &AppState,
    user: &User,
    role_id: uuid::Uuid,
) -> Result<(crate::models::Role, FactorBox), ToolError> {
    let authority = Authority::of(state, user)
        .await
        .map_err(ToolError::internal)?;
    let role = role_ops::renamable(state, &authority, role_id).await?;
    let factor = FactorBox::of(&authority, Some(&role));
    Ok((role, factor))
}

/// Handle edit role form submission.
///
/// POST /admin/people/roles/{id}/edit
async fn edit_role_submit(
    State(state): State<AppState>,
    session: Session,
    Path(role_id): Path<uuid::Uuid>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_permission(&state, &session, people::permission_here()).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let name = posted.get("name").unwrap_or_default().to_string();
    let existing = editable_role(&state, &user, role_id).await;
    // Only an administrator changes the setting; for anyone else, and on a
    // site's own host, it is kept.
    let is_admin = (people::site().is_none() && state.permissions().is_administrator(&user).await)
        .then(|| posted.contains("is_admin"));

    let mut errors = Vec::new();
    let mut requires_factor = None;
    if let Ok((role, factor)) = &existing {
        requires_factor = factor.posted(&posted);
        let problems =
            role_ops::update_problems(&state, role, &name, is_admin, requires_factor).await;
        match problems {
            Ok(problems) => errors = role_form_errors(&state, &user, &problems).await,
            Err(e) => {
                tracing::error!(error = %e, "failed to read the roles");
                return render_server_error("Failed to update role.");
            }
        }
    }
    let checked = admin_form::check(&state, &session, &user, &posted, ROLE_FORM_ID, errors).await;
    if let Err(Err(response)) = checked {
        return response;
    }
    let (role, factor) = match existing {
        Ok(editable) => editable,
        Err(e) => return role_refusal(&e, "Failed to update role."),
    };
    let form_state = match checked {
        Ok(form_state) => form_state,
        Err(Ok(errors)) => {
            return render_role_form(
                &state,
                &session,
                &user,
                Some(role_id),
                &name,
                (
                    is_admin.unwrap_or(role.is_admin),
                    factor.resent(requires_factor),
                ),
                &role.machine_name,
                &errors,
            )
            .await;
        }
        Err(Err(response)) => return response,
    };

    let mut input = serde_json::json!({ "id": role_id, "label": name });
    if let Some(is_admin) = is_admin {
        input["is_admin"] = serde_json::json!(is_admin);
    }
    if let Some(requires_factor) = requires_factor {
        input[REQUIRES_FACTOR] = serde_json::json!(requires_factor);
    }
    match web_tool::run(&state, user.id, role_ops::ROLE_UPDATE, input).await {
        Ok(_) => {
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            tracing::info!(role_id = %role_id, "role updated");
            Redirect::to("/admin/people/roles").into_response()
        }
        Err(e) => role_refusal(&e, "Failed to update role."),
    }
}

/// The form that deletes the role `role_id`, with a Cancel link back to the
/// roles.
fn role_delete_form(role_id: uuid::Uuid, cancel: String) -> crate::form::Form {
    crate::form::Form::new(ROLE_DELETE_FORM_ID)
        .action(format!("/admin/people/roles/{role_id}/delete"))
        .element(
            "op",
            FormElement::submit("Delete")
                .attribute("class", "button--danger")
                .suffix(cancel)
                .weight(10),
        )
}

/// Confirm deleting a role, naming how many users hold it.
///
/// GET /admin/people/roles/{id}/delete
async fn delete_role_form(
    State(state): State<AppState>,
    session: Session,
    Path(role_id): Path<uuid::Uuid>,
) -> Response {
    let current_user = match require_permission(&state, &session, people::permission_here()).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let loaded = async {
        let authority = Authority::of(&state, &current_user)
            .await
            .map_err(ToolError::internal)?;
        let role = role_ops::deletable(&state, &authority, role_id).await?;
        let members = role_ops::members(&state, role_id)
            .await
            .map_err(ToolError::internal)?;
        Ok((role, members))
    }
    .await;
    let (role, members) = match loaded {
        Ok(loaded) => loaded,
        Err(e) => return role_refusal(&e, "Failed to load the role."),
    };
    let cancel = cancel_link(&state, &current_user, "/admin/people/roles", "Cancel").await;
    let form_html = match admin_form::render(
        &state,
        &session,
        &current_user,
        role_delete_form(role_id, cancel),
        &[],
    )
    .await
    {
        Ok(html) => html,
        Err(response) => return response,
    };
    let mut context = tera::Context::new();
    context.insert(
        "role",
        &serde_json::json!({ "name": role.name, "members": members }),
    );
    context.insert("form", &form_html);
    context.insert("path", "/admin/people/roles");
    render_admin_template(
        &state,
        &super::helpers::user_context_for(&state, &current_user).await,
        "admin/role-delete.html",
        context,
    )
    .await
}

/// Delete a role.
///
/// POST /admin/people/roles/{id}/delete
async fn delete_role(
    State(state): State<AppState>,
    session: Session,
    Path(role_id): Path<uuid::Uuid>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let current_user = match require_permission(&state, &session, people::permission_here()).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };

    let form_state = match admin_form::check(
        &state,
        &session,
        &current_user,
        &posted,
        ROLE_DELETE_FORM_ID,
        Vec::new(),
    )
    .await
    {
        Ok(form_state) => form_state,
        Err(Ok(errors)) => return super::admin_form::refused(&errors),
        Err(Err(response)) => return response,
    };

    let input = serde_json::json!({ "id": role_id });
    match web_tool::run(&state, current_user.id, role_ops::ROLE_DELETE, input).await {
        Ok(_) => {
            admin_form::submitted(&state, &current_user, &form_state, &posted).await;
            Redirect::to("/admin/people/roles").into_response()
        }
        Err(e) => role_refusal(&e, "Failed to delete role."),
    }
}

/// Apply the role checkboxes a user form submitted.
///
/// The authoritative iteration is over the roles the server knows, not over
/// whatever keys the browser sent, so an unknown `role_*` key names nothing and
/// does nothing.
///
/// # The escalation guard
///
/// `administer users` is a grantable permission, and roles carry permissions.
/// Without a guard, a delegated user administrator could assign themselves a
/// role holding permissions well beyond their own — `administer site` and the
/// structure screens, say — by way of the screen they were given to manage
/// usernames. (Since BL-33 that is an escalation of permissions and not a
/// promotion to site administrator: the administrator role is not grantable here
/// at all, and `administer site` is an ordinary permission.) So a non-administrator
/// may only grant or revoke a role whose permissions they already hold
/// themselves; see [`Authority`].
///
/// Roles the actor may not touch are left exactly as they are on the target,
/// granted or not, rather than being silently dropped.
///
/// Returns the changes to make, each a role and whether the account should
/// hold it, for the caller to make in the same transaction as the rest of the
/// form ([`apply_role_membership_in`]). `new_account` is an account not yet
/// created, which holds no role. When the roles or the actor's own
/// permissions cannot be read, this fails and the caller changes nothing.
async fn plan_role_membership(
    state: &AppState,
    actor: &User,
    target_id: uuid::Uuid,
    new_account: bool,
    submitted: &std::collections::HashMap<String, String>,
) -> anyhow::Result<Vec<(crate::models::Role, bool)>> {
    let roles = state.roles().offered().await?;

    let held: std::collections::HashSet<uuid::Uuid> = if new_account {
        std::collections::HashSet::new()
    } else {
        state.roles().held(target_id).await?
    };

    let mut changes = Vec::new();
    // What the actor may delegate, loaded the first time it is needed.
    let mut authority = None;
    for role in roles {
        let wanted = submitted.contains_key(&format!("role_{}", role.id));
        let currently = held.contains(&role.id);
        if wanted == currently {
            continue;
        }

        let authority = match &authority {
            Some(authority) => authority,
            None => authority.insert(Authority::of(state, actor).await?),
        };
        if !matches!(authority, Authority::Unrestricted) {
            // Fails closed: a role whose permissions cannot be read is one the
            // actor cannot be shown to hold.
            let may_delegate = match state.roles().get_permissions(role.id).await {
                Ok(role_permissions) => authority.covers_role(&role, &role_permissions),
                Err(_) => false,
            };
            if !may_delegate {
                tracing::warn!(
                    actor = %actor.id,
                    target = %target_id,
                    role = %role.name,
                    "refused a role change carrying permissions the actor does not hold"
                );
                continue;
            }
        }

        changes.push((role, wanted));
    }
    Ok(changes)
}

/// Make the membership changes [`plan_role_membership`] chose on `tx`, the
/// form's transaction, each with its `user.roles_changed`. Returns what
/// changed, for [`crate::services::role::RoleService::membership_committed`]
/// once `tx` has committed.
async fn apply_role_membership_in(
    state: &AppState,
    tx: &mut sqlx::PgConnection,
    target_id: uuid::Uuid,
    plan: &[(crate::models::Role, bool)],
) -> anyhow::Result<Vec<crate::services::role::MembershipChange>> {
    let mut changed = Vec::new();
    // Additions first, so a form that swaps one administrator role for another
    // never passes through a state with none (the last administrator guard
    // checks after each removal).
    for adding in [true, false] {
        for (role, wanted) in plan.iter().filter(|(_, wanted)| *wanted == adding) {
            changed.extend(
                state
                    .roles()
                    .set_membership_in(tx, target_id, role, *wanted)
                    .await?,
            );
        }
    }
    Ok(changed)
}

/// What follows the committed membership changes of a form. A form that
/// changed no membership has no cache to drop.
async fn membership_committed(
    state: &AppState,
    target_id: uuid::Uuid,
    changed: &[crate::services::role::MembershipChange],
) {
    for change in changed {
        state
            .roles()
            .membership_committed(target_id, Some(change))
            .await;
    }
}

/// Tell every server that a disabled site's members changed: its directory
/// holds them, to let them in past the "not available" page.
fn members_changed(state: &AppState) {
    if people::site().is_some_and(|site| state.tenant_domains().is_disabled(site)) {
        crate::cache::generation::bump(crate::cache::generation::CacheKind::TenantDomains);
    }
}

/// Why a box of a site's permission page cannot be changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum Locked {
    /// The person looking does not hold the permission.
    NotHeld,
    /// The site's owner role holds everything, and nothing changes it.
    AlwaysKept,
    /// The role is the `system` role, which the site only sees.
    ReadOnly,
}

/// One box of a site's permission page.
#[derive(Debug, serde::Serialize)]
struct SiteBox {
    #[serde(flatten)]
    permission: GridPermission,
    held: bool,
    locked: Option<Locked>,
}

/// What a site's permission page was asked for.
#[derive(Debug, serde::Deserialize)]
struct GridQuery {
    /// The role to show; the first of the site's own when absent.
    role: Option<String>,
}

/// One role's permissions on a site's own host: a page a role, because the
/// grid of every role against every permission cannot be read at phone width.
/// It has the network's grid, narrowed to one column, with what the person
/// may not change shown and disabled.
async fn site_permissions_page(
    state: &AppState,
    session: &Session,
    user: &User,
    asked: Option<&str>,
) -> Response {
    let loaded = async {
        anyhow::Ok((
            role_ops::list(state).await?,
            Authority::of(state, user).await?,
        ))
    }
    .await;
    let (roles, authority) = match loaded {
        Ok(loaded) => loaded,
        Err(e) => {
            tracing::error!(error = %e, "failed to list roles");
            return render_server_error("Failed to load roles.");
        }
    };
    let read_only = |machine_name: &str| site_roles::refuse_read_only(machine_name).is_err();
    let role = match asked {
        Some(asked) => roles.iter().find(|r| r.id.to_string() == asked),
        None => roles.iter().find(|r| !read_only(&r.machine_name)),
    };
    let Some(role) = role else {
        return render_not_found();
    };
    let system = read_only(&role.machine_name);
    let owner = site_roles::holds_everything(&role.machine_name);

    let boxes: Vec<SiteBox> = grid_permissions(state)
        .await
        .into_iter()
        .filter_map(|permission| {
            let name = &permission.name;
            // An owner holds whatever is listed here. Asked of the role, a type
            // added since its permissions were read would show as not held.
            let held = owner || role.permissions.contains(name);
            if !held && site_roles::never_holds(&role.machine_name, name) {
                return None;
            }
            let locked = if system {
                Some(Locked::ReadOnly)
            } else if owner {
                Some(Locked::AlwaysKept)
            } else if !authority.covers(std::iter::once(name)) {
                Some(Locked::NotHeld)
            } else {
                None
            };
            Some(SiteBox {
                permission,
                held,
                locked,
            })
        })
        .collect();

    // A box that is locked posts nothing, so a save leaves it as it is.
    let mut form = crate::form::Form::new(PERMISSIONS_FORM_ID)
        .action(PERMISSIONS_PATH)
        .associated_input("role")
        .element("op", FormElement::submit("Save permissions").weight(10));
    let mut open = false;
    for (i, _) in boxes.iter().enumerate().filter(|(_, b)| b.locked.is_none()) {
        open = true;
        form = form
            .associated_input(format!("permname_{i}"))
            .associated_input(format!("perm_{i}_{}", role.id));
    }
    let form_html = if open {
        match admin_form::render(state, session, user, form, &[]).await {
            Ok(html) => html,
            Err(response) => return response,
        }
    } else {
        String::new()
    };

    let mut context = tera::Context::new();
    context.insert("roles", &roles);
    context.insert("role", role);
    context.insert("read_only", &system);
    context.insert("is_owner", &owner);
    context.insert("boxes", &boxes);
    context.insert("form", &form_html);
    context.insert("form_id", PERMISSIONS_FORM_ID);
    context.insert("path", PERMISSIONS_PATH);
    render_admin_template(
        state,
        &super::helpers::user_context_for(state, user).await,
        "admin/site-role-permissions.html",
        context,
    )
    .await
}

/// Show permission matrix.
///
/// GET /admin/people/permissions
async fn permissions_matrix(
    State(state): State<AppState>,
    session: Session,
    Query(query): Query<GridQuery>,
) -> Response {
    let user = match require_permission(&state, &session, people::permission_here()).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    if people::site().is_some() {
        return site_permissions_page(&state, &session, &user, query.role.as_deref()).await;
    }

    let roles = match state.roles().list().await {
        Ok(roles) => roles,
        Err(e) => {
            tracing::error!(error = %e, "failed to list roles");
            return render_error("Failed to load roles.");
        }
    };

    // Get permissions for each role
    let mut role_permissions: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();
    for role in &roles {
        let perms = state
            .roles()
            .get_permissions(role.id)
            .await
            .unwrap_or_default();
        role_permissions.insert(role.id.to_string(), perms);
    }

    // The grid itself stays in the page's table: its checkboxes and the
    // hidden permission names join this form through their `form`
    // attribute, so the form holds only the button, and declares the grid's
    // inputs so a plugin's validate and submit taps see what was posted.
    let grid = grid_permissions(&state).await;
    let mut form = crate::form::Form::new(PERMISSIONS_FORM_ID)
        .action("/admin/people/permissions")
        .element("op", FormElement::submit("Save permissions").weight(10));
    for i in 0..grid.len() {
        form = form.associated_input(format!("permname_{i}"));
        for role in &roles {
            form = form.associated_input(format!("perm_{i}_{}", role.id));
        }
    }
    let form_html = match admin_form::render(&state, &session, &user, form, &[]).await {
        Ok(html) => html,
        Err(response) => return response,
    };

    // The template reads `name` as what a person reads: the label. (A `Role`
    // serializes as its config file does, `label`.)
    let shown: Vec<serde_json::Value> = roles
        .iter()
        .map(|r| serde_json::json!({"id": r.id, "name": r.name, "machine_name": r.machine_name}))
        .collect();
    let mut context = tera::Context::new();
    context.insert("roles", &shown);
    context.insert("role_permissions", &role_permissions);
    context.insert("available_permissions", &grid);
    context.insert("form", &form_html);
    context.insert("form_id", PERMISSIONS_FORM_ID);
    context.insert("path", "/admin/people/permissions");

    render_admin_template(
        &state,
        &crate::routes::helpers::get_user_context(&session, &state).await,
        "admin/permissions.html",
        context,
    )
    .await
}

/// Save permission matrix.
///
/// POST /admin/people/permissions
async fn save_permissions(
    State(state): State<AppState>,
    session: Session,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let current_user = match require_permission(&state, &session, people::permission_here()).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };

    let form_state = match admin_form::check(
        &state,
        &session,
        &current_user,
        &posted,
        PERMISSIONS_FORM_ID,
        Vec::new(),
    )
    .await
    {
        Ok(form_state) => form_state,
        Err(Ok(errors)) => return super::admin_form::refused(&errors),
        Err(Err(response)) => return response,
    };
    let submitted = posted_map(&posted);

    // The roles the page showed: every role of the network's, or on a site's
    // own host the one it names, which the tool finds or does not.
    let roles: Vec<uuid::Uuid> = if people::site().is_some() {
        match posted.get("role").and_then(|id| id.parse().ok()) {
            Some(id) => vec![id],
            None => return render_not_found(),
        }
    } else {
        match state.roles().list().await {
            Ok(roles) => roles.into_iter().map(|role| role.id).collect(),
            Err(e) => {
                tracing::error!(error = %e, "failed to list roles");
                return render_server_error("Failed to load roles.");
            }
        }
    };

    // The form states which permissions it rendered, as `permname_{i}`, and
    // checks them as `perm_{i}_{role_id}`.
    //
    // The index matters. The old encoding put the permission name in the
    // checkbox key with spaces replaced by underscores, which is not
    // reversible: `create argus_feed content` and a hypothetical `create argus
    // feed content` produce the same key. That was harmless while the grid
    // rendered only the kernel's 21 names and stopped being harmless the moment
    // plugin permissions appeared, since plugin content permissions routinely
    // contain underscores. The name now travels as a value, where nothing has
    // to be escaped out of it.
    //
    // Reading the rendered set from the form rather than recomputing it is
    // deliberate too: it is the set the administrator actually saw, so it stays
    // correct even if a plugin was enabled or disabled between the render and
    // the save.
    //
    // Every index that came is read, not a run from 0: a site's page numbers
    // its locked boxes too and posts nothing for them.
    let mut rendered: Vec<(usize, String)> = submitted
        .iter()
        .filter_map(|(key, name)| {
            let index = key.strip_prefix("permname_")?.parse().ok()?;
            Some((index, name.clone()))
        })
        .collect();
    rendered.sort();

    // On a site's own host the page posts only the boxes it let the person
    // change, so the tool is given all of it, and refuses a request that was
    // made by hand.
    if people::site().is_none()
        && let Err(response) = keep_what_the_grid_offers(&state, &current_user, &mut rendered).await
    {
        return response;
    }

    // Scoped to what the form rendered: a permission this screen never
    // showed is left exactly as it was, granted or not. Replacing the whole
    // set here is what deleted 29 plugin grants across every role on a
    // 0.102.0 site.
    //
    // Every role's grants and their events commit together: a save that
    // cannot record a change makes none.
    let desired: Vec<serde_json::Value> = roles
        .iter()
        .map(|role| {
            let wanted: Vec<&String> = rendered
                .iter()
                .filter(|(index, _)| submitted.contains_key(&format!("perm_{index}_{role}")))
                .map(|(_, name)| name)
                .collect();
            serde_json::json!({ "id": role, "permissions": wanted })
        })
        .collect();
    let within: Vec<&String> = rendered.iter().map(|(_, name)| name).collect();
    let input = serde_json::json!({ "roles": desired, "within": within });
    if let Err(e) = web_tool::run(
        &state,
        current_user.id,
        role_ops::ROLE_PERMISSIONS_SET,
        input,
    )
    .await
    {
        return role_refusal(&e, "Failed to save permissions.");
    }

    admin_form::submitted(&state, &current_user, &form_state, &posted).await;
    tracing::info!(rendered = rendered.len(), "permissions updated");
    let back = match roles.first() {
        Some(role) if people::site().is_some() => permissions_url(*role),
        _ => PERMISSIONS_PATH.to_string(),
    };
    Redirect::to(&back).into_response()
}

/// Drop from `rendered`, what a post of the network's grid says it showed,
/// the names the actor cannot change there.
async fn keep_what_the_grid_offers(
    state: &AppState,
    current_user: &User,
    rendered: &mut Vec<(usize, String)>,
) -> Result<(), Response> {
    // Two filters on what the form claims it rendered, both of which leave a
    // dropped permission exactly as it was on every role.
    //
    // A name the grid does not know is dropped for everyone, administrators
    // included: this screen can only have rendered names from
    // `grid_permissions`, so anything else was typed into the request, and it
    // is not a permission anything checks.
    //
    // A permission the actor does not hold is dropped for a non-administrator, so
    // it is neither granted nor revoked on any role: the grid is the
    // `plan_role_membership` rule applied one box at a time.
    let known: std::collections::HashSet<String> = grid_permissions(state)
        .await
        .into_iter()
        .map(|p| p.name)
        .collect();
    let authority = match Authority::of(state, current_user).await {
        Ok(authority) => authority,
        Err(e) => {
            tracing::error!(error = %e, actor = %current_user.id, "failed to load the actor's permissions; the grid was not saved");
            return Err(Redirect::to(PERMISSIONS_PATH).into_response());
        }
    };
    let mut unknown = Vec::new();
    let mut refused = Vec::new();
    rendered.retain(|(_, name)| {
        if !known.contains(name) {
            unknown.push(name.clone());
            false
        } else if !authority.covers(std::iter::once(name)) {
            refused.push(name.clone());
            false
        } else {
            true
        }
    });
    if !unknown.is_empty() {
        tracing::warn!(
            actor = %current_user.id,
            permissions = ?unknown,
            "ignored permission names the grid does not render"
        );
    }
    if !refused.is_empty() {
        tracing::warn!(
            actor = %current_user.id,
            permissions = ?refused,
            "refused grid changes to permissions the actor does not hold"
        );
    }

    Ok(())
}

/// The routes this module serves under `/user` (`super::account`).
pub(crate) const ACCOUNT_ROUTES: &[super::account::AccountRoute] =
    &[super::account::AccountRoute {
        path: "/user/{id}/cancel",
        param: super::account::Param::Uuid,
        methods: || get(cancel_form_page).post(cancel_submit.erased()),
    }];

/// Build the router for admin user, role, and permission routes.
pub fn router() -> Router<AppState> {
    super::account::serve(Router::new(), ACCOUNT_ROUTES)
        .route("/admin/people", get(list_users))
        .route(
            "/admin/people/add",
            get(add_user_form).post(add_user_submit.erased()),
        )
        .route(
            "/admin/people/{id}/edit",
            get(edit_user_form).post(edit_user_submit.erased()),
        )
        .route(
            "/admin/people/{id}/delete",
            get(delete_user_form).post(delete_user.erased()),
        )
        .route(
            "/admin/people/{id}/cancel",
            get(cancel_form).post(cancel_submit.erased()),
        )
        .route("/admin/people/{id}/unlock", post(unlock_user))
        .route(
            "/admin/people/{id}/second-factor/reset",
            post(reset_second_factor),
        )
        .route(
            "/admin/people/{id}/password-reset",
            post(send_password_reset),
        )
        .route("/admin/people/roles", get(list_roles))
        .route(
            "/admin/people/roles/add",
            get(add_role_form).post(add_role_submit.erased()),
        )
        .route(
            "/admin/people/roles/{id}/edit",
            get(edit_role_form).post(edit_role_submit.erased()),
        )
        .route(
            "/admin/people/roles/{id}/delete",
            get(delete_role_form).post(delete_role.erased()),
        )
        .route(
            "/admin/people/permissions",
            get(permissions_matrix).post(save_permissions.erased()),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A missing account is the page's 404; a failed lookup is a logged 500,
    /// never passed off as a missing account.
    #[test]
    fn a_target_lookup_tells_a_missing_account_from_a_database_failure() {
        let id = uuid::Uuid::now_v7();
        let missing = found_target(Ok(None), id).err().map(|r| r.status());
        assert_eq!(missing, Some(axum::http::StatusCode::NOT_FOUND));
        let failed = found_target(Err(anyhow::anyhow!("connection reset")), id)
            .err()
            .map(|r| r.status());
        assert_eq!(failed, Some(axum::http::StatusCode::INTERNAL_SERVER_ERROR));
    }

    /// The people list's default sort is served by its index: the collation
    /// the migration creates is the one `natural!` names, and the index's
    /// expression is `USER_SORTS`' name SQL.
    #[test]
    fn the_name_sort_is_the_natural_index_expression() {
        let collation =
            include_str!("../../migrations/20261218000001_trovato_natural_collation.sql");
        let index = include_str!("../../migrations/20261218000002_users_name_natural_index.sql");
        let name_sql = USER_SORTS
            .iter()
            .find(|(k, _)| *k == "name")
            .map(|(_, sql)| *sql)
            .unwrap_or_default();
        let named = super::super::admin_list::natural!("x")
            .strip_prefix("x COLLATE ")
            .unwrap_or_default();
        assert_eq!(named, "trovato_natural");
        assert!(
            collation.contains(&format!(
                "CREATE COLLATION IF NOT EXISTS {named} (provider = icu, locale = 'und-u-kn-true')"
            )),
            "{collation}"
        );
        assert_eq!(name_sql, "lower(name) COLLATE trovato_natural");
        assert!(index.starts_with("-- no-transaction\n"), "{index}");
        assert!(
            index.contains(&format!(
                "CREATE INDEX CONCURRENTLY idx_users_name_natural ON users (({name_sql}));"
            )),
            "{index}"
        );
    }
}
