//! The invoker (B419a design §2): the only code that runs a tool's handler.

use std::time::Instant;

use serde_json::Value;

use crate::middleware::rate_limit::RateLimitCaller;
use crate::state::AppState;
use crate::tap::UserContext;
use crate::tools::definition::{ToolContext, invoker_scope};
use crate::tools::error::ToolError;
use crate::tools::{Channel, audit, registry};

/// How a call to `tools::invoke` should be carried out.
///
/// `Normal` is the only variant this part knows: the write-policy hook always
/// runs the write directly (design §3, planned for B419b), so there is
/// nothing yet for a second variant to mean. B419b adds `Apply`, for
/// `/admin/proposals` re-running a stored proposal as the person applying it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InvokeMode {
    /// Run the tool now, through the full invoker pipeline.
    #[default]
    Normal,
}

/// What a successful call produced.
#[derive(Debug, Clone)]
pub enum InvokeOutcome {
    /// The handler ran and returned this output.
    Ok(Value),
}

/// Whether the credential behind `principal` reaches `permission` on this
/// channel.
///
/// **Hook**: grants everything until B419c resolves a credential's own scope
/// set, tool allowlist and expiry against it. Kept as a named, called step
/// (design §2 step 5) rather than inlined, so B419c's real check replaces
/// exactly this and nothing that calls it.
fn credential_grants(_principal: &UserContext, _channel: Channel, _permission: &str) -> bool {
    true
}

/// Whether this write must become a stored proposal rather than run now.
///
/// **Hook**: always `false` until B419b (design §3). MCP, the Assistant and
/// the in-site AI will answer `true` for a `Write`/`Destructive` tool there;
/// today every write runs directly, the way the ten tools this part replaces
/// always did.
fn should_propose(
    _principal: &UserContext,
    _channel: Channel,
    _effect: crate::tools::Effect,
) -> bool {
    false
}

/// Run `name` for `principal`, arriving through `channel`, with `input` as
/// its arguments. The one function that runs a tool's handler (design §2).
///
/// # Errors
///
/// See [`ToolError`].
#[tracing::instrument(
    skip(state, input),
    fields(tool = name, channel = channel.as_str(), outcome = tracing::field::Empty)
)]
pub async fn invoke(
    state: &AppState,
    principal: &UserContext,
    channel: Channel,
    name: &str,
    input: Value,
    mode: InvokeMode,
) -> Result<InvokeOutcome, ToolError> {
    let InvokeMode::Normal = mode;
    let started = Instant::now();
    let result = invoke_inner(state, principal, channel, name, &input).await;

    let outcome = match &result {
        Ok(_) => audit::Outcome::Ok,
        Err(ToolError::NotFound) => audit::Outcome::Error("not_found"),
        Err(ToolError::InvalidInput { .. }) => audit::Outcome::Error("invalid_input"),
        Err(ToolError::Unauthenticated) => audit::Outcome::Error("unauthenticated"),
        Err(ToolError::Forbidden { .. }) => audit::Outcome::Error("forbidden"),
        Err(ToolError::OutOfScope) => audit::Outcome::Error("out_of_scope"),
        Err(ToolError::Conflict) => audit::Outcome::Error("conflict"),
        Err(ToolError::RateLimited) => audit::Outcome::Error("rate_limited"),
        Err(ToolError::ProposalRequired) => audit::Outcome::Error("proposal_required"),
        Err(ToolError::Internal) => audit::Outcome::Error("internal"),
    };
    tracing::Span::current().record("outcome", outcome.as_str());

    // A tool name the registry does not know cannot be audited as itself
    // (there is no effect, no permission, nothing the row's columns mean);
    // `NotFound` is the one outcome with no row, exactly the way an unknown
    // path never gets a web-server access-log line keyed on a route.
    //
    // Design §5: writes, proposals, applies and denials are recorded on
    // every surface; a successful *read* is recorded for every caller except
    // a person looking at their own screen in a browser session.
    let successful_browser_read =
        matches!(outcome, audit::Outcome::Ok) && channel.is_interactive_browser();
    if let Some(effect) = registry().get(name).map(|t| t.effect())
        && !(successful_browser_read && effect == crate::tools::Effect::Read)
    {
        audit::record(
            state.db(),
            audit::NewInvocation {
                tool: name,
                effect,
                channel,
                principal,
                input: &input,
                outcome,
                duration_ms: i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX),
            },
        )
        .await;
    }

    result.map(InvokeOutcome::Ok)
}

async fn invoke_inner(
    state: &AppState,
    principal: &UserContext,
    channel: Channel,
    name: &str,
    input: &Value,
) -> Result<Value, ToolError> {
    // 1. Find the tool.
    let tool = registry().get(name).ok_or(ToolError::NotFound)?;

    // 2. Validate the input against the full schema.
    tool.validate_input(input)?;

    // 3. Resolve the principal: `principal` already is one, built by the
    // surface that called us (a session, a bearer token, an MCP session).
    // Nothing further to resolve in this part.

    // 4. Check the permission.
    if !principal.can(tool.permission()) {
        if !principal.authenticated {
            return Err(ToolError::Unauthenticated);
        }
        return Err(ToolError::Forbidden {
            permission: tool.permission().to_string(),
        });
    }

    // 5. Check the credential grant (hook, B419c).
    if !credential_grants(principal, channel, tool.permission()) {
        return Err(ToolError::OutOfScope);
    }

    // 6. Apply the rate limit for the principal and the tool's effect.
    let bucket = format!("tool_{}", tool.effect().as_str());
    let identifier = principal.id.to_string();
    let caller = if principal.authenticated {
        RateLimitCaller::User(principal.roles())
    } else {
        RateLimitCaller::Anonymous
    };
    if state
        .rate_limiter()
        .check_as(&bucket, &identifier, caller)
        .await
        .is_err()
    {
        return Err(ToolError::RateLimited);
    }

    // 7. Apply the AI token budget when the channel is an AI one. A
    // pre-flight gate only: a tool call is not itself priced in tokens, so
    // nothing is recorded here, only checked.
    if channel.is_ai() {
        let check = state
            .ai_budgets()
            .check_budget(state.db(), principal.id, "tool_calls")
            .await
            .map_err(|e| {
                tracing::error!(error = %e, "AI token budget check failed");
                ToolError::Internal
            })?;
        if !check.allowed
            && matches!(
                check.action,
                crate::services::ai_token_budget::BudgetAction::Deny
            )
        {
            return Err(ToolError::RateLimited);
        }
    }

    // 8. Apply the write policy (hook, B419b): always runs directly today.
    if should_propose(principal, channel, tool.effect()) {
        return Err(ToolError::ProposalRequired);
    }

    // 9. Run the handler, marked as a call the invoker itself is making.
    let ctx = ToolContext {
        state: state.clone(),
        principal: principal.clone(),
        channel,
    };
    let output = invoker_scope(tool.execute(ctx, input.clone())).await?;

    // 10. In debug builds and under test, validate the output.
    tool.check_output_schema(&output);

    Ok(output)
}
