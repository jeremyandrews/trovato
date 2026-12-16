//! What editing in a stage looks like (B431): the stage indicator and
//! switcher every admin page carries, the preview banner on front end pages,
//! the notices on the item edit form, and the status message after a save in
//! a stage.
//!
//! Each builds the values a template shows; the templates put every word
//! through `t`. Nothing here blocks anything: a notice informs, and the
//! stage's review page decides what a publish does. A stage is named only to
//! a viewer who may use stages; anyone else is told "another stage".

use serde::Serialize;
use tower_sessions::Session;
use uuid::Uuid;

use crate::content::{PUBLISH_STAGES, USE_STAGES};
use crate::models::stage::{LIVE_STAGE_ID, Stage};
use crate::state::AppState;
use crate::tap::UserContext;

/// Where the stage switch form posts (`routes::admin::select_stage`).
pub const SWITCH_ACTION: &str = "/admin/stage/select";

/// The hidden field both switch forms return to the page through: named for
/// the stage switch, so its id never meets another form's `destination`.
pub const RETURN_FIELD: &str = "stage_return";

tokio::task_local! {
    /// The address of the GET request being handled, path and query: the
    /// page a stage switch returns to, with its filters, sort and page.
    /// Set for every request by [`crate::middleware::scope_theme`].
    static REQUEST_TARGET: Option<String>;
}

/// Run `f`, a request, with `target` (its path and query, when it is a GET)
/// where the stage switch form finds the page to return to.
pub async fn scope_request<F: std::future::Future>(target: Option<String>, f: F) -> F::Output {
    REQUEST_TARGET.scope(target, f).await
}

/// The path and query of the GET request being handled; `None` outside a
/// request or for any other method, whose address may not answer a GET.
fn request_target() -> Option<String> {
    REQUEST_TARGET
        .try_with(Clone::clone)
        .ok()
        .flatten()
        .filter(|t| t.starts_with('/') && !t.starts_with("//"))
}

/// The page context key a route sets when its page shows a stage it chose
/// itself rather than the session's (an item link naming `?stage=`): the
/// stage's id, Live's for Live.
pub const PAGE_STAGE_KEY: &str = "page_stage";

/// The id of the stage indicator's switch form.
pub const SWITCH_FORM_ID: &str = "stage_switch_form";

/// The id of the preview banner's "Switch to Live" form.
pub const PREVIEW_FORM_ID: &str = "stage_preview_form";

/// One stage the switcher offers.
#[derive(Debug, Clone, Serialize)]
pub struct StageOption {
    /// The stage.
    pub id: Uuid,
    /// Its label.
    pub label: String,
    /// Whether the session works in it now.
    pub selected: bool,
}

/// The link to the current stage's review page, with its counts.
#[derive(Debug, Clone, Serialize)]
pub struct ReviewLink {
    /// The review page.
    pub href: String,
    /// Changes the stage holds.
    pub changes: usize,
    /// Of them, how many need a decision.
    pub decisions: usize,
}

/// The stage indicator and switcher on an admin page.
#[derive(Debug, Clone, Serialize)]
pub struct StageIndicator {
    /// The stage the session works in; `None` on Live.
    pub current: Option<StageOption>,
    /// The switch form, drawn by the form renderer: the select, the page
    /// to return to and Switch.
    pub form: String,
    /// The current stage's review, for a holder of `publish stages`.
    pub review: Option<ReviewLink>,
}

/// The front end banner shown while the session previews a stage.
#[derive(Debug, Clone, Serialize)]
pub struct PreviewBanner {
    /// The stage's label.
    pub label: String,
    /// The "Switch to Live" form, drawn by the form renderer.
    pub form: String,
    /// The stage's review page, for a holder of `publish stages`.
    pub review_href: Option<String>,
}

/// One notice on the item edit form.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EditNotice {
    /// `live_modified` (Live changed after this stage's change),
    /// `also_in_stage` (in a stage: another stage changes it too) or
    /// `staged_elsewhere` (on Live: a stage changes it).
    pub kind: &'static str,
    /// The other stages the viewer may know by name, each once.
    pub stages: Vec<String>,
    /// Whether a stage the viewer may not know by name is among them: the
    /// template says "another stage" for it.
    pub unnamed: bool,
    /// Who changed Live, for `live_modified`, when known.
    pub by: Option<String>,
    /// When Live changed, in words, for `live_modified`.
    pub on: Option<String>,
}

/// The review page of `stage`.
pub fn review_href(stage: Uuid) -> String {
    format!("/admin/content/stages/{stage}")
}

/// The stage indicator for `viewer` on the admin page at `path`, or `None`
/// when they may not use stages. One statement for the stages, and for a
/// publisher in a stage one review of it for the counts: computed once per
/// page, as `render_admin_template` asks once.
pub async fn admin_indicator(
    state: &AppState,
    viewer: &UserContext,
    session: &Session,
    path: &str,
    shell: &super::admin_nav::AdminShell,
) -> Option<StageIndicator> {
    if !viewer.authenticated || !viewer.can(USE_STAGES) {
        return None;
    }
    let mut stages = match Stage::list_all(state.db()).await {
        Ok(stages) => stages,
        Err(e) => {
            tracing::warn!(error = %e, "could not list the stages for the indicator");
            return None;
        }
    };
    // Live first, whatever its weight.
    stages.sort_by_key(|s| s.id != LIVE_STAGE_ID);
    let requested = super::helpers::session_stage(session).await;
    let current_id = requested
        .filter(|id| stages.iter().any(|s| s.id == *id))
        .unwrap_or(LIVE_STAGE_ID);
    let options: Vec<StageOption> = stages
        .iter()
        .map(|s| StageOption {
            id: s.id,
            label: s.label.clone(),
            selected: s.id == current_id,
        })
        .collect();
    let current = options
        .iter()
        .find(|o| o.selected && o.id != LIVE_STAGE_ID)
        .cloned();
    // The link only when the review would open: never a refused or failed
    // review offered as an empty one.
    let review = match &current {
        Some(stage) if viewer.can(PUBLISH_STAGES) => {
            match state.stage().stage_counts(stage.id, viewer).await {
                Ok(counts) => counts.map(|counts| ReviewLink {
                    href: review_href(stage.id),
                    changes: counts.changes,
                    decisions: counts.decisions,
                }),
                Err(e) => {
                    tracing::warn!(error = %e, "could not count the stage's changes");
                    None
                }
            }
        }
        _ => None,
    };
    // Back to this very page, its filters, sort and page included.
    let destination = request_target()
        .unwrap_or_else(|| if path.is_empty() { "/admin" } else { path }.to_string());
    let form = crate::form::Form::new(SWITCH_FORM_ID)
        .action(SWITCH_ACTION)
        .attribute("class", "admin-stage__switch")
        .element(
            RETURN_FIELD,
            crate::form::FormElement::hidden().default_value(destination.as_str()),
        )
        .element("stage_id", {
            let mut select = crate::form::FormElement::select(
                options
                    .iter()
                    .map(|o| (o.id.to_string(), o.label.clone()))
                    .collect(),
            )
            .data_options()
            .title("Work in")
            .default_value(current_id.to_string())
            .weight(1);
            // Every option is a real choice: no empty placeholder.
            select.required = true;
            select
        })
        .element(
            "stage_switch",
            crate::form::FormElement::submit("Switch")
                .attribute("class", "button--secondary button--small")
                .weight(2),
        );
    let form = render_unsaved(state, session, form, Some(shell)).await?;
    Some(StageIndicator {
        current,
        form,
        review,
    })
}

/// `form` drawn by the one form renderer with a CSRF token of its own and no
/// saved form state, as the Log out form is (`admin_form::render_logout`):
/// the switch handler checks only the token, so a page view stores no form
/// state; the token itself is kept in the session, as every token is.
/// On an admin page, in the admin language of `shell`.
async fn render_unsaved(
    state: &AppState,
    session: &Session,
    form: crate::form::Form,
    shell: Option<&super::admin_nav::AdminShell>,
) -> Option<String> {
    let token = crate::form::csrf::generate_csrf_token(session).await;
    let render = || super::admin_form::render_logout(state, form, token);
    let rendered = match shell {
        Some(shell) => shell.scope(render),
        None => render(),
    };
    match rendered {
        Ok(html) => Some(html),
        Err(e) => {
            tracing::error!(error = %e, "failed to render the stage switch form");
            None
        }
    }
}

/// The preview banner for a front end page at `path`, when `viewer` is
/// signed in, may use stages and the page shows a stage that exists: the
/// stage the page chose itself (`shown`: `Some(Some(id))`, Live as
/// `Some(None)` or an id that is no stage), else the session's. `None` on
/// Live, so a Live page pays nothing for it.
pub async fn preview_banner(
    state: &AppState,
    viewer: &UserContext,
    session: &Session,
    path: &str,
    shown: Option<Option<Uuid>>,
) -> Option<PreviewBanner> {
    if !viewer.authenticated || !viewer.can(USE_STAGES) {
        return None;
    }
    let requested = match shown {
        Some(stage) => stage?,
        None => super::helpers::session_stage(session).await?,
    };
    if requested == LIVE_STAGE_ID {
        return None;
    }
    let stage = match Stage::find_by_id(state.db(), requested).await {
        Ok(stage) => stage?,
        Err(e) => {
            tracing::warn!(error = %e, "could not read the stage for the preview banner");
            return None;
        }
    };
    let destination = if path.starts_with('/') { path } else { "/" };
    let form = crate::form::Form::new(PREVIEW_FORM_ID)
        .action(SWITCH_ACTION)
        .attribute("class", "stage-preview__switch")
        .element(
            RETURN_FIELD,
            crate::form::FormElement::hidden().default_value(destination),
        )
        .element(
            "stage_id",
            crate::form::FormElement::hidden().default_value(LIVE_STAGE_ID.to_string()),
        )
        .element(
            "stage_preview_switch",
            crate::form::FormElement::submit("Switch to Live")
                .attribute("class", "stage-preview__button")
                .weight(1),
        );
    let form = render_unsaved(state, session, form, None).await?;
    Some(PreviewBanner {
        label: stage.label,
        form,
        // The review runs from the network host only: on a site's own host
        // it would be refused, so it is not offered.
        review_href: (viewer.can(PUBLISH_STAGES) && !crate::tenant_scope::on_site_host())
            .then(|| review_href(stage.id)),
    })
}

/// The notices for `viewer` editing item `item_id` in stage `working`
/// (`None`: on Live): Live changed after this stage's change, another stage
/// changes it too, or (on Live) a stage changes it. Never a refusal; empty
/// when the status cannot be read.
pub async fn edit_notices(
    state: &AppState,
    viewer: &UserContext,
    working: Option<Uuid>,
    item_id: Uuid,
) -> Vec<EditNotice> {
    let status = match state.stage().item_stage_status(&[item_id], viewer).await {
        Ok(status) => status,
        Err(e) => {
            tracing::warn!(error = %e, "could not read where the item is staged");
            return Vec::new();
        }
    };
    notices_of(status.of(item_id), working)
}

/// [`edit_notices`] from the item's entries.
fn notices_of(entries: &[crate::stage::ItemStageEntry], working: Option<Uuid>) -> Vec<EditNotice> {
    let mut out = Vec::new();
    let names = |others: &mut dyn Iterator<Item = &crate::stage::ItemStageEntry>| {
        let mut seen: Vec<String> = Vec::new();
        let mut unnamed = false;
        for entry in others {
            if !entry.named {
                unnamed = true;
            } else if !seen.contains(&entry.stage) {
                seen.push(entry.stage.clone());
            }
        }
        (seen, unnamed)
    };
    match working {
        Some(stage) => {
            if let Some(live) = entries
                .iter()
                .filter(|e| e.stage_id == stage)
                .find_map(|e| e.live_changed.as_ref())
            {
                out.push(EditNotice {
                    kind: "live_modified",
                    stages: Vec::new(),
                    unnamed: false,
                    by: live.by.clone(),
                    on: Some(live.on.clone()),
                });
            }
            let (stages, unnamed) = names(&mut entries.iter().filter(|e| e.stage_id != stage));
            if !stages.is_empty() || unnamed {
                out.push(EditNotice {
                    kind: "also_in_stage",
                    stages,
                    unnamed,
                    by: None,
                    on: None,
                });
            }
        }
        None => {
            let (stages, unnamed) = names(&mut entries.iter());
            if !stages.is_empty() || unnamed {
                out.push(EditNotice {
                    kind: "staged_elsewhere",
                    stages,
                    unnamed,
                    by: None,
                    on: None,
                });
            }
        }
    }
    out
}

/// Say, after a save placed in stage `stage`, where it went and that Live
/// does not have it until the stage is published. Nothing for a save on
/// Live.
pub async fn flash_saved_in_stage(state: &AppState, session: &Session, stage: Uuid) {
    if stage == LIVE_STAGE_ID {
        return;
    }
    let label = match Stage::find_by_id(state.db(), stage).await {
        Ok(Some(stage)) => stage.label,
        Ok(None) => return,
        Err(e) => {
            tracing::warn!(error = %e, "could not read the stage a save went to");
            return;
        }
    };
    let message =
        crate::i18n::UiMessage::new("Saved in {stage}. Not on Live until the stage is published.")
            .arg("stage", label);
    super::flash::set(session, super::flash::Level::Status, message).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stage::review::{ANOTHER_STAGE, ConflictCode, ItemChange};
    use crate::stage::{ItemStageEntry, LiveChange};

    fn entry(stage: Uuid, label: &str, live: bool) -> ItemStageEntry {
        let item = Uuid::now_v7();
        ItemStageEntry {
            stage_id: stage,
            stage: label.to_string(),
            named: label != ANOTHER_STAGE,
            key: format!("revision:{item}"),
            group_kind: "items".to_string(),
            item_id: item,
            change: ItemChange::Changed,
            staged_at: 1,
            live_changed: live.then(|| LiveChange {
                at: 2,
                on: "1 December".to_string(),
                by: Some("Anna".to_string()),
            }),
            conflicts: if live {
                vec![ConflictCode::LiveModified]
            } else {
                Vec::new()
            },
            other_stages: Vec::new(),
        }
    }

    #[test]
    fn in_a_stage_live_modified_and_the_other_stages_are_said() {
        let (spring, autumn) = (Uuid::now_v7(), Uuid::now_v7());
        let entries = [
            entry(spring, "Spring campaign", true),
            entry(autumn, "Autumn campaign", false),
        ];
        let notices = notices_of(&entries, Some(spring));
        assert_eq!(notices.len(), 2);
        assert_eq!(notices[0].kind, "live_modified");
        assert_eq!(notices[0].by.as_deref(), Some("Anna"));
        assert_eq!(notices[1].kind, "also_in_stage");
        assert_eq!(notices[1].stages, vec!["Autumn campaign".to_string()]);
        assert!(!notices[1].unnamed);
    }

    #[test]
    fn on_live_every_stage_is_said_once_and_unnamed_ones_once() {
        let entries = [
            entry(Uuid::now_v7(), ANOTHER_STAGE, false),
            entry(Uuid::now_v7(), ANOTHER_STAGE, false),
        ];
        let notices = notices_of(&entries, None);
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].kind, "staged_elsewhere");
        assert!(notices[0].stages.is_empty(), "never a name");
        assert!(notices[0].unnamed);
        assert!(notices_of(&[], None).is_empty());
    }
}
