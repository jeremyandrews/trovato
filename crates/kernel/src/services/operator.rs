//! Who the command line acts as.
//!
//! A `trovato` command runs as a named account, never as a special id. With
//! `--as <user>` it is that user, holding exactly what their roles grant (an
//! administrator keeps the administrator's access, as in the browser). Without
//! it, it is the `system` service account and holds only the `system` role's
//! grants, so a command that needs more says so with `--as`.

use std::sync::OnceLock;

use anyhow::{Context, Result};

use crate::state::AppState;
use crate::tap::UserContext;

static ACTING_AS: OnceLock<String> = OnceLock::new();

/// Record the account named by `--as`. Called once at startup; a later call
/// is ignored.
pub fn set_acting_as(name: String) {
    let _ = ACTING_AS.set(name);
}

/// The principal a command runs as: the `--as` account, else `system`.
///
/// # Errors
///
/// Fails when `--as` names no account, or one that is blocked or a service
/// account, or the account cannot be loaded.
pub async fn context(state: &AppState) -> Result<UserContext> {
    context_for(state, ACTING_AS.get().map(String::as_str)).await
}

/// [`context`] for an explicit `--as` value, `None` meaning `system`.
///
/// # Errors
///
/// As [`context`].
pub async fn context_for(state: &AppState, acting_as: Option<&str>) -> Result<UserContext> {
    let Some(name) = acting_as else {
        // Fails closed: when the account cannot be loaded (a scope naming no
        // tenant, say) the command holds no permission, and anything it writes
        // is refused loudly.
        return Ok(crate::services::system_account::context_or_unloaded(state.db()).await);
    };
    let user = state
        .users()
        .find_by_name(name)
        .await
        .context("failed to look up the --as account")?
        .with_context(|| format!("--as: no account named {name:?}"))?;
    anyhow::ensure!(
        user.is_active() && !user.is_service(),
        "--as: {name:?} is blocked or a service account and cannot be acted as"
    );
    state
        .permissions()
        .user_context(&user)
        .await
        .context("failed to load the --as account's permissions")
}
