//! Application error types.
//!
//! Provides structured error responses with machine-readable codes,
//! human-readable messages, request correlation IDs, and per-field
//! validation details. API requests receive JSON; HTML error pages
//! are rendered by separate helpers in `routes::helpers`.

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Serialize;

/// Structured error response returned to API clients.
#[derive(Debug, Serialize)]
pub struct ErrorResponse {
    /// Machine-readable error code (e.g., "validation_failed", "not_found").
    pub code: &'static str,
    /// Human-readable message safe for display to end users.
    pub message: String,
    /// Unique request correlation ID for log tracing.
    pub request_id: String,
    /// Optional field-level details (for validation errors).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<Vec<FieldError>>,
}

/// Per-field validation error.
#[derive(Debug, Clone, Serialize)]
pub struct FieldError {
    /// Field name that failed validation.
    pub field: String,
    /// Machine-readable error code (e.g., "required", "too_long", "invalid_format").
    pub code: &'static str,
    /// Human-readable description of what's wrong.
    pub message: String,
}

/// Application error with structured context.
#[derive(Debug, thiserror::Error)]
pub enum AppError {
    // --- Client errors (4xx) ---
    /// Content, user, or resource not found.
    #[error("{entity} not found")]
    NotFound {
        entity: &'static str,
        id: Option<String>,
    },

    /// Authentication required or credentials invalid.
    #[error("unauthorized: {reason}")]
    Unauthorized { reason: String },

    /// Authenticated but insufficient permissions.
    #[error("forbidden: {reason}")]
    Forbidden { reason: String },

    /// Input validation failed with field-level details.
    #[error("validation failed")]
    Validation { errors: Vec<FieldError> },

    /// General bad request (malformed JSON, missing header, etc.).
    #[error("bad request: {message}")]
    BadRequest { message: String },

    /// Resource conflict (duplicate, already exists, concurrent edit).
    #[error("conflict: {message}")]
    Conflict { message: String },

    /// Rate limit exceeded.
    #[error("rate limit exceeded")]
    RateLimited {
        retry_after_secs: u64,
        category: String,
    },

    /// Request payload too large.
    #[error("payload too large")]
    PayloadTooLarge { max_bytes: u64 },

    // --- Server errors (5xx) ---
    /// Database error — logged with full details, user sees classified message.
    #[error("database error")]
    Database {
        #[source]
        source: sqlx::Error,
        operation: &'static str,
    },

    /// External service unavailable (AI, SMTP, S3).
    #[error("service unavailable: {service}")]
    ServiceUnavailable {
        service: &'static str,
        reason: String,
    },

    /// Internal error — catch-all for unexpected failures.
    #[error("internal error")]
    Internal {
        #[source]
        source: anyhow::Error,
        context: Option<String>,
    },

    /// Plugin execution error.
    #[error("plugin error: {plugin}")]
    Plugin { plugin: String, message: String },

    /// A sign in that needs a second factor, or got a wrong one. Answers 401
    /// with a `code` a client can act on.
    #[error("second factor: {message}")]
    SecondFactor { code: &'static str, message: String },

    /// 403 whose `code` says what the account has to do first, or how else it
    /// signs in, so a client can act on it.
    #[error("{message}")]
    ActionRequired { code: &'static str, message: String },

    /// Any other refusal or failure a route answers with its own status and a
    /// message safe to show the caller. The code is the status's name.
    #[error("{status}: {message}")]
    Status { status: StatusCode, message: String },
}

// =========================================================================
// Convenience constructors
// =========================================================================

impl AppError {
    /// Resource not found (no ID).
    pub fn not_found(entity: &'static str) -> Self {
        Self::NotFound { entity, id: None }
    }

    /// Resource not found with a specific ID.
    pub fn not_found_id(entity: &'static str, id: impl ToString) -> Self {
        Self::NotFound {
            entity,
            id: Some(id.to_string()),
        }
    }

    /// Authentication required.
    pub fn unauthorized(reason: impl Into<String>) -> Self {
        Self::Unauthorized {
            reason: reason.into(),
        }
    }

    /// A sign in short of its second factor: 401 with its own `code`.
    pub fn second_factor(code: &'static str, message: impl Into<String>) -> Self {
        Self::SecondFactor {
            code,
            message: message.into(),
        }
    }

    /// A refusal that names what to do about it: 403 with its own `code`.
    pub fn action_required(code: &'static str, message: impl Into<String>) -> Self {
        Self::ActionRequired {
            code,
            message: message.into(),
        }
    }

    /// Permission denied.
    pub fn forbidden(reason: impl Into<String>) -> Self {
        Self::Forbidden {
            reason: reason.into(),
        }
    }

    /// Bad request (not a validation error).
    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::BadRequest {
            message: message.into(),
        }
    }

    /// Resource conflict.
    pub fn conflict(message: impl Into<String>) -> Self {
        Self::Conflict {
            message: message.into(),
        }
    }

    /// Database error with operation context.
    pub fn db(source: sqlx::Error, operation: &'static str) -> Self {
        Self::Database { source, operation }
    }

    /// External service unavailable.
    pub fn service_unavailable(service: &'static str, reason: impl Into<String>) -> Self {
        Self::ServiceUnavailable {
            service,
            reason: reason.into(),
        }
    }

    /// Internal error from any source.
    pub fn internal(source: impl Into<anyhow::Error>) -> Self {
        Self::Internal {
            source: source.into(),
            context: None,
        }
    }

    /// Internal error with additional context.
    pub fn internal_ctx(source: impl Into<anyhow::Error>, context: impl Into<String>) -> Self {
        Self::Internal {
            source: source.into(),
            context: Some(context.into()),
        }
    }

    /// A route's own status with a message safe to show the caller.
    ///
    /// For the statuses the named constructors above do not cover, or a
    /// message they would reword; the `code` is derived from the status.
    pub fn with_status(status: StatusCode, message: impl Into<String>) -> Self {
        Self::Status {
            status,
            message: message.into(),
        }
    }

    /// Validation error with per-field details.
    pub fn validation(errors: Vec<FieldError>) -> Self {
        Self::Validation { errors }
    }

    /// Create a single field error.
    pub fn field_error(
        field: impl Into<String>,
        code: &'static str,
        message: impl Into<String>,
    ) -> FieldError {
        FieldError {
            field: field.into(),
            code,
            message: message.into(),
        }
    }
}

// =========================================================================
// From implementations — preserve backward compatibility with `?` operator
// =========================================================================

impl From<anyhow::Error> for AppError {
    fn from(err: anyhow::Error) -> Self {
        Self::Internal {
            source: err,
            context: None,
        }
    }
}

impl From<sqlx::Error> for AppError {
    fn from(err: sqlx::Error) -> Self {
        if matches!(err, sqlx::Error::RowNotFound) {
            return Self::NotFound {
                entity: "record",
                id: None,
            };
        }
        Self::Database {
            source: err,
            operation: "query",
        }
    }
}

// =========================================================================
// HTTP response conversion
// =========================================================================

impl AppError {
    /// The HTTP status this error answers with.
    pub fn status(&self) -> StatusCode {
        self.describe().0
    }

    /// The machine-readable code this error answers with (`not_found`, ...).
    pub fn code(&self) -> &'static str {
        self.describe().1
    }

    /// The message a caller is shown: never a database or internal detail.
    pub fn public_message(&self) -> String {
        self.describe().2
    }

    /// Status, code, public message and field details, with no side effects.
    fn describe(&self) -> (StatusCode, &'static str, String, Option<Vec<FieldError>>) {
        match self {
            AppError::NotFound { entity, id } => {
                let msg = match id {
                    Some(id) => format!("{entity} '{id}' not found"),
                    None => format!("{entity} not found"),
                };
                (StatusCode::NOT_FOUND, "not_found", msg, None)
            }
            AppError::Unauthorized { reason } => (
                StatusCode::UNAUTHORIZED,
                "unauthorized",
                reason.clone(),
                None,
            ),
            AppError::SecondFactor { code, message } => {
                (StatusCode::UNAUTHORIZED, *code, message.clone(), None)
            }
            AppError::ActionRequired { code, message } => {
                (StatusCode::FORBIDDEN, *code, message.clone(), None)
            }
            AppError::Forbidden { reason } => {
                (StatusCode::FORBIDDEN, "forbidden", reason.clone(), None)
            }
            AppError::Validation { errors } => {
                let msg = format!("{} validation error(s)", errors.len());
                (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "validation_failed",
                    msg,
                    Some(errors.clone()),
                )
            }
            AppError::BadRequest { message } => (
                StatusCode::BAD_REQUEST,
                "bad_request",
                message.clone(),
                None,
            ),
            AppError::Conflict { message } => {
                (StatusCode::CONFLICT, "conflict", message.clone(), None)
            }
            AppError::RateLimited {
                retry_after_secs,
                category,
            } => {
                let msg = rate_limited_message(category, *retry_after_secs);
                (StatusCode::TOO_MANY_REQUESTS, "rate_limited", msg, None)
            }
            AppError::PayloadTooLarge { max_bytes } => {
                let msg = format!("Payload exceeds maximum size of {max_bytes} bytes");
                (
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "payload_too_large",
                    msg,
                    None,
                )
            }
            AppError::Database { source, operation } => (
                classify_db_status(source),
                "database_error",
                classify_db_error(source, operation),
                None,
            ),
            AppError::ServiceUnavailable { service, .. } => (
                StatusCode::SERVICE_UNAVAILABLE,
                "service_unavailable",
                format!("{service} is temporarily unavailable"),
                None,
            ),
            AppError::Internal { .. } => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal_error",
                "An unexpected error occurred".to_string(),
                None,
            ),
            AppError::Plugin { plugin, .. } => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "plugin_error",
                format!("Plugin '{plugin}' encountered an error"),
                None,
            ),
            AppError::Status { status, message } => {
                (*status, status_code_name(*status), message.clone(), None)
            }
        }
    }

    /// The JSON body this error answers with, under a fresh request id.
    ///
    /// For a caller that must add to the canonical body rather than replace it
    /// (the plugin route compatibility `error` key); everything else returns
    /// the error and lets [`IntoResponse`] build it.
    pub fn body(&self) -> ErrorResponse {
        let (_, code, message, details) = self.describe();
        ErrorResponse {
            code,
            message,
            request_id: uuid::Uuid::now_v7().to_string(),
            details,
        }
    }
}

/// The `code` for an [`AppError::Status`]: the status's name in snake case.
fn status_code_name(status: StatusCode) -> &'static str {
    match status.as_u16() {
        400 => "bad_request",
        401 => "unauthorized",
        403 => "forbidden",
        404 => "not_found",
        405 => "method_not_allowed",
        409 => "conflict",
        410 => "gone",
        413 => "payload_too_large",
        415 => "unsupported_media_type",
        422 => "validation_failed",
        429 => "rate_limited",
        500 => "internal_error",
        502 => "bad_gateway",
        503 => "service_unavailable",
        504 => "gateway_timeout",
        s if s >= 500 => "server_error",
        _ => "client_error",
    }
}

/// The message of [`AppError::RateLimited`], as an interface sentence: the
/// JSON body fills it in English, the error page in the page's language.
pub const RATE_LIMITED_MESSAGE: &str =
    "Rate limit exceeded for {category}. Retry after {retry_after_secs}s.";

/// The placeholders of [`RATE_LIMITED_MESSAGE`] and their values: what both
/// of its renderings fill it with.
fn rate_limited_args(category: &str, retry_after_secs: u64) -> Vec<(String, String)> {
    vec![
        ("category".to_string(), category.to_string()),
        ("retry_after_secs".to_string(), retry_after_secs.to_string()),
    ]
}

/// [`RATE_LIMITED_MESSAGE`] filled in English, the JSON body's message.
fn rate_limited_message(category: &str, retry_after_secs: u64) -> String {
    rate_limited_args(category, retry_after_secs)
        .iter()
        .fold(RATE_LIMITED_MESSAGE.to_string(), |msg, (name, value)| {
            msg.replace(&format!("{{{name}}}"), value)
        })
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let body = self.body();
        let status = self.status();
        let request_id = &body.request_id;

        match &self {
            AppError::Database { source, operation } => tracing::error!(
                error = %source,
                operation = operation,
                request_id = %request_id,
                "Database error"
            ),
            AppError::ServiceUnavailable { service, reason } => {
                tracing::warn!(service = service, reason = reason, "Service unavailable");
            }
            AppError::Internal { source, context } => tracing::error!(
                error = %source,
                context = context.as_deref().unwrap_or("none"),
                request_id = %request_id,
                "Internal error"
            ),
            AppError::Plugin { plugin, message } => {
                tracing::error!(plugin = plugin, message = message, "Plugin error");
            }
            _ => {}
        }

        let marker = crate::middleware::ErrorPage {
            status,
            message: body.message.clone(),
        };
        let mut response = (status, Json(body)).into_response();
        // So a browser asking for this gets the themed error page instead.
        response.extensions_mut().insert(marker);

        // Add Retry-After header for rate limiting
        if let AppError::RateLimited {
            retry_after_secs,
            category,
        } = &self
        {
            // The message as a sentence with placeholders, so the error page
            // shows it in the page's language; the JSON body keeps the
            // English text above.
            response
                .extensions_mut()
                .insert(crate::middleware::error_page::ErrorPageText {
                    source: RATE_LIMITED_MESSAGE,
                    args: rate_limited_args(category, *retry_after_secs),
                });
            // Infallible: numeric string is always a valid header value
            response.headers_mut().insert(
                "Retry-After",
                axum::http::HeaderValue::from(*retry_after_secs),
            );
        }

        response
    }
}

// =========================================================================
// Database error classification
// =========================================================================

/// Inspect `sqlx::Error` for known PostgreSQL error codes and return a
/// user-facing message instead of "internal server error".
fn classify_db_error(err: &sqlx::Error, operation: &str) -> String {
    match err {
        sqlx::Error::Database(db_err) => match db_err.code().as_deref() {
            Some("23505") => {
                let detail = db_err.message();
                format!("A record with that value already exists: {detail}")
            }
            Some("23503") => "Cannot delete: this record is referenced by other records".into(),
            Some("23502") => "A required field is missing".into(),
            Some("23514") => "A value violates a constraint".into(),
            Some("22001") => "A value is too long for its field".into(),
            _ => format!("Database {operation} failed"),
        },
        sqlx::Error::PoolTimedOut => "Database is busy, please try again".into(),
        sqlx::Error::PoolClosed => "Database is unavailable".into(),
        _ => format!("Database {operation} failed"),
    }
}

/// Map known database errors to appropriate HTTP status codes.
fn classify_db_status(err: &sqlx::Error) -> StatusCode {
    match err {
        sqlx::Error::Database(db_err) => match db_err.code().as_deref() {
            Some("23505") => StatusCode::CONFLICT,
            Some("23503") => StatusCode::CONFLICT,
            Some("23502") => StatusCode::UNPROCESSABLE_ENTITY,
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        },
        sqlx::Error::RowNotFound => StatusCode::NOT_FOUND,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

// =========================================================================
// Result type alias
// =========================================================================

/// Result type alias using AppError.
pub type AppResult<T> = Result<T, AppError>;

// =========================================================================
// Tests
// =========================================================================

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn not_found_without_id() {
        let err = AppError::not_found("item");
        let response = err.into_response();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[test]
    fn not_found_with_id() {
        let err = AppError::not_found_id("item", "abc-123");
        assert!(err.to_string().contains("item not found"));
    }

    #[test]
    fn validation_error_status() {
        let err = AppError::validation(vec![AppError::field_error(
            "email",
            "required",
            "Email is required",
        )]);
        let response = err.into_response();
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }

    #[test]
    fn bad_request_status() {
        let err = AppError::bad_request("malformed JSON");
        let response = err.into_response();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[test]
    fn unauthorized_status() {
        let err = AppError::unauthorized("login required");
        let response = err.into_response();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[test]
    fn forbidden_status() {
        let err = AppError::forbidden("no permission");
        let response = err.into_response();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    #[test]
    fn conflict_status() {
        let err = AppError::conflict("already exists");
        let response = err.into_response();
        assert_eq!(response.status(), StatusCode::CONFLICT);
    }

    #[test]
    fn internal_from_anyhow() {
        let anyhow_err = anyhow::anyhow!("something broke");
        let err: AppError = anyhow_err.into();
        let response = err.into_response();
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[test]
    fn sqlx_row_not_found_becomes_not_found() {
        let sqlx_err = sqlx::Error::RowNotFound;
        let err: AppError = sqlx_err.into();
        assert!(matches!(err, AppError::NotFound { .. }));
    }

    #[test]
    fn rate_limited_has_retry_after_header() {
        let err = AppError::RateLimited {
            retry_after_secs: 60,
            category: "api".to_string(),
        };
        let response = err.into_response();
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(
            response
                .headers()
                .get("Retry-After")
                .and_then(|v| v.to_str().ok()),
            Some("60")
        );
    }

    /// The JSON body and the error page fill one sentence: the body's
    /// English is the sentence filled, and the page fills every placeholder
    /// the sentence has.
    #[test]
    fn rate_limited_renders_one_sentence_both_ways() {
        let err = AppError::RateLimited {
            retry_after_secs: 60,
            category: "login".to_string(),
        };
        assert_eq!(
            err.body().message,
            "Rate limit exceeded for login. Retry after 60s."
        );
        let response = err.into_response();
        let text = response
            .extensions()
            .get::<crate::middleware::error_page::ErrorPageText>()
            .expect("the error page's sentence");
        assert_eq!(text.source, RATE_LIMITED_MESSAGE);
        let mut named: Vec<&str> = text.args.iter().map(|(k, _)| k.as_str()).collect();
        named.sort_unstable();
        let mut placeholders: Vec<&str> = RATE_LIMITED_MESSAGE
            .split('{')
            .skip(1)
            .filter_map(|rest| rest.split_once('}').map(|(name, _)| name))
            .collect();
        placeholders.sort_unstable();
        assert_eq!(named, placeholders);
    }

    #[test]
    fn classify_row_not_found_is_404() {
        assert_eq!(
            classify_db_status(&sqlx::Error::RowNotFound),
            StatusCode::NOT_FOUND
        );
    }

    #[test]
    fn pool_timeout_message_is_user_friendly() {
        let msg = classify_db_error(&sqlx::Error::PoolTimedOut, "query");
        assert!(msg.contains("busy") || msg.contains("try again"));
    }

    #[test]
    fn pool_closed_message() {
        let msg = classify_db_error(&sqlx::Error::PoolClosed, "query");
        assert!(msg.contains("unavailable"));
    }

    #[test]
    fn pool_timeout_status_is_500() {
        assert_eq!(
            classify_db_status(&sqlx::Error::PoolTimedOut),
            StatusCode::INTERNAL_SERVER_ERROR
        );
    }

    #[test]
    fn pool_closed_status_is_500() {
        assert_eq!(
            classify_db_status(&sqlx::Error::PoolClosed),
            StatusCode::INTERNAL_SERVER_ERROR
        );
    }

    #[test]
    fn service_unavailable_status() {
        let err = AppError::service_unavailable("SMTP", "connection refused");
        let response = err.into_response();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    }

    #[test]
    fn payload_too_large_status() {
        let err = AppError::PayloadTooLarge {
            max_bytes: 10_000_000,
        };
        let response = err.into_response();
        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    }

    /// No route or middleware writes a JSON error body of its own.
    ///
    /// Every JSON error is an `AppError`; the shapes it replaced were a
    /// `{"error": ...}` literal or the `JsonError` struct.
    #[test]
    fn no_route_writes_its_own_json_error_shape() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut offenders = Vec::new();
        for dir in ["routes", "middleware"] {
            for entry in std::fs::read_dir(src.join(dir)).unwrap() {
                let path = entry.unwrap().path();
                let name = path.file_name().unwrap().to_string_lossy().into_owned();
                let text = std::fs::read_to_string(&path).unwrap();
                for (n, line) in text.lines().enumerate() {
                    let code = line.trim_start();
                    if code.starts_with("//") {
                        continue;
                    }
                    if code.contains("JsonError")
                        || code.contains(r#"json!({ "error""#)
                        || code.contains(r#"json!({"error""#)
                    {
                        offenders.push(format!("{dir}/{name}:{}", n + 1));
                    }
                }
            }
        }
        assert!(
            offenders.is_empty(),
            "JSON error bodies that are not AppError: {offenders:?}"
        );
    }

    #[test]
    fn with_status_keeps_the_status_and_names_the_code() {
        let err = AppError::with_status(StatusCode::GONE, "it went");
        assert_eq!(err.status(), StatusCode::GONE);
        assert_eq!(err.code(), "gone");
        assert_eq!(err.public_message(), "it went");
        assert_eq!(err.into_response().status(), StatusCode::GONE);
    }

    #[test]
    fn plugin_error_status() {
        let err = AppError::Plugin {
            plugin: "test_plugin".to_string(),
            message: "tap failed".to_string(),
        };
        let response = err.into_response();
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }
}
