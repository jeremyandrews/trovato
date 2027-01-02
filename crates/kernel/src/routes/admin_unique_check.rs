//! The check of a field that is to be unique, on the field's own page
//! ([`crate::content::unique_check`]): how far it is, which items hold a value twice, and
//! the buttons that check again or cancel.
//!
//! Who administers the type sees it. A value shows only as that person may see it: what
//! the field's access or an item's own keeps from them is counted.

use axum::{
    extract::{Form, Path, State},
    response::{IntoResponse, Redirect, Response},
};
use serde::Serialize;
use tower_sessions::Session;

use super::admin_content_type::require_type_admin;
use super::admin_form;
use super::flash;
use crate::content::kind;
use crate::content::submission::PostedForm;
use crate::content::unique_check::{self, State as CheckState, UniqueCheck};

use crate::form::{Form as KernelForm, FormElement};
use crate::models::{Item, User};
use crate::state::AppState;
use crate::tap::UserContext;
use crate::tools::content_type_ops;

const AGAIN_FORM: &str = "unique_check_again";
const CANCEL_FORM: &str = "unique_check_cancel";

/// The forms for the check of the type as other sites read it, and the value that says so.
const OTHERS_AGAIN_FORM: &str = "unique_check_again_others";
const OTHERS_CANCEL_FORM: &str = "unique_check_cancel_others";
const OTHER_SITES: &str = "other_sites";

/// An item in the list.
#[derive(Debug, Serialize)]
struct HolderView {
    title: String,
    href: String,
    /// The value is in a version of it that waits in a stage.
    in_stage: bool,
}

/// A value several items hold.
#[derive(Debug, Serialize)]
struct ValueView {
    value: String,
    /// The site's name, where the list has more than one site's.
    site: Option<String>,
    items: Vec<HolderView>,
    hidden: usize,
    more: bool,
}

/// What the field's page shows of its check.
#[derive(Debug, Serialize)]
pub(super) struct Panel {
    checking: bool,
    /// Whether it has walked an item yet.
    begun: bool,
    /// Whether it is of the sites that have not changed the type, as this one has.
    of_others: bool,
    checked: i64,
    /// Whether this page may check again or cancel.
    ours: bool,
    total: i64,
    values: Vec<ValueView>,
    hidden: usize,
    /// Whether there are more values than the list holds.
    more: bool,
    again_form: Option<String>,
    cancel_form: Option<String>,
}

fn field_path(type_name: &str, field: &str) -> String {
    format!("/admin/structure/types/{type_name}/fields/{field}/edit")
}

/// The panel of `check`, for `user`; `of_others` when this site has a type of its own
/// and the check is of the one other sites read.
///
/// # Errors
///
/// The page to answer with when it cannot be drawn.
pub(super) async fn panel(
    state: &AppState,
    session: &Session,
    user: &User,
    viewer: &UserContext,
    check: &UniqueCheck,
    of_others: bool,
) -> Result<Panel, Response> {
    let checking = check.state() == CheckState::Checking;
    let ours = check.is_ours();
    let mut panel = Panel {
        checking,
        begun: check.has_begun(),
        of_others,
        // How many items other sites have is not for one of them.
        checked: if ours { check.checked } else { 0 },
        ours,
        total: 0,
        values: Vec::new(),
        hidden: 0,
        more: false,
        again_form: None,
        cancel_form: None,
    };
    if !checking {
        let found = unique_check::duplicates(state, viewer, check)
            .await
            .map_err(|e| {
                tracing::error!(error = %e, "failed to list the values held twice");
                super::helpers::render_server_error("Failed to load the field.")
            })?;
        panel.total = found.total;
        panel.hidden = found.hidden;
        panel.more = found.total > i64::from(unique_check::LISTED);
        let sites: std::collections::BTreeSet<_> = found.values.iter().map(|v| v.site).collect();
        for one in found.values {
            let site = if sites.len() > 1 || of_others {
                crate::models::tenant::Tenant::find_by_id(state.db(), one.site)
                    .await
                    .ok()
                    .flatten()
                    .map(|site| site.name)
            } else {
                None
            };
            let mut items = Vec::new();
            for holder in &one.items {
                items.push(HolderView {
                    title: holder.item.title.clone(),
                    href: href(state, viewer, &holder.item).await,
                    in_stage: holder.in_stage,
                });
            }
            panel.values.push(ValueView {
                value: shown(&one.value),
                site,
                items,
                hidden: one.hidden,
                more: one.more,
            });
        }
    }
    if ours {
        let path = field_path(&check.item_type, &check.field);
        let (again, cancel) = match of_others {
            true => (OTHERS_AGAIN_FORM, OTHERS_CANCEL_FORM),
            false => (AGAIN_FORM, CANCEL_FORM),
        };
        let form_of = |id: &str| match of_others {
            true => {
                KernelForm::new(id).element(OTHER_SITES, FormElement::hidden().default_value("1"))
            }
            false => KernelForm::new(id),
        };
        if !checking {
            let form = form_of(again)
                .action(format!("{path}/check-again"))
                .element("op", FormElement::submit("Check again"));
            panel.again_form = Some(admin_form::render(state, session, user, form, &[]).await?);
        }
        let form = form_of(cancel)
            .action(format!("{path}/check-cancel"))
            .element(
                "op",
                FormElement::submit("Cancel the check").attribute("class", "button--secondary"),
            );
        panel.cancel_form = Some(admin_form::render(state, session, user, form, &[]).await?);
    }
    Ok(panel)
}

/// A stored value as a line of text.
fn shown(value: &serde_json::Value) -> String {
    use serde_json::Value;
    let inner = ["value", "uri", "target_item"]
        .iter()
        .find_map(|key| value.get(*key).filter(|v| !v.is_null()))
        .unwrap_or(value);
    match inner {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// Where the viewer finds `item`.
async fn href(state: &AppState, viewer: &UserContext, item: &Item) -> String {
    let id = item.id;
    match item.kind {
        kind::CONTENT_CODE => format!("/item/{id}"),
        kind::COMMENT_CODE => format!("/admin/content/comments/{id}/edit"),
        kind::PROFILE_CODE => format!("/user/{}", item.author_id),
        kind::TAG_CODE => format!("/admin/structure/tags/{id}/edit"),
        _ => {
            super::translation_home::Home::of(state, viewer, item)
                .await
                .original
        }
    }
}

/// Check the field again.
///
/// POST /admin/structure/types/{type}/fields/{field}/edit/check-again
pub(super) async fn check_again(
    State(state): State<AppState>,
    session: Session,
    Path((type_name, field)): Path<(String, String)>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let of = (type_name, field);
    let tool = content_type_ops::UNIQUE_CHECK_AGAIN;
    let said = "The field is being checked again.";
    answer(
        &state,
        &session,
        of,
        PostedForm(pairs),
        [AGAIN_FORM, OTHERS_AGAIN_FORM],
        tool,
        said,
    )
    .await
}

/// Stop the check, or forget what it found.
///
/// POST /admin/structure/types/{type}/fields/{field}/edit/check-cancel
pub(super) async fn check_cancel(
    State(state): State<AppState>,
    session: Session,
    Path((type_name, field)): Path<(String, String)>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let of = (type_name, field);
    let tool = content_type_ops::UNIQUE_CHECK_CANCEL;
    let said = "The check is cancelled. Items may have the same value in this field.";
    answer(
        &state,
        &session,
        of,
        PostedForm(pairs),
        [CANCEL_FORM, OTHERS_CANCEL_FORM],
        tool,
        said,
    )
    .await
}

/// Run `tool` on the field for the posted form, of the two ids `forms` the second when it is
/// of the sites that have not changed the type, say `said` and show the field.
async fn answer(
    state: &AppState,
    session: &Session,
    (type_name, field): (String, String),
    posted: PostedForm,
    forms: [&str; 2],
    tool: &str,
    said: &'static str,
) -> Response {
    let user = match require_type_admin(state, session, Some(&type_name)).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let other_sites = posted.contains(OTHER_SITES);
    let form_id = forms[usize::from(other_sites)];
    let form_state =
        match admin_form::check(state, session, &user, &posted, form_id, Vec::new()).await {
            Ok(form_state) => form_state,
            Err(Ok(errors)) => return admin_form::refused(&errors),
            Err(Err(response)) => return response,
        };
    let input = serde_json::json!({ "content_type": type_name, "field": field, "other_sites": other_sites });
    match super::web_tool::run(state, user.id, tool, input).await {
        Ok(_) => {
            admin_form::submitted(state, &user, &form_state, &posted).await;
            flash::set(session, flash::Level::Status, said).await;
        }
        // It ended, or somebody else was first: the page says how it is.
        Err(crate::tools::ToolError::NotFound { .. }) => {}
        // Somebody saves many items: nothing was changed, and this says to try again.
        Err(crate::tools::ToolError::Unavailable { .. }) => {
            flash::set(
                session,
                flash::Level::Warning,
                unique_check::Busy.to_string(),
            )
            .await;
        }
        // A field of a profile that was closed since.
        Err(crate::tools::ToolError::InvalidInput { .. }) => {
            let why = crate::content::profile_kind::UNIQUE_AND_CLOSED;
            flash::set(session, flash::Level::Warning, why).await;
        }
        Err(error @ crate::tools::ToolError::Internal) => {
            return super::web_tool::failure(&error, "The check could not be changed.");
        }
        Err(error) => {
            return super::web_tool::refusal(&error, "You cannot change this check.");
        }
    }
    Redirect::to(&field_path(&type_name, &field)).into_response()
}
