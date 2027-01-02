//! Reports: the status report, the cron report and the site log (B107, B161).
//!
//! `/admin/reports/status` checks the versions, the database, the cache
//! server, cron, the file system and the security settings, now, and links to
//! running cron by hand; it takes `administer site`.
//! `/admin/reports/cron` shows the last cron run (when, on which server, how
//! long, what it did) and runs cron now, in this process, from a button; it
//! takes `run cron` or `administer site`. Its two settings, the built-in
//! scheduler's interval and the resident queue runner (B341), are saved from
//! forms on the same page and take `administer site` alone.
//! `/admin/reports/log` pages through `system_log`, filtered by message text,
//! level and type, and sorted by time, level or type. It takes
//! `administer site`, as `/cron/status` does, and also opens to
//! `access site reports`, as Drupal's recent log messages do.

use super::flash;
use crate::redis_conn::BoundedRedis;
use std::collections::HashMap;

use crate::routes::routing::{Erase as _, get};
use axum::extract::{Query, State};
use axum::response::{IntoResponse, Redirect, Response};
use axum::{Form, Router};
use serde::Serialize;
use sqlx::{Postgres, QueryBuilder};
use tower_sessions::Session;

use crate::content::submission::PostedForm;
use crate::cron::{
    CRON_INTERVAL_CONFIG_KEY, CronIntervalSource, CronResult, QueueRunnerConfig,
    save_queue_runner_config,
};
use crate::form::{FormElement, FormState, ProcessError, ValidationError};
use crate::models::SiteConfig;
use crate::models::role::{VIEW_AUDIT_LOG, permission_here};
use crate::state::AppState;
use crate::system_log::LogFilter;

use super::admin_list::{ListQuery, PER_PAGE};
use super::admin_trail::{Reader, Window};
use super::helpers::{
    render_admin_template, render_error, render_server_error, require_any_permission,
    require_permission,
};

/// The permission both reports take.
const PERMISSION: &str = "administer site";

/// The site log's own permission, Drupal's: it opens the log and nothing else.
pub const LOG_PERMISSION: &str = "access site reports";

/// Either runs cron by hand. `administer site` is what ran it before B161.
const CRON_PERMISSIONS: &[&str] = &["run cron", PERMISSION];

/// The levels the log filter offers.
const LEVELS: &[&str] = &["error", "warn", "info"];

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/admin/reports/cron",
            get(cron_report).post(run_cron_now.erased()),
        )
        .route(
            "/admin/reports/cron/scheduler",
            crate::routes::routing::post(save_scheduler_settings),
        )
        .route(
            "/admin/reports/cron/queue-runner",
            crate::routes::routing::post(save_queue_runner_settings),
        )
        .route("/admin/reports/status", get(status_report))
        .route("/admin/reports/log", get(log_report))
        .route("/admin/reports/tools", get(tools_report))
        .route("/admin/reports/accessibility", get(accessibility_report))
        .route("/admin/reports/page-not-found", get(page_not_found_report))
        .route(
            "/admin/reports/page-not-found/settings",
            get(page_not_found_settings_form).post(save_page_not_found_settings.erased()),
        )
}

// =============================================================================
// Cron
// =============================================================================

/// The last run, as the template shows it.
#[derive(Debug, Serialize)]
struct LastRunView {
    timestamp: i64,
    hostname: String,
    status: String,
    duration_ms: Option<u64>,
    tasks: Vec<String>,
    /// The raw result, for a record written before the fields above existed.
    result: String,
}

/// The Run now form, through the forms pipeline.
fn run_now_form() -> crate::form::Form {
    crate::form::Form::new("cron_run_now_form")
        .action("/admin/reports/cron")
        .element("op", FormElement::submit("Run cron now").weight(0))
}

/// The scheduler settings form's id.
const SCHEDULER_FORM_ID: &str = "cron_scheduler_settings_form";

/// The built-in scheduler's one setting, through the forms pipeline.
fn scheduler_settings_form(interval_secs: u64) -> crate::form::Form {
    crate::form::Form::new(SCHEDULER_FORM_ID)
        .action("/admin/reports/cron/scheduler")
        .element(
            "interval_secs",
            FormElement::textfield()
                .title("Scheduled interval (seconds)")
                .description(
                    "How often this server runs cron on its own, with no external caller \
                     needed. The default is 300 (five minutes); 0 turns the built-in \
                     scheduler off.",
                )
                .default_value(interval_secs.to_string())
                .attribute("inputmode", "numeric")
                .required()
                .weight(0),
        )
        .element(
            "op",
            FormElement::submit("Save scheduler setting").weight(10),
        )
}

/// The queue runner settings form's id and address.
const QUEUE_RUNNER_FORM_ID: &str = "cron_queue_runner_settings_form";
const QUEUE_RUNNER_PATH: &str = "/admin/reports/cron/queue-runner";

/// The resident queue runner's two settings, through the forms pipeline.
fn queue_runner_settings_form(config: &QueueRunnerConfig) -> crate::form::Form {
    crate::form::Form::new(QUEUE_RUNNER_FORM_ID)
        .action(QUEUE_RUNNER_PATH)
        .element(
            "enabled",
            FormElement::checkbox()
                .title("Run the resident queue runner")
                .description(
                    "Drains queued jobs on its own short cycle instead of at each cron run. \
                     Turning it on takes effect when each server next starts, and cron keeps \
                     draining until then; turning it off, or changing the cycle, takes effect \
                     at the runner's next pass.",
                )
                .default_value(config.enabled)
                .weight(0),
        )
        .element(
            "poll_interval_secs",
            FormElement::textfield()
                .title("Queue runner cycle (seconds)")
                .description(
                    "How long the runner waits between passes. From 1 to 3600; the default is 5.",
                )
                .default_value(config.poll_interval_secs.to_string())
                .attribute("inputmode", "numeric")
                .required()
                .weight(1),
        )
        .element(
            "op",
            FormElement::submit("Save queue runner setting").weight(10),
        )
}

/// GET /admin/reports/cron
async fn cron_report(State(state): State<AppState>, session: Session) -> Response {
    let user = match require_any_permission(&state, &session, CRON_PERMISSIONS).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let viewer = super::helpers::user_context_for(&state, &user).await;

    let last_run = match state.cron().last_run().await {
        Ok(run) => run.map(|run| LastRunView {
            timestamp: run.timestamp,
            hostname: run.hostname,
            status: run.status,
            duration_ms: run.duration_ms,
            tasks: run.tasks,
            result: run.result,
        }),
        Err(e) => {
            tracing::warn!(error = %e, "failed to read the last cron run");
            None
        }
    };

    // The builder's words ("Run cron now") in the viewer's admin language.
    let text = super::admin_nav::AdminText::for_page(&state, &viewer, "/admin/").await;
    let mut form_state = FormState::new("cron_run_now_form", "");
    form_state.user_id = Some(user.id);
    let form_html = match state
        .forms()
        .build(
            run_now_form(),
            &session,
            &super::item_form::tap_state(&state, &viewer),
            form_state,
        )
        .await
        .and_then(|form| text.scope(|| state.theme().render_form(&form)))
    {
        Ok(html) => html,
        Err(e) => {
            tracing::error!(error = %e, "failed to build the cron form");
            return render_server_error("The cron report could not be displayed.");
        }
    };

    // Changing the schedule is a site configuration decision, not merely
    // running cron by hand: a viewer holding only `run cron` (B161) sees the
    // current interval but not an edit form that `save_scheduler_settings`
    // (gated on `PERMISSION` alone) would refuse anyway.
    let scheduler_config = state.cron().scheduler_config().await;
    // With `CRON_INTERVAL_SECS` set the saved setting has no effect, so the
    // form is not offered; the page says where the interval comes from.
    let may_configure_scheduler =
        viewer.can(PERMISSION) && scheduler_config.source != CronIntervalSource::Environment;
    let scheduler_form_html = if may_configure_scheduler {
        let mut scheduler_form_state = FormState::new(SCHEDULER_FORM_ID, "");
        scheduler_form_state.user_id = Some(user.id);
        match state
            .forms()
            .build(
                scheduler_settings_form(scheduler_config.interval_secs),
                &session,
                &super::item_form::tap_state(&state, &viewer),
                scheduler_form_state,
            )
            .await
            .and_then(|form| text.scope(|| state.theme().render_form(&form)))
        {
            Ok(html) => Some(html),
            Err(e) => {
                tracing::error!(error = %e, "failed to build the cron scheduler settings form");
                return render_server_error("The cron report could not be displayed.");
            }
        }
    } else {
        None
    };

    // The queue runner's form, on the same terms as the scheduler's: shown
    // to whoever may save it, the setting alone to a viewer with `run cron`.
    let queue_runner = state.cron().queue_runner_config().await;
    let queue_runner_form_html = if viewer.can(PERMISSION) {
        let mut queue_runner_form_state = FormState::new(QUEUE_RUNNER_FORM_ID, "");
        queue_runner_form_state.user_id = Some(user.id);
        match state
            .forms()
            .build(
                queue_runner_settings_form(&queue_runner),
                &session,
                &super::item_form::tap_state(&state, &viewer),
                queue_runner_form_state,
            )
            .await
            .and_then(|form| text.scope(|| state.theme().render_form(&form)))
        {
            Ok(html) => Some(html),
            Err(e) => {
                tracing::error!(error = %e, "failed to build the queue runner settings form");
                return render_server_error("The cron report could not be displayed.");
            }
        }
    } else {
        None
    };

    let mut context = tera::Context::new();
    context.insert("queue_runner_enabled", &queue_runner.enabled);
    context.insert(
        "queue_runner_interval_secs",
        &queue_runner.poll_interval_secs,
    );
    context.insert("queue_runner_running", &state.cron().queue_runner_running());
    context.insert("queue_runner_form", &queue_runner_form_html);
    context.insert("last_run", &last_run);
    context.insert("run_now_form", &form_html);
    context.insert("scheduler_enabled", &scheduler_config.enabled());
    context.insert("scheduler_interval_secs", &scheduler_config.interval_secs);
    context.insert(
        "scheduler_from_environment",
        &(scheduler_config.source == CronIntervalSource::Environment),
    );
    context.insert("scheduler_form", &scheduler_form_html);
    context.insert("may_configure_scheduler", &may_configure_scheduler);
    context.insert("path", "/admin/reports/cron");
    render_admin_template(&state, &viewer, "admin/reports/cron.html", context).await
}

/// POST /admin/reports/cron: run cron in this process, then back to the
/// report.
async fn run_cron_now(
    State(state): State<AppState>,
    session: Session,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_any_permission(&state, &session, CRON_PERMISSIONS).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let form_state = match super::admin_form::check(
        &state,
        &session,
        &user,
        &posted,
        "cron_run_now_form",
        Vec::new(),
    )
    .await
    {
        Ok(form_state) => form_state,
        Err(Ok(errors)) => return super::admin_form::refused(&errors),
        Err(Err(response)) => return response,
    };

    tracing::info!(user_id = %user.id, "cron run from the admin report");
    // On its own task, as `POST /cron/{key}` runs it: a client that leaves
    // must not tear a run apart half way.
    let cron = state.cron().clone();
    let result = match tokio::spawn(async move { cron.run().await }).await {
        Ok(result) => result,
        Err(e) => CronResult::Failed(format!("cron task did not finish: {e}")),
    };
    let message = match result {
        CronResult::Completed { duration_ms, .. } => {
            format!("Cron ran in {duration_ms} ms.")
        }
        CronResult::Skipped => "Cron is already running on another server.".to_string(),
        CronResult::Failed(error) => format!("Cron failed: {error}"),
    };
    super::admin_form::submitted(&state, &user, &form_state, &posted).await;
    flash::set(&session, flash::Level::Status, message).await;
    Redirect::to("/admin/reports/cron").into_response()
}

/// POST /admin/reports/cron/scheduler: save the built-in scheduler's interval
/// (B178), then back to the report.
async fn save_scheduler_settings(
    State(state): State<AppState>,
    session: Session,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_permission(&state, &session, PERMISSION).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let viewer = super::helpers::user_context_for(&state, &user).await;
    let (form_state, interval_secs) = match state
        .forms()
        .process(
            posted.get("_form_build_id").unwrap_or_default(),
            &posted,
            &session,
            &super::item_form::tap_state(&state, &viewer),
            |form_state| {
                if form_state.form_id != SCHEDULER_FORM_ID {
                    return Err(vec![ValidationError::form(crate::form::FORM_EXPIRED)]);
                }
                match posted
                    .get("interval_secs")
                    .unwrap_or_default()
                    .trim()
                    .parse::<u64>()
                {
                    Ok(n) => Ok(n),
                    Err(_) => Err(vec![ValidationError::field(
                        "interval_secs",
                        "Enter a whole number of seconds, 0 or more.",
                    )]),
                }
            },
        )
        .await
    {
        Ok(checked) => checked,
        Err(ProcessError::Csrf) => {
            return render_error("Invalid or expired form token. Please try again.");
        }
        // A value that is not a whole number: say so on the report, where the
        // form is, rather than calling the form expired.
        Err(ProcessError::Invalid(errors)) => match errors.iter().find(|e| e.field.is_some()) {
            Some(error) => {
                flash::set(&session, flash::Level::Error, error.message.clone()).await;
                return Redirect::to("/admin/reports/cron").into_response();
            }
            None => return super::admin_form::refused(&errors),
        },
    };

    if let Err(e) = SiteConfig::set(
        state.db(),
        CRON_INTERVAL_CONFIG_KEY,
        serde_json::json!(interval_secs),
    )
    .await
    {
        tracing::error!(error = %e, "failed to save the cron scheduler setting");
        return render_server_error("The scheduler setting could not be saved.");
    }

    tracing::info!(
        user_id = %user.id,
        interval_secs,
        "built-in cron scheduler setting changed"
    );
    super::admin_form::submitted(&state, &user, &form_state, &posted).await;
    let message = if interval_secs == 0 {
        "Built-in cron scheduler turned off.".to_string()
    } else {
        format!("Built-in cron scheduler set to run every {interval_secs} seconds.")
    };
    flash::set(&session, flash::Level::Status, message).await;
    Redirect::to("/admin/reports/cron").into_response()
}

/// POST /admin/reports/cron/queue-runner: save the resident queue runner's
/// setting (B341), then back to the report.
async fn save_queue_runner_settings(
    State(state): State<AppState>,
    session: Session,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_permission(&state, &session, PERMISSION).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let viewer = super::helpers::user_context_for(&state, &user).await;
    let (form_state, config) = match state
        .forms()
        .process(
            posted.get("_form_build_id").unwrap_or_default(),
            &posted,
            &session,
            &super::item_form::tap_state(&state, &viewer),
            |form_state| {
                if form_state.form_id != QUEUE_RUNNER_FORM_ID {
                    return Err(vec![ValidationError::form(crate::form::FORM_EXPIRED)]);
                }
                let refused = || {
                    vec![ValidationError::field(
                        "poll_interval_secs",
                        crate::cron::QUEUE_RUNNER_POLL_ERROR,
                    )]
                };
                let poll_interval_secs = posted
                    .get("poll_interval_secs")
                    .unwrap_or_default()
                    .trim()
                    .parse::<u64>()
                    .map_err(|_| refused())?;
                let config = QueueRunnerConfig {
                    // An unticked checkbox is not submitted at all.
                    enabled: posted.get("enabled").is_some(),
                    poll_interval_secs,
                };
                config.validate().map_err(|_| refused())?;
                Ok(config)
            },
        )
        .await
    {
        Ok(checked) => checked,
        Err(ProcessError::Csrf) => {
            return render_error("Invalid or expired form token. Please try again.");
        }
        Err(ProcessError::Invalid(errors)) => match errors.iter().find(|e| e.field.is_some()) {
            Some(error) => {
                flash::set(&session, flash::Level::Error, error.message.clone()).await;
                return Redirect::to("/admin/reports/cron").into_response();
            }
            None => return super::admin_form::refused(&errors),
        },
    };

    if let Err(e) = save_queue_runner_config(state.db(), &config).await {
        tracing::error!(error = %e, "failed to save the queue runner setting");
        return render_server_error("The queue runner setting could not be saved.");
    }

    tracing::info!(
        log_type = "config",
        user_id = %user.id,
        enabled = config.enabled,
        poll_interval_secs = config.poll_interval_secs,
        "queue runner setting saved"
    );
    super::admin_form::submitted(&state, &user, &form_state, &posted).await;
    let message = if config.enabled && !state.cron().queue_runner_running() {
        "Queue runner setting saved. Restart each server to start its runner; cron keeps \
         draining queued jobs until then."
    } else {
        "Queue runner setting saved."
    };
    flash::set(&session, flash::Level::Status, message).await;
    Redirect::to("/admin/reports/cron").into_response()
}

// =============================================================================
// Log
// =============================================================================

/// The log's sortable columns: key and SQL. `time` is the row id, which is
/// the order rows were written in; `level` orders by severity, least first.
const LOG_SORTS: &[(&str, &str)] = &[
    ("time", "id"),
    (
        "level",
        "CASE level WHEN 'error' THEN 3 WHEN 'warn' THEN 2 ELSE 1 END",
    ),
    ("type", "log_type"),
];

/// GET /admin/reports/log
///
/// The parameters: `q` (message contains), `level`, `type`, `sort` and
/// `page`.
async fn log_report(
    State(state): State<AppState>,
    session: Session,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_any_permission(&state, &session, &[LOG_PERMISSION, PERMISSION]).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let viewer = super::helpers::user_context_for(&state, &user).await;

    let query = ListQuery::from_params(&params);
    let sort = query.sort(LOG_SORTS, ("time", true));
    let wanted_level = params.get("level").map(String::as_str).unwrap_or("");
    let level = LEVELS
        .iter()
        .find(|l| **l == wanted_level)
        .map(|l| (*l).to_string());
    let log_type = params
        .get("type")
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty());
    let filter = LogFilter {
        level: level.clone(),
        log_type: log_type.clone(),
        message_like: query.like(),
    };

    let (entries, total) = match crate::system_log::list(
        state.db(),
        &filter,
        Some(&sort.order_by()),
        PER_PAGE,
        query.offset(),
    )
    .await
    {
        Ok(found) => found,
        Err(e) => {
            tracing::error!(error = %e, "failed to read the system log");
            return render_server_error("The log could not be read.");
        }
    };
    let types = crate::system_log::types(state.db())
        .await
        .unwrap_or_default();

    // A level is a fixed word the select translates; a type is data.
    let level_options: Vec<(String, String)> = LEVELS
        .iter()
        .map(|l| ((*l).to_string(), (*l).to_string()))
        .collect();
    let type_options: Vec<(String, String)> =
        types.iter().map(|t| (t.clone(), t.clone())).collect();
    let list = query.view(total, entries.len(), Some(&sort));
    let forms = match super::admin_list::render_forms(
        &state,
        &session,
        &user,
        &list,
        "/admin/reports/log",
        "Filter the log",
        "Message contains",
        vec![
            (
                "level",
                crate::form::FormElement::select(level_options)
                    .title("Level")
                    .placeholder("- Any -")
                    .default_value(level.unwrap_or_default()),
            ),
            (
                "type",
                crate::form::FormElement::select(type_options)
                    .title("Type")
                    .placeholder("- Any -")
                    .default_value(log_type.unwrap_or_default()),
            ),
        ],
    )
    .await
    {
        Ok(forms) => forms,
        Err(response) => return response,
    };

    let mut context = tera::Context::new();
    context.insert("list", &list);
    forms.insert_into(&mut context);
    context.insert("entries", &entries);
    // Each entry's level, as every listing shows a state (`ListState`).
    let states: std::collections::HashMap<String, super::admin_list::StateView> = entries
        .iter()
        .map(|e| {
            (
                e.id.to_string(),
                super::admin_list::ListState::of_log_level(&e.level).view(),
            )
        })
        .collect();
    context.insert("states", &states);
    context.insert("path", "/admin/reports/log");
    render_admin_template(&state, &viewer, "admin/reports/log.html", context).await
}

// =============================================================================
// Page not found (B306)
// =============================================================================

/// The report's sortable columns: key and SQL.
const NOT_FOUND_SORTS: &[(&str, &str)] = &[
    ("hits", "hits"),
    ("first_seen", "first_seen"),
    ("last_seen", "last_seen"),
];

/// GET /admin/reports/page-not-found
///
/// Every address a visitor requested that the site could not find,
/// aggregated per path and language, most frequent first.
async fn page_not_found_report(
    State(state): State<AppState>,
    session: Session,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_any_permission(&state, &session, &[LOG_PERMISSION, PERMISSION]).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let viewer = super::helpers::user_context_for(&state, &user).await;

    let query = ListQuery::from_params(&params);
    let sort = query.sort(NOT_FOUND_SORTS, ("hits", true));

    let (entries, total) = match crate::middleware::not_found_log::list(
        state.db(),
        Some(&sort.order_by()),
        PER_PAGE,
        query.offset(),
    )
    .await
    {
        Ok(found) => found,
        Err(e) => {
            tracing::error!(error = %e, "failed to read the 404 log");
            return render_server_error("The 404 log could not be read.");
        }
    };

    // A "Create redirect" link per row, only while the redirects plugin is
    // enabled and the viewer may use it.
    let offer_redirects = state.redirect_cache().is_some() && viewer.can("administer redirects");

    let mut context = tera::Context::new();
    context.insert("list", &query.view(total, entries.len(), Some(&sort)));
    context.insert("entries", &entries);
    context.insert("offer_redirects", &offer_redirects);
    context.insert("path", "/admin/reports/page-not-found");
    render_admin_template(
        &state,
        &viewer,
        "admin/reports/page-not-found.html",
        context,
    )
    .await
}

/// The settings form's id.
const NOT_FOUND_SETTINGS_FORM_ID: &str = "not_found_log_settings_form";

/// Where the save confirmation waits for the redirect.
const NOT_FOUND_SETTINGS_FLASH: &str = "not_found_log_settings_flash";

/// The settings form, through the kernel's form pipeline.
fn not_found_settings_form(
    settings: &crate::middleware::not_found_log::NotFoundLogSettings,
) -> crate::form::Form {
    crate::form::Form::new(NOT_FOUND_SETTINGS_FORM_ID)
        .action("/admin/reports/page-not-found/settings")
        .element(
            "enabled",
            FormElement::checkbox()
                .title("Record pages visitors could not find")
                .default_value(settings.enabled)
                .weight(0),
        )
        .element(
            "retention_days",
            FormElement::textfield()
                .title("Retention (days)")
                .description("An entry not seen again in this many days is removed.")
                .default_value(settings.retention_days.to_string())
                .attribute("inputmode", "numeric")
                .required()
                .weight(1),
        )
        .element(
            "max_rows",
            FormElement::textfield()
                .title("Maximum rows")
                .description("Only this many addresses are kept, the most frequent first.")
                .default_value(settings.max_rows.to_string())
                .attribute("inputmode", "numeric")
                .required()
                .weight(2),
        )
        .element(
            "ignore",
            FormElement::textarea(6)
                .title("Never record an address containing")
                .description("One case-insensitive substring per line.")
                .default_value(settings.ignore.join("\n"))
                .weight(3),
        )
        .element("op", FormElement::submit("Save settings").weight(10))
}

/// GET /admin/reports/page-not-found/settings
async fn page_not_found_settings_form(State(state): State<AppState>, session: Session) -> Response {
    let user = match require_permission(&state, &session, PERMISSION).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let settings = state.not_found_log().settings();
    render_not_found_settings(&state, &session, &user, &settings, &[]).await
}

async fn render_not_found_settings(
    state: &AppState,
    session: &Session,
    user: &crate::models::User,
    settings: &crate::middleware::not_found_log::NotFoundLogSettings,
    errors: &[ValidationError],
) -> Response {
    let form_html = match super::admin_form::render(
        state,
        session,
        user,
        not_found_settings_form(settings),
        errors,
    )
    .await
    {
        Ok(html) => html,
        Err(response) => return response,
    };
    let flash: Option<String> = session
        .remove(NOT_FOUND_SETTINGS_FLASH)
        .await
        .ok()
        .flatten();

    let mut context = tera::Context::new();
    context.insert("settings_form", &form_html);
    context.insert("flash", &flash);
    context.insert("path", "/admin/reports/page-not-found/settings");

    let viewer = super::helpers::user_context_for(state, user).await;
    render_admin_template(
        state,
        &viewer,
        "admin/reports/page-not-found-settings.html",
        context,
    )
    .await
}

/// POST /admin/reports/page-not-found/settings
async fn save_page_not_found_settings(
    State(state): State<AppState>,
    session: Session,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_permission(&state, &session, PERMISSION).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };

    let retention_days = posted
        .get("retention_days")
        .unwrap_or_default()
        .trim()
        .parse::<i64>()
        .ok()
        .filter(|n| (1..=crate::middleware::not_found_log::MAX_RETENTION_DAYS).contains(n));
    let max_rows = posted
        .get("max_rows")
        .unwrap_or_default()
        .trim()
        .parse::<i64>()
        .ok()
        .filter(|n| *n > 0);
    let mut field_errors = Vec::new();
    if retention_days.is_none() {
        field_errors.push(ValidationError::field(
            "retention_days",
            "Enter a whole number of days, from 1 to 365000.",
        ));
    }
    if max_rows.is_none() {
        field_errors.push(ValidationError::field(
            "max_rows",
            "Enter a whole number of rows, 1 or more.",
        ));
    }

    // The posted values as settings: what a refused form shows again and what
    // an accepted one saves.
    let submitted = crate::middleware::not_found_log::NotFoundLogSettings {
        enabled: posted.contains("enabled"),
        retention_days: retention_days
            .unwrap_or(crate::middleware::not_found_log::DEFAULT_RETENTION_DAYS),
        max_rows: max_rows.unwrap_or(crate::middleware::not_found_log::DEFAULT_MAX_ROWS),
        ignore: posted
            .get("ignore")
            .unwrap_or_default()
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect(),
    };

    let form_state = match super::admin_form::check(
        &state,
        &session,
        &user,
        &posted,
        NOT_FOUND_SETTINGS_FORM_ID,
        field_errors,
    )
    .await
    {
        Ok(form_state) => form_state,
        Err(Ok(errors)) => {
            return render_not_found_settings(&state, &session, &user, &submitted, &errors).await;
        }
        Err(Err(response)) => return response,
    };

    let settings = submitted;

    if let Err(e) = SiteConfig::set(
        state.db(),
        crate::middleware::not_found_log::SETTINGS_KEY,
        settings.to_value(),
    )
    .await
    {
        tracing::error!(error = %e, "failed to save the 404 log settings");
        return render_server_error("The settings could not be saved.");
    }
    // `SiteConfig::set` bumps the `SiteConfig` cache kind, which every
    // server (this one included) picks up within `cache::generation::SETTLE`;
    // reload this server's copy at once so the save is visible immediately.
    if let Err(e) = state.not_found_log().reload_settings(state.db()).await {
        tracing::warn!(error = %e, "failed to reload the 404 log settings after a save");
    }
    super::admin_form::submitted(&state, &user, &form_state, &posted).await;

    tracing::info!(
        log_type = "config",
        user_id = %user.id,
        enabled = settings.enabled,
        retention_days = settings.retention_days,
        max_rows = settings.max_rows,
        "404 log settings changed"
    );
    let _ = session
        .insert(NOT_FOUND_SETTINGS_FLASH, "The settings were saved.")
        .await;
    Redirect::to("/admin/reports/page-not-found/settings").into_response()
}

/// An image whose media item says nothing about what it shows.
#[derive(Debug, Serialize, sqlx::FromRow)]
struct MissingAlt {
    /// The media item, whose form takes the text.
    media_id: uuid::Uuid,
    filename: String,
    created: i64,
    /// Whether the viewer may edit the media item.
    #[sqlx(skip)]
    may_fix: bool,
}

/// Most images the accessibility report lists.
const MISSING_ALT_ROWS: i64 = 50;

/// An item whose rich text holds images with no text alternative, as the
/// "In content" section lists it.
#[derive(Debug, Serialize)]
struct MissingAltItem {
    title: String,
    item_type: String,
    count: i32,
    href: String,
}

/// Most items the accessibility report's "In content" section lists.
const MISSING_ALT_ITEM_ROWS: i64 = 50;

/// GET /admin/reports/accessibility: images without a text alternative,
/// uploaded or written into rich text, the viewer's own accessibility
/// settings, and how the administration is checked.
async fn accessibility_report(State(state): State<AppState>, session: Session) -> Response {
    let user = match require_permission(&state, &session, PERMISSION).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let viewer = super::helpers::user_context_for(&state, &user).await;

    // An image nobody has described, whether or not an item uses it yet. One
    // marked decorative has its answer; a file only an earlier revision of its
    // media item shows is not asked about.
    let undescribed = format!(
        "FROM file_managed f JOIN item m ON m.id = f.media_id AND m.tenant_id = f.tenant_id \
         WHERE f.filemime LIKE 'image/%' AND {} IS NULL AND {}{}",
        crate::content::media::alt_sql("m"),
        crate::content::references::names_file("m", "f"),
        crate::tenant_scope::sql_filter("f.tenant_id"),
    );
    let missing_total: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT COUNT(*) {undescribed}"
    )))
    .fetch_one(state.db())
    .await
    .unwrap_or_else(|e| {
        tracing::warn!(error = %e, "accessibility report: count images");
        0
    });
    let mut missing: Vec<MissingAlt> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT m.id AS media_id, f.filename, f.created {undescribed} \
         ORDER BY f.created DESC, f.id DESC LIMIT $1"
    )))
    .bind(MISSING_ALT_ROWS)
    .fetch_all(state.db())
    .await
    .unwrap_or_default();
    let media: Vec<uuid::Uuid> = missing.iter().map(|m| m.media_id).collect();
    let editable = super::admin::editable_items(&state, &viewer, &media)
        .await
        .unwrap_or_else(|e| {
            tracing::warn!(error = %e, "accessibility report: who may edit the images");
            Default::default()
        });
    for image in &mut missing {
        image.may_fix = editable.contains(&image.media_id);
    }

    let (content_missing_total, content_missing) = content_missing_alt(&state, &viewer).await;

    let prefs = super::admin_nav::Preferences::load(state.db(), user.id).await;

    let mut context = tera::Context::new();
    context.insert("missing_total", &missing_total);
    context.insert("missing", &missing);
    context.insert("content_missing_total", &content_missing_total);
    context.insert("content_missing", &content_missing);
    context.insert("pref_theme", prefs.theme.as_deref().unwrap_or("system"));
    context.insert("pref_slash", &!prefs.search_slash_off);
    context.insert("pref_key", prefs.search_key());
    context.insert("path", "/admin/reports/accessibility");
    render_admin_template(&state, &viewer, "admin/reports/accessibility.html", context).await
}

/// Content items whose rich text holds images with no text alternative: the
/// total with a finding, and the newest [`MISSING_ALT_ITEM_ROWS`], each linked
/// to the item's edit form for a viewer who may edit it, to the item for a
/// viewer who may only view it, and left out for anyone else (B199's listing
/// rule, `routes::admin_dashboard::your_content`). Reads only the stored scan
/// ([`crate::content::accessibility_scan`]), written on save: no item's HTML
/// is parsed here.
async fn content_missing_alt(
    state: &AppState,
    viewer: &crate::tap::UserContext,
) -> (i64, Vec<MissingAltItem>) {
    // This request's site's items, as the rows below: on a site's host the
    // total never counts another site's content.
    let total: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT COUNT(*) FROM item_accessibility \
         JOIN item ON item.id = item_accessibility.item_id \
         WHERE item_accessibility.images_missing_alt > 0 AND {}{}",
        crate::content::kind::listable_predicate_qualified(),
        crate::tenant_scope::sql_filter("item.tenant_id")
    )))
    .fetch_one(state.db())
    .await
    .unwrap_or_else(|e| {
        tracing::warn!(error = %e, "accessibility report: count items");
        0
    });

    let rows: Vec<(uuid::Uuid, i32)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT item_accessibility.item_id, item_accessibility.images_missing_alt \
         FROM item_accessibility JOIN item ON item.id = item_accessibility.item_id \
         WHERE item_accessibility.images_missing_alt > 0 AND {}{} \
         ORDER BY item.changed DESC, item.id DESC LIMIT $1",
        crate::content::kind::listable_predicate_qualified(),
        crate::tenant_scope::sql_filter("item.tenant_id")
    )))
    .bind(MISSING_ALT_ITEM_ROWS)
    .fetch_all(state.db())
    .await
    .unwrap_or_default();
    let counts: HashMap<uuid::Uuid, i32> = rows.into_iter().collect();
    let ids: Vec<uuid::Uuid> = counts.keys().copied().collect();

    let mut items = crate::models::Item::find_by_ids(state.db(), &ids)
        .await
        .unwrap_or_default();
    items.sort_by_key(|i| std::cmp::Reverse((i.changed, i.id)));

    let editor = viewer.can("edit any content");
    let mut content_missing = Vec::new();
    for item in items {
        let href = if editor {
            format!("/admin/content/{}/edit", item.id)
        } else if state
            .items()
            .check_access(&item, "edit", viewer)
            .await
            .unwrap_or(false)
        {
            format!("/item/{}/edit", item.id)
        } else if state
            .items()
            .check_access(&item, "view", viewer)
            .await
            .unwrap_or(false)
        {
            format!("/item/{}", item.id)
        } else {
            continue;
        };
        let count = counts.get(&item.id).copied().unwrap_or(0);
        content_missing.push(MissingAltItem {
            title: item.title.clone(),
            item_type: item.item_type.clone(),
            count,
            href,
        });
    }
    (total, content_missing)
}

// =============================================================================
// Status report
// =============================================================================

/// One line of the status report: what was checked, what it found, and how
/// much it matters.
#[derive(Debug, Serialize)]
struct Requirement {
    /// What was checked, in the source language.
    title: &'static str,
    /// What it found: a version, a time, a word. Data, not translated.
    value: String,
    /// `ok`, `warning` or `error`.
    severity: &'static str,
    /// What to do about it, in the source language, when there is anything.
    description: Option<&'static str>,
    /// When `value` is a time: the time (Unix seconds), which the template
    /// writes as "Last run …" in the viewer's timezone (`admin_time_text`).
    time: Option<i64>,
}

impl Requirement {
    fn new(title: &'static str, value: impl Into<String>, severity: &'static str) -> Self {
        Self {
            title,
            value: value.into(),
            severity,
            description: None,
            time: None,
        }
    }

    /// A row whose value is the time of the last run.
    fn last_run(title: &'static str, ts: i64, severity: &'static str) -> Self {
        Self {
            time: Some(ts),
            ..Self::new(title, "", severity)
        }
    }

    fn because(mut self, description: &'static str) -> Self {
        self.description = Some(description);
        self
    }
}

/// How old the last cron run may be before the report warns.
const CRON_STALE_SECS: i64 = 24 * 60 * 60;

/// GET /admin/reports/status: the versions, the database, the cache server,
/// cron, the file system and the security notices, each checked now.
///
/// No value here is a secret: no connection string, key, token or password
/// is read into the page, only versions, times, a directory and yes or no.
async fn status_report(State(state): State<AppState>, session: Session) -> Response {
    let user = match require_permission(&state, &session, PERMISSION).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let viewer = super::helpers::user_context_for(&state, &user).await;

    let mut rows = vec![Requirement::new(
        "Trovato",
        crate::update_status::running_version(),
        "ok",
    )];
    for (plugin, tap) in crate::access::unreadable_access_answers() {
        rows.push(Requirement::new(
            "Unreadable plugin access decision",
            format!("{plugin} ({tap})"),
            "warning",
        ));
    }
    rows.push(update_requirement(&state).await);
    rows.extend(database_requirements(&state).await);
    rows.push(redis_requirement(&state).await);
    let (cron_row, last_cron) = cron_requirement(&state).await;
    rows.push(cron_row);
    rows.push(files_requirement(&state).await);
    rows.push(if state.runtime().serve_unmanaged_files {
        Requirement::new("Unmanaged files", "Served (default)", "ok")
    } else {
        Requirement::new(
            "Unmanaged files",
            "Refused (SERVE_UNMANAGED_FILES=false)",
            "ok",
        )
    });
    rows.push(field_index_requirement(&state).await);
    rows.extend(site_problem_requirements(&state));
    rows.push(second_factor_requirement(&state).await);
    rows.push(privacy_notice_requirement(&state, &viewer).await);
    rows.push(match state.runtime().cookie_secure {
        crate::session::CookieSecure::Never => Requirement::new(
            "Session cookies",
            "Sent over plain HTTP",
            "warning",
        )
        .because("COOKIE_SECURE=never sends the sign-in cookie without HTTPS. Use it only on a private network or for local development."),
        _ => Requirement::new("Session cookies", "HTTPS only", "ok"),
    });
    let maintenance = crate::models::SiteConfig::get(
        state.db(),
        crate::middleware::maintenance::MAINTENANCE_MODE_KEY,
    )
    .await
    .ok()
    .flatten()
    .and_then(|v| v.as_bool())
    .unwrap_or(false);
    rows.push(if maintenance {
        Requirement::new("Maintenance mode", "On", "warning")
            .because("Visitors see the maintenance message. Turn it off under Site settings.")
    } else {
        Requirement::new("Maintenance mode", "Off", "ok")
    });

    let errors = rows.iter().filter(|r| r.severity == "error").count();
    let warnings = rows.iter().filter(|r| r.severity == "warning").count();

    let mut context = tera::Context::new();
    context.insert("rows", &rows);
    context.insert("errors", &errors);
    context.insert("warnings", &warnings);
    context.insert("last_cron", &last_cron);
    context.insert("may_run_cron", &may_run_cron(&viewer));
    context.insert("path", "/admin/reports/status");
    render_admin_template(&state, &viewer, "admin/reports/status.html", context).await
}

/// The "Second factor" row: what people can set up where this request is,
/// and whether the second factor roles require by default goes unasked
/// because nothing can be (B676).
async fn second_factor_requirement(state: &AppState) -> Requirement {
    const TITLE: &str = "Second factor";
    let here = state.factors_here();
    match (here.secret_box.is_some(), here.rp_id.is_some()) {
        (true, true) => Requirement::new(TITLE, "Authenticator apps and passkeys", "ok"),
        (true, false) => Requirement::new(TITLE, "Authenticator apps", "ok"),
        (false, true) => Requirement::new(TITLE, "Passkeys only", "ok").because(
            "ENCRYPTION_KEY is not set, so nobody can set up an authenticator app. Set it, for example to the output of openssl rand -hex 32, and restart the server.",
        ),
        (false, false) => {
            let unasked = crate::services::second_factor::defaults_unasked(state.db(), here)
                .await
                .unwrap_or_else(|e| {
                    tracing::error!(error = %e, "failed to read the roles for the status report");
                    true
                });
            if unasked {
                Requirement::new(TITLE, "Not asked for", "error")
                    .because(crate::services::second_factor::DEFAULTS_UNASKED)
            } else {
                Requirement::new(TITLE, "None can be set up", "warning").because(
                    "This server has no ENCRYPTION_KEY and passkeys do not work at this address, so nobody can set up a second factor. Set ENCRYPTION_KEY and restart the server.",
                )
            }
        }
    }
}

/// What [`privacy_notice_requirement`] reads, in one statement: the main
/// site's notice (`$1` its id, `$2` the key), the two settings that say who
/// may register (`$3`, `$4`), and how many other active sites have no notice.
const PRIVACY_NOTICES_SQL: &str = "SELECT \
    (SELECT value FROM site_config WHERE tenant_id = $1 AND key = $2), \
    (SELECT value FROM site_config WHERE tenant_id = $1 AND key = $3), \
    (SELECT value FROM site_config WHERE tenant_id = $1 AND key = $4), \
    (SELECT COUNT(*) FROM tenant t WHERE t.status AND t.id <> $1 \
        AND NOT EXISTS (SELECT 1 FROM site_config c \
            WHERE c.tenant_id = t.id AND c.key = $2 AND c.value <> '\"\"'::jsonb))";

/// The "Privacy notice" row (B479p3a): whether the main site collects
/// personal data, by open registration or a contact form, with no notice, and
/// on a hosted install how many active sites have none.
async fn privacy_notice_requirement(
    state: &AppState,
    viewer: &crate::tap::UserContext,
) -> Requirement {
    use serde_json::Value;

    use crate::models::site_config::{
        LEGACY_REGISTRATION_KEY, PRIVACY_NOTICE_KEY, RegistrationMode, USER_REGISTRATION_KEY,
    };
    type Row = (Option<Value>, Option<Value>, Option<Value>, i64);
    const TITLE: &str = "Privacy notice";
    let text = super::admin_nav::AdminText::for_page(state, viewer, "/admin/reports/status").await;
    let read = sqlx::query_as::<_, Row>(PRIVACY_NOTICES_SQL)
        .bind(crate::models::tenant::DEFAULT_TENANT_ID)
        .bind(PRIVACY_NOTICE_KEY)
        .bind(USER_REGISTRATION_KEY)
        .bind(LEGACY_REGISTRATION_KEY)
        .fetch_one(state.db())
        .await;
    let (notice, mode, legacy, sites) = match read {
        Ok(row) => row,
        Err(e) => {
            tracing::error!(error = %e, "failed to read the privacy notices for the status report");
            return Requirement::new(TITLE, text.plain("Could not be read", &[]), "warning");
        }
    };
    let has_notice = notice
        .as_ref()
        .and_then(Value::as_str)
        .is_some_and(|n| !n.is_empty());
    let collects = RegistrationMode::resolve(mode.as_ref(), legacy.as_ref()).is_open()
        || state.is_plugin_enabled(crate::plugin::names::CONTACT);
    let hosted = matches!(
        state.runtime().tenant_resolution,
        crate::middleware::TenantResolution::Host
    );
    let (one, many) = match (!has_notice && collects, hosted && sites > 0) {
        (false, false) if has_notice => {
            return Requirement::new(TITLE, text.plain("Set", &[]), "ok");
        }
        (false, false) => return Requirement::new(TITLE, text.plain("Not needed", &[]), "ok"),
        (true, false) => {
            return Requirement::new(TITLE, text.plain("The main site has none", &[]), "warning")
                .because("People can register or write to the main site, which links no privacy notice. Write a page that says what the site keeps about people, then set Privacy notice under Site settings.");
        }
        (false, true) => (
            "{count} active site has none",
            "{count} active sites have none",
        ),
        (true, true) => (
            "The main site has none, and {count} active site has none",
            "The main site has none, and {count} active sites have none",
        ),
    };
    let found = crate::i18n::UiMessage::new(one)
        .plural(many, sites)
        .arg("count", sites.to_string());
    Requirement::new(TITLE, text.message(&found), "warning").because(
        "Each site links its own privacy notice and never another site's. The owner of a site sets it on the site's own settings page; the main site's is under Site settings.",
    )
}

/// The "Site address" and "Outgoing email" rows, from the startup settings
/// whatever host this request reached the site at.
fn site_problem_requirements(state: &AppState) -> [Requirement; 2] {
    let problems = state.site_problems();
    let address = if problems.site_address {
        Requirement::new("Site address", problems.site_url.clone(), "error").because(
            "SITE_URL is unset or names a loopback host, so links in email, feeds and the sitemap point at an address nobody else can open. Set SITE_URL to the address visitors use and restart the server.",
        )
    } else {
        Requirement::new("Site address", problems.site_url.clone(), "ok")
    };
    let mail = if problems.no_mail {
        Requirement::new("Outgoing email", "No mail transport", "error").because(
            "The site cannot send email. Set SMTP_HOST (with SMTP_PORT, SMTP_FROM_EMAIL and the credentials it needs) or choose a mail transport provider with SLOT_MAIL_TRANSPORT, then restart the server.",
        )
    } else {
        // In the order the mail worker tries them.
        let how = state
            .slots()
            .providers(crate::slots::MAIL_TRANSPORT)
            .iter()
            .map(|p| match p {
                crate::slots::Provider::Plugin(name) => name.clone(),
                crate::slots::Provider::Builtin => format!(
                    "SMTP ({})",
                    state.smtp_summary().host.as_deref().unwrap_or_default()
                ),
            })
            .collect::<Vec<_>>()
            .join(", ");
        if problems.from_on_localhost {
            Requirement::new("Outgoing email", how, "warning").because(
                "SMTP_FROM_EMAIL is on a localhost domain, so mail will likely be refused or marked as spam. Set it to an address on the site's own domain.",
            )
        } else {
            Requirement::new("Outgoing email", how, "ok")
        }
    };
    [address, mail]
}

/// Whether every field marked "Filterable and sortable" has a ready, valid
/// index (B207). A field without one still answers, by reading every item of
/// its type.
async fn field_index_requirement(state: &AppState) -> Requirement {
    const TITLE: &str = "Field indexes";
    match crate::gather::field_index::missing(state.db()).await {
        Ok(missing) if missing.is_empty() => Requirement::new(TITLE, "All ready", "ok"),
        Ok(missing) => {
            let failed = missing.iter().any(|(_, _, s)| s == "failed");
            let names: Vec<String> = missing
                .iter()
                .map(|(t, f, s)| match f.as_str() {
                    "*" => format!("{t}, several fields at once ({s})"),
                    "+" => format!("{t}, newest first ({s})"),
                    _ => format!("{t}.{f} ({s})"),
                })
                .collect();
            if failed {
                Requirement::new(TITLE, names.join(", "), "error").because(
                    "Building an index failed. The content type's fields page shows the error; cron tries again after an hour. Listings on these fields read every item of the type until then.",
                )
            } else {
                Requirement::new(TITLE, names.join(", "), "warning").because(
                    "These indexes are queued or being built. Listings on these fields read every item of the type until they are ready.",
                )
            }
        }
        Err(_) => Requirement::new(TITLE, "Could not be read", "warning"),
    }
}

/// Whether the viewer may run cron by hand.
fn may_run_cron(viewer: &crate::tap::UserContext) -> bool {
    CRON_PERMISSIONS.iter().any(|p| viewer.can(p))
}

/// Whether a newer release exists, from the last update check.
async fn update_requirement(state: &AppState) -> Requirement {
    const TITLE: &str = "Updates";
    match crate::update_status::stored_status(state.db()).await {
        Some(status) if status.is_behind() && status.is_security => Requirement::new(
            TITLE,
            format!("{} available", status.latest_version),
            "error",
        )
        .because("A security release of Trovato is available. Update as soon as you can."),
        Some(status) if status.is_behind() => Requirement::new(
            TITLE,
            format!("{} available", status.latest_version),
            "warning",
        )
        .because("A newer release of Trovato is available."),
        Some(_) => Requirement::new(TITLE, "Up to date", "ok"),
        None if crate::update_status::setting_allows_check(state.db()).await => {
            Requirement::new(TITLE, "Not checked yet", "warning")
                .because("Cron checks for new releases once a day.")
        }
        None => Requirement::new(TITLE, "Not checked", "warning")
            .because("Update checks are off, so this site cannot tell you about a security release. Turn them on under Site settings."),
    }
}

/// The database server's version and the schema's last migration.
async fn database_requirements(state: &AppState) -> Vec<Requirement> {
    let version: Result<String, _> = sqlx::query_scalar("SELECT current_setting('server_version')")
        .fetch_one(state.db())
        .await;
    let mut rows = vec![match version {
        Ok(v) => Requirement::new("Database", format!("PostgreSQL {v}"), "ok"),
        Err(e) => {
            tracing::warn!(error = %e, "status report: database version");
            return vec![Requirement::new("Database", "Not reachable", "error")];
        }
    }];
    let schema: Result<(i64, Option<i64>), _> =
        sqlx::query_as("SELECT COUNT(*), MAX(version) FROM _sqlx_migrations WHERE success")
            .fetch_one(state.db())
            .await;
    rows.push(match schema {
        Ok((count, Some(latest))) => Requirement::new(
            "Database schema",
            format!("{count} migrations, the latest {latest}"),
            "ok",
        ),
        Ok((_, None)) | Err(_) => Requirement::new("Database schema", "Unknown", "warning")
            .because("The migration record could not be read."),
    });
    rows
}

/// Whether the cache server answers, and its version.
async fn redis_requirement(state: &AppState) -> Requirement {
    const TITLE: &str = "Cache server";
    let info: redis::RedisResult<String> = async {
        let mut conn = state.redis().bounded_connection().await?;
        redis::cmd("INFO")
            .arg("server")
            .query_async(&mut conn)
            .await
    }
    .await;
    match info {
        Ok(info) => {
            let version = info
                .lines()
                .find_map(|l| l.strip_prefix("redis_version:"))
                .map(|v| format!("Redis {}", v.trim()))
                .unwrap_or_else(|| "Redis".to_string());
            Requirement::new(TITLE, version, "ok")
        }
        Err(e) => {
            tracing::warn!(error = %e, "status report: cache server");
            Requirement::new(TITLE, "Not reachable", "error")
                .because("Caches, sessions and cron need Redis.")
        }
    }
}

/// When cron last ran, and the row saying so.
async fn cron_requirement(state: &AppState) -> (Requirement, Option<i64>) {
    const TITLE: &str = "Cron maintenance tasks";
    let last = match state.cron().last_run().await {
        Ok(run) => run,
        Err(e) => {
            tracing::warn!(error = %e, "status report: last cron run");
            None
        }
    };
    let Some(run) = last else {
        return (
            Requirement::new(TITLE, "Not run in the last day", "warning")
                .because("Cron has not run in the last day. Schedule a request to the cron address with the cron key, or run it manually."),
            None,
        );
    };
    let age = chrono::Utc::now().timestamp() - run.timestamp;
    let row = if run.status == "failed" {
        Requirement::last_run(TITLE, run.timestamp, "error")
            .because("The last run failed. See the cron report.")
    } else if age > CRON_STALE_SECS {
        Requirement::last_run(TITLE, run.timestamp, "warning")
            .because("Cron has not run in the last day.")
    } else {
        Requirement::last_run(TITLE, run.timestamp, "ok")
    };
    (row, Some(run.timestamp))
}

/// Whether this server can write to the uploads directory.
async fn files_requirement(state: &AppState) -> Requirement {
    const TITLE: &str = "File system";
    let Some(dir) = state.files().local_dir() else {
        let storage = state.files().storage();
        let place = storage.describe();
        // Bounded: a slow store must not hold the status page.
        let checked =
            tokio::time::timeout(std::time::Duration::from_secs(5), storage.check_usable())
                .await
                .unwrap_or_else(|_| {
                    Err(anyhow::anyhow!("the store did not answer within 5 seconds"))
                });
        return match checked {
            Ok(()) => Requirement::new(TITLE, format!("Object storage ({place})"), "ok"),
            Err(e) => {
                tracing::warn!(error = %format!("{e:#}"), "status report: file store");
                Requirement::new(TITLE, format!("Not usable ({place})"), "error").because(
                    "Uploads will fail. Check the S3_* settings and this server's access to the bucket.",
                )
            }
        };
    };
    match crate::file::storage::check_writable(dir).await {
        Ok(()) => Requirement::new(TITLE, format!("Writable ({})", dir.display()), "ok"),
        Err(e) => {
            tracing::warn!(error = %e, "status report: uploads directory");
            Requirement::new(TITLE, format!("Not writable ({})", dir.display()), "error")
                .because("Uploads will fail. Set UPLOADS_DIR to a directory this server can write.")
        }
    }
}

// =============================================================================
// Tool invocations (B419a)
// =============================================================================

/// The outcomes the tools report filters on: `ok`, and every way an
/// invocation can fail ([`crate::tools::ToolError::kind`]).
const TOOL_OUTCOMES: &[&str] = &[
    "ok",
    "preview",
    "invalid_input",
    "unauthenticated",
    "forbidden",
    "out_of_scope",
    "conflict",
    "rate_limited",
    "proposal_required",
    "not_found",
    "internal",
];

/// The effects and channels the tools report filters on.
const TOOL_EFFECTS: &[&str] = &["read", "write", "destructive", "unknown"];
const TOOL_CHANNELS: &[&str] = &["api", "mcp", "assistant", "site_ai", "form"];

/// A row of the tools report.
#[derive(Debug, Serialize, sqlx::FromRow)]
struct ToolRow {
    created: i64,
    tool: String,
    effect: String,
    channel: String,
    user_name: Option<String>,
    credential_kind: String,
    outcome: String,
    duration_ms: i64,
    input: serde_json::Value,
    /// The site it is of, where the report names one.
    site_name: Option<String>,
    /// Whether it shows a network administrator in place of a name.
    by_network: bool,
}

/// What the tools report filters on.
#[derive(Debug, Default)]
struct ToolFilter {
    tool: Option<String>,
    effect: Option<String>,
    channel: Option<String>,
    outcome: Option<String>,
    user: Option<String>,
}

impl ToolFilter {
    fn push(&self, sql: &mut QueryBuilder<Postgres>, reader: &Reader) {
        for (column, wanted) in [
            (" AND r.tool = ", &self.tool),
            (" AND r.effect = ", &self.effect),
            (" AND r.channel = ", &self.channel),
            (" AND r.outcome = ", &self.outcome),
        ] {
            if let Some(wanted) = wanted {
                sql.push(column).push_bind(wanted.clone());
            }
        }
        if let Some(user) = &self.user {
            sql.push(" AND ")
                .push(reader.actor_name())
                .push(" ILIKE ")
                .push_bind(format!("%{user}%"));
        }
    }
}

/// The statement that counts what `reader` has under `filter`, and names the
/// tools a site's own rows are of, for its filter.
fn tools_count_sql(reader: &Reader, filter: &ToolFilter) -> QueryBuilder<Postgres> {
    let mut sql = QueryBuilder::new("SELECT COUNT(*), ");
    match reader {
        Reader::Site(site) => sql
            .push("ARRAY(SELECT DISTINCT tool::text FROM tool_invocation WHERE tenant_id = ")
            .push_bind(*site)
            .push(")"),
        Reader::Operator { .. } => sql.push("ARRAY[]::text[]"),
    };
    reader.push_from(&mut sql, "tool_invocation", filter.user.is_some());
    filter.push(&mut sql, reader);
    sql
}

/// The statement that reads one page of it, newest first.
fn tools_page_sql(reader: &Reader, filter: &ToolFilter, window: Window) -> QueryBuilder<Postgres> {
    let mut sql = QueryBuilder::new(format!(
        "SELECT r.created, {} AS tool, r.effect, r.channel, {} AS user_name, r.credential_kind, \
                r.outcome, r.duration_ms, {} AS input, {}",
        match reader {
            Reader::Site(_) => "r.tool",
            Reader::Operator { .. } => "COALESCE(n.entity_id, r.tool)",
        },
        reader.actor_name(),
        match reader {
            Reader::Site(_) => "r.input",
            Reader::Operator { .. } => "COALESCE(n.details, r.input)",
        },
        reader.site_columns(),
    ));
    reader.push_from(&mut sql, "tool_invocation", true);
    filter.push(&mut sql, reader);
    window.push(&mut sql, &[("r.created", true), ("r.id", true)]);
    sql
}

/// The permission that opens the tools report here: `administer site`, as the
/// status report's, and on a site's own host the site's `view site audit
/// trail`.
pub(super) fn tools_permission_here() -> &'static str {
    let own = permission_here(VIEW_AUDIT_LOG);
    if own == VIEW_AUDIT_LOG {
        PERMISSION
    } else {
        own
    }
}

/// GET /admin/reports/tools: what was asked of the site through the tool
/// registry, by whom, through which surface, and how it ended. On a site's own
/// host, what was asked of that site ([`super::admin_trail`]).
async fn tools_report(
    State(state): State<AppState>,
    session: Session,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_permission(&state, &session, tools_permission_here()).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let viewer = super::helpers::user_context_for(&state, &user).await;

    let query = ListQuery::from_params(&params);
    let pick = |key: &str, allowed: &[&str]| -> Option<String> {
        let wanted = params.get(key).map(|v| v.trim()).unwrap_or("");
        allowed
            .iter()
            .find(|a| **a == wanted)
            .map(|a| (*a).to_string())
    };
    let reader = Reader::here(params.get("site"));
    let mut tool_names = super::admin_trail::offered_tools(&state, &viewer);
    let filter = ToolFilter {
        // On a site a name not offered is looked for all the same, and nothing
        // is found: passing it over would tell a tool of another site, which is
        // offered to nobody here, from none.
        tool: params
            .get("tool")
            .map(|t| t.trim().to_string())
            .filter(|t| match &reader {
                Reader::Site(_) => !t.is_empty() && t.len() <= 128,
                Reader::Operator { .. } => tool_names.contains(t),
            }),
        effect: pick("effect", TOOL_EFFECTS),
        channel: pick("channel", TOOL_CHANNELS),
        outcome: pick("outcome", TOOL_OUTCOMES),
        user: Some(query.q.trim().to_string()).filter(|q| !q.is_empty()),
    };

    let read = async {
        let (total, called): (i64, Vec<String>) = tools_count_sql(&reader, &filter)
            .build_query_as()
            .fetch_one(state.db())
            .await?;
        let window = Window::of(&query, total);
        let rows: Vec<ToolRow> = tools_page_sql(&reader, &filter, window)
            .build_query_as()
            .fetch_all(state.db())
            .await?;
        Ok::<_, sqlx::Error>((window.in_order(rows), total, called))
    };
    let (entries, total, called) = match read.await {
        Ok(found) => found,
        Err(e) => {
            tracing::error!(error = %e, "failed to read the tool invocations");
            return render_server_error("The tool invocations could not be read.");
        }
    };

    if !called.is_empty() {
        tool_names.extend(called);
        tool_names.sort();
        tool_names.dedup();
    }

    let options = |values: &[&str]| -> Vec<(String, String)> {
        values
            .iter()
            .map(|v| ((*v).to_string(), (*v).to_string()))
            .collect()
    };
    let list = query.view(total, entries.len(), None);
    let mut fields = vec![
        (
            "tool",
            crate::form::FormElement::select(
                tool_names.iter().map(|n| (n.clone(), n.clone())).collect(),
            )
            .title("Tool")
            .placeholder("- Any -")
            .default_value(filter.tool.clone().unwrap_or_default()),
        ),
        (
            "effect",
            crate::form::FormElement::select(options(TOOL_EFFECTS))
                .title("Effect")
                .placeholder("- Any -")
                .default_value(filter.effect.clone().unwrap_or_default()),
        ),
        (
            "channel",
            crate::form::FormElement::select(options(TOOL_CHANNELS))
                .title("Channel")
                .placeholder("- Any -")
                .default_value(filter.channel.clone().unwrap_or_default()),
        ),
        (
            "outcome",
            crate::form::FormElement::select(options(TOOL_OUTCOMES))
                .title("Outcome")
                .placeholder("- Any -")
                .default_value(filter.outcome.clone().unwrap_or_default()),
        ),
    ];
    fields.extend(reader.site_filter(&state));
    let forms = match super::admin_list::render_forms(
        &state,
        &session,
        &user,
        &list,
        "/admin/reports/tools",
        "Filter the tool invocations",
        "User contains",
        fields,
    )
    .await
    {
        Ok(forms) => forms,
        Err(response) => return response,
    };

    let mut context = tera::Context::new();
    context.insert("list", &list);
    forms.insert_into(&mut context);
    context.insert("entries", &entries);
    context.insert("names_sites", &reader.names_sites());
    context.insert("path", "/admin/reports/tools");
    render_admin_template(&state, &viewer, "admin/reports/tools.html", context).await
}
