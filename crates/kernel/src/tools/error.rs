//! The one error type every tool surface maps, once (B419a design §2).

/// Why `tools::invoke` refused, or how the handler itself failed.
///
/// Every surface (the JSON API, MCP, and later the Assistant, the in site AI
/// and the HTML forms) maps this enum exactly once, rather than inventing its
/// own notion of "forbidden" or "not found" for tools. [`Self::Internal`]
/// never carries detail to the caller — the detail goes to the trace span and
/// the audit row instead.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ToolError {
    /// No tool is registered by that name.
    #[error("no such tool")]
    NotFound,

    /// The input failed the tool's `input_schema`.
    #[error("invalid input at {pointer}: {message}")]
    InvalidInput {
        /// The JSON Pointer (RFC 6901) of the value that failed.
        pointer: String,
        /// Why it failed, safe to show the caller.
        message: String,
    },

    /// The principal is not signed in, and the tool requires a permission no
    /// anonymous visitor can hold.
    #[error("authentication required")]
    Unauthenticated,

    /// The principal is signed in but does not hold the tool's permission.
    #[error("forbidden: requires the '{permission}' permission")]
    Forbidden {
        /// The permission the tool is declared with.
        permission: String,
    },

    /// The credential presented (an API token's scope, an OAuth token's
    /// grant) does not reach this tool, even though the principal's own
    /// permissions would allow it (B419c, not reachable in this part).
    #[error("out of scope for this credential")]
    OutOfScope,

    /// The handler refused because of the state of what it was asked to
    /// change (a concurrent edit, a duplicate), not because of who asked.
    #[error("conflict")]
    Conflict,

    /// The caller has made too many calls, or spent too much of an AI token
    /// budget, in the current window.
    #[error("rate limited")]
    RateLimited,

    /// This write must be proposed and applied by a person rather than run
    /// directly (B419b's write policy, not reachable in this part: the hook
    /// here always runs the write).
    #[error("this write must be proposed, not run directly")]
    ProposalRequired,

    /// Anything else: a handler's own failure, a database error, a bug.
    /// Carries no detail to the caller by design.
    #[error("internal error")]
    Internal,
}
