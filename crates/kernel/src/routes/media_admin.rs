//! Media add, edit and delete in the admin pages (BG15 part 9).
//!
//! - `/admin/content/media/add` lists the media types the viewer may create;
//!   each leads to `/admin/content/media/add/{type}`, the ordinary item form of
//!   the type with the file upload as its source field's widget. The add and
//!   edit forms are `admin_content`'s, under the library's addresses
//!   (`admin_content::Place`); the edit page shows "used in" below the form
//!   ([`used_in_view`]).
//! - `/admin/content/media/{id}/delete` confirms one delete. A media item a
//!   published Live item or an open stage revision uses is refused, naming up
//!   to ten of the items using it that the viewer may view; a holder of
//!   `administer media` may tick "delete even if used". A use by an unpublished
//!   item does not block, and the confirmation names it.
//! - `/admin/content/media/bulk` confirms the delete of the rows ticked on a
//!   page of the library's table (at most one page, 50), naming those in use,
//!   which are skipped unless forced; `/admin/content/media/bulk/delete` then
//!   deletes each in its own transaction.
//!
//! Every delete is the `media_delete` tool
//! ([`crate::content::media_usage::delete`]), called through the invoker.

use std::collections::HashSet;

use axum::Router;
use axum::extract::{Form, Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use serde::Serialize;
use tower_sessions::Session;
use uuid::Uuid;

use super::admin_form;
use super::admin_nav::AdminText;
use super::flash;
use super::helpers::{
    admin_user_context, render_admin_template, render_forbidden, render_not_found,
    render_server_error, require_login,
};
use crate::access::media::ADMINISTER_MEDIA;
use crate::content::media_usage::{self, UseCursor, UseRow, Uses};
use crate::content::submission::PostedForm;
use crate::form::{Form as BuiltForm, FormElement};
use crate::models::Item;
use crate::routes::routing::{Erase as _, get, post};
use crate::state::AppState;
use crate::tap::UserContext;
use crate::tools::ToolError;

/// The library, under which every media page is.
pub(crate) const LIBRARY: &str = "/admin/content/media";

/// The form on the page that confirms one delete.
const DELETE_FORM_ID: &str = "media_delete_form";

/// The form the library's table rows join to be deleted together.
pub(crate) const BULK_FORM_ID: &str = "media_bulk_form";

/// The form that confirms a bulk delete.
const BULK_DELETE_FORM_ID: &str = "media_bulk_delete_form";

/// Where the library's bulk form posts.
pub(crate) const BULK_PATH: &str = "/admin/content/media/bulk";

/// How many rows one bulk delete takes: one page of the library.
const BULK_MAX: usize = crate::content::media_library::PER_PAGE;

/// Mount the media add chooser, delete and bulk delete routes.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/admin/content/media/add", get(add_chooser))
        .route(
            "/admin/content/media/{id}/delete",
            get(delete_page).post(delete_media.erased()),
        )
        .route("/admin/content/media/bulk", post(bulk_confirm))
        .route("/admin/content/media/bulk/delete", post(bulk_delete))
}

/// Whether `viewer` may delete some media item.
pub(crate) fn may_delete_media(viewer: &UserContext) -> bool {
    use crate::access::media::{DELETE_ANY_MEDIA, DELETE_OWN_MEDIA};
    viewer.is_admin()
        || viewer.can(ADMINISTER_MEDIA)
        || viewer.can(DELETE_ANY_MEDIA)
        || viewer.can(DELETE_OWN_MEDIA)
}

// =============================================================================
// The chooser
// =============================================================================

/// One media type the chooser offers.
#[derive(Debug, Serialize)]
struct Offered {
    machine_name: String,
    label: String,
    description: String,
}

/// The media types the viewer may create, each a link to its add form.
///
/// GET /admin/content/media/add
async fn add_chooser(State(state): State<AppState>, session: Session) -> Response {
    let user = match require_login(&state, &session).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let viewer = admin_user_context(&state, &user).await;
    let mut offered = Vec::new();
    for (definition, _) in state.content_types().media_types() {
        match state
            .items()
            .may_create_type(&definition.machine_name, &viewer)
            .await
        {
            Ok(true) => offered.push(Offered {
                machine_name: definition.machine_name.clone(),
                label: definition.label.clone(),
                description: definition.description.clone(),
            }),
            Ok(false) => {}
            Err(e) => {
                tracing::error!(error = %format!("{e:#}"), "failed to decide who may create media");
                return render_server_error("Failed to load the media types.");
            }
        }
    }
    if offered.is_empty() && !viewer.is_admin() {
        return render_forbidden("You do not have permission to view this page.");
    }
    let mut context = tera::Context::new();
    context.insert("media_types", &offered);
    context.insert("path", "/admin/content/media/add");
    render_admin_template(&state, &viewer, "admin/media-add-select.html", context).await
}

// =============================================================================
// Used in
// =============================================================================

/// What the edit page of a media item shows of its uses.
#[derive(Debug, Serialize)]
pub(crate) struct UsedInView {
    /// The uses of this page the viewer may see.
    rows: Vec<UseRow>,
    /// The next page's address; empty on the last.
    next_url: String,
    /// The first page's address; empty on the first.
    first_url: String,
    /// How many uses of this page are left out: for `administer media` alone.
    #[serde(skip_serializing_if = "Option::is_none")]
    hidden: Option<usize>,
    /// How many uses the media item has: for `administer media` alone.
    #[serde(skip_serializing_if = "Option::is_none")]
    count: Option<i64>,
}

/// The page of `media`'s uses after `after` that `viewer` may see, with its
/// links, and for a holder of `administer media` the count and how many it
/// left out.
///
/// # Errors
///
/// A statement's or an access check's failure.
pub(crate) async fn used_in_view(
    state: &AppState,
    viewer: &UserContext,
    media: &Item,
    after: Option<&UseCursor>,
) -> anyhow::Result<UsedInView> {
    let page = media_usage::used_in(
        state,
        viewer,
        media.id,
        after,
        media_usage::USED_IN_PER_PAGE,
    )
    .await?;
    let administers = viewer.is_admin() || viewer.can(ADMINISTER_MEDIA);
    let count = if administers {
        Some(
            crate::aggregate::value(
                state.db(),
                crate::aggregate::MEDIA_USES,
                &media.id.to_string(),
                crate::aggregate::ALL,
            )
            .await?,
        )
    } else {
        None
    };
    let edit = format!("{LIBRARY}/{}/edit", media.id);
    Ok(UsedInView {
        rows: page.rows,
        next_url: page
            .next
            .map(|next| format!("{edit}?uses_after={}#used-in", next.token()))
            .unwrap_or_default(),
        first_url: if after.is_some() {
            format!("{edit}#used-in")
        } else {
            String::new()
        },
        hidden: administers.then_some(page.hidden),
        count,
    })
}

// =============================================================================
// Delete
// =============================================================================

/// The media item `id` and the signed in user, when the user may delete it.
async fn delete_gate(
    state: &AppState,
    session: &Session,
    id: Uuid,
) -> Result<(crate::models::User, UserContext, Item), Response> {
    let user = require_login(state, session).await?;
    let viewer = admin_user_context(state, &user).await;
    let item = match state.items().load_shown(id).await {
        Ok(Some(item)) if item.kind == crate::content::kind::MEDIA_CODE => item,
        Ok(_) => return Err(render_not_found()),
        Err(e) => {
            tracing::error!(error = %format!("{e:#}"), "failed to load a media item");
            return Err(render_server_error("The media item could not be read."));
        }
    };
    match state.items().check_access(&item, "delete", &viewer).await {
        Ok(true) => Ok((user, viewer, item)),
        Ok(false) => Err(render_forbidden(
            "You do not have permission to delete this media item.",
        )),
        Err(e) => {
            tracing::error!(error = %format!("{e:#}"), "failed to check a media delete");
            Err(render_server_error(
                "The media item's access could not be checked.",
            ))
        }
    }
}

/// The delete form of `item`: the force box for whoever may force a used one,
/// the button unless it is used and they may not, and Cancel.
fn delete_form(item: &Item, uses: &Uses, may_force: bool, text: &AdminText) -> BuiltForm {
    let mut form = BuiltForm::new(DELETE_FORM_ID).action(format!("{LIBRARY}/{}/delete", item.id));
    if uses.blocks() && may_force {
        form = form.element(
            "force",
            FormElement::checkbox()
                .title("Delete even if used")
                .description(
                    "The items that use it keep a reference to nothing, which their pages skip.",
                )
                .weight(0),
        );
    }
    let cancel = format!(
        r#"<a href="{LIBRARY}/{}/edit" class="button button--secondary">{}</a>"#,
        item.id,
        text.html("Cancel", &[])
    );
    let element = if uses.blocks() && !may_force {
        FormElement::markup(cancel)
    } else {
        FormElement::submit("Delete")
            .attribute("class", "button--danger")
            .suffix(cancel)
    };
    form.element("op", element.weight(10))
}

/// The confirmation of one delete, or its refusal: answered with `status`, and
/// `message` above it when a post was refused.
async fn render_delete(
    state: &AppState,
    session: &Session,
    user: &crate::models::User,
    viewer: &UserContext,
    item: &Item,
    status: StatusCode,
    refused: bool,
) -> Response {
    let (uses, users) = match tokio::try_join!(
        media_usage::uses(state.db(), item.id),
        media_usage::named_users(state, viewer, item.id)
    ) {
        Ok(found) => found,
        Err(e) => {
            tracing::error!(error = %format!("{e:#}"), "failed to read a media item's uses");
            return render_server_error("The media item's uses could not be read.");
        }
    };
    let may_force = media_usage::may_force(viewer);
    let path = format!("{LIBRARY}/{}/delete", item.id);
    let text = AdminText::for_page(state, viewer, &path).await;
    let form = delete_form(item, &uses, may_force, &text);
    let form_html = match admin_form::render(state, session, user, form, &[]).await {
        Ok(html) => html,
        Err(response) => return response,
    };
    let mut context = tera::Context::new();
    context.insert("item", item);
    context.insert("uses", &uses);
    context.insert("users", &users);
    context.insert("may_force", &may_force);
    context.insert("refused", &refused);
    context.insert(
        "used_in_url",
        &format!("{LIBRARY}/{}/edit#used-in", item.id),
    );
    context.insert("form", &form_html);
    context.insert("path", &path);
    let mut response =
        render_admin_template(state, viewer, "admin/media-delete.html", context).await;
    if response.status() == StatusCode::OK {
        *response.status_mut() = status;
    }
    response
}

/// Confirm deleting one media item, or say why it may not be.
///
/// GET /admin/content/media/{id}/delete
async fn delete_page(
    State(state): State<AppState>,
    session: Session,
    Path(id): Path<Uuid>,
) -> Response {
    let (user, viewer, item) = match delete_gate(&state, &session, id).await {
        Ok(gated) => gated,
        Err(refusal) => return refusal,
    };
    render_delete(
        &state,
        &session,
        &user,
        &viewer,
        &item,
        StatusCode::OK,
        false,
    )
    .await
}

/// Delete one media item, from its confirmation's form.
///
/// POST /admin/content/media/{id}/delete
async fn delete_media(
    State(state): State<AppState>,
    session: Session,
    Path(id): Path<Uuid>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let (user, viewer, item) = match delete_gate(&state, &session, id).await {
        Ok(gated) => gated,
        Err(refusal) => return refusal,
    };
    let form_state =
        match admin_form::check(&state, &session, &user, &posted, DELETE_FORM_ID, Vec::new()).await
        {
            Ok(form_state) => form_state,
            Err(Ok(errors)) => return admin_form::refused(&errors),
            Err(Err(response)) => return response,
        };
    let force = posted.get("force") == Some("1");
    let input = serde_json::json!({ "id": id, "force": force });
    match super::web_tool::run(&state, user.id, "media_delete", input).await {
        Ok(_) => {
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            let msg = crate::i18n::UiMessage::new("Media item {title} has been deleted.")
                .arg("title", item.title.clone());
            flash::set(&session, flash::Level::Status, msg).await;
            Redirect::to(LIBRARY).into_response()
        }
        Err(ToolError::Conflict { .. }) => {
            render_delete(
                &state,
                &session,
                &user,
                &viewer,
                &item,
                StatusCode::CONFLICT,
                true,
            )
            .await
        }
        Err(e @ (ToolError::NotFound { .. } | ToolError::Forbidden { .. })) => {
            super::web_tool::refusal(&e, "You do not have permission to delete this media item.")
        }
        Err(e) => {
            tracing::error!(error = %e, "failed to delete a media item");
            super::web_tool::failure(&e, "Failed to delete the media item.")
        }
    }
}

// =============================================================================
// Bulk delete
// =============================================================================

/// The form the library's table rows join through their `form` attribute: its
/// one button.
pub(crate) fn bulk_form() -> BuiltForm {
    BuiltForm::new(BULK_FORM_ID).action(BULK_PATH).element(
        "op",
        FormElement::submit("Delete selected").attribute("class", "button--danger"),
    )
}

/// One row a bulk delete confirms.
#[derive(Debug, Serialize)]
struct BulkRow {
    id: Uuid,
    title: String,
    /// Whether a published item or an open stage revision uses it.
    blocked: bool,
    /// Whether an unpublished item uses it.
    unpublished: bool,
    /// Up to ten items the viewer may view that use it, when anything does.
    users: Vec<UseRow>,
}

/// The media items `posted` ticks that `viewer` may delete, at most
/// [`BULK_MAX`], each once, in the order they were ticked.
async fn ticked(
    state: &AppState,
    viewer: &UserContext,
    posted: &PostedForm,
) -> anyhow::Result<Vec<Item>> {
    let mut seen = HashSet::new();
    let ids: Vec<Uuid> = posted
        .values_of("ids")
        .into_iter()
        .filter_map(|id| id.parse().ok())
        .filter(|id| seen.insert(*id))
        .take(BULK_MAX)
        .collect();
    let mut found: std::collections::HashMap<Uuid, Item> = Item::find_by_ids(state.db(), &ids)
        .await?
        .into_iter()
        .map(|item| (item.id, item))
        .collect();
    let mut items = Vec::new();
    for id in ids {
        let Some(item) = found.remove(&id) else {
            continue;
        };
        if item.kind == crate::content::kind::MEDIA_CODE
            && state.items().check_access(&item, "delete", viewer).await?
        {
            items.push(item);
        }
    }
    Ok(items)
}

/// Confirm the delete of the ticked rows, naming those in use.
///
/// POST /admin/content/media/bulk
async fn bulk_confirm(
    State(state): State<AppState>,
    session: Session,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_login(&state, &session).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let viewer = admin_user_context(&state, &user).await;
    if !may_delete_media(&viewer) {
        return render_forbidden("You do not have permission to delete media.");
    }
    if let Err(refused) =
        admin_form::check(&state, &session, &user, &posted, BULK_FORM_ID, Vec::new()).await
    {
        return match refused {
            Ok(errors) => admin_form::refused(&errors),
            Err(response) => response,
        };
    }
    let items = match ticked(&state, &viewer, &posted).await {
        Ok(items) => items,
        Err(e) => {
            tracing::error!(error = %format!("{e:#}"), "failed to read the ticked media");
            return render_server_error("The selected media could not be read.");
        }
    };
    if items.is_empty() {
        flash::set(
            &session,
            flash::Level::Warning,
            "Select the media items to delete.",
        )
        .await;
        return Redirect::to(&format!("{LIBRARY}?display=table")).into_response();
    }
    let mut rows = Vec::with_capacity(items.len());
    for item in &items {
        let uses = match media_usage::uses(state.db(), item.id).await {
            Ok(uses) => uses,
            Err(e) => {
                tracing::error!(error = %format!("{e:#}"), "failed to read a media item's uses");
                return render_server_error("The selected media could not be read.");
            }
        };
        let users = if uses.any() {
            match media_usage::named_users(&state, &viewer, item.id).await {
                Ok(users) => users,
                Err(e) => {
                    tracing::error!(error = %format!("{e:#}"), "failed to read a media item's uses");
                    return render_server_error("The selected media could not be read.");
                }
            }
        } else {
            Vec::new()
        };
        rows.push(BulkRow {
            id: item.id,
            title: item.title.clone(),
            blocked: uses.blocks(),
            unpublished: uses.unpublished,
            users,
        });
    }
    let may_force = media_usage::may_force(&viewer);
    let any_blocked = rows.iter().any(|row| row.blocked);
    let path = BULK_PATH;
    let text = AdminText::for_page(&state, &viewer, path).await;
    let hidden: String = rows
        .iter()
        .map(|row| format!(r#"<input type="hidden" name="ids" value="{}">"#, row.id))
        .collect();
    let mut form = BuiltForm::new(BULK_DELETE_FORM_ID)
        .action("/admin/content/media/bulk/delete")
        .element("ids", FormElement::markup(hidden).weight(0));
    if any_blocked && may_force {
        form = form.element(
            "force",
            FormElement::checkbox()
                .title("Delete even if used")
                .description(
                    "The items that use them keep a reference to nothing, which their pages skip.",
                )
                .weight(1),
        );
    }
    form = form.element(
        "op",
        FormElement::submit("Delete")
            .attribute("class", "button--danger")
            .suffix(format!(
                r#"<a href="{LIBRARY}?display=table" class="button button--secondary">{}</a>"#,
                text.html("Cancel", &[])
            ))
            .weight(10),
    );
    let form_html = match admin_form::render(&state, &session, &user, form, &[]).await {
        Ok(html) => html,
        Err(response) => return response,
    };
    let mut context = tera::Context::new();
    context.insert("rows", &rows);
    context.insert("any_blocked", &any_blocked);
    context.insert("may_force", &may_force);
    context.insert("form", &form_html);
    context.insert("path", path);
    render_admin_template(&state, &viewer, "admin/media-bulk-delete.html", context).await
}

/// Delete the confirmed rows, each through the `media_delete` tool in its own
/// transaction; those in use are skipped unless forced.
///
/// POST /admin/content/media/bulk/delete
async fn bulk_delete(
    State(state): State<AppState>,
    session: Session,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_login(&state, &session).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let viewer = admin_user_context(&state, &user).await;
    if !may_delete_media(&viewer) {
        return render_forbidden("You do not have permission to delete media.");
    }
    let form_state = match admin_form::check(
        &state,
        &session,
        &user,
        &posted,
        BULK_DELETE_FORM_ID,
        Vec::new(),
    )
    .await
    {
        Ok(form_state) => form_state,
        Err(Ok(errors)) => return admin_form::refused(&errors),
        Err(Err(response)) => return response,
    };
    let items = match ticked(&state, &viewer, &posted).await {
        Ok(items) => items,
        Err(e) => {
            tracing::error!(error = %format!("{e:#}"), "failed to read the media to delete");
            return render_server_error("The selected media could not be read.");
        }
    };
    let force = posted.get("force") == Some("1");
    let (mut deleted, mut skipped, mut failed) = (0usize, 0usize, 0usize);
    for item in items {
        let input = serde_json::json!({ "id": item.id, "force": force });
        match super::web_tool::run(&state, user.id, "media_delete", input).await {
            Ok(_) => deleted += 1,
            Err(ToolError::Conflict { .. }) => skipped += 1,
            Err(e) => {
                tracing::warn!(item_id = %item.id, error = %e, "a media item of a bulk delete was not deleted");
                failed += 1;
            }
        }
    }
    admin_form::submitted(&state, &user, &form_state, &posted).await;
    let msg = crate::i18n::UiMessage::new("Media items deleted: {deleted}.")
        .arg("deleted", deleted.to_string());
    flash::set(&session, flash::Level::Status, msg).await;
    if skipped > 0 {
        let msg = crate::i18n::UiMessage::new("Media items in use, not deleted: {skipped}.")
            .arg("skipped", skipped.to_string());
        flash::set(&session, flash::Level::Warning, msg).await;
    }
    if failed > 0 {
        let msg = crate::i18n::UiMessage::new("Media items that could not be deleted: {failed}.")
            .arg("failed", failed.to_string());
        flash::set(&session, flash::Level::Error, msg).await;
    }
    Redirect::to(&format!("{LIBRARY}?display=table")).into_response()
}
