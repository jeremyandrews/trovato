//! The invoker: the only code that runs a tool.
//!
//! The order is the contract (`docs/design/tools.md`): find the tool,
//! validate the input against the whole schema, resolve the principal, check
//! the permission, check the credential grant, apply the rate limit, apply the
//! AI token budget, apply the write policy, run the handler, validate the
//! output (debug builds and tests), write the audit row, emit one span.

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::Value;
use tracing::Instrument;

use super::audit;
use super::definition::{Description, Effect, Tool, ToolContext, ToolDescriptor};
use super::error::ToolError;
use super::principal::{Channel, Credential, Mode, Principal};
use super::proposals::{self, Receipt};
use super::registry::{Registry, registry};
use crate::auth_scope::{TokenGrant, effective_rights};
use crate::state::AppState;
use crate::tap::UserContext;

/// What an invocation produced.
#[derive(Debug, Clone)]
pub enum Invoked {
    /// The tool ran; this is its output.
    Output(Value),
    /// [`Mode::Describe`]: what it would do.
    Description(Description),
    /// The write policy stored a proposal a person applies instead.
    Proposal(Receipt),
}

impl Invoked {
    /// The result as JSON, whichever it is.
    pub fn into_value(self) -> Value {
        match self {
            Self::Output(value) => value,
            Self::Description(description) => {
                serde_json::to_value(description).unwrap_or(Value::Null)
            }
            Self::Proposal(receipt) => serde_json::to_value(receipt).unwrap_or(Value::Null),
        }
    }
}

/// Calls allowed per principal and minute, by effect.
const READ_LIMIT_PER_MINUTE: u32 = 600;
const WRITE_LIMIT_PER_MINUTE: u32 = 120;

/// Run tool `name` through the kernel's registry.
///
/// # Errors
///
/// A [`ToolError`], as described in `docs/design/tools.md`.
pub async fn invoke(
    state: &AppState,
    principal: &Principal,
    channel: Channel,
    name: &str,
    input: Value,
    mode: Mode,
) -> Result<Invoked, ToolError> {
    invoke_in(registry(), state, principal, channel, name, input, mode).await
}

/// [`invoke`] against a given registry (the kernel's own is [`registry`]).
///
/// # Errors
///
/// A [`ToolError`].
pub async fn invoke_in(
    registry: &Registry,
    state: &AppState,
    principal: &Principal,
    channel: Channel,
    name: &str,
    input: Value,
    mode: Mode,
) -> Result<Invoked, ToolError> {
    invoke_in_origin(
        registry,
        state,
        principal,
        channel,
        name,
        input,
        mode,
        Origin::Call,
    )
    .await
}

/// Where a call comes from: a caller's own request, or a person applying a
/// stored proposal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Origin {
    /// A caller's own request: the write policy decides.
    Call,
    /// A person applying proposal `id` from the review page: the write
    /// policy decides as for any call, and the audit row carries the id.
    Apply(uuid::Uuid),
    /// An Assistant conversation's call: a write is stored as a proposal
    /// that belongs to the conversation (id, scope, scope id).
    Conversation(uuid::Uuid, String, Option<String>),
}

/// Run tool `name` for an Assistant conversation: the same invoker, with
/// channel `assistant`, and a write becomes a proposal that belongs to the
/// conversation and its scope.
///
/// # Errors
///
/// A [`ToolError`].
pub async fn invoke_for_conversation(
    state: &AppState,
    principal: &Principal,
    conversation: (uuid::Uuid, String, Option<String>),
    name: &str,
    input: Value,
) -> Result<Invoked, ToolError> {
    invoke_in_origin(
        registry(),
        state,
        principal,
        Channel::Assistant,
        name,
        input,
        Mode::Execute,
        Origin::Conversation(conversation.0, conversation.1, conversation.2),
    )
    .await
}

/// A tool found for one call: the kernel's, or a live plugin's.
#[derive(Clone)]
pub(super) enum Found<'r> {
    /// One of the kernel's own, in the static registry.
    Kernel(&'r Tool),
    /// A plugin's, shared out of the live set.
    Plugin(Arc<Tool>),
}

impl std::ops::Deref for Found<'_> {
    type Target = Tool;
    fn deref(&self) -> &Tool {
        match self {
            Self::Kernel(tool) => tool,
            Self::Plugin(tool) => tool,
        }
    }
}

/// The tool called `name`: the registry's first (a plugin cannot take a kernel
/// name), then a live plugin tool.
pub(super) fn find<'r>(registry: &'r Registry, state: &AppState, name: &str) -> Option<Found<'r>> {
    match registry.get(name) {
        Some(tool) => Some(Found::Kernel(tool)),
        None => state.plugin_tools().get(name).map(Found::Plugin),
    }
}

/// The descriptor of the tool called `name` when it is registered: the
/// kernel's, or a live plugin's. No access check: for a surface that offers a
/// fixed set of tools (an Assistant scope) and checks access when it calls.
pub fn descriptor_of(state: &AppState, name: &str) -> Option<ToolDescriptor> {
    find(registry(), state, name).map(|tool| tool.descriptor())
}

/// The descriptor of the tool called `name`, also when it is a plugin's that is
/// now disabled. For redaction of stored input only: never for a call.
pub fn declared_descriptor_of(state: &AppState, name: &str) -> Option<ToolDescriptor> {
    descriptor_of(state, name).or_else(|| {
        state
            .plugin_tools()
            .get_declared(name)
            .map(|tool| tool.descriptor())
    })
}

/// [`invoke`] for the proposals module.
pub(super) async fn invoke_origin(
    state: &AppState,
    principal: &Principal,
    channel: Channel,
    name: &str,
    input: Value,
    mode: Mode,
    origin: Origin,
) -> Result<Invoked, ToolError> {
    invoke_in_origin(
        registry(),
        state,
        principal,
        channel,
        name,
        input,
        mode,
        origin,
    )
    .await
}

// The one entry every public form delegates to.
#[allow(clippy::too_many_arguments)]
async fn invoke_in_origin(
    registry: &Registry,
    state: &AppState,
    principal: &Principal,
    channel: Channel,
    name: &str,
    input: Value,
    mode: Mode,
    origin: Origin,
) -> Result<Invoked, ToolError> {
    crate::shallow::shallow(invoke_in_origin_boxed(
        registry, state, principal, channel, name, input, mode, origin,
    ))
    .await
}

/// `invoke_in_origin`'s body, boxed by it (`crate::shallow`).
async fn invoke_in_origin_boxed(
    registry: &Registry,
    state: &AppState,
    principal: &Principal,
    channel: Channel,
    name: &str,
    input: Value,
    mode: Mode,
    origin: Origin,
) -> Result<Invoked, ToolError> {
    let span = tracing::info_span!(
        "tool.invoke",
        tool = name,
        channel = channel.as_str(),
        credential = principal.credential.kind(),
        outcome = tracing::field::Empty,
    );
    let recorded = span.clone();
    let started = Instant::now();
    let result = run(
        registry, state, principal, channel, name, &input, mode, &origin,
    )
    .instrument(span)
    .await;
    let outcome = match &result {
        Ok(_) => "ok",
        Err((_, error)) => error.kind(),
    };
    recorded.record("outcome", outcome);

    let tool_seen = match &result {
        Ok((tool, _)) => Some(tool.clone()),
        Err((tool, _)) => tool.clone(),
    };
    let preview = matches!(&result, Ok((_, Invoked::Description(_))));
    let outcome = if preview { "preview" } else { outcome };
    let proposal_id = match (&result, &origin) {
        (Ok((_, Invoked::Proposal(receipt))), _) => Some(receipt.proposal_id),
        (_, Origin::Apply(id)) => Some(*id),
        _ => None,
    };
    let outcome = if matches!(&result, Ok((_, Invoked::Proposal(_)))) {
        "proposal"
    } else {
        outcome
    };
    let result = result.map(|(_, invoked)| invoked).map_err(|(_, e)| e);
    let tool = tool_seen.as_ref();
    let denied = result.as_ref().err().is_some_and(ToolError::is_denial);
    // A read by a person at a browser is not recorded; a refusal always is.
    let interactive = principal.credential == super::principal::Credential::Session
        && matches!(channel, Channel::Api | Channel::Form);
    let skip = tool.as_ref().is_some_and(|t| t.effect() == Effect::Read) && interactive && !denied;
    // A stored proposal wrote its own row (`proposals::create`), which the
    // Assistant shares.
    let skip = skip || matches!(&result, Ok(Invoked::Proposal(_)));
    if !skip {
        let record = audit::Record {
            tool: tool.map_or_else(|| name.chars().take(64).collect(), |t| t.name().to_string()),
            effect: tool.map_or("unknown", |t| t.effect().as_str()).to_string(),
            channel: channel.as_str().to_string(),
            user_id: principal.user_id,
            credential_id: principal.credential.id(),
            credential_kind: principal.credential.kind().to_string(),
            oauth_client_id: principal.credential.oauth_client_id().map(str::to_string),
            // Without a schema nothing can be told sensitive: store no input.
            input: audit::Input::new(
                tool.map(|t| t.input_schema_ref()),
                tool.map_or_else(
                    || serde_json::json!({}),
                    |t| audit::redact(t.input_schema_ref(), &input),
                ),
                principal.user_id,
            ),
            outcome: outcome.to_string(),
            proposal_id,
            duration_ms: i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX),
        };
        if let Err(e) = audit::write(state.db(), record).await {
            tracing::error!(error = %e, tool = name, "failed to record a tool invocation");
        }
    }
    result
}

type Failed<'r> = (Option<Found<'r>>, ToolError);

async fn run<'r>(
    registry: &'r Registry,
    state: &AppState,
    principal: &Principal,
    channel: Channel,
    name: &str,
    input: &Value,
    mode: Mode,
    origin: &Origin,
) -> Result<(Found<'r>, Invoked), Failed<'r>> {
    // 1. Find the tool.
    let Some(tool) = find(registry, state, name) else {
        return Err((None, ToolError::not_found(format!("unknown tool: {name}"))));
    };
    let fail = |tool: &Found<'r>, error: ToolError| -> Failed<'r> { (Some(tool.clone()), error) };

    // 2. Validate the input against the whole schema.
    if let Err(error) = validate_input(&tool, input) {
        return Err(fail(&tool, error));
    }

    // 3. Resolve the principal: the account, its permissions and the
    // credential's grant, now, intersected by `effective_rights`.
    let (user, grant) = match rights(state, principal).await {
        Ok(rights) => rights,
        Err(error) => return Err(fail(&tool, error)),
    };

    // 4. Check the permission.
    if !user.can(tool.permission()) {
        let error = if user.authenticated {
            ToolError::forbidden(tool.permission())
        } else {
            ToolError::Unauthenticated
        };
        return Err(fail(&tool, error));
    }

    if let Some(gate) = tool.input_gate
        && let Err(error) = gate(&user, input)
    {
        return Err(fail(&tool, error));
    }

    // 5. Check the credential grant.
    if let Err(error) = credential_grant(&tool, grant.as_ref()) {
        return Err(fail(&tool, error));
    }

    // 6. Apply the rate limit for the principal and the effect.
    if let Err(error) = rate_limit(state, &tool, principal).await {
        return Err(fail(&tool, error));
    }

    // 7. Apply the AI token budget when the channel is an AI one.
    if channel.is_ai()
        && let Err(error) = ai_budget(state, principal).await
    {
        return Err(fail(&tool, error));
    }

    // 8. Apply the write policy: a read runs; a write or destructive call runs
    // for a person at a browser (or a token with the apply grant) and is a
    // proposal for everyone else. Applying a stored proposal is that person
    // at a browser, under the same rule.
    let proposes = mode == Mode::Execute
        && tool.effect() != Effect::Read
        && !proposals::runs_directly(principal, channel, grant.as_ref());

    let ctx = ToolContext {
        state: state.clone(),
        user: Arc::new(user),
        principal: principal.clone(),
        channel,
        proposal_id: match origin {
            Origin::Apply(id) => Some(*id),
            Origin::Conversation(..) | Origin::Call => proposes.then(uuid::Uuid::now_v7),
        },
    };

    // 9. Run the handler, or store the proposal.
    if proposes {
        let conversation = match origin {
            Origin::Conversation(id, scope, scope_id) => {
                Some((*id, scope.clone(), scope_id.clone()))
            }
            _ => None,
        };
        return propose(tool.clone(), ctx, input, conversation)
            .await
            .map_err(|e| fail(&tool, e));
    }
    match mode {
        Mode::Describe => {
            if !tool.has_describe() {
                // A read has nothing to describe: say so.
                let description = Description {
                    summary: format!("{} changes nothing.", tool.title()),
                    details: serde_json::json!({"effect": tool.effect().as_str()}),
                };
                return Ok((tool, Invoked::Description(description)));
            }
            match tool.call_describe(ctx, input.clone()).await {
                Ok(description) => Ok((tool, Invoked::Description(description))),
                Err(error) => Err(fail(&tool, error)),
            }
        }
        Mode::Execute => {
            let output = match tool.call_execute(ctx, input.clone()).await {
                Ok(output) => output,
                Err(error) => return Err(fail(&tool, error)),
            };
            // 10. In debug builds and tests, hold the output to its schema.
            #[cfg(debug_assertions)]
            if let Some(validator) = tool.output_validator()
                && let Err(e) = validator.validate(&output)
            {
                tracing::error!(
                    tool = tool.name(),
                    path = %e.instance_path(),
                    error = %e,
                    "tool output does not satisfy its output schema"
                );
                return Err(fail(&tool, ToolError::Internal));
            }
            Ok((tool, Invoked::Output(output)))
        }
    }
}

/// Validate `input` against the tool's input schema, naming the first
/// offending value by JSON Pointer.
fn validate_input(tool: &Tool, input: &Value) -> Result<(), ToolError> {
    let Some(validator) = tool.input_validator() else {
        return Err(ToolError::Internal);
    };
    match validator.validate(input) {
        Ok(()) => Ok(()),
        Err(error) => Err(ToolError::invalid(
            error.instance_path().to_string(),
            error.to_string(),
        )),
    }
}

/// The caller's account and permissions, loaded for this call, with the
/// credential's grant applied.
pub(super) async fn resolve_user(
    state: &AppState,
    principal: &Principal,
) -> Result<UserContext, ToolError> {
    rights(state, principal).await.map(|(user, _)| user)
}

/// What `principal` may do on this call: the account's permissions loaded now,
/// intersected with the credential's grant by
/// [`crate::auth_scope::effective_rights`]. For a surface that serves more than
/// tools (the MCP resources) and must not act as the whole user.
///
/// # Errors
///
/// `Unauthenticated` for a user who is gone or blocked, or a token that is
/// revoked or expired; `Internal` otherwise.
pub async fn user_context(
    state: &AppState,
    principal: &Principal,
) -> Result<UserContext, ToolError> {
    resolve_user(state, principal).await
}

/// The grant of `principal`'s credential, read from the database now.
///
/// `None` for a credential with no grant of its own (a browser session, nobody
/// signed in). An API token is looked up by its id every call: a token that is
/// revoked, expired, or whose owner is blocked, or a principal that does not
/// name its token, is `Unauthenticated`. An OAuth token is
/// looked up the same way, by the sign in it belongs to: its grant is the scope
/// the person's consent holds now, and it never carries `apply`.
async fn credential_grant_of(
    state: &AppState,
    principal: &Principal,
    user_id: uuid::Uuid,
) -> Result<Option<TokenGrant>, ToolError> {
    match &principal.credential {
        Credential::Session | Credential::Anonymous => Ok(None),
        Credential::ApiToken { id: Some(id) } => {
            let token = crate::models::api_token::ApiToken::find_live(state.db(), *id, user_id)
                .await
                .map_err(ToolError::internal)?;
            token
                .map(|t| Some(t.grant()))
                .ok_or(ToolError::Unauthenticated)
        }
        Credential::ApiToken { id: None } => Err(ToolError::Unauthenticated),
        // The consented scope as it stands now, by the sign in the token
        // belongs to; `None` once anything it depends on has ended.
        Credential::OAuth {
            client_id,
            id: Some(id),
        } => crate::services::oauth::live_grant(state, *id, user_id, client_id)
            .await
            .map_err(ToolError::internal)?
            .map(Some)
            .ok_or(ToolError::Unauthenticated),
        Credential::OAuth { id: None, .. } => Err(ToolError::Unauthenticated),
    }
}

/// The user and the grant, as [`resolve_user`] and the invoker use them.
pub(super) async fn rights(
    state: &AppState,
    principal: &Principal,
) -> Result<(UserContext, Option<TokenGrant>), ToolError> {
    let Some(user_id) = principal.user_id else {
        return Ok((UserContext::anonymous(), None));
    };
    let user = state
        .users()
        .find_by_id(user_id)
        .await
        .map_err(ToolError::internal)?;
    let Some(user) = user.filter(|u| u.is_active()) else {
        return Err(ToolError::Unauthenticated);
    };
    let grant = credential_grant_of(state, principal, user_id).await?;
    // A credential with a grant is read from the database, not the role cache:
    // a role removed anywhere takes effect on this very call.
    let permissions = state.permissions();
    let context = if grant.is_some() {
        permissions.user_context_fresh(&user).await
    } else {
        permissions.user_context(&user).await
    }
    .map_err(ToolError::internal)?;
    Ok((effective_rights(context, grant.as_ref()), grant))
}

/// The credential grant: a token's tool allowlist must name the tool, and a
/// tool that changes anything needs a write scope however its permission is
/// held. The second matters because a tool's access to an item can come from a
/// group or a plugin rather than a site permission the scope filtered, so the
/// effect, not only the permission, is checked. The scopes were applied to the
/// permissions already (`effective_rights`).
fn credential_grant(tool: &Tool, grant: Option<&TokenGrant>) -> Result<(), ToolError> {
    let Some(grant) = grant else {
        return Ok(());
    };
    let writes_allowed = grant.ceiling() >= Some(crate::auth_scope::Scope::ContentWrite);
    if !grant.allows_tool(tool.name()) || (tool.effect() != Effect::Read && !writes_allowed) {
        return Err(ToolError::OutOfScope);
    }
    Ok(())
}

/// Store the call as a proposal: say what it would do, change nothing.
async fn propose<'r>(
    tool: Found<'r>,
    ctx: ToolContext,
    input: &Value,
    conversation: Option<(uuid::Uuid, String, Option<String>)>,
) -> Result<(Found<'r>, Invoked), ToolError> {
    let state = ctx.state.clone();
    let principal = ctx.principal.clone();
    let channel = ctx.channel;
    let id = ctx.proposal_id.unwrap_or_else(uuid::Uuid::now_v7);
    let description = tool.call_describe(ctx, input.clone()).await?;
    let receipt = proposals::create(
        state.db(),
        proposals::NewProposal {
            id,
            tool: tool.name(),
            input,
            audit_input: audit::Input::new(
                Some(tool.input_schema_ref()),
                audit::redact(tool.input_schema_ref(), input),
                principal.user_id,
            ),
            principal: &principal,
            channel,
            summary: &description.summary,
            details: description.details,
            effect: tool.effect(),
            conversation,
        },
    )
    .await
    .map_err(ToolError::internal)?;
    Ok((tool, Invoked::Proposal(receipt)))
}

async fn rate_limit(state: &AppState, tool: &Tool, principal: &Principal) -> Result<(), ToolError> {
    let (bucket, limit) = match tool.effect() {
        Effect::Read => ("tool_read", READ_LIMIT_PER_MINUTE),
        Effect::Write | Effect::Destructive => ("tool_write", WRITE_LIMIT_PER_MINUTE),
    };
    let who = principal
        .user_id
        .map_or_else(|| "anonymous".to_string(), |id| id.to_string());
    let identifier = who;
    state
        .rate_limiter()
        .check_limit(bucket, &identifier, limit, Duration::from_secs(60))
        .await
        .map_err(|retry_after_secs| ToolError::RateLimited { retry_after_secs })
}

/// An AI caller whose token budget is spent for any provider is refused.
async fn ai_budget(state: &AppState, principal: &Principal) -> Result<(), ToolError> {
    use crate::services::ai_token_budget::BudgetAction;
    let Some(user_id) = principal.user_id else {
        return Ok(());
    };
    let budgets = state.ai_budgets();
    let Some(config) = budgets.get_config().await.map_err(ToolError::internal)? else {
        return Ok(());
    };
    // Every provider with a limit: a role default or this user's own override.
    let mut providers: std::collections::BTreeSet<String> =
        config.defaults.keys().cloned().collect();
    providers.extend(
        budgets
            .get_all_user_overrides(state.db(), user_id)
            .await
            .map_err(ToolError::internal)?
            .into_keys(),
    );
    for provider in &providers {
        let check = budgets
            .check_budget(state.db(), user_id, provider)
            .await
            .map_err(ToolError::internal)?;
        if !check.allowed && matches!(check.action, BudgetAction::Deny | BudgetAction::Queue) {
            return Err(ToolError::RateLimited {
                retry_after_secs: 3600,
            });
        }
    }
    Ok(())
}

/// What `principal` may call: the registry's tools whose permission the
/// caller holds, sorted by name. The one list both the JSON API and MCP
/// serve.
///
/// # Errors
///
/// `Unauthenticated` for a user who is gone or blocked; `Internal` otherwise.
pub async fn catalog(
    state: &AppState,
    principal: &Principal,
) -> Result<Vec<ToolDescriptor>, ToolError> {
    catalog_in(registry(), state, principal).await
}

/// [`catalog`] against a given registry.
///
/// # Errors
///
/// As [`catalog`].
pub async fn catalog_in(
    registry: &Registry,
    state: &AppState,
    principal: &Principal,
) -> Result<Vec<ToolDescriptor>, ToolError> {
    let (user, grant) = rights(state, principal).await?;
    let plugin_tools = state.plugin_tools().tools();
    let mut listed: Vec<ToolDescriptor> = registry
        .iter()
        .chain(plugin_tools.iter().map(|tool| tool.as_ref()))
        .filter(|tool| user.can(tool.permission()))
        .filter(|tool| credential_grant(tool, grant.as_ref()).is_ok())
        .map(Tool::descriptor)
        .collect();
    listed.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(listed)
}

/// One tool as `principal` may see it: `NotFound` when it does not exist or
/// the caller may not call it, so a hidden tool is not told apart from none.
///
/// # Errors
///
/// `NotFound`, or as [`catalog`].
pub async fn describe_tool(
    state: &AppState,
    principal: &Principal,
    name: &str,
) -> Result<ToolDescriptor, ToolError> {
    let hidden = || ToolError::not_found(format!("unknown tool: {name}"));
    let tool = find(registry(), state, name).ok_or_else(hidden)?;
    let (user, grant) = rights(state, principal).await?;
    if user.can(tool.permission()) && credential_grant(&tool, grant.as_ref()).is_ok() {
        Ok(tool.descriptor())
    } else {
        Err(hidden())
    }
}
