//! Who the command line acts as.
//!
//! A `trovato` command runs as a named account, never as a special id. With
//! `--as <user>` it is that user, holding exactly what their roles grant (an
//! administrator keeps the administrator's access, as in the browser). Without
//! it, it is the `system` service account and holds only the `system` role's
//! grants, so a command that needs more says so with `--as`.
//!
//! Which commands ask: those that write or delete content through the item
//! service (`item delete`, `item revision-delete`) decide with the account's
//! access on the item's own site, and `stage` refuses a `--as` account without
//! `publish stages`. The commands that administer the install itself (`user`,
//! `site`, `plugin`, `migrate`, `import`, `config`) act with the database
//! access whoever runs them already has.

use std::sync::OnceLock;

use anyhow::{Context, Result};

use crate::models::User;
use crate::state::AppState;
use crate::tap::UserContext;

static ACTING_AS: OnceLock<String> = OnceLock::new();

/// Record the account named by `--as`. Called once at startup; a later call
/// is ignored.
pub fn set_acting_as(name: String) {
    let _ = ACTING_AS.set(name);
}

/// Whether `--as` named an account (not yet resolved: the name may name no
/// account).
pub fn is_acting_as_named() -> bool {
    ACTING_AS.get().is_some()
}

/// Who a command acts as, resolved once: the account a `--as` name named, or
/// the `system` service account of whichever site the command acts on.
#[derive(Debug, Clone)]
pub enum Operator {
    /// No `--as`: the `system` account of the site in scope when the context
    /// is built ([`Operator::context`]).
    System,
    /// The account `--as` named, found on the tenant in scope when it was
    /// resolved and kept as that account wherever the command then acts.
    Person(Box<User>),
}

impl Operator {
    /// The principal in the current tenant scope: the person's access there,
    /// or the `system` account of that tenant holding its own role's grants.
    /// Built inside an item's own site scope, a network `system` account's
    /// grants never reach the site (the site's own `system` account acts).
    ///
    /// # Errors
    ///
    /// Fails when the person's permissions cannot be loaded.
    pub async fn context(&self, state: &AppState) -> Result<UserContext> {
        match self {
            // Fails closed: when the account cannot be loaded (a scope naming
            // no tenant, say) the command holds no permission, and anything it
            // writes is refused loudly.
            Operator::System => {
                Ok(crate::services::system_account::context_or_unloaded(state.db()).await)
            }
            Operator::Person(user) => state
                .permissions()
                .user_context(user)
                .await
                .context("failed to load the --as account's permissions"),
        }
    }

    /// Whether `--as` named a person.
    pub fn is_person(&self) -> bool {
        matches!(self, Operator::Person(_))
    }
}

/// The operator a command runs as: the `--as` account, else `system`.
///
/// # Errors
///
/// Fails when `--as` names no account, or one that is blocked or a service
/// account, or the account cannot be loaded.
pub async fn resolve(state: &AppState) -> Result<Operator> {
    resolve_for(state, ACTING_AS.get().map(String::as_str)).await
}

/// [`resolve`] for an explicit `--as` value, `None` meaning `system`.
///
/// # Errors
///
/// As [`resolve`].
pub async fn resolve_for(state: &AppState, acting_as: Option<&str>) -> Result<Operator> {
    let Some(name) = acting_as else {
        return Ok(Operator::System);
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
    Ok(Operator::Person(Box::new(user)))
}

/// The principal a command runs as, in the current scope: [`resolve`], then
/// [`Operator::context`].
///
/// # Errors
///
/// As [`resolve`] and [`Operator::context`].
pub async fn context(state: &AppState) -> Result<UserContext> {
    resolve(state).await?.context(state).await
}

/// [`context`] for an explicit `--as` value, `None` meaning `system`.
///
/// # Errors
///
/// As [`context`].
pub async fn context_for(state: &AppState, acting_as: Option<&str>) -> Result<UserContext> {
    resolve_for(state, acting_as).await?.context(state).await
}
