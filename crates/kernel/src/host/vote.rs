//! Vote host functions (BG172): cast and retract the acting user's vote.
//!
//! Every rule is [`crate::votes::service`]'s, the code the REST routes run: the
//! kind, the permission, the rate limit, who may view the target, and a kind's
//! bar on voting for one's own. The vote is always the acting user's own; no
//! call names another voter. Totals and the user's own votes are read with the
//! `query` interface (`docs/votes.md`).

use anyhow::Result;
use serde::Deserialize;
use uuid::Uuid;
use wasmtime::Linker;

use super::trace::TracedLinker;
use super::{read_string_from_memory, write_string_to_memory};
use crate::plugin::{PluginState, WasmtimeExt};
use crate::tap::{RequestServices, UserContext};
use crate::votes::service::{self, VoteError, write_body};
use trovato_sdk::host_errors;

/// What `cast` and `retract` take. `retract` reads no ballot.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct VoteRequest {
    kind: String,
    target_type: String,
    target_id: Uuid,
    #[serde(default)]
    value: Option<f64>,
    #[serde(default)]
    reaction: Option<String>,
}

/// The error code for a refusal.
fn code(plugin: &str, refused: VoteError) -> i32 {
    match refused {
        VoteError::NotFound(_) => host_errors::ERR_VOTE_NOT_FOUND,
        VoteError::Anonymous | VoteError::Forbidden(_) | VoteError::InsideTap => {
            host_errors::ERR_VOTE_DENIED
        }
        VoteError::Invalid(_) => host_errors::ERR_VOTE_INVALID,
        VoteError::RateLimited(_) => host_errors::ERR_VOTE_RATE_LIMITED,
        VoteError::Internal(e) => {
            tracing::warn!(plugin, error = %e, "a plugin's vote failed");
            host_errors::ERR_SQL_FAILED
        }
    }
}

/// `cast` (or, with `cast` false, `retract`) for `plugin`, as `user`: what the
/// REST routes answer, as JSON, or an error code.
pub async fn vote_for(
    services: &RequestServices,
    plugin: &str,
    user: &UserContext,
    request_json: &str,
    cast: bool,
) -> Result<String, i32> {
    let r: VoteRequest =
        serde_json::from_str(request_json).map_err(|_| host_errors::ERR_PARAM_DESERIALIZE)?;
    // Cron and the queue act for no person, so they have no vote.
    if user.is_background() {
        return Err(host_errors::ERR_VOTE_DENIED);
    }
    let state = services.vote_state().ok_or(host_errors::ERR_NO_SERVICES)?;
    let done = if cast {
        service::cast(
            &state,
            user,
            &r.kind,
            &r.target_type,
            r.target_id,
            r.value,
            r.reaction.as_deref(),
        )
        .await
    } else {
        service::retract(&state, user, &r.kind, &r.target_type, r.target_id).await
    };
    let (kind, outcome) = done.map_err(|e| code(plugin, e))?;
    let answer = write_body(
        user,
        &kind,
        &r.target_type,
        r.target_id,
        &outcome,
        outcome.current.as_ref(),
    );
    serde_json::to_string(&answer).map_err(|_| host_errors::ERR_SERIALIZE_FAILED)
}

/// Register the vote host functions.
pub fn register_vote_functions(linker: &mut Linker<PluginState>) -> Result<()> {
    for (name, cast) in [("cast", true), ("retract", false)] {
        linker
            .func_wrap_async_traced(
                "trovato:kernel/vote",
                name,
                move |mut caller: wasmtime::Caller<'_, PluginState>,
                      (req_ptr, req_len, out_ptr, out_max_len): (i32, i32, i32, i32)| {
                    Box::new(async move {
                        let Some(wasmtime::Extern::Memory(memory)) = caller.get_export("memory")
                        else {
                            return host_errors::ERR_MEMORY_MISSING;
                        };
                        let Ok(request_json) =
                            read_string_from_memory(&memory, &caller, req_ptr, req_len)
                        else {
                            return host_errors::ERR_PARAM1_READ;
                        };
                        let Some(services) = caller.data().request.services() else {
                            return host_errors::ERR_NO_SERVICES;
                        };
                        let services = services.clone();
                        let plugin = caller.data().plugin_name.clone();
                        let user = caller.data().request.user.clone();
                        let json =
                            match vote_for(&services, &plugin, &user, &request_json, cast).await {
                                Ok(json) => json,
                                Err(code) => return code,
                            };
                        write_string_to_memory(&memory, &mut caller, out_ptr, out_max_len, &json)
                            .unwrap_or(host_errors::ERR_PARAM2_OR_OUTPUT)
                    })
                },
            )
            .into_anyhow()?;
    }
    Ok(())
}
