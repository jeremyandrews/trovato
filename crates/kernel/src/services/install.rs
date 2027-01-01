//! What first-time setup does, shared by the web installer
//! (`routes::install`) and the `trovato install` command (`main.rs`): create
//! the first administrator, record the site's name and mail, and mark the
//! site installed.
//!
//! The web installer still asks for these in its own two steps, each with its
//! own page and its own error message; this module is the one place that
//! does the work once a step's form has passed its own checks, so the two
//! callers cannot drift apart on what "installed" means.

use anyhow::Result;

use crate::models::{CreateUser, SiteConfig, User};
use crate::routes::helpers::{is_valid_email, validate_password, validate_username};
use crate::state::AppState;
use crate::tap::UserContext;

/// What the installer and `trovato install` say about an address given but
/// malformed.
pub const INVALID_EMAIL: &str = "Enter a valid email address, or leave it empty.";

/// Why [`create_admin`] refused to create the account.
pub enum CreateAdminError {
    /// The username fails [`validate_username`]; the text names what is wrong.
    Username(&'static str),
    /// The email is given but fails [`is_valid_email`]. An empty email is
    /// not an error: the administrator then has no address (B413).
    Email(&'static str),
    /// The password fails [`validate_password`]; the text names what is wrong.
    Password(String),
    /// Another account already holds this username.
    UsernameTaken,
    /// Another account already holds this email.
    EmailTaken,
    /// An administrator already exists, or another submission is creating
    /// one right now: the admin step is done, and the caller goes on to the
    /// site step.
    AdminExists,
    /// The insert itself failed.
    Failed(anyhow::Error),
}

/// How many users hold a role with the every permission setting (excluding the
/// anonymous account), active or not.
///
/// Zero means the installer's admin step has not run yet; the web installer
/// and `trovato install` both use this to decide whether to create one.
pub async fn admin_count(pool: &sqlx::PgPool) -> Result<i64> {
    let count = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(DISTINCT u.id) FROM users u \
         JOIN user_roles ur ON ur.user_id = u.id \
         JOIN roles r ON r.id = ur.role_id \
         WHERE r.is_admin AND r.tenant_id IS NULL \
           AND u.id != '00000000-0000-0000-0000-000000000000'",
    )
    .fetch_one(pool)
    .await?;
    Ok(count)
}

/// Create the first administrator: the work `install_admin_submit` does once
/// its form has passed its own checks (the token, matching passwords), shared
/// with the CLI, which has no confirmation field to check.
///
/// Two callers at once (two browser submissions, or a browser and a container
/// start running `trovato install`) would both count no administrator and both
/// create one, since hashing the password leaves a wide gap between the count
/// and the insert. Only the caller holding a transaction advisory lock may
/// count and create; one that finds it taken gets
/// [`CreateAdminError::AdminExists`], as it would once the other's account
/// exists. The lock is tried rather than waited for, so no caller holds a
/// connection while it waits for one the holder needs to write the account.
/// Dropping the transaction on any early return releases it.
///
/// `path` names where the account came from (`installer` or `cli`), passed
/// straight through to [`crate::services::user::UserService::create`] for its
/// security event.
pub async fn create_admin(
    state: &AppState,
    username: &str,
    email: &str,
    password: String,
    path: &str,
) -> Result<User, CreateAdminError> {
    let username = username.trim();
    let email = email.trim();

    validate_username(username).map_err(CreateAdminError::Username)?;
    // No address is allowed, as for any other account (B309): the account
    // then gets no mail and cannot reset its password by email.
    if !email.is_empty() && !is_valid_email(email) {
        return Err(CreateAdminError::Email(INVALID_EMAIL));
    }
    validate_password(state, &password)
        .await
        .map_err(CreateAdminError::Password)?;

    let mut lock = state
        .db()
        .begin()
        .await
        .map_err(|e| CreateAdminError::Failed(e.into()))?;
    let locked = sqlx::query_scalar::<_, bool>("SELECT pg_try_advisory_xact_lock(hashtext($1))")
        .bind("trovato_install_admin")
        .fetch_one(&mut *lock)
        .await
        .map_err(|e| CreateAdminError::Failed(e.into()))?;
    if !locked {
        return Err(CreateAdminError::AdminExists);
    }
    if admin_count(state.db())
        .await
        .map_err(CreateAdminError::Failed)?
        > 0
    {
        return Err(CreateAdminError::AdminExists);
    }

    if let Ok(Some(_)) = state.users().find_by_name(username).await {
        return Err(CreateAdminError::UsernameTaken);
    }
    if !email.is_empty()
        && let Ok(Some(_)) = state.users().find_by_mail(email).await
    {
        return Err(CreateAdminError::EmailTaken);
    }

    let input = CreateUser {
        name: username.to_string(),
        password,
        mail: email.to_string(),
        display_name: String::new(),
    };

    // Anonymous context: no user exists yet to act as.
    let anon = UserContext::anonymous();
    let created = create_administrator(state, input, &anon, path).await;
    // The account is written (or not): the next caller may count.
    if let Err(e) = lock.commit().await {
        tracing::warn!(error = %e, "failed to release the installer's admin lock");
    }
    created.map_err(CreateAdminError::Failed)
}

/// Create the account and give it the `administrator` role, in one
/// transaction: the role is reused when it exists (the migration creates it)
/// and created with the every permission setting when it does not. No
/// account is an administrator but by holding it.
async fn create_administrator(
    state: &AppState,
    input: CreateUser,
    acting: &UserContext,
    path: &str,
) -> Result<User> {
    let pass = crate::models::user::stored_password(&input.password)?;
    let mut tx = state.db().begin().await?;
    let user = state
        .users()
        .create_in(&mut tx, input, &pass, 1, acting, path)
        .await?;
    let role = administrator_role_in(&mut tx).await?;
    let change = state.roles().assign_in(&mut tx, user.id, role).await?;
    tx.commit().await?;
    state.users().created_with_status(&user, 1, acting).await;
    state
        .roles()
        .membership_committed(user.id, change.as_ref())
        .await;
    Ok(user)
}

/// The role the installer's account holds, found by its machine name: `administrator` when it is
/// already a role with the every permission setting or has no members (the
/// migration creates it), else a role of a free name, so installing never
/// promotes the existing members of an ordinary role of that name. A role it
/// makes, or gives the every permission setting, requires a second factor as
/// such a role does by default (B676); one that already has the setting is
/// left as it is.
///
/// # Errors
///
/// Fails when a statement fails.
pub async fn administrator_role_in(tx: &mut sqlx::PgConnection) -> Result<uuid::Uuid> {
    use crate::models::role::ADMINISTRATOR_ROLE_NAME as NAME;
    let existing = sqlx::query_as::<_, (uuid::Uuid, bool, bool)>(
        "SELECT r.id, r.is_admin, EXISTS (SELECT 1 FROM user_roles ur WHERE ur.role_id = r.id) \
         FROM roles r WHERE r.machine_name = $1 AND r.tenant_id IS NULL",
    )
    .bind(NAME)
    .fetch_optional(&mut *tx)
    .await?;
    let name = match existing {
        Some((id, true, _)) => return Ok(id),
        Some((id, false, false)) => {
            sqlx::query("UPDATE roles SET is_admin = true WHERE id = $1")
                .bind(id)
                .execute(&mut *tx)
                .await?;
            crate::models::Role::require_factor_by_default(&mut *tx, id).await?;
            return Ok(id);
        }
        Some(_) => "site administrator",
        None => NAME,
    };
    let mut candidate = name.to_string();
    let mut n = 1;
    while sqlx::query_scalar::<_, bool>("SELECT EXISTS (SELECT 1 FROM roles WHERE name = $1)")
        .bind(&candidate)
        .fetch_one(&mut *tx)
        .await?
    {
        n += 1;
        candidate = format!("{name} {n}");
    }
    Ok(sqlx::query_scalar::<_, uuid::Uuid>(
        "INSERT INTO roles (id, name, is_admin, requires_second_factor, second_factor_by_default) \
         VALUES ($1, $2, true, $3, $3) RETURNING id",
    )
    .bind(uuid::Uuid::now_v7())
    .bind(&candidate)
    .bind(crate::models::role::requires_factor_by_default(
        &candidate, true, false,
    ))
    .fetch_one(&mut *tx)
    .await?)
}

/// Why [`finish_site_setup`] could not complete the site step.
pub enum FinishSiteSetupError {
    /// The site name is empty.
    SiteNameRequired,
    /// Saving the site name failed.
    SiteNameSaveFailed(anyhow::Error),
    /// Marking the site installed failed.
    MarkInstalledFailed(anyhow::Error),
}

/// Give the Basic page type's body the rich text editor. A migration creates
/// the type, and one that said this would change every site already running;
/// this runs once, on a site being installed.
async fn edit_page_body_as_rich_text(pool: &sqlx::PgPool) -> anyhow::Result<()> {
    sqlx::query(
        "UPDATE item_type SET settings = jsonb_set(settings, '{fields}', ( \
           SELECT jsonb_agg(CASE \
             WHEN f.field ->> 'field_name' = 'body' \
               AND NOT COALESCE(f.field -> 'settings', '{}'::jsonb) ? 'editor' \
             THEN jsonb_set(f.field, '{settings}', \
                    COALESCE(f.field -> 'settings', '{}'::jsonb) || '{\"editor\": \"rich_text\"}'::jsonb) \
             ELSE f.field END ORDER BY f.ord) \
           FROM jsonb_array_elements(settings -> 'fields') WITH ORDINALITY AS f(field, ord))) \
         WHERE type = 'page' AND jsonb_array_length(settings -> 'fields') > 0",
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Record the site's name, slogan and mail, and mark it installed: the work
/// `install_site_submit` does once its form has a name, now shared with the
/// CLI.
///
/// The slogan and mail are best-effort, as the web form already treats them:
/// a site is still installed even if one of them fails to save, with the
/// failure logged rather than refused.
pub async fn finish_site_setup(
    pool: &sqlx::PgPool,
    site_name: &str,
    site_slogan: Option<&str>,
    site_mail: Option<&str>,
) -> Result<(), FinishSiteSetupError> {
    let site_name = site_name.trim();
    if site_name.is_empty() {
        return Err(FinishSiteSetupError::SiteNameRequired);
    }

    SiteConfig::set_site_name(pool, site_name)
        .await
        .map_err(FinishSiteSetupError::SiteNameSaveFailed)?;

    if let Some(slogan) = site_slogan
        && let Err(e) = SiteConfig::set_site_slogan(pool, slogan.trim()).await
    {
        tracing::error!(error = %e, "failed to set site slogan");
    }

    if let Some(mail) = site_mail
        && let Err(e) = SiteConfig::set_site_mail(pool, mail.trim()).await
    {
        tracing::error!(error = %e, "failed to set site mail");
    }

    if let Err(e) = edit_page_body_as_rich_text(pool).await {
        tracing::error!(error = %e, "failed to set the page body's editor");
    }

    SiteConfig::mark_installed(pool)
        .await
        .map_err(FinishSiteSetupError::MarkInstalledFailed)
}
