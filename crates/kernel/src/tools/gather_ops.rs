//! Tools that change a site's gathers.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::builtin::internal;
use super::definition::{Description, Effect, Tool, ToolContext};
use super::error::ToolError;
use super::registry::{Registry, RegistryError};
use crate::gather::{AddressTaken, GatherQuery};

/// Puts a site's copy of a catalogue gather back as shipped.
pub const GATHER_RESTORE: &str = "gather_restore";

const ADMINISTER_SITE: &str = "administer site";
/// What a site's own administrator holds for the site's gathers.
const ADMINISTER_SITE_GATHERS: &str = "administer site gathers";

/// Register the gather tools.
pub(super) fn register(registry: &mut Registry) -> Result<(), RegistryError> {
    registry.register(gather_restore())
}

/// The input of `gather_restore`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GatherRestoreInput {
    /// The gather's id.
    pub query_id: String,
}

/// The output of `gather_restore`.
#[derive(Debug, Serialize, JsonSchema)]
struct GatherRestoreOutput {
    /// The gather's id.
    query_id: String,
    /// Its label, as shipped.
    label: String,
}

/// The request's site's copy of `query_id`, and what is shipped; or that there
/// is nothing to put back.
fn to_restore(ctx: &ToolContext, query_id: &str) -> Result<(GatherQuery, GatherQuery), ToolError> {
    let gathers = ctx.state.gather();
    gathers
        .get_query(query_id)
        .and_then(|_| gathers.copy_and_shipped(query_id))
        .ok_or_else(|| nothing_to_restore(query_id))
}

fn nothing_to_restore(query_id: &str) -> ToolError {
    ToolError::not_found(format!(
        "this site has not changed a shipped gather named {query_id}"
    ))
}

fn gather_restore() -> Tool {
    Tool::new(
        GATHER_RESTORE,
        "Put a gather back as shipped",
        "Put a gather this site changed back as the system or its plugin ships it: what it \
         lists, how it shows it, and its addresses. What the site changed in it is lost. The \
         content it lists stays. A gather the site made itself cannot be put back. Refused when \
         another gather of the site has one of its addresses.",
        Effect::Destructive,
        ADMINISTER_SITE,
        |ctx: ToolContext, input: GatherRestoreInput| async move {
            to_restore(&ctx, &input.query_id)?;
            let restored = ctx
                .state
                .gather()
                .restore_query(&input.query_id)
                .await
                .map_err(|e| match e.downcast::<AddressTaken>() {
                    Ok(taken) => ToolError::Conflict {
                        message: taken.to_string(),
                        detail: None,
                    },
                    Err(e) => internal(e),
                })?
                .ok_or_else(|| nothing_to_restore(&input.query_id))?;
            ctx.state.reconcile_field_indexes();
            tracing::info!(log_type = "config", user_id = %ctx.user.id, query_id = %restored.query_id, "gather put back as shipped");
            Ok(GatherRestoreOutput {
                query_id: restored.query_id,
                label: restored.label,
            })
        },
    )
    .on_a_site(ADMINISTER_SITE_GATHERS)
    .with_describe(|ctx: ToolContext, input: GatherRestoreInput| async move {
        let (own, shipped) = to_restore(&ctx, &input.query_id)?;
        Ok(Description {
            summary: format!(
                "Put the gather {} ({}) back as shipped, named {}",
                own.label, input.query_id, shipped.label
            ),
            details: serde_json::json!({
                "query_id": input.query_id,
                "label": shipped.label,
            }),
        })
    })
}
