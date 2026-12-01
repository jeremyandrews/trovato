//! The generic tools endpoints (B419a design §6): the registry and the
//! invoker, as JSON. `GET /api/v1/tools` lists what this caller may call,
//! `GET /api/v1/tools/{name}` is one tool's schema, `POST
//! /api/v1/tools/{name}` runs it through [`tools::invoke`].
//!
//! The MCP server (`crates/mcp-server/src/server.rs`) is a second projection
//! of the same registry; both read the one source of truth rather than
//! keeping their own copies (design §6).

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use serde_json::{Value, json};
use tower_sessions::Session;

use crate::error::AppError;
use crate::middleware::api_token::is_token_authenticated;
use crate::routes::helpers::get_user_context;
use crate::state::AppState;
use crate::tools::{self, Channel, InvokeMode, InvokeOutcome, ToolDef, ToolError};

use super::api::doc;

/// The tools JSON API, under `/api/v1` ([`super::api`]).
pub fn api() -> super::api::ApiRoutes {
    super::api::ApiRoutes::new("tools")
        .get(
            "/tools",
            list_tools,
            doc("List the tools this caller may see and call"),
        )
        .get(
            "/tools/{name}",
            get_tool,
            doc("One tool's title, description, schemas, effect and permission"),
        )
        .post(
            "/tools/{name}",
            call_tool,
            doc("Call a tool; the body is its input").describe(
                "Runs the named tool through the invoker: the same validation, permission \
                 check, rate limit and audit row MCP's `tools/call` goes through.",
            ),
        )
}

fn tool_json(def: &Arc<ToolDef>) -> Value {
    json!({
        "name": def.name(),
        "title": def.title(),
        "description": def.description(),
        "input_schema": def.input_schema(),
        "output_schema": def.output_schema(),
        "effect": def.effect(),
        "idempotent": def.idempotent(),
        "permission": def.permission(),
    })
}

/// `GET /api/v1/tools`.
async fn list_tools(State(state): State<AppState>, session: Session) -> Json<Value> {
    let principal = get_user_context(&session, &state).await;
    let tools: Vec<Value> = tools::registry()
        .visible_to(&principal)
        .into_iter()
        .map(tool_json)
        .collect();
    Json(json!({ "tools": tools }))
}

/// `GET /api/v1/tools/{name}`.
async fn get_tool(
    State(state): State<AppState>,
    session: Session,
    Path(name): Path<String>,
) -> Result<Json<Value>, AppError> {
    let principal = get_user_context(&session, &state).await;
    let def = tools::registry()
        .get(&name)
        .ok_or_else(|| AppError::not_found("tool"))?;
    if !principal.can(def.permission()) {
        return Err(AppError::forbidden(format!(
            "Permission required: {}",
            def.permission()
        )));
    }
    Ok(Json(tool_json(def)))
}

/// `POST /api/v1/tools/{name}`: the body is the tool's input.
async fn call_tool(
    State(state): State<AppState>,
    session: Session,
    Path(name): Path<String>,
    headers: axum::http::HeaderMap,
    Json(input): Json<Value>,
) -> Result<Json<Value>, AppError> {
    let principal = get_user_context(&session, &state).await;
    // A request a session cookie authenticated still needs its CSRF header
    // for a write, the same rule every other JSON write takes; a bearer
    // token is not ambient, so it needs none (`middleware::api_token`'s own
    // docs, G-CSRF-NO-BEARER-BYPASS).
    if !is_token_authenticated() && headers.get("x-csrf-token").is_none() {
        return Err(AppError::forbidden("Missing X-CSRF-Token header"));
    }
    let channel = if is_token_authenticated() {
        Channel::HttpToken
    } else {
        Channel::HttpSession
    };
    match tools::invoke(
        &state,
        &principal,
        channel,
        &name,
        input,
        InvokeMode::Normal,
    )
    .await
    {
        Ok(InvokeOutcome::Ok(output)) => Ok(Json(output)),
        Err(e) => Err(app_error_for(e)),
    }
}

/// How this surface maps [`ToolError`] (design §2: every surface maps it
/// exactly once).
fn app_error_for(e: ToolError) -> AppError {
    match e {
        ToolError::NotFound => AppError::not_found("tool"),
        ToolError::InvalidInput { pointer, message } => {
            AppError::validation(vec![crate::error::FieldError {
                field: pointer,
                code: "invalid_input",
                message,
            }])
        }
        ToolError::Unauthenticated => AppError::unauthorized("Sign in to use this tool"),
        ToolError::Forbidden { permission } => {
            AppError::forbidden(format!("Permission required: {permission}"))
        }
        ToolError::OutOfScope => AppError::forbidden("Out of scope for this credential"),
        ToolError::Conflict => AppError::conflict("Conflict"),
        ToolError::RateLimited => AppError::RateLimited {
            retry_after_secs: 60,
            category: "tools".to_string(),
        },
        ToolError::ProposalRequired => AppError::with_status(
            axum::http::StatusCode::ACCEPTED,
            "This write must be proposed and applied by a person",
        ),
        ToolError::Internal => AppError::internal(anyhow::anyhow!("tool invocation failed")),
    }
}
