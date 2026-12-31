//! Accounts, with the ids and dates the file gives.
//!
//! Checked as the admin "Add user" form and `trovato user create` check an
//! account (`routes::admin_user::new_account_problems`): a name is required,
//! an email address is not, and whichever of them is given may not belong to
//! another account, ignoring case. `display_name` is optional and never
//! unique: it names nobody, it only shows a reader a name in place of
//! `name`. A password arrives only as a hash, and
//! only as an Argon2 PHC string or a Drupal hash
//! (`models::legacy_password`), the formats `User::verify_password` accepts;
//! a Drupal hash is stored as given and replaced by an Argon2id hash on the
//! account's first sign in. Anything else is refused, never stored,
//! and never echoed. No `tap_user_register`: a migrated account gets no
//! welcome mail. Roles are granted by name, the administrator role like any
//! other (an import runs with an operator's authority); none is taken away.
//!
//! Not through `UserService` (no tap, the file's id and date, one
//! transaction), but with the same security events it writes, built by the
//! same functions: `account.created` (path `import`), `user.name_changed`,
//! `user.mail_changed`, `user.status_changed`, `password.set` or
//! `password.changed` (via `import`), `user.roles_changed` for each role
//! granted, and `account.deleted` for a `delete` record. They are queued on
//! the [`Run`] and written once the import commits, so a dry run or a run
//! rolled back records nothing.

use anyhow::{Context, Result};
use uuid::Uuid;

use super::record::UserRecord;
use super::{Outcome, Run, require_id};
use crate::models::User;
use crate::services::user::{
    AccountFields, account_change_events, account_created_event, account_deleted_event,
    password_event,
};

/// Tables and columns a stored user's id may still sit in, with what to call
/// it in the refusal. The same ones [`User::reattribute_content`] hands to the
/// anonymous author, or clears, on every other delete path: an import
/// `delete` refuses instead, on every one of them, so a migration never
/// silently reattributes a site's content to "Anonymous", nor erases who did
/// an administrative act, without being told.
const USER_REFERENCES: &[(&str, &str, &str)] = &[
    ("item", "author_id", "an item's or a comment's author"),
    ("item_revision", "author_id", "a revision's author"),
    ("file_managed", "owner_id", "a file's owner"),
    ("config_revision", "author_id", "a config revision's author"),
    ("stage_deletion", "deleted_by", "a stage deletion's actor"),
];

/// The column limit of `users.name` and `users.mail`.
const MAX_LENGTH: usize = 255;

/// Whether `hash` is one the kernel can verify a password against: an Argon2
/// PHC string, or a Drupal hash (`models::legacy_password`), which the
/// account's first sign in replaces with Argon2id.
fn is_verifiable_hash(hash: &str) -> bool {
    crate::models::legacy_password::is_legacy_hash(hash)
        || argon2::PasswordHash::new(hash).is_ok_and(|h| {
            matches!(h.algorithm.as_str(), "argon2id" | "argon2i" | "argon2d") && h.hash.is_some()
        })
}

/// A stored account, as a record would describe it.
#[derive(Debug, PartialEq, sqlx::FromRow)]
struct StoredUser {
    name: String,
    mail: String,
    display_name: String,
    status: i16,
    created: i64,
    pass: String,
}

impl StoredUser {
    /// The fields whose change is a security event. A file cannot set the
    /// administrator flag, so an import never changes it.
    fn fields(&self) -> AccountFields<'_> {
        AccountFields {
            name: &self.name,
            mail: &self.mail,
            status: self.status,
        }
    }
}

/// Refuse an account held by another tenant than the run's: a record names
/// only the run's own accounts, as every other record names only its own
/// site's rows. The refusal names the tenant that holds the id.
async fn refuse_other_tenant(run: &mut Run<'_>, id: Uuid) -> Result<()> {
    let holder: Option<(Uuid, String)> = sqlx::query_as(
        "SELECT u.tenant_id, t.machine_name FROM users u \
         JOIN tenant t ON t.id = u.tenant_id WHERE u.id = $1",
    )
    .bind(id)
    .fetch_optional(&mut *run.tx)
    .await
    .context("failed to look up the user's tenant")?;
    if let Some((tenant, name)) = holder
        && tenant != run.tenant
    {
        anyhow::bail!(
            "user {id} belongs to the site '{name}', and an import writes only its own accounts"
        );
    }
    Ok(())
}

/// Import one `user` record.
pub(crate) async fn import_user(run: &mut Run<'_>, r: UserRecord) -> Result<Outcome> {
    require_id(r.id, "id")?;
    refuse_other_tenant(run, r.id).await?;
    let name = r.name.trim().to_string();
    let mail = r.mail.trim().to_string();
    let display_name = r.display_name.trim().to_string();
    if name.is_empty() {
        anyhow::bail!("Username is required.");
    }
    if name.chars().count() > MAX_LENGTH || mail.chars().count() > MAX_LENGTH {
        anyhow::bail!("name and mail are at most {MAX_LENGTH} characters");
    }
    if let Err(msg) = crate::routes::helpers::validate_display_name(&display_name) {
        anyhow::bail!("{msg}");
    }
    let status = r.status.unwrap_or(1);
    super::require_flag(status, "status")?;
    if let Some(hash) = &r.password_hash
        && !is_verifiable_hash(hash)
    {
        // The value is not repeated: it is a credential.
        anyhow::bail!(
            "password_hash is not a format Trovato verifies (an Argon2 PHC string \
             $argon2id$..., or a Drupal hash: $2y$ bcrypt, $S$ SHA 512, $P$ or $H$ MD5, \
             or a U$ prefixed one, with a bcrypt cost of 4 to 16 and a portable hash \
             count character from 7 to 20 as a power of two); leave it out, and set a password with \
             `trovato user reset-password` after the import"
        );
    }

    let stored: Option<StoredUser> = sqlx::query_as(
        "SELECT name, mail, display_name, status, extract(epoch FROM created)::bigint AS created, \
         pass FROM users WHERE id = $1 AND tenant_id = $2 FOR UPDATE",
    )
    .bind(r.id)
    .bind(run.tenant)
    .fetch_optional(&mut *run.tx)
    .await
    .context("failed to look up the user")?;

    let taken: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM users WHERE lower(name) = lower($1) AND id <> $2 AND tenant_id = $3",
    )
    .bind(&name)
    .bind(r.id)
    .bind(run.tenant)
    .fetch_optional(&mut *run.tx)
    .await
    .context("failed to look up the name")?;
    if taken.is_some() {
        anyhow::bail!("Username '{name}' is already taken.");
    }
    // Empty (no address) is never unique, so it is never looked up: every
    // such account would otherwise collide with every other one.
    let taken: Option<Uuid> = if mail.is_empty() {
        None
    } else {
        sqlx::query_scalar(
            "SELECT id FROM users WHERE lower(mail) = lower($1) AND id <> $2 AND tenant_id = $3",
        )
        .bind(&mail)
        .bind(r.id)
        .bind(run.tenant)
        .fetch_optional(&mut *run.tx)
        .await
        .context("failed to look up the email address")?
    };
    if taken.is_some() {
        anyhow::bail!("Email '{mail}' is already in use.");
    }

    let mut roles = Vec::new();
    for role in &r.roles {
        let id: Option<Uuid> = if run.tenant == crate::models::tenant::DEFAULT_TENANT_ID {
            sqlx::query_scalar("SELECT id FROM roles WHERE machine_name = $1 AND tenant_id IS NULL")
                .bind(role)
                .fetch_optional(&mut *run.tx)
                .await
        } else {
            // A site's account holds the site's own roles.
            sqlx::query_scalar("SELECT id FROM roles WHERE machine_name = $1 AND tenant_id = $2")
                .bind(role)
                .bind(run.tenant)
                .fetch_optional(&mut *run.tx)
                .await
        }
        .context("failed to look up a role")?;
        match id {
            Some(id) => roles.push(id),
            None => anyhow::bail!("Role '{role}' not found."),
        }
    }

    // Without a hash in the file, a stored password stays: one set with
    // `reset-password` after the first run is not wiped by the next.
    let pass = match (&r.password_hash, &stored) {
        (Some(hash), _) => hash.clone(),
        (None, Some(stored)) => stored.pass.clone(),
        (None, None) => String::new(),
    };
    let wanted = StoredUser {
        name,
        mail,
        display_name,
        status,
        created: r.created,
        pass,
    };
    let missing_roles: Vec<Uuid> = {
        let held: Vec<Uuid> = sqlx::query_scalar(
            "SELECT role_id FROM user_roles WHERE user_id = $1 \
                 UNION SELECT role_id FROM user_tenant_role WHERE user_id = $1",
        )
        .bind(r.id)
        .fetch_all(&mut *run.tx)
        .await
        .context("failed to read the user's roles")?;
        roles.into_iter().filter(|r| !held.contains(r)).collect()
    };
    if stored.as_ref() == Some(&wanted) && missing_roles.is_empty() {
        return Ok(Outcome::Unchanged);
    }

    if let Some(before) = &stored {
        // Blocking the last active holder of an administrator role is refused
        // here as everywhere else. Only a status change can do it, so an
        // update that leaves the status alone neither takes the lock nor counts.
        let guard = if before.status != wanted.status {
            Some(crate::models::role::AdminGuard::begin(&mut run.tx).await?)
        } else {
            None
        };
        // `pass_changed` only moves when the hash actually changes (compared
        // to `pass` as the row held it before this statement, which is what
        // every expression in its `SET` list reads from); a re-import that
        // repeats the same hash, or changes an unrelated field, leaves it
        // alone.
        sqlx::query(
            "UPDATE users SET name = $2, mail = $3, status = $4, created = to_timestamp($5), \
             pass = $6, display_name = $7, \
             pass_changed = CASE WHEN pass = $6 THEN pass_changed \
                                  WHEN $6 = '' THEN NULL ELSE NOW() END \
             WHERE id = $1",
        )
        .bind(r.id)
        .bind(&wanted.name)
        .bind(&wanted.mail)
        .bind(wanted.status)
        .bind(wanted.created as f64)
        .bind(&wanted.pass)
        .bind(&wanted.display_name)
        .execute(&mut *run.tx)
        .await
        .context("failed to update the user")?;
        if let Some(guard) = guard {
            guard.finish(&mut run.tx, "blocking this user").await?;
        }
    } else {
        sqlx::query(
            "INSERT INTO users (id, name, pass, mail, status, created, display_name, \
             pass_changed, tenant_id) \
             VALUES ($1, $2, $3, $4, $5, to_timestamp($6), $7, \
                      CASE WHEN $3 = '' THEN NULL ELSE NOW() END, $8)",
        )
        .bind(r.id)
        .bind(&wanted.name)
        .bind(&wanted.pass)
        .bind(&wanted.mail)
        .bind(wanted.status)
        .bind(wanted.created as f64)
        .bind(&wanted.display_name)
        .bind(run.tenant)
        .execute(&mut *run.tx)
        .await
        .context("failed to insert the user")?;
        crate::content::profile_kind::create_in(&mut run.tx, &[r.id]).await?;
    }
    if run.tenant != crate::models::tenant::DEFAULT_TENANT_ID {
        // An account of a site is a member of it.
        sqlx::query(
            "INSERT INTO user_tenant (user_id, tenant_id) VALUES ($1, $2) ON CONFLICT DO NOTHING",
        )
        .bind(r.id)
        .bind(run.tenant)
        .execute(&mut *run.tx)
        .await
        .context("failed to make the user a member")?;
    }
    // The security events every other path writes for the same changes,
    // built by the same functions, and queued for after the commit.
    match &stored {
        Some(stored) => {
            run.security_events.extend(account_change_events(
                r.id,
                None,
                &stored.fields(),
                &wanted.fields(),
            ));
            if stored.pass != wanted.pass {
                run.security_events.push(password_event(
                    r.id,
                    None,
                    !stored.pass.is_empty(),
                    "import",
                ));
            }
        }
        None => run.security_events.push(account_created_event(
            r.id,
            None,
            "import",
            wanted.status == 1,
        )),
    }
    for role in missing_roles {
        let granted = if run.tenant == crate::models::tenant::DEFAULT_TENANT_ID {
            sqlx::query(
                "INSERT INTO user_roles (user_id, role_id) SELECT $1, $2 \
                 WHERE $3::uuid IS NOT NULL ON CONFLICT DO NOTHING",
            )
        } else {
            // A site account holds its site's roles by its membership.
            sqlx::query(
                "INSERT INTO user_tenant_role (user_id, tenant_id, role_id) \
                 VALUES ($1, $3, $2) ON CONFLICT DO NOTHING",
            )
        }
        .bind(r.id)
        .bind(role)
        .bind(run.tenant)
        .execute(&mut *run.tx)
        .await
        .context("failed to grant a role")?;
        // Audited only when the insert added the row: `ON CONFLICT DO NOTHING`
        // adds none when the grant already exists (another writer made it
        // since the lookup above), and no event may claim a grant this import
        // did not make.
        if granted.rows_affected() > 0 {
            run.role_grants.push((r.id, role));
        }
    }
    Ok(if stored.is_some() {
        Outcome::Updated
    } else {
        Outcome::Created
    })
}

/// Import one `delete` record naming a user: remove the account, unless
/// something stored still points at it (an item, a revision, a comment, a
/// file it owns, or one of the two administrative provenance columns
/// `User::delete_in` otherwise clears silently) or it is the site's one
/// remaining active administrator, in which case the import fails naming the
/// record, and nothing is written (`docs/design/import.md`, "Delete"). Every
/// other deletion path (`UserService::delete`, the admin delete button) hands
/// referencing rows to the anonymous author instead of refusing; import does
/// not, so a migration never reattributes content, or erases who did an
/// administrative act, without the operator choosing to. The account's
/// sessions are queued for revocation and its `account.deleted` event for
/// writing, both after the import commits, the same as every other
/// non-transactional consequence of a commit here (`Run::file_bytes_to_remove`,
/// the cache clear). An id that is not a stored user is unchanged, so a rerun
/// is idempotent.
pub(crate) async fn delete_user(run: &mut Run<'_>, id: Uuid) -> Result<Outcome> {
    require_id(id, "id")?;
    refuse_other_tenant(run, id).await?;
    // The menus of the links that go with it before the account, as every writer of
    // both takes them.
    crate::services::user_erasure::hold_menus(&mut run.tx, id).await?;
    let stored: Option<i16> =
        sqlx::query_scalar("SELECT status FROM users WHERE id = $1 AND tenant_id = $2 FOR UPDATE")
            .bind(id)
            .bind(run.tenant)
            .fetch_optional(&mut *run.tx)
            .await
            .context("failed to look up the user")?;
    if stored.is_none() {
        return Ok(Outcome::Unchanged);
    }
    // Its own profile is no reference to it: it goes with the account.
    crate::content::profile_kind::delete_of(&mut run.tx, id).await?;
    // The last active holder of an administrator role is refused by
    // `User::delete_in` itself, with its reason, as it is on every path.
    for (table, column, what) in USER_REFERENCES {
        let sql = format!("SELECT 1 FROM {table} WHERE {column} = $1 LIMIT 1");
        let referenced: Option<i32> = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(id)
            .fetch_optional(&mut *run.tx)
            .await
            .with_context(|| format!("failed to check {table}.{column}"))?;
        if referenced.is_some() {
            anyhow::bail!("user {id} is still {what} and cannot be deleted by import");
        }
    }
    User::delete_in(&mut run.tx, id).await?;
    run.security_events.push(account_deleted_event(id));
    run.users_to_revoke_sessions.push(id);
    Ok(Outcome::Deleted)
}
