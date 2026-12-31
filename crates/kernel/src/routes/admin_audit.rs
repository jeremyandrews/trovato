//! The audit log report: `/admin/reports/audit`.
//!
//! Pages through the `trovato_audit_log` plugin's `audit_log` table, newest
//! first unless a column is sorted, with the admin listing pattern
//! ([`super::admin_list`]): a text filter over the action, type, ID and user
//! name, sortable columns and the shared pager. The rows are written by the
//! write services through [`AuditTrail`](crate::services::audit::AuditTrail).
//! Gated on the plugin, and on its `view audit log` permission; on a site's own
//! host, where it lists that site's rows alone ([`super::admin_trail`]), on
//! `view site audit trail` instead.

use std::collections::HashMap;

use crate::routes::routing::get;
use axum::Router;
use axum::extract::{Query, State};
use axum::response::Response;
use serde::Serialize;
use sqlx::{Postgres, QueryBuilder};
use tower_sessions::Session;
use uuid::Uuid;

use crate::models::role::{VIEW_AUDIT_LOG, permission_here};
use crate::state::AppState;

use super::admin_list::{ListQuery, Sort};
use super::admin_trail::{Reader, Window};
use super::helpers::{render_admin_template, render_server_error, require_permission};

/// The audit log's sortable columns: key and SQL, but for the user's, which is
/// [`Reader::actor_name`].
const AUDIT_SORTS: &[(&str, &str)] = &[
    ("time", "r.created"),
    ("user", ""),
    ("action", "r.action"),
    ("type", "r.entity_type"),
];

/// The shape of a UUID as text: an audited id is text, and is compared as the
/// UUID it is, so the item is found by its key.
const UUID_TEXT: &str = "^[0-9a-fA-F]{8}-([0-9a-fA-F]{4}-){3}[0-9a-fA-F]{12}$";

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/admin/reports/audit", get(audit_report))
        // Not found where the page does not exist (BG102, `admin_nav::At`).
        .layer(axum::middleware::from_fn(super::admin_nav::only_where_it_exists))
}

/// One row as the template shows it.
#[derive(Debug, Serialize, sqlx::FromRow)]
struct AuditRow {
    created: i64,
    action: String,
    entity_type: String,
    entity_id: String,
    user_id: Option<Uuid>,
    user_name: Option<String>,
    ip_address: String,
    details: serde_json::Value,
    /// Whether `entity_id` is a content item, whose page the row links to.
    has_page: bool,
    /// The site it is of, where the report names one.
    site_name: Option<String>,
    /// Whether it shows a network administrator in place of a name.
    by_network: bool,
}

/// The statement that counts what `reader` has under the text filter `like`.
fn count_sql(reader: &Reader, like: Option<&str>) -> QueryBuilder<Postgres> {
    let mut sql = QueryBuilder::new("SELECT COUNT(*)");
    reader.push_from(&mut sql, "audit_log", like.is_some());
    push_filter(&mut sql, reader, like);
    sql
}

/// The statement that reads one page of it.
fn page_sql(
    reader: &Reader,
    like: Option<&str>,
    sort: &Sort<'_>,
    window: Window,
) -> QueryBuilder<Postgres> {
    let name = reader.actor_name();
    let mut sql = QueryBuilder::new(format!(
        "SELECT r.created, r.action, r.entity_type, {entity_id} AS entity_id, \
                {user_id} AS user_id, {name} AS user_name, {ip} AS ip_address, \
                {details} AS details, {site}, \
                COALESCE(r.entity_type = 'item' AND (SELECT i.kind = 0 FROM item i \
                 WHERE i.id = CASE WHEN r.entity_id ~ '{UUID_TEXT}' \
                                   THEN r.entity_id::uuid END), false) AS has_page",
        entity_id = reader.column("entity_id"),
        user_id = reader.column("user_id"),
        ip = reader.column("ip_address"),
        details = reader.column("details"),
        site = reader.site_columns(),
    ));
    reader.push_from(&mut sql, "audit_log", true);
    push_filter(&mut sql, reader, like);
    let by_name = format!("lower({name}) COLLATE trovato_natural");
    // Ties: newest first, then the id; a sort by time needs only the id.
    let by = match sort.key {
        "time" => vec![(sort.sql, sort.desc), ("r.id", true)],
        "user" => vec![(&*by_name, sort.desc), ("r.created", true), ("r.id", true)],
        _ => vec![(sort.sql, sort.desc), ("r.created", true), ("r.id", true)],
    };
    window.push(&mut sql, &by);
    sql
}

/// The text filter's condition.
fn push_filter(sql: &mut QueryBuilder<Postgres>, reader: &Reader, like: Option<&str>) {
    let Some(like) = like else { return };
    let texts = [
        "r.action".to_string(),
        "r.entity_type".to_string(),
        reader.column("entity_id"),
        reader.actor_name(),
    ];
    for (n, text) in texts.iter().enumerate() {
        sql.push(if n == 0 { " AND (" } else { " OR " })
            .push(text)
            .push(" ILIKE ")
            .push_bind(like.to_string());
    }
    sql.push(")");
}

/// GET /admin/reports/audit
async fn audit_report(
    State(state): State<AppState>,
    session: Session,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_permission(&state, &session, permission_here(VIEW_AUDIT_LOG)).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let viewer = super::helpers::user_context_for(&state, &user).await;

    let query = ListQuery::from_params(&params);
    let sort = query.sort(AUDIT_SORTS, ("time", true));
    let like = query.like();
    let reader = Reader::here(params.get("site"));

    let total = match count_sql(&reader, like.as_deref())
        .build_query_scalar::<i64>()
        .fetch_one(state.db())
        .await
    {
        Ok(total) => total,
        Err(e) => {
            tracing::error!(error = %e, "failed to count the audit log");
            return render_server_error("The audit log could not be read.");
        }
    };
    let window = Window::of(&query, total);
    let rows = match page_sql(&reader, like.as_deref(), &sort, window)
        .build_query_as::<AuditRow>()
        .fetch_all(state.db())
        .await
    {
        Ok(rows) => window.in_order(rows),
        Err(e) => {
            tracing::error!(error = %e, "failed to read the audit log");
            return render_server_error("The audit log could not be read.");
        }
    };

    let list = query.view(total, rows.len(), Some(&sort));
    let forms = match super::admin_list::render_forms(
        &state,
        &session,
        &user,
        &list,
        "/admin/reports/audit",
        "Filter the audit log",
        "Action, type, ID or user contains",
        reader.site_filter(&state).into_iter().collect(),
    )
    .await
    {
        Ok(forms) => forms,
        Err(response) => return response,
    };
    let mut context = tera::Context::new();
    context.insert("list", &list);
    forms.insert_into(&mut context);
    context.insert("entries", &rows);
    context.insert("names_sites", &reader.names_sites());
    context.insert("path", "/admin/reports/audit");
    render_admin_template(&state, &viewer, "admin/reports/audit.html", context).await
}
