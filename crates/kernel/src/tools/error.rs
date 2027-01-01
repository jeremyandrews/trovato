//! The one typed error every tool invocation ends in, and its mapping onto
//! the JSON API. The MCP mapping lives in `crate::mcp::server`.

use axum::http::StatusCode;

use crate::error::{AppError, FieldError};

/// Why an invocation did not produce output.
///
/// Each variant is mapped once per surface. [`ToolError::Internal`] never
/// carries detail to the caller: the detail goes to the log where it happens
/// ([`ToolError::internal`]).
#[derive(Debug, Clone, thiserror::Error)]
pub enum ToolError {
    /// No such tool, or no such thing for the tool to act on.
    #[error("{message}")]
    NotFound { message: String },
    /// The input does not satisfy the tool's input schema, or its meaning.
    /// `pointer` is a JSON Pointer to the offending value ("" is the whole
    /// input).
    #[error("invalid input at {pointer:?}: {message}")]
    InvalidInput { pointer: String, message: String },
    /// Nobody is signed in, or the credential no longer authenticates anyone.
    #[error("authentication required")]
    Unauthenticated,
    /// The caller lacks `permission` (or a finer rule the service applied).
    #[error("permission denied: {permission}")]
    Forbidden { permission: String },
    /// The credential's grant does not cover this tool (B419c).
    #[error("outside the credential's scope")]
    OutOfScope,
    /// The call conflicts with the current state. `detail` is what the
    /// caller needs to try again, if anything (a stale stage review carries
    /// the fresh review).
    #[error("{message}")]
    Conflict {
        message: String,
        detail: Option<serde_json::Value>,
    },
    /// Too many calls, or the AI budget is spent.
    #[error("rate limit exceeded")]
    RateLimited { retry_after_secs: u64 },
    /// The write policy turned the call into a stored proposal (B419b).
    #[error("a person must apply this change")]
    ProposalRequired,
    /// It took longer than it may, or cannot be done just now: another call may be.
    #[error("{message}")]
    Unavailable { message: String },
    /// Something failed that the caller can do nothing about.
    #[error("internal error")]
    Internal,
}

impl ToolError {
    /// An internal failure: logged here, in full, and reported to the caller
    /// as [`ToolError::Internal`] with nothing in it.
    pub fn internal(error: impl std::fmt::Display) -> Self {
        tracing::error!(error = %error, "tool failed");
        Self::Internal
    }

    /// A `NotFound` with a message.
    pub fn not_found(message: impl Into<String>) -> Self {
        Self::NotFound {
            message: message.into(),
        }
    }

    /// An `InvalidInput` for the value at `pointer`.
    pub fn invalid(pointer: impl Into<String>, message: impl Into<String>) -> Self {
        Self::InvalidInput {
            pointer: pointer.into(),
            message: message.into(),
        }
    }

    /// A `Forbidden` naming what the caller lacks.
    pub fn forbidden(permission: impl Into<String>) -> Self {
        Self::Forbidden {
            permission: permission.into(),
        }
    }

    /// A `Conflict` with a message and what the caller needs to try again.
    pub fn conflict(message: impl Into<String>, detail: Option<serde_json::Value>) -> Self {
        Self::Conflict {
            message: message.into(),
            detail,
        }
    }

    /// The word the audit row records as the outcome.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::NotFound { .. } => "not_found",
            Self::InvalidInput { .. } => "invalid_input",
            Self::Unauthenticated => "unauthenticated",
            Self::Forbidden { .. } => "forbidden",
            Self::OutOfScope => "out_of_scope",
            Self::Conflict { .. } => "conflict",
            Self::RateLimited { .. } => "rate_limited",
            Self::ProposalRequired => "proposal_required",
            Self::Unavailable { .. } => "unavailable",
            Self::Internal => "internal",
        }
    }

    /// Whether this is a refusal of the caller (not a mistake in the call):
    /// the kinds the audit records even for an interactive browser read.
    pub fn is_denial(&self) -> bool {
        matches!(
            self,
            Self::Unauthenticated
                | Self::Forbidden { .. }
                | Self::OutOfScope
                | Self::RateLimited { .. }
                | Self::ProposalRequired
        )
    }

    /// The HTTP status the JSON API answers with.
    pub fn status(&self) -> StatusCode {
        match self {
            Self::NotFound { .. } => StatusCode::NOT_FOUND,
            Self::InvalidInput { .. } => StatusCode::UNPROCESSABLE_ENTITY,
            Self::Unauthenticated => StatusCode::UNAUTHORIZED,
            Self::Forbidden { .. } | Self::OutOfScope => StatusCode::FORBIDDEN,
            Self::Conflict { .. } | Self::ProposalRequired => StatusCode::CONFLICT,
            Self::RateLimited { .. } => StatusCode::TOO_MANY_REQUESTS,
            Self::Unavailable { .. } => StatusCode::SERVICE_UNAVAILABLE,
            Self::Internal => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    /// The JSON API's error body for this error.
    pub fn to_app_error(&self) -> AppError {
        match self {
            Self::InvalidInput { pointer, message } => AppError::Validation {
                errors: vec![FieldError {
                    field: pointer.clone(),
                    code: "invalid_input",
                    message: message.clone(),
                }],
            },
            Self::Unauthenticated => AppError::unauthorized("Authentication required"),
            Self::Forbidden { permission } => {
                AppError::forbidden(format!("Permission required: {permission}"))
            }
            Self::RateLimited { retry_after_secs } => AppError::RateLimited {
                retry_after_secs: *retry_after_secs,
                category: "tools".to_string(),
            },
            Self::Internal => {
                AppError::with_status(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error")
            }
            other => AppError::with_status(other.status(), other.to_string()),
        }
    }
}
