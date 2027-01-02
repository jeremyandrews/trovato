//! Admin routes for content item management.

use super::flash;
use crate::routes::routing::{Erase as _, get, post};
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Redirect, Response};
use axum::{Extension, Form, Router};
use tower_sessions::Session;

use crate::content::submission::PostedForm;
use crate::form::FormElement;
use crate::state::AppState;

use super::admin_form;
use super::admin_list::{ListQuery, PER_PAGE};
use super::helpers::{
    admin_user_context, build_local_tasks, render_admin_template, render_error, render_forbidden,
    render_not_found, render_server_error, require_any_permission, require_login,
    require_permission, single_form_field,
};
use super::item_media::ItemPost;

/// Drupal's permission for the content list, without the right to edit
/// everything on it: what an author holds to find their own work.
pub const ACCESS_CONTENT_OVERVIEW: &str = "access content overview";

/// What lets a viewer see and edit every item: the content list shows such a
/// viewer every row, and anyone else only the rows they may open.
pub const EDIT_ANY_CONTENT: &str = "edit any content";
const ADMIN_PAGES: &str = "access administration pages";

/// The content list's bulk form: the action select, the target stage and
/// Apply. The row checkboxes join it through their `form` attribute.
const BULK_FORM_ID: &str = "content_bulk_form";

/// The moderated content list's filter: a GET form with the moderation
/// state select.
const MODERATED_FILTER_FORM_ID: &str = "moderated-filter";

/// The form on the page that confirms deleting one item.
const DELETE_FORM_ID: &str = "content_delete_form";

/// Where the admin pages of an item of a type are: a media item's under the
/// media library (BG15 part 9), every other item's under the content list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    Content,
    Media,
}

impl Place {
    /// The place of the items of `type_name`.
    fn of(state: &AppState, type_name: &str) -> Self {
        if state.content_types().kind_of(type_name) == crate::content::kind::MEDIA_KIND {
            Place::Media
        } else {
            Place::Content
        }
    }

    fn list(self) -> &'static str {
        match self {
            Place::Content => "/admin/content",
            Place::Media => super::media_admin::LIBRARY,
        }
    }

    fn add(self, type_name: &str) -> String {
        format!("{}/add/{type_name}", self.list())
    }

    fn edit(self, id: uuid::Uuid) -> String {
        format!("{}/{id}/edit", self.list())
    }

    fn delete(self, id: uuid::Uuid) -> String {
        format!("{}/{id}/delete", self.list())
    }
}

/// The bulk form, offering `actions` and, when there are any, the stages a
/// move can target. Both option lists are `(value, label)`; the action labels
/// are English sources the form templates translate, the stage labels data.
fn bulk_form(actions: Vec<(String, String)>, stages: &[(String, &str)]) -> crate::form::Form {
    let mut form = crate::form::Form::new(BULK_FORM_ID)
        .action("/admin/content/bulk?confirm=delete")
        .element(
            "action",
            FormElement::select(actions).title("Bulk action").weight(0),
        );
    if !stages.is_empty() {
        // The target of "Move selected to stage"; the other actions ignore
        // it. Each item's move is decided by the editorial workflow.
        form = form.element(
            "stage",
            FormElement::select(
                stages
                    .iter()
                    .map(|(value, label)| (value.clone(), (*label).to_string()))
                    .collect(),
            )
            .data_options()
            .title("Target stage")
            .weight(1),
        );
    }
    // The row checkboxes sit in the listing's table and join the form through
    // their `form` attribute.
    form.associated_input("ids").element(
        "op",
        FormElement::submit("Apply")
            .attribute("class", "button--secondary button--small")
            .weight(10),
    )
}

/// The form that deletes item `id`, with a Cancel link back to the list.
fn delete_form_for(id: uuid::Uuid, cancel: &str) -> crate::form::Form {
    crate::form::Form::new(DELETE_FORM_ID)
        .action(format!("/admin/content/{id}/delete"))
        .element(
            "op",
            FormElement::submit("Delete")
                .attribute("class", "button--danger")
                .suffix(format!(
                    r#"<a href="/admin/content" class="button button--secondary">{cancel}</a>"#
                ))
                .weight(10),
        )
}

/// List all content.
///
/// GET /admin/content
/// The content listing's sortable columns: key and SQL.
const CONTENT_SORTS: &[(&str, &str)] = &[
    ("title", super::admin_list::natural!("lower(title)")),
    ("type", "type"),
    ("status", "status"),
    ("changed", "changed"),
];

async fn list_content(
    State(state): State<AppState>,
    session: Session,
    axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Response {
    let user = match require_any_permission(
        &state,
        &session,
        &[ACCESS_CONTENT_OVERVIEW, EDIT_ANY_CONTENT],
    )
    .await
    {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };

    let type_filter = params
        .get("type")
        .map(|s| s.as_str())
        .filter(|s| !s.is_empty());
    let status_filter = params.get("status").and_then(|s| s.parse::<i16>().ok());
    // A site in more than one language lists each item's language, filters
    // by it and, with content translation on, shows a row per translation
    // (Drupal's content overview). A one-language site pays nothing for it.
    let known_languages = state.known_languages();
    let multilingual = known_languages.len() > 1;
    let translations =
        multilingual && state.is_plugin_enabled(crate::plugin::names::CONTENT_TRANSLATION);
    let language_filter = params
        .get("language")
        .map(String::as_str)
        .filter(|l| multilingual && known_languages.iter().any(|k| k == l));
    let query = ListQuery::from_params(&params);
    let sort = query.sort(CONTENT_SORTS, ("changed", true));
    let like = query.like();
    let viewer = admin_user_context(&state, &user).await;
    // "Changed in stage" (B431), for a holder of `use stages`: the items a
    // stage creates, revises or deletes. Ignored for anyone else, as a
    // `?stage=` is.
    let uses_stages = viewer.can(crate::content::USE_STAGES);
    let changed_in = params
        .get("changed_in")
        .and_then(|s| s.parse::<uuid::Uuid>().ok())
        .filter(|id| uses_stages && *id != crate::models::stage::LIVE_STAGE_ID);

    let (items, total) = match state
        .items()
        .admin_page(
            type_filter,
            status_filter,
            like.as_deref(),
            language_filter,
            translations,
            changed_in,
            &sort.order_by(),
            PER_PAGE,
            query.offset(),
        )
        .await
    {
        Ok(page) => page,
        Err(e) => {
            tracing::error!(error = %e, "failed to list content");
            return render_server_error("Failed to load content.");
        }
    };

    // What this viewer may do with each row. `edit any content` sees every
    // item, as the list always showed it; whoever holds only the overview
    // sees the items they may view, Drupal's content overview under item
    // access, and is offered Edit and Delete only where the item pages would
    // let them. The answers are `check_access`'s, so the list never shows or
    // offers more than the items themselves allow.
    // In a stage the list shows the stage's version of each item it changed
    // (B441): one query for the page, none on Live. It is put over the rows
    // before access is decided, as the item page decides it, so a row is
    // shown, and offered for edit or delete, on the version it shows.
    let mut items = items;
    if let Some(stage) = super::helpers::viewer_stage(&state, &viewer, &session).await
        && let Err(e) = state.items().overlay_pending_page(&mut items, stage).await
    {
        tracing::warn!(error = %e, "failed to read the stage's versions for the content list");
    }
    let editor = viewer.can(EDIT_ANY_CONTENT);
    let admitted = admits_to_edit_form(&viewer);
    let deleter = viewer.can("delete any content");
    let mut shown = Vec::with_capacity(items.len());
    let mut operations: std::collections::HashMap<String, serde_json::Value> =
        std::collections::HashMap::new();
    for item in items {
        if !editor && !allowed(&state, &item, "view", &viewer).await {
            continue;
        }
        // The admin form where the viewer is admitted to it, else the item
        // page's. `edit any content` is offered without a decision per row, as
        // before; the form asks it when opened.
        let edit = if editor {
            Some("admin")
        } else {
            allowed(&state, &item, "edit", &viewer)
                .await
                .then_some(if admitted { "admin" } else { "item" })
        };
        let delete = deleter || allowed(&state, &item, "delete", &viewer).await;
        // The confirmation screen needs `view` on the source, which an editor's
        // row is not checked for above, so the link is offered on both.
        let clone =
            may_clone(&viewer, &item.item_type) && allowed(&state, &item, "view", &viewer).await;
        operations.insert(
            item.id.to_string(),
            serde_json::json!({ "edit": edit, "translate": editor, "delete": delete, "clone": clone }),
        );
        shown.push(item);
    }
    let items = shown;

    // Each shown item's translations, in one query, as rows under it: only
    // those in the filtered language when the list is filtered by one.
    let mut translation_rows: std::collections::HashMap<String, Vec<serde_json::Value>> =
        std::collections::HashMap::new();
    if translations && !items.is_empty() {
        let ids: Vec<uuid::Uuid> = items.iter().map(|i| i.id).collect();
        match state.items().translations_of(&ids).await {
            Ok(rows) => {
                for (item_id, language, title) in rows {
                    if language_filter.is_some_and(|l| l != language) {
                        continue;
                    }
                    translation_rows
                        .entry(item_id.to_string())
                        .or_default()
                        .push(serde_json::json!({ "language": language, "title": title }));
                }
            }
            Err(e) => tracing::warn!(error = %e, "translations for the content list failed"),
        }
    }
    // The site's language names, for the column and the filter.
    let language_names: std::collections::BTreeMap<String, String> = if multilingual {
        crate::models::Language::list_all(state.db())
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|l| (l.id, l.label))
            .collect()
    } else {
        std::collections::BTreeMap::new()
    };

    // The authors' names, through the user cache: one statement at most for
    // the page's uncached accounts together, never one per author.
    let author_ids: Vec<uuid::Uuid> = items.iter().map(|i| i.author_id).collect();
    let authors: std::collections::HashMap<String, String> = state
        .users()
        .find_many(&author_ids)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|(id, user)| (id.to_string(), user.name))
        .collect();

    let content_types = state.content_types().list_all().await;

    // Every stage, for the Stage column, and the targets the bulk move offers:
    // the stages the viewer may move some item to, by the rule that decides
    // each move (`ItemService::stages_movable_to`). Each selected item's move
    // is still decided when the action runs.
    let (stages, move_targets) = match state.items().stage_view().await {
        Ok(view) => (
            view.stages().to_vec(),
            crate::content::ItemService::stages_movable_to(&view, &viewer),
        ),
        Err(e) => {
            tracing::warn!(error = %e, "stage list for the bulk move failed");
            (Vec::new(), Vec::new())
        }
    };

    // The Stage column (B431), for a holder of `use stages`: where each row
    // lives, the stages that change it and whether a publish will ask for a
    // decision on it. One query for the page (`item_stage_status`), never
    // one per row.
    let stage_cells = if uses_stages {
        let ids: Vec<uuid::Uuid> = items.iter().map(|i| i.id).collect();
        let status = state
            .stage()
            .item_stage_status(&ids, &viewer)
            .await
            .unwrap_or_else(|e| {
                tracing::warn!(error = %e, "could not read where the listed items are staged");
                crate::stage::ItemStageStatus::default()
            });
        Some(stage_cells_of(&items, &stages, &status))
    } else {
        None
    };

    let mut context = tera::Context::new();
    context.insert("items", &items);
    context.insert("operations", &operations);
    // Each row's state, as every listing shows one (`ListState`).
    let states: std::collections::HashMap<String, super::admin_list::StateView> = items
        .iter()
        .map(|i| {
            (
                i.id.to_string(),
                super::admin_list::ListState::of_item(i.status).view(),
            )
        })
        .collect();
    context.insert("states", &states);
    context.insert("show_stage", &stage_cells.is_some());
    context.insert("stage_cells", &stage_cells.unwrap_or_default());
    context.insert("authors", &authors);
    context.insert("content_types", &content_types);
    // The bulk select's options, from the registry: only the actions the
    // viewer may take, the same question the bulk handler asks again. The labels
    // are English sources the form templates translate. A move is offered
    // only when there is a stage the viewer may move something to, and the
    // target select only with an action that needs it.
    let mut offers_move = false;
    let bulk_options: Vec<(String, String)> = state
        .batch_executor()
        .registry()
        .offered(&viewer)
        .filter(|action| !action.needs_stage() || !move_targets.is_empty())
        .inspect(|action| offers_move |= action.needs_stage())
        .map(|action| (action.name.clone(), action.label.clone()))
        .collect();
    let stage_options: Vec<(String, &str)> = move_targets
        .iter()
        .filter(|_| offers_move)
        .map(|s| (s.id.to_string(), s.label.as_str()))
        .collect();
    // The bulk form, when the list has rows and the viewer may take an action.
    let bulk_form_html = if items.is_empty() || bulk_options.is_empty() {
        None
    } else {
        match admin_form::render(
            &state,
            &session,
            &user,
            bulk_form(bulk_options, &stage_options),
            &[],
        )
        .await
        {
            Ok(html) => Some(html),
            Err(response) => return response,
        }
    };
    context.insert("bulk_form", &bulk_form_html);
    context.insert("bulk_form_id", BULK_FORM_ID);
    if let Some(panel) = show_batch(&state, &session, &viewer, params.get("batch")).await {
        context.insert("batch", &panel);
    }
    let list = query.view(total, items.len(), Some(&sort));
    // The filter's selects: the type (its labels are data) and the status.
    let type_options: Vec<(String, String)> = content_types
        .iter()
        .map(|ct| (ct.machine_name.clone(), ct.label.clone()))
        .collect();
    let status_options = vec![
        ("1".to_string(), "Published".to_string()),
        ("0".to_string(), "Unpublished".to_string()),
    ];
    let mut filters = vec![
        (
            "type",
            FormElement::select(type_options)
                .data_options()
                .title("Type")
                .placeholder("- Any -")
                .default_value(type_filter.unwrap_or("")),
        ),
        (
            "status",
            FormElement::select(status_options)
                .title("Status")
                .placeholder("- Any -")
                .default_value(status_filter.map(|s| s.to_string()).unwrap_or_default()),
        ),
    ];
    if uses_stages {
        let stage_choices: Vec<(String, String)> = stages
            .iter()
            .filter(|s| s.id != crate::models::stage::LIVE_STAGE_ID)
            .map(|s| (s.id.to_string(), s.label.clone()))
            .collect();
        if !stage_choices.is_empty() {
            filters.push((
                "changed_in",
                FormElement::select(stage_choices)
                    .data_options()
                    .title("Changed in stage")
                    .placeholder("- Any -")
                    .default_value(changed_in.map(|s| s.to_string()).unwrap_or_default()),
            ));
        }
    }
    if multilingual {
        let language_options: Vec<(String, String)> = known_languages
            .iter()
            .map(|code| {
                let label = language_names
                    .get(code)
                    .cloned()
                    .unwrap_or_else(|| code.clone());
                (code.clone(), label)
            })
            .collect();
        filters.push((
            "language",
            FormElement::select(language_options)
                .data_options()
                .title("Language")
                .placeholder("- Any -")
                .default_value(language_filter.unwrap_or("")),
        ));
    }
    let forms = match super::admin_list::render_forms(
        &state,
        &session,
        &user,
        &list,
        "/admin/content",
        "Filter content",
        "Title contains",
        filters,
    )
    .await
    {
        Ok(forms) => forms,
        Err(response) => return response,
    };
    context.insert("multilingual", &multilingual);
    context.insert("language_filter", &language_filter);
    context.insert("language_names", &language_names);
    context.insert("translations", &translation_rows);
    forms.insert_into(&mut context);
    context.insert("list", &list);
    context.insert("path", "/admin/content");

    render_admin_template(&state, &viewer, "admin/content-list.html", context).await
}

/// The Stage column's cells, by item id: where each item lives (Live, or
/// the stage it was created in), each other stage that changes it, and
/// whether a publish will ask for a decision on it.
fn stage_cells_of(
    items: &[crate::models::Item],
    stages: &[crate::models::stage::Stage],
    status: &crate::stage::ItemStageStatus,
) -> std::collections::HashMap<String, serde_json::Value> {
    items
        .iter()
        .map(|item| {
            let live = item.stage_id == crate::models::stage::LIVE_STAGE_ID;
            let home = stages
                .iter()
                .find(|s| s.id == item.stage_id)
                .map(|s| s.label.clone())
                .unwrap_or_default();
            let entries = status.of(item.id);
            let changes: Vec<serde_json::Value> = entries
                .iter()
                .filter(|e| e.stage_id != item.stage_id)
                .map(|e| {
                    serde_json::json!({
                        "stage": e.stage,
                        "deleted": e.change == crate::stage::review::ItemChange::Deleted,
                    })
                })
                .collect();
            let decision = entries
                .iter()
                .any(crate::stage::ItemStageEntry::needs_decision);
            (
                item.id.to_string(),
                serde_json::json!({
                    "live": live,
                    "home": home,
                    "changes": changes,
                    "decision": decision,
                }),
            )
        })
        .collect()
}

/// How many rows the moderated content list has at most.
const MODERATED_ROWS: i64 = 200;

/// The moderated content list: every item of a moderated type whose latest
/// revision is not published, and every translation of one whose latest words
/// are not, newest change first. The only listing where a translation has a row
/// of its own; it leads to the screens of its language, for who may translate
/// the item.
///
/// GET /admin/content/moderated, `?state=<id>` to narrow it to one state. For
/// a holder of `view latest version` or `edit any content`.
async fn list_moderated(
    State(state): State<AppState>,
    session: Session,
    axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Response {
    use crate::content::moderation;

    let viewer = crate::routes::helpers::get_user_context(&session, &state).await;
    if !(viewer.can(moderation::VIEW_LATEST_VERSION) || viewer.can("edit any content")) {
        return match require_permission(&state, &session, moderation::VIEW_LATEST_VERSION).await {
            Err(refusal) => refusal,
            Ok(_) => render_forbidden("You may not see the moderated content list."),
        };
    }

    // The workflows in use decide the filter's options and which states are
    // published (excluded from the unfiltered list). More than one workflow
    // in use labels each option "Workflow: State", so two workflows sharing a
    // state's meaning (the import rule in `moderation::problems`) are not
    // offered as if they were the same choice.
    let type_workflows = match state.items().moderation_type_workflows().await {
        Ok(pairs) => pairs,
        Err(e) => {
            tracing::error!(error = %e, "failed to read the moderation workflows");
            return render_server_error("Failed to load moderated content.");
        }
    };
    let mut workflows: Vec<crate::content::moderation::ModerationWorkflow> = Vec::new();
    for (_, w) in &type_workflows {
        if !workflows.iter().any(|seen| seen.id == w.id) {
            workflows.push(w.clone());
        }
    }
    // No moderated type yet: offer the built in states, as the list always did.
    if workflows.is_empty() {
        workflows.push(crate::content::moderation::builtin_editorial());
    }
    workflows.sort_by(|a, b| a.id.cmp(&b.id));
    let multiple_workflows = workflows.len() > 1;
    let mut published_states: std::collections::BTreeSet<String> =
        std::collections::BTreeSet::new();
    let mut filter_options: Vec<(String, String)> = Vec::new();
    let mut seen_states = std::collections::HashSet::new();
    for workflow in &workflows {
        for s in &workflow.states {
            if s.published {
                published_states.insert(s.id.clone());
            } else {
                // With several workflows in use the option names its
                // workflow too, so two workflows sharing a state id are
                // two options, each narrowing to its own items.
                let (value, label) = if multiple_workflows {
                    (
                        format!("{}:{}", workflow.id, s.id),
                        format!("{}: {}", workflow.label, s.label),
                    )
                } else {
                    (s.id.clone(), s.label.clone())
                };
                seen_states.insert(value.clone());
                filter_options.push((value, label));
            }
        }
    }
    let published_states: Vec<String> = published_states.into_iter().collect();
    let state_filter = params
        .get("state")
        .filter(|s| seen_states.contains(s.as_str()))
        .cloned();
    let (only_workflow, only_state) = match state_filter.as_deref().and_then(|s| s.split_once(':'))
    {
        Some((w, s)) => (Some(w.to_string()), Some(s.to_string())),
        None => (None, state_filter.clone()),
    };

    let rows = match crate::models::Item::list_moderated_for_workflows(
        state.db(),
        &type_workflows,
        &published_states,
        only_state.as_ref().map(std::slice::from_ref),
        only_workflow.as_deref(),
        MODERATED_ROWS,
    )
    .await
    {
        Ok(rows) => rows,
        Err(e) => {
            tracing::error!(error = %e, "failed to list moderated content");
            return render_server_error("Failed to load moderated content.");
        }
    };
    let translations = match crate::models::Item::list_moderated_translations(
        state.db(),
        &type_workflows,
        &published_states,
        only_state.as_ref().map(std::slice::from_ref),
        only_workflow.as_deref(),
        MODERATED_ROWS,
    )
    .await
    {
        Ok(rows) => rows,
        Err(e) => {
            tracing::error!(error = %e, "failed to list moderated translations");
            return render_server_error("Failed to load moderated content.");
        }
    };
    let originals: std::collections::HashSet<uuid::Uuid> =
        translations.iter().map(|t| t.item_id).collect();
    let mut ids: Vec<uuid::Uuid> = rows.iter().map(|r| r.id).collect();
    ids.extend(&originals);
    ids.sort_unstable();
    ids.dedup();
    // An item this viewer may not see is not listed.
    let items = crate::models::Item::find_by_ids(state.db(), &ids)
        .await
        .unwrap_or_default();
    let mut visible = std::collections::HashSet::new();
    // A draft of a language is for who may translate the item.
    let mut translatable = std::collections::HashSet::new();
    // Of those, the ones whose form opens for the viewer.
    let mut openable = std::collections::HashSet::new();
    for item in &items {
        if !allowed(&state, item, "view", &viewer).await {
            continue;
        }
        visible.insert(item.id);
        if originals.contains(&item.id) && state.items().may_translate(item, &viewer).await {
            translatable.insert(item.id);
            if super::translation_home::may_open(&state, &viewer, item).await {
                openable.insert(item.id);
            }
        }
    }
    let language_names = crate::models::Language::names(state.db()).await;
    let mut author_ids: Vec<uuid::Uuid> = rows.iter().map(|r| r.author_id).collect();
    author_ids.extend(translations.iter().map(|t| t.author_id));
    author_ids.sort_unstable();
    author_ids.dedup();
    let authors = state
        .users()
        .names_by_ids(&author_ids)
        .await
        .unwrap_or_default();
    let labels: std::collections::HashMap<String, String> = state
        .content_types()
        .list_all()
        .await
        .into_iter()
        .map(|ct| (ct.machine_name, ct.label))
        .collect();
    // The workflow of each distinct item type among the rows, for the
    // state's label: a row's `state` is a bare id, not tied to a workflow.
    let workflow_of_type: std::collections::HashMap<
        &str,
        &crate::content::moderation::ModerationWorkflow,
    > = type_workflows
        .iter()
        .map(|(t, w)| (t.as_str(), w))
        .collect();
    let row = |item_type: &str, author: uuid::Uuid, row_state: &str, more: serde_json::Value| {
        let state_label = workflow_of_type
            .get(item_type)
            .map(|w| w.label(row_state))
            .unwrap_or_else(|| row_state.to_string());
        let mut row = serde_json::json!({
            "type": labels.get(item_type).map_or(item_type, String::as_str),
            "author": authors.get(&author).cloned().unwrap_or_else(|| {
                crate::models::user::ANONYMOUS_DISPLAY_NAME.to_string()
            }),
            "state": state_label,
        });
        if let (Some(row), Some(more)) = (row.as_object_mut(), more.as_object()) {
            row.extend(more.clone());
        }
        row
    };
    let mut listed: Vec<(i64, serde_json::Value)> = rows
        .iter()
        .filter(|r| visible.contains(&r.id))
        .map(|r| {
            let more = serde_json::json!({
                "id": r.id, "title": r.title, "ahead": r.ahead, "changed": r.changed,
            });
            (r.changed, row(&r.item_type, r.author_id, &r.state, more))
        })
        .collect();
    listed.extend(
        translations
            .iter()
            .filter(|t| translatable.contains(&t.item_id))
            .map(|t| {
                let screens = format!("/admin/content/{}/translate/{}", t.item_id, t.language);
                let more = serde_json::json!({
                    // Its row's id on the page, not an item's.
                    "id": format!("{}-{}", t.item_id, t.language),
                    "title": t.title, "ahead": t.ahead, "changed": t.changed,
                    "language": language_names.get(&t.language).unwrap_or(&t.language),
                    "review": format!("{screens}/revisions/{}", t.version),
                    "revisions": format!("{screens}/revisions"),
                    "edit": openable.contains(&t.item_id).then_some(screens),
                });
                (t.changed, row(&t.item_type, t.author_id, &t.state, more))
            }),
    );
    // Each was cut at the same number by itself, so that however many languages
    // wait, they push no item out.
    listed.sort_by_key(|(changed, _)| std::cmp::Reverse(*changed));
    let listed: Vec<serde_json::Value> = listed.into_iter().map(|(_, row)| row).collect();

    // The filter: one select, its empty choice every non-published state.
    let filter = crate::form::Form::new(MODERATED_FILTER_FORM_ID)
        .method("get")
        .action("/admin/content/moderated")
        .attribute("class", "filter-form")
        .element(
            "state",
            FormElement::select(filter_options)
                .title("Moderation state")
                .placeholder("- Any not published -")
                .default_value(state_filter.unwrap_or_default())
                .weight(0),
        )
        .element(
            "op",
            FormElement::submit("Filter")
                .attribute("class", "button--secondary")
                .weight(1),
        );
    // The list is for a holder of a permission, who may be anonymous on a
    // site that grants it so; the form is built for whoever is asking.
    let filter_form = match super::helpers::session_user(&state, &session).await {
        Some(account) => admin_form::render(&state, &session, &account, filter, &[]).await,
        None => admin_form::render_as(&state, &session, &viewer, filter, &[]).await,
    };
    let filter_form = match filter_form {
        Ok(html) => html,
        Err(response) => return response,
    };

    let mut context = tera::Context::new();
    context.insert("items", &listed);
    context.insert("filter_form", &filter_form);
    context.insert("path", "/admin/content/moderated");
    render_admin_template(&state, &viewer, "admin/content-moderated.html", context).await
}

/// Whether `viewer` may do `op` to `item`; a failed check is a no.
async fn allowed(
    state: &AppState,
    item: &crate::models::Item,
    op: &str,
    viewer: &crate::tap::UserContext,
) -> bool {
    matches!(state.items().check_access(item, op, viewer).await, Ok(true))
}

/// Select content type before adding.
///
/// GET /admin/content/add
async fn select_content_type(State(state): State<AppState>, session: Session) -> Response {
    let user = match require_login(&state, &session).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let viewer = admin_user_context(&state, &user).await;

    // Drupal's chooser opens to whoever may create some type and lists those
    // types: each link leads to `/admin/content/add/{type}`, which asks for
    // the same (`ItemService::may_create_type`). Nobody who may create nothing
    // is let in, but an administrator, who is told to add a type.
    let content_types = state.content_types().creatable_by(&viewer);
    if content_types.is_empty() && !viewer.is_admin() {
        return render_forbidden("You do not have permission to view this page.");
    }

    let mut context = tera::Context::new();
    context.insert("content_types", &content_types);
    context.insert("path", "/admin/content/add");

    render_admin_template(
        &state,
        &crate::routes::helpers::get_user_context(&session, &state).await,
        "admin/content-add-select.html",
        context,
    )
    .await
}

/// The signed in user, when they may create an item of `type_name`: `create
/// {type} content`, or for a media type the media rule's create.
async fn require_creator(
    state: &AppState,
    session: &Session,
    type_name: &str,
) -> Result<crate::models::User, Response> {
    let user = require_login(state, session).await?;
    let viewer = admin_user_context(state, &user).await;
    match state.items().may_create_type(type_name, &viewer).await {
        Ok(true) => Ok(user),
        Ok(false) => Err(render_forbidden(
            "You do not have permission to view this page.",
        )),
        Err(e) => {
            tracing::error!(error = %e, "failed to decide who may create content");
            Err(render_server_error("Failed to load the content type."))
        }
    }
}

/// Show add content form.
///
/// GET /admin/content/add/{type}
async fn add_content_form(
    State(state): State<AppState>,
    session: Session,
    Path(type_name): Path<String>,
) -> Response {
    // What `/item/add/{type}` checks, so the two ways into the same form agree.
    // Gating this on `is_admin` was what made a role holding a plugin's own
    // content permissions unable to use the admin UI to create that plugin's
    // content.
    let user = match require_creator(&state, &session, &type_name).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };

    let Some(content_type) = state.content_types().get(&type_name) else {
        return render_not_found();
    };

    let user_ctx = admin_user_context(&state, &user).await;
    render_content_form(&state, &session, &user_ctx, &content_type, None, None, &[]).await
}

/// Render the admin content form, add or edit, with whatever posted values
/// and errors the caller has.
///
/// One body for every caller — the GETs, a validation failure, and a write
/// the field or publish gate refused — so they cannot disagree about what the
/// page shows. The form itself comes from `item_form::build`, the pipeline
/// `/item/add` and `/item/{id}/edit` use too; this adds the admin chrome.
async fn render_content_form(
    state: &AppState,
    session: &Session,
    user_ctx: &crate::tap::UserContext,
    content_type: &trovato_sdk::types::ContentTypeDefinition,
    item: Option<&crate::models::Item>,
    posted: Option<&PostedForm>,
    errors: &[crate::form::ValidationError],
) -> Response {
    render_content_form_page(
        state,
        session,
        user_ctx,
        content_type,
        item,
        posted,
        errors,
        None,
        None,
    )
    .await
}

/// The preview of a submission, above the admin content form shown again
/// with what was posted. Nothing is saved.
async fn render_content_preview(
    state: &AppState,
    session: &Session,
    user_ctx: &crate::tap::UserContext,
    content_type: &trovato_sdk::types::ContentTypeDefinition,
    item: Option<&crate::models::Item>,
    posted: &PostedForm,
    fields: &serde_json::Map<String, serde_json::Value>,
) -> Response {
    let title = posted.get("title").unwrap_or_default().trim().to_string();
    let preview = super::item_form::render_preview(
        state,
        user_ctx,
        content_type,
        item,
        &title,
        fields,
        "/admin/content",
    )
    .await;
    render_content_form_page(
        state,
        session,
        user_ctx,
        content_type,
        item,
        Some(posted),
        &[],
        Some(preview),
        None,
    )
    .await
}

/// [`render_content_form`], under `preview` when the page answers a
/// preview, and with `used_in` below the form of a media item's page.
#[allow(clippy::too_many_arguments)]
async fn render_content_form_page(
    state: &AppState,
    session: &Session,
    user_ctx: &crate::tap::UserContext,
    content_type: &trovato_sdk::types::ContentTypeDefinition,
    item: Option<&crate::models::Item>,
    posted: Option<&PostedForm>,
    errors: &[crate::form::ValidationError],
    preview: Option<super::item_form::Preview>,
    used_in: Option<super::media_admin::UsedInView>,
) -> Response {
    let type_name = &content_type.machine_name;
    let place = Place::of(state, type_name);
    let path = match item {
        Some(item) => place.edit(item.id),
        None => place.add(type_name),
    };
    let text = super::admin_nav::AdminText::for_page(state, user_ctx, &path).await;
    let mut extra = vec![(
        "cancel".to_string(),
        crate::form::FormElement::markup(format!(
            r#"<a href="{}" class="button button--secondary">{}</a>"#,
            place.list(),
            text.html("Cancel", &[])
        ))
        .weight(crate::content::SUBMIT_WEIGHT + 1),
    )];
    if let Some(item) = item {
        extra.extend(super::item_form::stage_element(state, user_ctx, item).await);
        extra.extend(
            super::item_form::delete_link_element(
                state,
                user_ctx,
                item,
                &place.delete(item.id),
                &text.scope(|| crate::i18n::text("Delete", &[])),
            )
            .await,
        );
    }
    let mut form = match super::item_form::build(
        state,
        session,
        user_ctx,
        content_type,
        item,
        &path,
        extra,
        posted,
        preview.as_ref(),
    )
    .await
    {
        Ok(form) => form,
        Err(e) => {
            tracing::error!(error = %e, "failed to build the content form");
            return render_server_error("Failed to build the form.");
        }
    };
    if let Some(posted) = posted {
        super::item_form::redisplay(&mut form, posted);
    }
    // In the viewer's admin language: the form templates' own words go
    // through `t`.
    let form_html = match text.scope(|| state.theme().render_form_with_errors(&form, errors)) {
        Ok(html) => html,
        Err(e) => {
            tracing::error!(error = %e, "failed to render the content form");
            return render_server_error("Failed to render the form.");
        }
    };

    let mut context = tera::Context::new();
    context.insert("editing", &item.is_some());
    context.insert("content_type", content_type);
    context.insert("form_html", &form_html);
    if let Some(preview) = &preview {
        context.insert("preview_html", &preview.html);
    }
    // A media item's page lists its uses whatever answers it: a failed save,
    // a search for media and a preview show the first page of them.
    let used_in = match (used_in, item) {
        (Some(used_in), _) => Some(used_in),
        (None, Some(item)) if item.kind == crate::content::kind::MEDIA_CODE => {
            match super::media_admin::used_in_view(state, user_ctx, item, None).await {
                Ok(used_in) => Some(used_in),
                Err(e) => {
                    tracing::error!(error = %format!("{e:#}"), item_id = %item.id, "failed to read a media item's uses");
                    return render_server_error("The media item's uses could not be read.");
                }
            }
        }
        _ => None,
    };
    if let Some(used_in) = &used_in {
        context.insert("used_in", used_in);
    }
    // A media item is changed under its own page of the admin.
    let place = match item {
        Some(item) => {
            let home = super::translation_home::Home::of(state, user_ctx, item).await;
            home.place(&path)
        }
        None => path.clone(),
    };
    context.insert("path", &place);
    // Where else the item is changed (B431): notices, never a refusal.
    if let Some(item) = item {
        let working = super::helpers::viewer_stage(state, user_ctx, session).await;
        let notices = super::stage_ui::edit_notices(state, user_ctx, working, item.id).await;
        context.insert("stage_notices", &notices);
    }
    if let Some(item) = item
        && let Some(lock) = super::item::take_edit_lock(state, user_ctx, item.id).await
    {
        context.insert("content_lock", &lock);
        // The token the lock script's first request sends (`<meta
        // name="csrf-token">`); each answer carries the next.
        context.insert(
            "csrf_token",
            &crate::form::csrf::generate_csrf_token(session).await,
        );
    }
    if let Some(item) = item {
        let item_id = item.id;
        let translations = super::translation_home::link(state, user_ctx, item).await;
        // Local task tabs for item edit pages (hardcoded + plugin-registered)
        context.insert(
            "local_tasks",
            &build_local_tasks(
                state,
                "/admin/content/:id",
                &path,
                Some(&item_id.to_string()),
                {
                    let mut tabs = vec![
                        serde_json::json!({"title": "Edit", "path": &path, "active": true}),
                        serde_json::json!({"title": "Revisions", "path": format!("/item/{item_id}/revisions"), "active": false}),
                    ];
                    if let Some(translations) = translations {
                        tabs.insert(1, serde_json::json!({"title": "Translate", "path": translations, "active": false}));
                    }
                    // Only content has a page to view.
                    if item.kind == crate::content::kind::CONTENT_CODE {
                        tabs.insert(0, serde_json::json!({"title": "View", "path": format!("/item/{item_id}"), "active": false}));
                    }
                    if may_clone(user_ctx, &item.item_type)
                        && allowed(state, item, "view", user_ctx).await
                    {
                        tabs.push(serde_json::json!({"title": "Clone", "path": format!("/admin/content/{item_id}/clone"), "active": false}));
                    }
                    tabs
                },
            ),
        );
    }

    render_admin_template(
        state,
        &crate::routes::helpers::get_user_context(session, state).await,
        "admin/content-form.html",
        context,
    )
    .await
}

/// Handle add content form submission.
///
/// POST /admin/content/add/{type}
async fn add_content_submit(
    State(state): State<AppState>,
    session: Session,
    Extension(resolved_lang): Extension<crate::middleware::language::ResolvedLanguage>,
    Path(type_name): Path<String>,
    post: ItemPost,
) -> Response {
    let posted = &post.form;
    // The check the GET above makes.
    let user = match require_creator(&state, &session, &type_name).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };

    let Some(content_type) = state.content_types().get(&type_name) else {
        return render_not_found();
    };
    let user_ctx = admin_user_context(&state, &user).await;

    match super::item_media::searches(&state, &session, &user_ctx, &content_type, None, posted)
        .await
    {
        Ok(false) => {}
        // Media were asked for: the form again, listing what is found.
        Ok(true) => {
            return render_content_form(
                &state,
                &session,
                &user_ctx,
                &content_type,
                None,
                Some(posted),
                &[],
            )
            .await;
        }
        Err(_) => return render_error("Invalid or expired form token. Please try again."),
    }

    let mut processed =
        match super::item_form::process(&state, &session, &user_ctx, &content_type, None, &post)
            .await
        {
            Ok(processed) if super::item_form::wants_preview(posted) => {
                let fields = processed.without_uploads();
                return render_content_preview(
                    &state,
                    &session,
                    &user_ctx,
                    &content_type,
                    None,
                    posted,
                    &fields,
                )
                .await;
            }
            Ok(processed) => processed,
            Err(crate::form::ProcessError::Csrf) => {
                return render_error("Invalid or expired form token. Please try again.");
            }
            Err(crate::form::ProcessError::Invalid(errors)) => {
                return render_content_form(
                    &state,
                    &session,
                    &user_ctx,
                    &content_type,
                    None,
                    Some(posted),
                    &errors,
                )
                .await;
            }
        };

    let publishing = match super::item_form::requested_publishing(&state, posted).await {
        Ok(publishing) => publishing,
        Err(errors) => {
            return render_content_form(
                &state,
                &session,
                &user_ctx,
                &content_type,
                None,
                Some(posted),
                &errors,
            )
            .await;
        }
    };

    // The files are stored last: nothing but the save itself can refuse it now.
    let sent = std::mem::take(&mut processed.uploads);
    let uploads = match super::item_media::store(&state, &user_ctx, sent).await {
        Ok(uploads) => uploads,
        Err(errors) => {
            return render_content_form(
                &state,
                &session,
                &user_ctx,
                &content_type,
                None,
                Some(posted),
                &errors,
            )
            .await;
        }
    };
    let created = serde_json::json!({
        "uploads": uploads,
        "content_type": type_name,
        "title": posted.get("title").unwrap_or_default().trim(),
        "status": requested_status(posted),
        "fields": serde_json::Value::Object(processed.fields),
        "log": "Created via admin UI",
        "promote": publishing.promote,
        "sticky": publishing.sticky,
        "author_id": publishing.author_id,
        "created": publishing.created,
        "language": resolved_lang.0,
        "moderation_state": requested_moderation_state(posted),
        // An empty box takes the author's own default.
        "retention_days": publishing.retention.flatten(),
        // The item's own comment override (B239), applied by the tool as its
        // own write once the create has succeeded.
        "comment_mode": super::item_form::requested_comment_mode(posted),
        // The address, written with the item; an empty box leaves the
        // automatic one.
        "url_alias": posted.get("url_alias"),
    });
    let saved = super::web_tool::run(&state, user.id, "item_create", created)
        .await
        .and_then(super::web_tool::item_of);
    if saved.is_err() {
        super::item_media::discard(&state, &uploads).await;
    }
    match saved {
        Ok(item) => {
            super::item_form::apply_menu(&state, &session, &user_ctx, &item, posted).await;

            state
                .forms()
                .submitted(
                    &processed.form_state,
                    &processed.posted,
                    Some(item.id),
                    &super::item_form::tap_state(&state, &user_ctx),
                )
                .await;

            tracing::info!(item_id = %item.id, "content created");

            // Flash success message with link to edit the created item
            let msg = crate::i18n::UiMessage::new("{type} {title} has been created.")
                .arg("type", content_type.label.clone())
                .arg("title", item.title.clone())
                .link(Place::of(&state, &type_name).edit(item.id), "Edit {title}");
            flash::set(&session, flash::Level::Status, msg).await;
            super::stage_ui::flash_saved_in_stage(&state, &session, item.stage_id).await;
            super::item_form::flash_hidden_media(&state, &session, &user_ctx, &item).await;

            // A new media item lands in the library that lists it.
            if Place::of(&state, &type_name) == Place::Media {
                return Redirect::to(Place::Media.list()).into_response();
            }
            // On the new item, as Drupal lands an editor on the post they made.
            Redirect::to(&super::helpers::item_landing(&state, &user_ctx, item.id).await)
                .into_response()
        }
        Err(e) => {
            // A write the field or publish gate or the field value check
            // refused is the user's to fix, so the form comes back with the
            // reason on it rather than a 500.
            if let Some(errors) = super::web_tool::form_errors(&e) {
                return render_content_form(
                    &state,
                    &session,
                    &user_ctx,
                    &content_type,
                    None,
                    Some(posted),
                    &errors,
                )
                .await;
            }
            tracing::error!(error = %e, "failed to create content");
            super::web_tool::failure(&e, "Failed to create content.")
        }
    }
}

/// The form errors for a write the service refused for a reason the person at
/// the form can fix: a write gate ([`crate::content::WriteDenied`]) or the
/// field value check ([`crate::content::InvalidFieldValues`]), each value's
/// error beside its field. `None` for any other failure.
pub(crate) fn write_refusal(e: &anyhow::Error) -> Option<Vec<crate::form::ValidationError>> {
    if let Some(denied) = e.downcast_ref::<crate::content::WriteDenied>() {
        return Some(vec![crate::form::ValidationError::form(denied.to_string())]);
    }
    if let Some(refused) = e.downcast_ref::<crate::content::kind::LiveOnly>() {
        return Some(vec![crate::form::ValidationError::form(
            refused.to_string(),
        )]);
    }
    if let Some(refused) = e.downcast_ref::<crate::content::comment_kind::CommentRefused>() {
        return Some(vec![crate::form::ValidationError::form(
            refused.to_string(),
        )]);
    }
    if let Some(refused) = e.downcast_ref::<crate::content::menu_link_kind::MenuLinkRefused>() {
        return Some(vec![crate::form::ValidationError::form(
            refused.to_string(),
        )]);
    }
    if let Some(refused) = e.downcast_ref::<crate::content::profile_kind::ProfileRefused>() {
        return Some(vec![crate::form::ValidationError::form(
            refused.to_string(),
        )]);
    }
    if let Some(held) = e.downcast_ref::<crate::content::profile_kind::AccountHeld>() {
        return Some(vec![crate::form::ValidationError::form(held.to_string())]);
    }
    if e.is::<crate::models::item::MovedSinceRead>() {
        return Some(vec![crate::form::ValidationError::form(
            "Somebody else saved this at the same time. Please try again.",
        )]);
    }
    e.downcast_ref::<crate::content::InvalidFieldValues>()
        .map(|invalid| {
            invalid
                .0
                .iter()
                .map(|v| {
                    // A rule about the item rather than one field shows above
                    // the form.
                    if crate::content::constraints::is_form_level(v.code) {
                        crate::form::ValidationError::form(v.message.clone())
                    } else {
                        crate::form::ValidationError::field(
                            v.element.as_deref().unwrap_or(&v.field),
                            v.message.clone(),
                        )
                    }
                })
                .collect()
        })
}

/// Whether the admin edit form lets `viewer` ask to edit an item at all: the
/// permissions [`edit_gate`] requires before it asks about the item itself.
/// Whoever may edit an item without them edits it at `/item/{id}/edit`.
pub(crate) fn admits_to_edit_form(viewer: &crate::tap::UserContext) -> bool {
    viewer.can(ADMIN_PAGES) || viewer.can(EDIT_ANY_CONTENT)
}

/// Who may edit item `id`, and the item as the route shows it: the admin
/// section's `access administration pages`, or `edit any content`, which always
/// opened this form, admits a user to ask, and the item's own edit decision answers, on the stage's version, before any of the body is
/// read. A user who may neither edit nor view it gets a 404, so a 403 never
/// confirms an item they cannot see. `writing` picks the stage a save builds on
/// rather than the one the form shows; the stage is returned. A comment is sent to its
/// own form, before anything posted is read.
async fn edit_gate(
    state: &AppState,
    session: &Session,
    item_id: uuid::Uuid,
    writing: bool,
) -> Result<
    (
        crate::tap::UserContext,
        crate::models::Item,
        Option<uuid::Uuid>,
    ),
    Response,
> {
    // A media editor works from the library (`access media overview`), and
    // reaches a media item's form without the content admin's permissions.
    let user = require_any_permission(
        state,
        session,
        &[
            ADMIN_PAGES,
            EDIT_ANY_CONTENT,
            crate::access::media::ACCESS_MEDIA_OVERVIEW,
        ],
    )
    .await?;
    let user_ctx = admin_user_context(state, &user).await;
    let stage = if writing {
        // A stage that cannot be read fails the save rather than sending it to Live.
        match super::helpers::write_stage(state, &user_ctx, session).await {
            Ok(stage) => stage,
            Err(e) => {
                if let Some(refused) = e.downcast_ref::<super::helpers::StageWriteRefused>() {
                    return Err(super::helpers::error_page(
                        axum::http::StatusCode::CONFLICT,
                        refused.0,
                    ));
                }
                tracing::error!(error = %e, item_id = %item_id, "the stage of a save could not be read");
                return Err(render_server_error(
                    "The stage you are working in could not be read.",
                ));
            }
        }
    } else {
        super::helpers::viewer_stage(state, &user_ctx, session).await
    };
    let item = match state.items().load_in_stage(item_id, stage).await {
        Ok(Some(item)) => item,
        Ok(None) => return Err(render_not_found()),
        Err(e) => {
            tracing::error!(error = %e, item_id = %item_id, "failed to load the item to edit");
            return Err(render_server_error("The item could not be read."));
        }
    };
    // Any other item is the content admin's alone: not there for the rest.
    if item.kind != crate::content::kind::MEDIA_CODE
        && !(user_ctx.is_admin() || user_ctx.can(ADMIN_PAGES) || user_ctx.can(EDIT_ANY_CONTENT))
    {
        return Err(render_not_found());
    }
    // A check that fails is a server error, not a refusal.
    let decide = |op: &'static str| {
        let (item, user_ctx) = (&item, &user_ctx);
        async move {
            state
                .items()
                .check_access(item, op, user_ctx)
                .await
                .map_err(|e| {
                    tracing::error!(error = %e, item_id = %item_id, op, "access check failed");
                    render_server_error("The item's access could not be checked.")
                })
        }
    };
    if !decide("edit").await? {
        return Err(if decide("view").await? {
            render_forbidden("You may not edit this item.")
        } else {
            render_not_found()
        });
    }
    if let Some(own) = super::item::comments_own_form(&item) {
        return Err(own);
    }
    Ok((user_ctx, item, stage))
}

/// Show edit content form.
///
/// GET /admin/content/{id}/edit
async fn edit_content_form(
    State(state): State<AppState>,
    session: Session,
    Path(item_id): Path<uuid::Uuid>,
) -> Response {
    let (user_ctx, item, _) = match edit_gate(&state, &session, item_id, false).await {
        Ok(gate) => gate,
        Err(refusal) => return refusal,
    };

    let Some(content_type) = state.content_types().get(&item.item_type) else {
        return render_server_error("Content type not found.");
    };

    render_content_form(
        &state,
        &session,
        &user_ctx,
        &content_type,
        Some(&item),
        None,
        &[],
    )
    .await
}

/// The status a submission asks for, or `None` when it said nothing.
///
/// An unchecked checkbox posts nothing, so the form stamps `_status_rendered`
/// beside the published control it renders for a user who may publish.
/// Without the marker an absent `status` and a form that never offered one
/// are the same request, and `None` goes to the service as "leave it".
fn requested_status(posted: &PostedForm) -> Option<i16> {
    posted
        .contains("_status_rendered")
        .then(|| i16::from(posted.contains("status")))
}

/// The content moderation state a submission asks for, on a moderated type;
/// `None` when the form offered no choice.
fn requested_moderation_state(posted: &PostedForm) -> Option<&str> {
    posted.get("moderation_state").filter(|s| !s.is_empty())
}

/// The stage a submission asks to move the item to: `Ok(None)` when it asked
/// for none, `Err` when the value is not a stage id. Whether the move is
/// allowed is `ItemService::update`'s decision.
fn requested_stage(posted: &PostedForm) -> Result<Option<uuid::Uuid>, ()> {
    match posted.get("_stage").map(str::trim) {
        None | Some("") => Ok(None),
        Some(value) => uuid::Uuid::parse_str(value).map(Some).map_err(|_| ()),
    }
}

/// Handle edit content form submission.
///
/// POST /admin/content/{id}/edit
async fn edit_content_submit(
    State(state): State<AppState>,
    session: Session,
    Path(item_id): Path<uuid::Uuid>,
    post: ItemPost,
) -> Response {
    let posted = &post.form;
    let (user_ctx, item, stage) = match edit_gate(&state, &session, item_id, true).await {
        Ok(gate) => gate,
        Err(refusal) => return refusal,
    };

    let Some(content_type) = state.content_types().get(&item.item_type) else {
        return render_server_error("Content type not found.");
    };

    match super::item_media::searches(
        &state,
        &session,
        &user_ctx,
        &content_type,
        Some(&item),
        posted,
    )
    .await
    {
        Ok(false) => {}
        // Media were asked for: the form again, listing what is found.
        Ok(true) => {
            return render_content_form(
                &state,
                &session,
                &user_ctx,
                &content_type,
                Some(&item),
                Some(posted),
                &[],
            )
            .await;
        }
        Err(_) => return render_error("Invalid or expired form token. Please try again."),
    }

    // Built over the stored fields from the list the form rendered, so a key
    // it did not show is kept rather than erased.
    let mut processed = match super::item_form::process(
        &state,
        &session,
        &user_ctx,
        &content_type,
        Some(&item),
        &post,
    )
    .await
    {
        Ok(processed) if super::item_form::wants_preview(posted) => {
            let fields = processed.without_uploads();
            return render_content_preview(
                &state,
                &session,
                &user_ctx,
                &content_type,
                Some(&item),
                posted,
                &fields,
            )
            .await;
        }
        Ok(processed) => processed,
        Err(crate::form::ProcessError::Csrf) => {
            return render_error("Invalid or expired form token. Please try again.");
        }
        Err(crate::form::ProcessError::Invalid(errors)) => {
            return render_content_form(
                &state,
                &session,
                &user_ctx,
                &content_type,
                Some(&item),
                Some(posted),
                &errors,
            )
            .await;
        }
    };

    let Ok(stage_id) = requested_stage(posted) else {
        return render_error("The form could not be read.");
    };
    let place = Place::of(&state, &item.item_type);
    let publishing = match super::item_form::requested_publishing(&state, posted).await {
        Ok(publishing) => publishing,
        Err(errors) => {
            return render_content_form(
                &state,
                &session,
                &user_ctx,
                &content_type,
                Some(&item),
                Some(posted),
                &errors,
            )
            .await;
        }
    };

    // Another editor's lock refuses the save, on the form.
    if super::item::locked_by_other(&state, &user_ctx, item_id).await {
        let mut response = render_content_form(
            &state,
            &session,
            &user_ctx,
            &content_type,
            Some(&item),
            Some(posted),
            &[crate::form::ValidationError::form(
                super::item::LOCKED_MESSAGE.to_string(),
            )],
        )
        .await;
        *response.status_mut() = axum::http::StatusCode::CONFLICT;
        return response;
    }

    // The retention window is on the item row, so a stage's own edit of a Live
    // item leaves it, and a different one posted from a stage is refused (by
    // the tool, beside the field) rather than dropped. An empty box clears it,
    // which the tool spells 0.
    // The files are stored last: nothing but the save itself can refuse it now.
    let sent = std::mem::take(&mut processed.uploads);
    let uploads = match super::item_media::store(&state, &user_ctx, sent).await {
        Ok(uploads) => uploads,
        Err(errors) => {
            return render_content_form(
                &state,
                &session,
                &user_ctx,
                &content_type,
                Some(&item),
                Some(posted),
                &errors,
            )
            .await;
        }
    };
    let updated = serde_json::json!({
        "uploads": uploads,
        "id": item_id,
        "title": posted.get("title").map(|t| t.trim().to_string()),
        "status": requested_status(posted),
        "fields": serde_json::Value::Object(processed.fields),
        // The editor's "Revision log message", when they wrote one: it is what
        // the revision list shows beside this revision.
        "log": posted
            .get("log")
            .map(|log| log.trim().to_string())
            .filter(|log| !log.is_empty())
            .or_else(|| Some("Updated via admin UI".to_string())),
        "promote": publishing.promote,
        "sticky": publishing.sticky,
        "author_id": publishing.author_id,
        "created": publishing.created,
        "stage_id": stage_id,
        "write_stage": stage,
        "moderation_state": requested_moderation_state(posted),
        // The item's own comment override (B239), applied by the tool as its
        // own write; a stage edit of a Live item leaves it as it is.
        "comment_mode": super::item_form::requested_comment_mode(posted),
        "retention_days": publishing.retention.map(|days| days.unwrap_or(0)),
        // The address, on the stage only for a save in one; an empty box
        // removes it.
        "url_alias": posted.get("url_alias"),
    });
    let saved = super::web_tool::run(&state, user_ctx.id, "item_update", updated)
        .await
        .and_then(super::web_tool::item_of);
    if saved.is_err() {
        super::item_media::discard(&state, &uploads).await;
    }
    match saved {
        Ok(updated) => {
            super::item::release_edit_lock(&state, &user_ctx, item_id).await;
            super::item_form::apply_menu(&state, &session, &user_ctx, &updated, posted).await;

            state
                .forms()
                .submitted(
                    &processed.form_state,
                    &processed.posted,
                    Some(item_id),
                    &super::item_form::tap_state(&state, &user_ctx),
                )
                .await;

            tracing::info!(item_id = %item_id, "content updated");

            let msg = crate::i18n::UiMessage::new("{type} {title} has been updated.")
                .arg("type", content_type.label.clone())
                .arg("title", updated.title.clone())
                .link(place.edit(item_id), "Edit {title}");
            flash::set(&session, flash::Level::Status, msg).await;
            super::stage_ui::flash_saved_in_stage(&state, &session, updated.stage_id).await;
            super::item_form::flash_hidden_media(&state, &session, &user_ctx, &updated).await;

            // A media item has no page: its own form again, with its uses.
            if place == Place::Media {
                return Redirect::to(&place.edit(item_id)).into_response();
            }
            // On the item, as Drupal lands an editor on the post they saved.
            Redirect::to(&super::helpers::item_landing(&state, &user_ctx, item_id).await)
                .into_response()
        }
        Err(e) => {
            // As on the add path: a refusal belongs on the form, not in a 500.
            if let Some(errors) = super::web_tool::form_errors(&e) {
                return render_content_form(
                    &state,
                    &session,
                    &user_ctx,
                    &content_type,
                    Some(&item),
                    Some(posted),
                    &errors,
                )
                .await;
            }
            // The item-level refusal from `ItemService::update`.
            if matches!(e, crate::tools::ToolError::NotFound { .. }) {
                return render_forbidden("You may not edit this item.");
            }
            tracing::error!(error = %e, "failed to update content");
            super::web_tool::failure(&e, "Failed to update content.")
        }
    }
}

/// Who may delete item `id`, and the item: any signed in user may come in,
/// and whether this item may go is the item's own access check (which reads
/// `delete any content`, `delete own content`, `delete {type} content` and
/// `delete own {type}`), asked before the delete so a refusal is a 403 and
/// not a failed write. The confirm page and the delete itself both start
/// here.
async fn delete_gate(
    state: &AppState,
    session: &Session,
    item_id: uuid::Uuid,
) -> Result<
    (
        crate::models::User,
        crate::tap::UserContext,
        crate::models::Item,
    ),
    Response,
> {
    let user = require_login(state, session).await?;
    let user_ctx = admin_user_context(state, &user).await;
    let Some(item) = state.items().load_shown(item_id).await.ok().flatten() else {
        return Err(render_not_found());
    };
    if !allowed(state, &item, "delete", &user_ctx).await {
        return Err(render_forbidden(
            "You do not have permission to delete this content.",
        ));
    }
    Ok((user, user_ctx, item))
}

/// Confirm deleting one item: what the content list's Delete link opens, so
/// the delete is never one click away.
///
/// GET /admin/content/{id}/delete
async fn delete_content_form(
    State(state): State<AppState>,
    session: Session,
    Path(item_id): Path<uuid::Uuid>,
) -> Response {
    let (user, viewer, item) = match delete_gate(&state, &session, item_id).await {
        Ok(gated) => gated,
        Err(refusal) => return refusal,
    };
    // A media item is deleted on its own page, which asks who uses it.
    if item.kind == crate::content::kind::MEDIA_CODE {
        return Redirect::to(&Place::Media.delete(item_id)).into_response();
    }
    let path = format!("/admin/content/{item_id}/delete");
    let text = super::admin_nav::AdminText::for_page(&state, &viewer, &path).await;
    let form = delete_form_for(item_id, &text.html("Cancel", &[]));
    let form_html = match admin_form::render(&state, &session, &user, form, &[]).await {
        Ok(html) => html,
        Err(response) => return response,
    };
    let mut context = tera::Context::new();
    context.insert("item", &item);
    context.insert("form", &form_html);
    context.insert("path", &path);
    render_admin_template(&state, &viewer, "admin/content-delete.html", context).await
}

/// Delete content.
///
/// POST /admin/content/{id}/delete, from the confirm page's form.
async fn delete_content(
    State(state): State<AppState>,
    session: Session,
    Path(item_id): Path<uuid::Uuid>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let (user, user_ctx, item) = match delete_gate(&state, &session, item_id).await {
        Ok(gated) => gated,
        Err(refusal) => return refusal,
    };
    // Never past the check of who uses it: its own page asks.
    if item.kind == crate::content::kind::MEDIA_CODE {
        return Redirect::to(&Place::Media.delete(item_id)).into_response();
    }
    let form_state =
        match admin_form::check(&state, &session, &user, &posted, DELETE_FORM_ID, Vec::new()).await
        {
            Ok(form_state) => form_state,
            Err(Ok(errors)) => return super::admin_form::refused(&errors),
            Err(Err(response)) => return response,
        };
    let deleted = serde_json::json!({ "id": item_id });
    match super::web_tool::run(&state, user_ctx.id, "item_delete", deleted).await {
        Ok(_) => {
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            tracing::info!(item_id = %item_id, "content deleted");
            flash::set(&session, flash::Level::Status, "Content has been deleted.").await;
            Redirect::to("/admin/content").into_response()
        }
        Err(crate::tools::ToolError::NotFound { .. }) => render_not_found(),
        Err(e) => {
            tracing::error!(error = %e, "failed to delete content");
            super::web_tool::failure(&e, "Failed to delete content.")
        }
    }
}

/// The clone confirmation form's id.
const CLONE_FORM_ID: &str = "clone_content_form";

/// Whether `viewer` may clone an item of `item_type`: held implicitly by an
/// administrator and by `administer content`, as the permission grid lists it
/// (B306).
fn may_clone(viewer: &crate::tap::UserContext, item_type: &str) -> bool {
    crate::content::ItemService::may_clone(viewer, item_type)
}

/// The clone confirmation form: a checkbox for translations, shown only when
/// the source has any, and a Clone button.
fn clone_form(has_translations: bool) -> crate::form::Form {
    use crate::form::FormElement;
    let mut form = crate::form::Form::new(CLONE_FORM_ID);
    if has_translations {
        form = form.element(
            "with_translations",
            FormElement::checkbox()
                .title("Also copy translations")
                .weight(0),
        );
    }
    form.element("op", FormElement::submit("Clone").weight(10))
}

/// GET /admin/content/{id}/clone
async fn clone_content_form(
    State(state): State<AppState>,
    session: Session,
    Path(item_id): Path<uuid::Uuid>,
) -> Response {
    let user = match require_login(&state, &session).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let viewer = admin_user_context(&state, &user).await;
    let Some(item) = state.items().load_shown(item_id).await.ok().flatten() else {
        return render_not_found();
    };
    if !may_clone(&viewer, &item.item_type) || !allowed(&state, &item, "view", &viewer).await {
        return render_forbidden("You do not have permission to clone this content.");
    }
    render_clone_form(&state, &session, &user, &item, &[]).await
}

async fn render_clone_form(
    state: &AppState,
    session: &Session,
    user: &crate::models::User,
    item: &crate::models::Item,
    errors: &[crate::form::ValidationError],
) -> Response {
    let translations = state
        .items()
        .list_translations(item.id)
        .await
        .unwrap_or_default();
    let form_html = match super::admin_form::render(
        state,
        session,
        user,
        clone_form(!translations.is_empty()),
        errors,
    )
    .await
    {
        Ok(html) => html,
        Err(response) => return response,
    };

    let mut context = tera::Context::new();
    context.insert("item", item);
    context.insert("clone_form", &form_html);
    context.insert("path", &format!("/admin/content/{}/clone", item.id));

    let viewer = super::helpers::user_context_for(state, user).await;
    render_admin_template(state, &viewer, "admin/content-clone.html", context).await
}

/// POST /admin/content/{id}/clone
async fn clone_content_submit(
    State(state): State<AppState>,
    session: Session,
    Path(item_id): Path<uuid::Uuid>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_login(&state, &session).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let viewer = admin_user_context(&state, &user).await;
    let Some(item) = state.items().load_shown(item_id).await.ok().flatten() else {
        return render_not_found();
    };
    if !may_clone(&viewer, &item.item_type) || !allowed(&state, &item, "view", &viewer).await {
        return render_forbidden("You do not have permission to clone this content.");
    }

    let form_state =
        match super::admin_form::check(&state, &session, &user, &posted, CLONE_FORM_ID, Vec::new())
            .await
        {
            Ok(form_state) => form_state,
            Err(Ok(errors)) => {
                return render_clone_form(&state, &session, &user, &item, &errors).await;
            }
            Err(Err(response)) => return response,
        };

    let with_translations = posted.contains("with_translations");
    let cloned = if with_translations {
        serde_json::json!({ "id": item_id, "with_translations": true })
    } else {
        serde_json::json!({ "id": item_id })
    };
    match super::web_tool::run(&state, viewer.id, "item_clone", cloned)
        .await
        .and_then(super::web_tool::item_of)
    {
        Ok(new_item) => {
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            tracing::info!(source_id = %item_id, new_item_id = %new_item.id, "content cloned");
            flash::set(
                &session,
                flash::Level::Status,
                "The item was cloned as a new draft.",
            )
            .await;
            // The admin edit form needs `edit any content`; an editor without
            // it edits through the item page's own form, decided per item.
            let destination = if viewer.can(EDIT_ANY_CONTENT) {
                format!("/admin/content/{}/edit", new_item.id)
            } else {
                format!("/item/{}/edit", new_item.id)
            };
            Redirect::to(&destination).into_response()
        }
        Err(e) => {
            // A refusal the person can read: a field, publish or file gate, or
            // a value the field check rejects.
            if let Some(errors) = super::web_tool::form_errors(&e) {
                return render_clone_form(&state, &session, &user, &item, &errors).await;
            }
            if matches!(e, crate::tools::ToolError::NotFound { .. }) {
                return render_forbidden("You may not clone this item.");
            }
            tracing::error!(error = %e, "failed to clone content");
            super::web_tool::failure(&e, "Failed to clone content.")
        }
    }
}

/// Bulk action form data, read from the body the content list screen posts.
///
/// The screen posts one `ids[]` pair per checked box. That shape is read by
/// [`BulkActionForm::parse`] rather than by `axum::Form`: `Form` deserializes
/// with `serde_urlencoded`, which does not gather repeated keys into a
/// sequence, so a `Vec` field fed by `ids[]` refused every request that
/// selected anything, with a 422, before the handler ran.
#[derive(Debug, PartialEq)]
struct BulkActionForm {
    action: String,
    ids: Vec<uuid::Uuid>,
    /// The target of `move_to_stage`, as sent; read only by that action.
    stage: Option<String>,
}

/// Why a bulk action body was not turned into a [`BulkActionForm`].
#[derive(Debug, PartialEq)]
enum BulkFormError {
    /// `_token` or `action` is missing or appears more than once. Refused with
    /// a 400 before any permission lookup: there is no single action to gate.
    Malformed(&'static str),
    /// An `ids[]` value is not a UUID. The action is carried so the handler
    /// can still run its permission and form checks before refusing the
    /// whole selection.
    InvalidId { action: String, value: String },
}

impl BulkActionForm {
    /// Parse an `application/x-www-form-urlencoded` bulk action body.
    ///
    /// `_token` and `action` must each appear exactly once (the same rule
    /// [`single_form_field`] applies to the CSRF token everywhere else); the
    /// token itself is checked by the form pipeline with the rest of the
    /// submission. Every
    /// `ids[]` value must be a UUID; a repeated id is kept once, at the
    /// position it was first seen. No `ids[]` at all is an empty selection.
    fn parse(body: &str) -> Result<Self, BulkFormError> {
        single_form_field(body, "_token")
            .ok_or(BulkFormError::Malformed("missing or repeated _token"))?;
        let action = single_form_field(body, "action")
            .ok_or(BulkFormError::Malformed("missing or repeated action"))?;

        let mut ids: Vec<uuid::Uuid> = Vec::new();
        for (key, value) in url::form_urlencoded::parse(body.as_bytes()) {
            if key != "ids[]" {
                continue;
            }
            let Ok(id) = uuid::Uuid::parse_str(&value) else {
                return Err(BulkFormError::InvalidId {
                    action,
                    value: value.into_owned(),
                });
            };
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        let stage = single_form_field(body, "stage");
        Ok(Self { action, ids, stage })
    }
}

/// The bulk action the list is showing, from its `?batch=<id>`.
///
/// A batch that has ended is told as a flash message, the way the list has
/// always reported a bulk action, so it reads and is styled as every other
/// outcome. It is set again on every visit to the URL while the batch record lives. A running one is returned for the progress
/// panel above the table. Only the person who submitted the batch, or an
/// administrator, sees either; an id that is not a batch, or not theirs, shows
/// nothing.
async fn show_batch(
    state: &AppState,
    session: &Session,
    viewer: &crate::tap::UserContext,
    id: Option<&String>,
) -> Option<serde_json::Value> {
    use crate::batch::BatchStatus;
    use crate::i18n::UiMessage;

    let id = uuid::Uuid::parse_str(id?).ok()?;
    let operation = state.batch().get(id).await.ok().flatten()?;
    if operation.owner_id != viewer.id && !viewer.is_network_admin() {
        return None;
    }
    let progress = &operation.progress;
    let message = match operation.status {
        BatchStatus::Pending | BatchStatus::Running => {
            return Some(serde_json::json!({
                "id": operation.id,
                "processed": progress.processed,
                "total": progress.total,
                "percentage": progress.percentage,
            }));
        }
        BatchStatus::Complete => operation
            .result
            .as_ref()
            .and_then(|r| r.get("message_ui"))
            .and_then(|m| serde_json::from_value::<UiMessage>(m.clone()).ok())?,
        BatchStatus::Failed => UiMessage::new("The bulk action stopped: {reason}")
            .arg("reason", operation.error.unwrap_or_default())
            .error(),
        BatchStatus::Cancelled => {
            UiMessage::new("The bulk action was cancelled after {processed} of {total} items.")
                .arg("processed", progress.processed.to_string())
                .arg("total", progress.total.to_string())
        }
    };
    flash::set(session, flash::Level::Status, message).await;
    None
}

/// Bulk operations on content items.
///
/// POST /admin/content/bulk
async fn bulk_content_action(
    State(state): State<AppState>,
    session: Session,
    body: axum::body::Bytes,
) -> Response {
    let Ok(body) = std::str::from_utf8(&body) else {
        return render_error("The form could not be read.");
    };
    // An unreadable id does not refuse the request here: the permission and
    // form checks still run first, and the selection is refused below them,
    // before any write.
    let (form, invalid_id) = match BulkActionForm::parse(body) {
        Ok(form) => (form, None),
        Err(BulkFormError::InvalidId { action, value }) => (
            BulkActionForm {
                action,
                ids: Vec::new(),
                stage: None,
            },
            Some(value),
        ),
        Err(BulkFormError::Malformed(reason)) => {
            tracing::debug!(reason, "bulk action body refused");
            return render_error("The form could not be read.");
        }
    };

    // A bulk action is gated on the permissions for the action it performs, not
    // on one permission for the whole screen: bulk delete is a delete, and a
    // role that may publish must not get a delete for free by routing it
    // through this endpoint. The registry holds each action's permission sets
    // (publish and unpublish need `publish content` on top of the edit
    // permission, promote and sticky the publish or administer permission),
    // asked once here so the screen refuses rather than reporting every item as
    // failed; the executor asks again, as the user the database has, before
    // every chunk. A move to another stage is an edit, and each item's move is
    // then decided by the workflow in `ItemService::update`. An unrecognized
    // action asks for the edit permission and is then rejected as unknown below.
    let registry = state.batch_executor().registry();
    let action = registry.get(&form.action);
    let user = match action {
        Some(_) => require_login(&state, &session).await,
        None => {
            require_any_permission(&state, &session, &[EDIT_ANY_CONTENT, "edit own content"]).await
        }
    };
    let user = match user {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let user_ctx = admin_user_context(&state, &user).await;
    // The page's own gate, as before; `item_bulk` asks again before it runs.
    if action.is_some_and(|action| !action.permits(&user_ctx)) {
        return render_forbidden("You do not have permission to view this page.");
    }
    // The form token and the saved state of the list's bulk form. The
    // confirmation page rebuilds a bulk delete under this form's id, so a
    // confirmed delete passes here too.
    let posted = PostedForm(
        url::form_urlencoded::parse(body.as_bytes())
            .into_owned()
            .collect(),
    );
    let form_state =
        match admin_form::check(&state, &session, &user, &posted, BULK_FORM_ID, Vec::new()).await {
            Ok(form_state) => form_state,
            Err(Ok(errors)) => return super::admin_form::refused(&errors),
            Err(Err(response)) => return response,
        };

    let Some(action) = action else {
        flash::set(
            &session,
            flash::Level::Error,
            crate::i18n::UiMessage::new("Unknown action: {action}")
                .arg("action", form.action.chars().take(64).collect::<String>()),
        )
        .await;
        return Redirect::to("/admin/content").into_response();
    };

    // Never act on part of a selection the browser did not send cleanly. The
    // value is echoed escaped and cut short: it is whatever the client sent.
    if let Some(value) = invalid_id {
        let shown: String = value.chars().take(64).collect();
        flash::set(
            &session,
            flash::Level::Error,
            crate::i18n::UiMessage::new("Nothing was changed: \"{value}\" is not a valid item id.")
                .arg("value", shown),
        )
        .await;
        return Redirect::to("/admin/content").into_response();
    }

    if form.ids.is_empty() {
        flash::set(
            &session,
            flash::Level::Error,
            crate::i18n::UiMessage::new("No items selected."),
        )
        .await;
        return Redirect::to("/admin/content").into_response();
    }

    // A move needs a target, and the target must be a stage id. Refused whole,
    // before any write; whether the stage exists, and whether this user may
    // move each item there, is the service's decision per item.
    let mut params = serde_json::json!({ "item_ids": form.ids });
    if action.needs_stage() {
        match form
            .stage
            .as_deref()
            .and_then(|v| uuid::Uuid::parse_str(v.trim()).ok())
        {
            Some(stage) => params["stage"] = serde_json::json!(stage),
            None => {
                flash::set(
                    &session,
                    flash::Level::Error,
                    crate::i18n::UiMessage::new("Nothing was moved: choose a stage."),
                )
                .await;
                return Redirect::to("/admin/content").into_response();
            }
        }
    }

    // The one submit path: a selection that fits in this request has run when
    // this returns, a larger one runs on the queue. Either way the list shows
    // the batch, so a person sees where it is and how it ended.
    let mut bulk = serde_json::json!({ "action": form.action, "ids": form.ids });
    if let Some(stage) = params.get("stage") {
        bulk["stage"] = stage.clone();
    }
    let batch = match super::web_tool::run(&state, user_ctx.id, "item_bulk", bulk).await {
        Ok(output) => output["batch_id"].as_str().unwrap_or_default().to_string(),
        Err(e @ crate::tools::ToolError::Forbidden { .. }) => {
            return super::web_tool::refusal(&e, "You do not have permission to view this page.");
        }
        Err(e) => return super::web_tool::refusal(&e, "The action could not be run."),
    };
    admin_form::submitted(&state, &user, &form_state, &posted).await;

    Redirect::to(&format!("/admin/content?batch={batch}")).into_response()
}

/// The add form of a media type, under the library.
///
/// GET /admin/content/media/add/{type}
async fn add_media_form(
    State(state): State<AppState>,
    session: Session,
    Path(type_name): Path<String>,
) -> Response {
    if Place::of(&state, &type_name) != Place::Media {
        return render_not_found();
    }
    add_content_form(State(state), session, Path(type_name)).await
}

/// Save the add form of a media type, under the library: a type that is not
/// of media has no such form.
///
/// POST /admin/content/media/add/{type}
async fn add_media_submit(
    State(state): State<AppState>,
    session: Session,
    lang: Extension<crate::middleware::language::ResolvedLanguage>,
    Path(type_name): Path<String>,
    form: ItemPost,
) -> Response {
    if Place::of(&state, &type_name) != Place::Media {
        return render_not_found();
    }
    add_content_submit(State(state), session, lang, Path(type_name), form).await
}

/// A media item's edit form, with the page of its uses below it that the
/// address asks for (`uses_after`).
///
/// GET /admin/content/media/{id}/edit
async fn edit_media_form(
    State(state): State<AppState>,
    session: Session,
    Path(item_id): Path<uuid::Uuid>,
    axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Response {
    let (user_ctx, item, _) = match edit_gate(&state, &session, item_id, false).await {
        Ok(gate) => gate,
        Err(refusal) => return refusal,
    };
    if item.kind != crate::content::kind::MEDIA_CODE {
        return render_not_found();
    }
    let Some(content_type) = state.content_types().get(&item.item_type) else {
        return render_server_error("Content type not found.");
    };
    let after = params
        .get("uses_after")
        .and_then(|token| crate::content::media_usage::UseCursor::parse(token));
    let used_in = match super::media_admin::used_in_view(&state, &user_ctx, &item, after.as_ref())
        .await
    {
        Ok(used_in) => used_in,
        Err(e) => {
            tracing::error!(error = %format!("{e:#}"), item_id = %item_id, "failed to read a media item's uses");
            return render_server_error("The media item's uses could not be read.");
        }
    };
    render_content_form_page(
        &state,
        &session,
        &user_ctx,
        &content_type,
        Some(&item),
        None,
        &[],
        None,
        Some(used_in),
    )
    .await
}

/// Save a media item's edit form: an item that is not of media has no such
/// form here, whatever the generic edit form would do with it.
///
/// POST /admin/content/media/{id}/edit
async fn edit_media_submit(
    State(state): State<AppState>,
    session: Session,
    Path(item_id): Path<uuid::Uuid>,
    post: ItemPost,
) -> Response {
    match state.items().load_shown(item_id).await {
        Ok(Some(item)) if item.kind == crate::content::kind::MEDIA_CODE => {}
        Ok(_) => return render_not_found(),
        Err(e) => {
            tracing::error!(error = %format!("{e:#}"), item_id = %item_id, "failed to load a media item");
            return render_server_error("The media item could not be read.");
        }
    }
    edit_content_submit(State(state), session, Path(item_id), post).await
}

/// Build admin content routes.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/admin/content", get(list_content))
        .route("/admin/content/moderated", get(list_moderated))
        .route("/admin/content/add", get(select_content_type))
        .route(
            "/admin/content/add/{type}",
            get(add_content_form).post(add_content_submit.erased()),
        )
        .route(
            "/admin/content/{id}/edit",
            get(edit_content_form).post(edit_content_submit.erased()),
        )
        .route(
            "/admin/content/{id}/delete",
            get(delete_content_form).post(delete_content.erased()),
        )
        .route(
            "/admin/content/{id}/clone",
            get(clone_content_form).post(clone_content_submit.erased()),
        )
        .route("/admin/content/bulk", post(bulk_content_action))
        // A media item's forms (BG15 part 9): the same form, under the library.
        .route(
            "/admin/content/media/add/{type}",
            get(add_media_form).post(add_media_submit.erased()),
        )
        .route(
            "/admin/content/media/{id}/edit",
            get(edit_media_form).post(edit_media_submit.erased()),
        )
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    const A: &str = "0190a0b0-0000-7000-8000-00000000000a";
    const B: &str = "0190a0b0-0000-7000-8000-00000000000b";
    const C: &str = "0190a0b0-0000-7000-8000-00000000000c";

    fn uuid(s: &str) -> uuid::Uuid {
        uuid::Uuid::parse_str(s).unwrap()
    }

    /// The title sort is the expression idx_item_no_profile_title indexes, so the
    /// first page of a large site reads from the index in either direction.
    #[test]
    fn the_title_sort_is_the_natural_index_expression() {
        let index = include_str!("../../migrations/20270102155058_item_no_profile_title_index.sql");
        let title_sql = CONTENT_SORTS
            .iter()
            .find(|(k, _)| *k == "title")
            .map(|(_, sql)| *sql)
            .unwrap_or_default();
        assert_eq!(title_sql, "lower(title) COLLATE trovato_natural");
        assert!(index.starts_with("-- no-transaction\n"), "{index}");
        assert!(
            index.contains(&format!(
                "CREATE INDEX CONCURRENTLY idx_item_no_profile_title\n    \
                 ON item (({title_sql})) WHERE kind NOT IN (4, 8);"
            )),
            "{index}"
        );
    }

    #[test]
    fn several_ids_are_read_in_the_order_they_were_sent() {
        let body = format!("_token=t&action=publish&ids%5B%5D={B}&ids%5B%5D={A}&ids[]={C}");
        let form = BulkActionForm::parse(&body).unwrap();
        assert_eq!(form.ids, vec![uuid(B), uuid(A), uuid(C)]);
        assert_eq!(form.action, "publish");
    }

    #[test]
    fn a_token_with_reserved_characters_is_read_once() {
        // `+`, `/` and `=` percent encoded, and a literal `+` for a space, as a
        // browser encodes the form.
        let body = format!("_token=a%2Bb%2Fc%3D%3D+d&action=delete&ids%5B%5D={A}");
        let form = BulkActionForm::parse(&body).unwrap();
        assert_eq!(form.action, "delete");
        assert_eq!(form.ids, vec![uuid(A)]);
    }

    #[test]
    fn an_unreadable_id_is_an_error_that_keeps_the_token_and_action() {
        let body = format!("_token=t&action=publish&ids%5B%5D={A}&ids%5B%5D=not-a-uuid");
        assert_eq!(
            BulkActionForm::parse(&body),
            Err(BulkFormError::InvalidId {
                action: "publish".to_string(),
                value: "not-a-uuid".to_string(),
            })
        );
    }

    #[test]
    fn a_repeated_id_is_kept_once_at_its_first_position() {
        let body = format!("_token=t&action=publish&ids[]={A}&ids[]={B}&ids[]={A}");
        let form = BulkActionForm::parse(&body).unwrap();
        assert_eq!(form.ids, vec![uuid(A), uuid(B)]);
    }

    #[test]
    fn a_repeated_token_or_action_is_malformed() {
        assert!(matches!(
            BulkActionForm::parse("_token=t&_token=t&action=publish"),
            Err(BulkFormError::Malformed(_))
        ));
        assert!(matches!(
            BulkActionForm::parse("_token=t&action=publish&action=delete"),
            Err(BulkFormError::Malformed(_))
        ));
    }

    #[test]
    fn a_missing_token_or_action_is_malformed() {
        assert!(matches!(
            BulkActionForm::parse("action=publish"),
            Err(BulkFormError::Malformed(_))
        ));
        assert!(matches!(
            BulkActionForm::parse("_token=t"),
            Err(BulkFormError::Malformed(_))
        ));
    }

    #[test]
    fn no_ids_is_an_empty_selection() {
        let form = BulkActionForm::parse("_token=t&action=unpublish").unwrap();
        assert!(form.ids.is_empty());
    }
}
