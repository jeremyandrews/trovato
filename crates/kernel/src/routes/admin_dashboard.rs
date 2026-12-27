//! The dashboard's panels: what needs the viewer now, beside the cards that
//! lead to each area.
//!
//! - **Your recent content**: what the viewer wrote last, and how much of it
//!   is not published.
//! - **Waiting for you**: drafts to review and comments waiting for
//!   moderation (the `CommentsWaiting` status line).
//! - **Scheduled tasks**: whether the last cron run worked, and plugin queue
//!   jobs that stopped after repeated failures.
//! - **Recent errors**: errors the site log recorded in the last day (the
//!   `LogErrors` status line).
//!
//! A panel is shown only to someone who may open the page it is about, by
//! the same rule as the sidebar (`admin_nav::offered_pages`), and every row
//! links to a page that viewer may open. Numbers are words ("3 drafts to
//! review"), never a bare figure or a colour.

use serde::Serialize;

use crate::i18n::UiMessage;
use crate::state::AppState;
use crate::tap::UserContext;

use super::admin_nav;
use super::admin_search_index::shorten;

/// Most rows a panel lists.
const ROWS: i64 = 5;

/// One line in a panel.
#[derive(Debug, Clone, Serialize)]
pub struct PanelRow {
    /// What the row is: a title or message (data), or a message to translate.
    pub text: UiMessage,
    /// More about it, such as "page, not published".
    pub detail: Option<UiMessage>,
    /// Where it leads, when somewhere.
    pub href: Option<String>,
    /// The same words as a status line, when the row is one
    /// ([`admin_nav::status_line`]): drawn by `render_status_line`, as a
    /// badge when work waits.
    pub status_line: Option<admin_nav::StatusLine>,
}

/// One dashboard panel: a section with a heading.
#[derive(Debug, Clone, Serialize)]
pub struct Panel {
    /// Its id suffix: `dashboard-panel-{key}`.
    pub key: &'static str,
    pub title: &'static str,
    /// One sentence that says the state in words.
    pub summary: UiMessage,
    /// The same sentence as a status line, when the summary is one.
    pub summary_line: Option<admin_nav::StatusLine>,
    pub rows: Vec<PanelRow>,
    /// A link to the whole list, with its words.
    pub more: Option<(UiMessage, String)>,
}

/// Data shown as data: a title or a log message, never translated.
fn data(text: impl Into<String>) -> UiMessage {
    UiMessage::new("{text}").arg("text", text)
}

fn count(n: i64, one: &str, many: &str) -> UiMessage {
    UiMessage::new(one).plural(many, n)
}

/// The panels `viewer` may see, in order.
pub async fn panels(state: &AppState, viewer: &UserContext) -> Vec<Panel> {
    let mut enabled: Vec<String> = state.enabled_plugins().into_iter().collect();
    enabled.sort();
    let nav = state.plugin_admin_nav();
    let offered = admin_nav::offered_pages(viewer, &enabled, nav.links(), nav.cards());
    let may_open = |href: &str| offered.iter().any(|p| p.href == href);

    let mut panels = Vec::new();
    if let Some(panel) = your_content(state, viewer).await {
        panels.push(panel);
    }
    if let Some(panel) = waiting(
        state,
        viewer,
        may_open("/admin/content/moderated"),
        may_open("/admin/content/comments"),
    )
    .await
    {
        panels.push(panel);
    }
    if may_open("/admin/reports/cron") {
        panels.push(tasks(state).await);
    }
    if may_open("/admin/reports/log")
        && let Some(panel) = errors(state, viewer).await
    {
        panels.push(panel);
    }
    panels
}

/// What the viewer wrote last. Shown to anyone who has written something or
/// may create content. Each row links as the content listing does: the admin
/// edit form for someone who may edit any content, else the item's own edit
/// form or page, whichever the viewer may open.
async fn your_content(state: &AppState, viewer: &UserContext) -> Option<Panel> {
    if !viewer.authenticated {
        return None;
    }
    // The viewer's content on this request's site (hosted tenancy part 2), not
    // the comments they wrote, nor a tile item (BG15 part 13): content alone.
    let tenant = crate::tenant_scope::sql_filter("tenant_id");
    let content = crate::content::kind::listable_predicate();
    let (total, unpublished): (i64, i64) = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT COUNT(*), COUNT(*) FILTER (WHERE status <> 1) FROM item WHERE author_id = $1 AND {content}{tenant}",
    )))
    .bind(viewer.id)
    .fetch_one(state.db())
    .await
    .unwrap_or((0, 0));
    let may_create = viewer.can("create content")
        || state
            .content_types()
            .list_all()
            .await
            .iter()
            .any(|ct| viewer.can(&format!("create {} content", ct.machine_name)));
    if total == 0 && !may_create {
        return None;
    }
    let ids: Vec<(uuid::Uuid,)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT id FROM item WHERE author_id = $1 AND {content}{tenant} ORDER BY changed DESC, id DESC LIMIT $2",
    )))
    .bind(viewer.id)
    .bind(ROWS)
    .fetch_all(state.db())
    .await
    .unwrap_or_default();
    let ids: Vec<uuid::Uuid> = ids.into_iter().map(|(id,)| id).collect();
    let mut items = crate::models::Item::find_by_ids(state.db(), &ids)
        .await
        .unwrap_or_default();
    items.sort_by_key(|i| std::cmp::Reverse((i.changed, i.id)));

    let editor = viewer.can("edit any content");
    let mut rows = Vec::new();
    for item in items {
        let href = if editor {
            Some(format!("/admin/content/{}/edit", item.id))
        } else if state
            .items()
            .check_access(&item, "edit", viewer)
            .await
            .unwrap_or(false)
        {
            Some(format!("/item/{}/edit", item.id))
        } else if state
            .items()
            .check_access(&item, "view", viewer)
            .await
            .unwrap_or(false)
        {
            Some(format!("/item/{}", item.id))
        } else {
            continue;
        };
        rows.push(PanelRow {
            text: data(item.title.clone()),
            detail: Some(
                if item.status == 1 {
                    UiMessage::new("{type}, published, changed {time}")
                } else {
                    UiMessage::new("{type}, not published, changed {time}")
                }
                .arg("type", item.item_type.clone())
                .time("time", item.changed),
            ),
            href,
            status_line: None,
        });
    }
    let summary = if total == 0 {
        UiMessage::new("You have not written anything yet.")
    } else {
        count(
            total,
            "You have written {count} item; {unpublished} not published.",
            "You have written {count} items; {unpublished} not published.",
        )
        .arg("unpublished", unpublished.to_string())
    };
    Some(Panel {
        key: "content",
        title: "Your recent content",
        summary,
        summary_line: None,
        rows,
        more: None,
    })
}

/// Drafts to review and comments to approve, for whoever may do it.
async fn waiting(
    state: &AppState,
    viewer: &UserContext,
    may_review: bool,
    may_moderate_comments: bool,
) -> Option<Panel> {
    if !may_review && !may_moderate_comments {
        return None;
    }
    let mut rows = Vec::new();
    let mut total = 0;
    if may_review {
        // The states a draft waits to be reviewed in: every non-published
        // state that is not the default revision (what Draft means today),
        // across whichever workflows are in use.
        let type_workflows = match state.items().moderation_type_workflows().await {
            Ok(pairs) => pairs,
            Err(e) => {
                tracing::error!(error = %e, "failed to read the moderation workflows");
                Vec::new()
            }
        };
        let mut review_states: Vec<String> = Vec::new();
        for (_, workflow) in &type_workflows {
            for s in workflow.states.iter().filter(|s| !s.default_revision) {
                if !review_states.contains(&s.id) {
                    review_states.push(s.id.clone());
                }
            }
        }
        let drafts = crate::models::Item::list_moderated_for_workflows(
            state.db(),
            &type_workflows,
            &[],
            Some(&review_states),
            None,
            200,
        )
        .await
        .unwrap_or_default();
        let ids: Vec<uuid::Uuid> = drafts.iter().map(|d| d.id).collect();
        let items = crate::models::Item::find_by_ids(state.db(), &ids)
            .await
            .unwrap_or_default();
        let mut n: i64 = 0;
        for item in &items {
            if state
                .items()
                .check_access(item, "view", viewer)
                .await
                .unwrap_or(false)
            {
                n += 1;
            }
        }
        total += n;
        rows.push(PanelRow {
            text: count(n, "{count} draft to review", "{count} drafts to review"),
            detail: None,
            href: Some("/admin/content/moderated".to_string()),
            status_line: None,
        });
    }
    let mut uncounted = false;
    if may_moderate_comments {
        let pending = crate::models::comment::CommentStatus::Pending.as_i16();
        let href = Some(format!("/admin/content/comments?status={pending}"));
        match admin_nav::status_line(admin_nav::Status::CommentsWaiting, viewer, state).await {
            // The sentence and its count are `status_line`'s, so the count is
            // run and worded once; the total reads the same number.
            Some(line) => {
                total += line.message.count.unwrap_or(0);
                rows.push(PanelRow {
                    text: line.message.clone(),
                    detail: None,
                    href,
                    status_line: Some(line),
                });
            }
            // The count could not be read: say so, never "nothing waits".
            None => {
                uncounted = true;
                rows.push(PanelRow {
                    text: UiMessage::new("Comments waiting for moderation could not be counted"),
                    detail: None,
                    href,
                    status_line: None,
                });
            }
        }
    }
    Some(Panel {
        key: "waiting",
        title: "Waiting for you",
        summary: waiting_summary(total, uncounted),
        summary_line: None,
        rows,
        more: None,
    })
}

/// The Waiting for you sentence: how much waits, and never an all clear
/// when part of it could not be counted.
fn waiting_summary(total: i64, uncounted: bool) -> UiMessage {
    match (total, uncounted) {
        (0, false) => UiMessage::new("Nothing is waiting for you."),
        (0, true) => UiMessage::new("What waits for you could not be counted."),
        (n, false) => count(
            n,
            "{count} thing waits for you.",
            "{count} things wait for you.",
        ),
        (n, true) => count(
            n,
            "At least {count} thing waits for you.",
            "At least {count} things wait for you.",
        ),
    }
}

/// Whether the last cron run worked, and dead plugin queue jobs.
async fn tasks(state: &AppState) -> Panel {
    let last = state.cron().last_run().await.ok().flatten();
    let dead: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM plugin_queue WHERE status = 'dead'")
        .fetch_one(state.db())
        .await
        .unwrap_or(0);
    let failed = last.as_ref().is_some_and(|run| run.status == "failed");
    let cron = match &last {
        None => UiMessage::new("Cron has not run yet."),
        Some(run) if run.status == "failed" => {
            UiMessage::new("Error: the last cron run ({time}) failed.").time("time", run.timestamp)
        }
        Some(run) if run.status == "skipped" => {
            UiMessage::new("The last cron run ({time}) was skipped: another server was running it.")
                .time("time", run.timestamp)
        }
        Some(run) => {
            UiMessage::new("Cron last ran ({time}) and worked.").time("time", run.timestamp)
        }
    };
    let rows = vec![
        PanelRow {
            text: cron,
            detail: None,
            href: Some("/admin/reports/cron".to_string()),
            status_line: None,
        },
        PanelRow {
            text: count(
                dead,
                "{count} queued job stopped after failing repeatedly",
                "{count} queued jobs stopped after failing repeatedly",
            ),
            detail: (dead > 0)
                .then(|| UiMessage::new("Listed by the dead-letter API, /api/v1/queue/dlq.")),
            href: None,
            status_line: None,
        },
    ];
    Panel {
        key: "tasks",
        title: "Scheduled tasks",
        summary: if failed || dead > 0 {
            UiMessage::new("Something needs attention.")
        } else {
            UiMessage::new("Scheduled tasks are working.")
        },
        summary_line: None,
        rows,
        more: None,
    }
}

/// Errors the site log recorded in the last day, newest first. Its summary
/// is the `LogErrors` status line, so the count is run and worded once;
/// without it (the count could not be read) there is no panel.
async fn errors(state: &AppState, viewer: &UserContext) -> Option<Panel> {
    errors_at(state, viewer, chrono::Utc::now().timestamp()).await
}

/// The Recent errors panel as at `now` (Unix seconds). The count and the
/// rows share one cutoff, so an error the summary counts is never missing
/// from the rows for having crossed the cutoff between two clock reads.
pub async fn errors_at(state: &AppState, viewer: &UserContext, now: i64) -> Option<Panel> {
    let line = admin_nav::status_line_at(admin_nav::Status::LogErrors, viewer, state, now).await?;
    let since = now - 24 * 60 * 60;
    let latest: Vec<(i64, String, String)> = sqlx::query_as(
        "SELECT created, log_type, message FROM system_log \
         WHERE level = 'error' AND created >= $1 ORDER BY id DESC LIMIT $2",
    )
    .bind(since)
    .bind(ROWS)
    .fetch_all(state.db())
    .await
    .unwrap_or_default();
    let rows = latest
        .into_iter()
        .map(|(created, log_type, message)| PanelRow {
            text: data(shorten(&message, 120)),
            detail: Some(
                UiMessage::new("{type}, {time}")
                    .arg("type", log_type)
                    .time("time", created),
            ),
            href: Some(format!(
                "/admin/reports/log?level=error&q={}",
                urlencoding::encode(&message.chars().take(60).collect::<String>())
            )),
            status_line: None,
        })
        .collect();
    Some(Panel {
        key: "errors",
        title: "Recent errors",
        summary: line.message.clone(),
        summary_line: Some(line),
        rows,
        more: Some((
            UiMessage::new("All errors in the log"),
            "/admin/reports/log?level=error".to_string(),
        )),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_message_is_shortened_with_an_ellipsis() {
        assert_eq!(shorten("one two three four", 10), "one two t…");
    }

    #[test]
    fn the_waiting_summary_never_gives_an_all_clear_it_could_not_count() {
        assert_eq!(waiting_summary(0, false).s, "Nothing is waiting for you.");
        assert_eq!(
            waiting_summary(0, true).s,
            "What waits for you could not be counted."
        );
        let some = waiting_summary(3, false);
        assert_eq!(
            (some.plural.as_deref(), some.count),
            (Some("{count} things wait for you."), Some(3))
        );
        let at_least = waiting_summary(3, true);
        assert_eq!(
            (at_least.plural.as_deref(), at_least.count),
            (Some("At least {count} things wait for you."), Some(3))
        );
    }

    /// A panel's time is kept as a timestamp and written when the panel is
    /// shown, in the viewer's timezone, never as UTC text.
    #[test]
    fn a_time_is_written_in_the_viewers_timezone() {
        let m = UiMessage::new("Cron last ran ({time}) and worked.").time("time", 0);
        assert_eq!(m.times.get("time"), Some(&0));
        assert!(m.args.is_empty(), "a time is not a fixed argument");
        let utc =
            crate::i18n::scope_with_time("en", chrono_tz::Tz::UTC, None, || m.text(None, "en"));
        assert_eq!(utc, "Cron last ran (1 Jan 1970, 00:00) and worked.");
        let tokyo =
            crate::i18n::scope_with_time("en", chrono_tz::Asia::Tokyo, None, || m.text(None, "en"));
        assert_eq!(tokyo, "Cron last ran (1 Jan 1970, 09:00) and worked.");
        assert_eq!(
            tokyo,
            format!(
                "Cron last ran ({}) and worked.",
                crate::i18n::scope_with_time("en", chrono_tz::Asia::Tokyo, None, || {
                    crate::i18n::admin_time_text_for(0, false)
                })
            )
        );
    }
}
