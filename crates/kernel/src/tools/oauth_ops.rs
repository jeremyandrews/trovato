//! The OAuth clients and consents as tools (B419g).
//!
//! * `oauth_client_revoke`: an administrator shuts out a client that introduced
//!   itself.
//! * `oauth_registration_set`: whether clients may introduce themselves.
//! * `oauth_consent_revoke`: a person takes back what they let a client do.
//!
//! Giving a consent is not here and must never be: a tool is something a token
//! can call, and no token may let another program in. That is
//! `/oauth/authorize`, which only a person in a browser reaches.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::builtin::internal;
use super::definition::{Description, Effect, Tool, ToolContext};
use super::error::ToolError;
use super::registry::{Registry, RegistryError};
use crate::services::{oauth, oauth_client};

/// The name of the client revocation.
pub const OAUTH_CLIENT_REVOKE: &str = "oauth_client_revoke";
/// The name of the registration setting's save.
pub const OAUTH_REGISTRATION_SET: &str = "oauth_registration_set";
/// The name of the consent revocation.
pub const OAUTH_CONSENT_REVOKE: &str = "oauth_consent_revoke";

/// The permission the OAuth clients page and its tools take.
pub const ADMINISTER: &str = "administer oauth clients";

/// Register the OAuth tools.
pub(super) fn register(registry: &mut Registry) -> Result<(), RegistryError> {
    registry.register(client_revoke())?;
    registry.register(registration_set())?;
    registry.register(consent_revoke())?;
    Ok(())
}

/// The tables belong to a plugin a site may not run.
fn running(ctx: &ToolContext) -> Result<(), ToolError> {
    match ctx.state.oauth() {
        Some(_) => Ok(()),
        None => Err(ToolError::not_found("this site does not run OAuth")),
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ClientRevokeInput {
    /// The id of the client's row on the OAuth clients page.
    id: Uuid,
}

#[derive(Debug, Serialize, JsonSchema)]
struct ClientRevokeOutput {
    /// The client that was revoked.
    id: Uuid,
    /// How many people had let it in, and no longer do.
    consents_ended: usize,
}

fn no_client() -> ToolError {
    ToolError::not_found("no such client, or it is revoked already")
}

fn client_revoke() -> Tool {
    Tool::new(
        OAUTH_CLIENT_REVOKE,
        "Revoke an OAuth client",
        "Shut out an OAuth client that registered itself or is known by its metadata document. \
         Every consent given to it ends, every token under them stops working at once, and it can \
         never ask again under the same id. A client configured by an administrator is site \
         configuration and is not revoked here.",
        Effect::Destructive,
        ADMINISTER,
        |ctx: ToolContext, input: ClientRevokeInput| async move {
            running(&ctx)?;
            let consents_ended = oauth_client::revoke(&ctx.state, input.id, ctx.user.id)
                .await
                .map_err(internal)?
                .ok_or_else(no_client)?;
            Ok(ClientRevokeOutput {
                id: input.id,
                consents_ended,
            })
        },
    )
    .with_describe(|ctx: ToolContext, input: ClientRevokeInput| async move {
        running(&ctx)?;
        let client = oauth_client::summary(ctx.state.db(), input.id)
            .await
            .map_err(internal)?
            .filter(|client| client.revoked.is_none())
            .ok_or_else(no_client)?;
        Ok(Description {
            summary: format!(
                "Revoke the OAuth client \"{}\" and end the consent of {} account(s).",
                client.name, client.people
            ),
            details: serde_json::json!({
                "id": client.id,
                "client_id": client.client_id,
                "redirect_uris": client.redirect_uris,
            }),
        })
    })
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct RegistrationSetting {
    /// Whether a client may introduce itself, by registering or by a metadata
    /// document.
    open: bool,
}

fn registration_set() -> Tool {
    Tool::new(
        OAUTH_REGISTRATION_SET,
        "Let OAuth clients register themselves, or not",
        "Set whether an OAuth client this site does not know may introduce itself: register at \
         /oauth/register, or be read from its metadata document. Turning it off leaves the clients \
         already known, and every consent, as they are.",
        Effect::Write,
        ADMINISTER,
        |ctx: ToolContext, input: RegistrationSetting| async move {
            running(&ctx)?;
            oauth_client::set_registration_open(&ctx.state, input.open)
                .await
                .map_err(internal)?;
            tracing::info!(log_type = "config", user_id = %ctx.user.id, open = input.open, "OAuth client registration changed");
            Ok(input)
        },
    )
    .idempotent(true)
    .with_describe(|_ctx: ToolContext, input: RegistrationSetting| async move {
        Ok(Description {
            summary: if input.open {
                "Let OAuth clients register themselves.".to_string()
            } else {
                "Stop OAuth clients from registering themselves.".to_string()
            },
            details: serde_json::json!({ "open": input.open }),
        })
    })
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ConsentRevokeInput {
    /// The id of the consent on the caller's Connected apps page.
    id: Uuid,
}

#[derive(Debug, Serialize, JsonSchema)]
struct ConsentRevokeOutput {
    /// The consent that was taken back.
    id: Uuid,
}

fn no_consent() -> ToolError {
    ToolError::not_found("you gave no such consent")
}

fn consent_revoke() -> Tool {
    Tool::new(
        OAUTH_CONSENT_REVOKE,
        "Disconnect an app",
        "Take back a consent the caller gave an OAuth client. Its tokens stop working at once; it \
         must ask again to be let in.",
        Effect::Destructive,
        "access content",
        |ctx: ToolContext, input: ConsentRevokeInput| async move {
            running(&ctx)?;
            if !ctx.user.authenticated {
                return Err(ToolError::Unauthenticated);
            }
            oauth::take_back_consent(&ctx.state, ctx.user.id, input.id)
                .await
                .map_err(internal)?
                .then_some(ConsentRevokeOutput { id: input.id })
                .ok_or_else(no_consent)
        },
    )
    .with_describe(|ctx: ToolContext, input: ConsentRevokeInput| async move {
        running(&ctx)?;
        let consent = oauth::consents_of(ctx.state.db(), ctx.user.id)
            .await
            .map_err(internal)?
            .into_iter()
            .find(|consent| consent.id == input.id)
            .ok_or_else(no_consent)?;
        Ok(Description {
            summary: format!(
                "Disconnect \"{}\", which may act as you with {}.",
                consent.name, consent.scope
            ),
            details: serde_json::json!({ "id": consent.id }),
        })
    })
}
