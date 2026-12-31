//! Account management as tools (BG138).
//!
//! * `user_unlock`: an administrator lifts an account's sign in lock.
//! * `user_password_reset_send`: a site's owner mails an account of the site
//!   the link that sets a new password.
//! * `user_second_factor_reset`: an administrator takes another account's
//!   second factor off. Only the button on the account's page runs it.
//!
//! Both follow the People screens ([`crate::services::people`]): on a site's
//! own host they take `administer site members` and reach that site's
//! accounts only, elsewhere `administer users`, and a caller who is not an
//! administrator acts only on an account whose permissions they all hold. An
//! account of another site is not found, exactly as one that does not exist.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::builtin::internal;
use super::definition::{Description, Effect, Tool, ToolContext};
use super::error::ToolError;
use super::principal::{Channel, Credential};
use super::registry::{Registry, RegistryError};
use crate::audit::{SecurityEvent, SecurityEventKind};
use crate::models::User;
use crate::services::people::{ADMINISTER_SITE_MEMBERS, ADMINISTER_USERS, Authority, site};
use crate::services::second_factor::{self, ResetBy};

/// The name of the unlock.
pub const USER_UNLOCK: &str = "user_unlock";
/// The name of the password reset mail.
pub const USER_PASSWORD_RESET_SEND: &str = "user_password_reset_send";

/// The name of the second factor reset.
pub const USER_SECOND_FACTOR_RESET: &str = "user_second_factor_reset";

/// Register the account tools.
pub(super) fn register(registry: &mut Registry) -> Result<(), RegistryError> {
    registry.register(unlock())?;
    registry.register(password_reset_send())?;
    registry.register(second_factor_reset())?;
    Ok(())
}

#[derive(Debug, Deserialize, JsonSchema)]
struct AccountInput {
    /// The id of the account.
    id: Uuid,
}

fn no_account() -> ToolError {
    ToolError::not_found("no such account")
}

/// The account `id` the caller may act on. A service account is nobody's to
/// act on, so it is not found either.
async fn account(ctx: &ToolContext, id: Uuid) -> Result<User, ToolError> {
    let target = ctx
        .state
        .users()
        .find_by_id(id)
        .await
        .map_err(internal)?
        .filter(|user| !user.is_service())
        .ok_or_else(no_account)?;
    if !Authority::of_context(&ctx.user)
        .may_act_on(&ctx.state, &target)
        .await
    {
        return Err(ToolError::forbidden("every permission the account holds"));
    }
    Ok(target)
}

#[derive(Debug, Serialize, JsonSchema)]
struct UnlockOutput {
    /// The account.
    id: Uuid,
    /// Whether sign in was locked; `false` when there was nothing to clear.
    was_locked: bool,
}

fn unlock() -> Tool {
    Tool::new(
        USER_UNLOCK,
        "Unlock an account's sign in",
        "Clear the lock that too many wrong passwords or codes put on an account, for every \
         address and for both the username and the email address, so the right password works \
         again at once. Wrong codes stay counted when the account is the caller's own. Says \
         whether there was a lock. The password is not changed.",
        Effect::Write,
        ADMINISTER_USERS,
        |ctx: ToolContext, input: AccountInput| async move {
            let target = account(&ctx, input.id).await?;
            let lockout = ctx.state.lockout();
            // Nobody gives themselves more guesses at their own second factor:
            // a token of theirs may be all the caller holds.
            let was_locked = if target.id == ctx.user.id {
                lockout.clear_passwords(&target).await
            } else {
                lockout.clear_account(&target).await
            }
            .map_err(internal)?;
            if was_locked {
                // Best effort, as an event with no stored change behind it is
                // written: the lock was in Redis and is gone.
                let audit = ctx.state.audit_trail();
                audit
                    .security(
                        SecurityEvent::new(SecurityEventKind::UserUnlocked)
                            .user(target.id)
                            .maybe_actor(Some(ctx.user.id).filter(|actor| *actor != target.id))
                            .detail("via", "admin"),
                    )
                    .await;
                audit
                    .record(
                        "unlock",
                        "user",
                        target.id,
                        Some(ctx.user.id),
                        serde_json::json!({ "via": "admin" }),
                    )
                    .await;
            }
            Ok(UnlockOutput {
                id: target.id,
                was_locked,
            })
        },
    )
    .on_a_site(ADMINISTER_SITE_MEMBERS)
    .idempotent(true)
    .with_describe(|ctx: ToolContext, input: AccountInput| async move {
        let target = account(&ctx, input.id).await?;
        Ok(Description {
            summary: format!("Clear the sign in lock of the account \"{}\".", target.name),
            details: serde_json::json!({ "id": target.id }),
        })
    })
}

#[derive(Debug, Deserialize, JsonSchema)]
struct SecondFactorResetInput {
    /// The id of the account.
    id: Uuid,
    /// Remove the account's passkeys too.
    #[serde(default)]
    remove_passkeys: bool,
}

#[derive(Debug, Serialize, JsonSchema)]
struct SecondFactorResetOutput {
    /// The account.
    id: Uuid,
    /// Whether the account had a second factor.
    had_factor: bool,
    /// How many passkeys were removed.
    passkeys_removed: usize,
}

/// The account whose second factor the caller may take off.
///
/// Only a person at a browser, from the account's page: never a token, an MCP
/// client or an assistant, and not as a proposal either. Any of those could
/// otherwise take off the protection that is there for a stolen credential.
/// And never one's own: `/user/two-factor` asks for a code, which an open
/// session does not prove.
async fn factor_account(ctx: &ToolContext, id: Uuid) -> Result<User, ToolError> {
    if ctx.principal.credential != Credential::Session
        || ctx.channel != Channel::Form
        || ctx.proposal_id.is_some()
    {
        return Err(ToolError::forbidden(
            "a person at the account's page in a browser",
        ));
    }
    let target = account(ctx, id).await?;
    if target.id == ctx.user.id {
        return Err(ToolError::conflict(
            "Turn off your own second factor on your two-factor authentication page.",
            None,
        ));
    }
    Ok(target)
}

fn second_factor_reset() -> Tool {
    Tool::new(
        USER_SECOND_FACTOR_RESET,
        "Reset an account's second factor",
        "Delete an account's authenticator app factor and its recovery codes, and its passkeys \
         when asked, and end its sessions. For a person who lost their phone. Runs only from \
         the account's page in a browser, never for a token or an assistant, and never on the \
         caller's own account.",
        Effect::Destructive,
        ADMINISTER_USERS,
        |ctx: ToolContext, input: SecondFactorResetInput| async move {
            let target = factor_account(&ctx, input.id).await?;
            let by = ResetBy::Admin(ctx.user.id);
            let reset = second_factor::reset(
                ctx.state.db(),
                ctx.state.security_audit(),
                target.id,
                input.remove_passkeys,
                by,
            )
            .await
            .map_err(internal)?;
            if reset.changed() {
                crate::services::session_registry::end_user_sessions(
                    &ctx.state,
                    target.id,
                    None,
                    by.actor(),
                    "second_factor_reset",
                )
                .await;
                second_factor::record_reset(
                    ctx.state.audit_trail(),
                    target.tenant_id,
                    target.id,
                    reset,
                    by,
                )
                .await;
            }
            Ok(SecondFactorResetOutput {
                id: target.id,
                had_factor: reset.factor,
                passkeys_removed: reset.passkeys,
            })
        },
    )
    .on_a_site(ADMINISTER_SITE_MEMBERS)
    .idempotent(true)
    .with_describe(
        |ctx: ToolContext, input: SecondFactorResetInput| async move {
            let target = factor_account(&ctx, input.id).await?;
            Ok(Description {
                summary: format!(
                    "Reset the second factor of the account \"{}\".",
                    target.name
                ),
                details: serde_json::json!({
                    "id": target.id,
                    "remove_passkeys": input.remove_passkeys,
                }),
            })
        },
    )
}

#[derive(Debug, Serialize, JsonSchema)]
struct ResetSendOutput {
    /// The account.
    id: Uuid,
    /// Whether this queued a mail; `false` when one was queued moments ago.
    queued: bool,
}

/// The checks a send makes before it changes anything: a site's own host, an
/// account the caller may act on with an address to mail, and a site that can
/// send mail.
async fn mailable(ctx: &ToolContext, id: Uuid) -> Result<User, ToolError> {
    if site().is_none() {
        return Err(no_account());
    }
    let target = account(ctx, id).await?;
    if target.mail_address().is_none() {
        return Err(ToolError::invalid(
            "/id",
            "This account has no email address.",
        ));
    }
    if ctx.state.account_mail_unavailable() {
        return Err(ToolError::conflict(
            "This site cannot send email right now.",
            None,
        ));
    }
    Ok(target)
}

fn password_reset_send() -> Tool {
    Tool::new(
        USER_PASSWORD_RESET_SEND,
        "Send an account a password reset",
        "Mail an account of this site the link that lets its holder choose a new password, as \
         the \"Forgot your password?\" page does. On a site's own host only. At most three an \
         hour for one address, counted with that page's.",
        Effect::Write,
        ADMINISTER_SITE_MEMBERS,
        |ctx: ToolContext, input: AccountInput| async move {
            let target = mailable(&ctx, input.id).await?;
            // The count the "Forgot your password?" page keeps: this site's,
            // for this address.
            let key =
                crate::routes::password_reset::reset_mail_key(target.tenant_id, &target.mail);
            if let Err(retry_after_secs) = ctx
                .state
                .rate_limiter()
                .check("reset_mail", &key)
                .await
            {
                return Err(ToolError::RateLimited { retry_after_secs });
            }
            let queued = crate::routes::password_reset::mail_reset_link(&ctx.state, &target)
                .await
                .map_err(internal)?;
            tracing::info!(user_id = %target.id, actor = %ctx.user.id, queued, "password reset sent by an administrator");
            Ok(ResetSendOutput {
                id: target.id,
                queued,
            })
        },
    )
    .with_describe(|ctx: ToolContext, input: AccountInput| async move {
        let target = mailable(&ctx, input.id).await?;
        Ok(Description {
            summary: format!("Mail the account \"{}\" a password reset link.", target.name),
            details: serde_json::json!({ "id": target.id }),
        })
    })
}
