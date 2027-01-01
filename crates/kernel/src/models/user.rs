//! User model and CRUD operations.

use anyhow::{Context, Result};
use argon2::password_hash::SaltString;
use argon2::password_hash::rand_core::OsRng;
use argon2::{Algorithm, Argon2, Params, PasswordHash, PasswordHasher, PasswordVerifier, Version};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{AssertSqlSafe, PgPool};
use uuid::Uuid;

use super::legacy_password;

/// The name of the `system` service account, the principal of background work.
pub const SYSTEM_ACCOUNT_NAME: &str = "system";

/// The name of the `deleted user` service account, which keeps the content of
/// an account that was deleted.
pub const DELETED_ACCOUNT_NAME: &str = "deleted user";

/// What a service account is for, as `users.service_kind` stores it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceKind {
    /// The `system` account: cron, the queue worker and plugin background calls
    /// act as it, holding the `system` role's grants.
    System,
    /// The `deleted user` account: owns the content kept from deleted accounts.
    Deleted,
}

impl ServiceKind {
    /// The stored value.
    pub fn as_str(self) -> &'static str {
        match self {
            ServiceKind::System => "system",
            ServiceKind::Deleted => "deleted",
        }
    }
}

/// Display name for authored content with no resolvable account: an id that
/// matches no row at all (the `deleted user` account resolves to its own `name`
/// without reaching this constant). The one spelling every author-name call site
/// uses, so a theme never has to guess between this and a template's own
/// `default()` fallback.
pub const ANONYMOUS_DISPLAY_NAME: &str = "anonymous";

/// User record.
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct User {
    pub id: Uuid,
    pub name: String,
    #[serde(skip_serializing)]
    pub pass: String,
    pub mail: String,
    /// The name shown to readers in place of `name`, when set. Never the
    /// account's identifier: sign in, admin lists and `/user/<name>` style
    /// paths always use `name`. See [`User::shown_name`].
    #[serde(default)]
    pub display_name: String,
    pub created: DateTime<Utc>,
    pub access: Option<DateTime<Utc>>,
    pub login: Option<DateTime<Utc>>,
    pub status: i16,
    pub timezone: Option<String>,
    pub language: Option<String>,
    pub data: serde_json::Value,

    /// `Some("system")` or `Some("deleted")` for a service account: one that no
    /// one signs in as and that holds background work or kept content. `None`
    /// for a person.
    #[serde(default)]
    pub service_kind: Option<String>,

    /// The tenant the account belongs to: a site, or the default tenant (the
    /// network itself). An account signs in on its own tenant's host only.
    #[serde(default = "default_tenant_id")]
    pub tenant_id: Uuid,

    /// The grant of the API token this request came in by, set by
    /// `routes::helpers::session_user` and never stored: `None` for a person at a
    /// browser. [`crate::routes::helpers::user_context_for`] applies it.
    #[sqlx(skip)]
    #[serde(skip)]
    pub credential_grant: Option<crate::auth_scope::TokenGrant>,

    /// Whether the user has given consent (GDPR).
    #[serde(default)]
    pub consent_given: Option<bool>,

    /// When consent was recorded.
    #[serde(default)]
    pub consent_date: Option<DateTime<Utc>>,

    /// Privacy policy version consented to.
    #[serde(default)]
    pub consent_version: Option<String>,

    /// User-requested data retention period in days.
    #[serde(default)]
    pub data_retention_days: Option<i32>,

    /// When the current password was set. `None` for a row from before this
    /// column existed (no backfill) and for an account with no password.
    /// [`crate::models::PasswordPolicy::expired`] reads it.
    #[serde(default, skip_serializing)]
    pub pass_changed: Option<DateTime<Utc>>,
}

/// The tenant an account belongs to when nothing else says: the network's.
fn default_tenant_id() -> Uuid {
    crate::models::tenant::DEFAULT_TENANT_ID
}

/// Input for creating a new user.
#[derive(Debug, Deserialize)]
pub struct CreateUser {
    pub name: String,
    /// The plain password, hashed on insert. Empty for an account with no
    /// password, which cannot sign in with one until a password is set.
    pub password: String,
    pub mail: String,
    /// The name to show readers in place of `name`. Empty for "not set".
    #[serde(default)]
    pub display_name: String,
}

/// Input for updating a user.
#[derive(Debug, Default, Clone, Deserialize)]
pub struct UpdateUser {
    pub name: Option<String>,
    pub mail: Option<String>,
    pub status: Option<i16>,
    pub timezone: Option<String>,
    pub language: Option<String>,
    pub data: Option<serde_json::Value>,
    pub display_name: Option<String>,
    /// The member's default retention for what they post, in days: the outer
    /// `None` leaves it, `Some(None)` clears it (keep), `Some(Some(n))` sets it.
    pub data_retention_days: Option<Option<i32>>,
}

/// An account's fields a change to which is a security event, as they were
/// before an update ([`User::update_returning_before`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountBefore {
    /// The username.
    pub name: String,
    /// The e-mail address.
    pub mail: String,
    /// `1` active, `0` blocked.
    pub status: i16,
}

impl AccountBefore {
    /// `user`'s fields as they are now.
    pub fn of(user: &User) -> Self {
        Self {
            name: user.name.clone(),
            mail: user.mail.clone(),
            status: user.status,
        }
    }
}

impl User {
    /// Whether this account may be seen from the current request: it belongs to
    /// the request's tenant. Always true outside a `host` mode request. A session naming an
    /// account for which this is false is signed out on that host.
    pub fn in_scope(&self) -> bool {
        crate::tenant_scope::admits(self.tenant_id)
    }

    /// Whether this is a service account: `system` or `deleted user`.
    pub fn is_service(&self) -> bool {
        self.service_kind.is_some()
    }

    /// Check if this user is active: unblocked, and a person. A service account
    /// (`system`, `deleted user`) is never active, so no sign in path accepts it
    /// even if an administrator unblocks it and sets a password.
    pub fn is_active(&self) -> bool {
        self.status == 1 && self.service_kind.is_none()
    }

    /// The id of `tenant`'s service account of `kind`, creating the pair of
    /// service accounts through `seed_principals` when the tenant has none yet
    /// (a database from before the migration ran for it).
    ///
    /// # Errors
    ///
    /// Fails when the database cannot be read or the account cannot be made.
    pub async fn service_account_id(
        conn: &mut sqlx::PgConnection,
        tenant: Uuid,
        kind: ServiceKind,
    ) -> Result<Uuid> {
        let find = "SELECT id FROM users WHERE tenant_id = $1 AND service_kind = $2";
        if let Some(id) = sqlx::query_scalar::<_, Uuid>(find)
            .bind(tenant)
            .bind(kind.as_str())
            .fetch_optional(&mut *conn)
            .await
            .context("failed to read the service account")?
        {
            return Ok(id);
        }
        sqlx::query("SELECT seed_principals($1)")
            .bind(tenant)
            .execute(&mut *conn)
            .await
            .context("failed to create the service accounts")?;
        sqlx::query_scalar::<_, Uuid>(find)
            .bind(tenant)
            .bind(kind.as_str())
            .fetch_one(&mut *conn)
            .await
            .context("the tenant has no service account of this kind")
    }

    /// Find a user by ID.
    pub async fn find_by_id(pool: &PgPool, id: Uuid) -> Result<Option<Self>> {
        let user = sqlx::query_as::<_, User>(AssertSqlSafe(
            crate::tenant_scope::scoped_account_sql("SELECT * FROM users WHERE id = $1/*ACCOUNT*/"),
        ))
        .bind(id)
        .fetch_optional(pool)
        .await
        .context("failed to fetch user by id")?;

        Ok(user)
    }

    /// The users among `ids`, in one query. An id with no row is absent.
    pub async fn find_by_ids(pool: &PgPool, ids: &[Uuid]) -> Result<Vec<Self>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        sqlx::query_as::<_, User>(AssertSqlSafe(crate::tenant_scope::scoped_account_sql(
            "SELECT * FROM users WHERE id = ANY($1)/*ACCOUNT*/",
        )))
        .bind(ids)
        .fetch_all(pool)
        .await
        .context("failed to fetch users by id")
    }

    /// The names of the users among `ids`, in one query.
    ///
    /// An id with no row is absent from the map. Deleted accounts never are:
    /// account deletion reattributes their content to the `deleted user` account,
    /// whose row names it.
    pub async fn names_by_ids(
        pool: &PgPool,
        ids: &[Uuid],
    ) -> Result<std::collections::HashMap<Uuid, String>> {
        if ids.is_empty() {
            return Ok(std::collections::HashMap::new());
        }
        let rows: Vec<(Uuid, String)> =
            sqlx::query_as(AssertSqlSafe(crate::tenant_scope::scoped_account_sql(
                "SELECT id, name FROM users WHERE id = ANY($1)/*ACCOUNT*/",
            )))
            .bind(ids)
            .fetch_all(pool)
            .await
            .context("failed to fetch user names")?;
        Ok(rows.into_iter().collect())
    }

    /// Find a user by username (case-insensitive).
    pub async fn find_by_name(pool: &PgPool, name: &str) -> Result<Option<Self>> {
        let user = sqlx::query_as::<_, User>(
            "SELECT * FROM users WHERE LOWER(name) = LOWER($1) AND tenant_id = $2",
        )
        .bind(name)
        .bind(crate::tenant_scope::write_tenant())
        .fetch_optional(pool)
        .await
        .context("failed to fetch user by name")?;

        Ok(user)
    }

    /// Find a user by email (case-insensitive).
    ///
    /// An empty or whitespace-only `mail` matches nothing: that is how "no
    /// address" is stored (`User::mail_address`), and it is never unique, so
    /// treating it as a lookup value would return an arbitrary account with no
    /// address instead of the intended "not found".
    pub async fn find_by_mail(pool: &PgPool, mail: &str) -> Result<Option<Self>> {
        if mail.trim().is_empty() {
            return Ok(None);
        }
        let user = sqlx::query_as::<_, User>(
            "SELECT * FROM users WHERE LOWER(mail) = LOWER($1) AND tenant_id = $2",
        )
        .bind(mail)
        .bind(crate::tenant_scope::write_tenant())
        .fetch_optional(pool)
        .await
        .context("failed to fetch user by mail")?;

        Ok(user)
    }

    /// Create a new user (active by default).
    pub async fn create<'e, E: sqlx::PgExecutor<'e>>(pool: E, input: CreateUser) -> Result<Self> {
        Self::create_with_status(pool, input, 1).await
    }

    /// Create a new user with a specific status.
    ///
    /// Use `status = 0` for inactive accounts pending email verification.
    pub async fn create_with_status<'e, E: sqlx::PgExecutor<'e>>(
        executor: E,
        input: CreateUser,
        status: i16,
    ) -> Result<Self> {
        let pass = stored_password(&input.password)?;
        Self::insert_hashed(executor, input, &pass, status).await
    }

    /// [`Self::create_with_status`] with the password already hashed, so a
    /// caller can hash (slow, by design) before it opens a transaction.
    ///
    /// The account's profile is written by the same statement (BG11 part 14): a
    /// person's account is never there without one.
    pub(crate) async fn insert_hashed<'e, E: sqlx::PgExecutor<'e>>(
        executor: E,
        input: CreateUser,
        pass: &str,
        status: i16,
    ) -> Result<Self> {
        let id = Uuid::now_v7();
        let user = sqlx::query_as::<_, User>(
            r#"
            INSERT INTO users (id, name, pass, mail, status, display_name, pass_changed, tenant_id)
            VALUES ($1, $2, $3, $4, $5, $6, CASE WHEN $3 = '' THEN NULL ELSE NOW() END, $7)
            RETURNING *, create_profiles(ARRAY[id])
            "#,
        )
        .bind(id)
        .bind(&input.name)
        .bind(pass)
        .bind(&input.mail)
        .bind(status)
        .bind(&input.display_name)
        .bind(crate::tenant_scope::write_tenant())
        .fetch_one(executor)
        .await
        .context("failed to create user")?;

        Ok(user)
    }

    /// Update a user.
    pub async fn update(pool: &PgPool, id: Uuid, input: UpdateUser) -> Result<Option<Self>> {
        let mut conn = pool
            .acquire()
            .await
            .context("failed to acquire a connection to update a user")?;
        Ok(Self::update_returning_before(&mut conn, id, input)
            .await?
            .map(|(user, _)| user))
    }

    /// [`Self::update`] on `conn` (a transaction the caller commits), also
    /// returning the fields a change to which is a security event, as they
    /// were before the update.
    ///
    /// One statement either way: the earlier values come from a subquery the
    /// `UPDATE` joins, which reads the row as it was before the statement
    /// changed it, so recording what changed costs no read of its own.
    ///
    /// The subquery locks the row (`FOR NO KEY UPDATE`, as the update itself does,
    /// so a row that refers to the account does not wait). Without the lock it would
    /// read the statement's snapshot, and an update that waited on a
    /// concurrent one would report the values from before that one committed:
    /// an address the other request had just set, then replaced here, would
    /// appear in no event at all. Locking reads the row as last committed.
    pub async fn update_returning_before(
        conn: &mut sqlx::PgConnection,
        id: Uuid,
        input: UpdateUser,
    ) -> Result<Option<(Self, AccountBefore)>> {
        // Blocking the last active holder of an administrator role is
        // refused, on every path that updates an account. The guard needs a
        // transaction (its lock and its rollback), which a savepoint gives when
        // the caller has none of its own.
        if !input.status.is_some_and(|status| status != 1) {
            return Self::update_unguarded(conn, id, input).await;
        }
        use sqlx::Connection;
        let mut tx = conn
            .begin()
            .await
            .context("failed to begin the account update")?;
        // And a site keeps an active owner, when it is the site's own host
        // that blocks one.
        let owners = crate::services::site_roles::OwnerGuard::begin(&mut tx).await?;
        let guard = crate::models::role::AdminGuard::begin(&mut tx).await?;
        let updated = Self::update_unguarded(&mut tx, id, input).await?;
        if updated.is_some() {
            guard.finish(&mut tx, "blocking this user").await?;
            owners.finish(&mut tx, "blocking this account").await?;
        }
        tx.commit()
            .await
            .context("failed to commit the account update")?;
        Ok(updated)
    }

    async fn update_unguarded(
        conn: &mut sqlx::PgConnection,
        id: Uuid,
        input: UpdateUser,
    ) -> Result<Option<(Self, AccountBefore)>> {
        // Build dynamic update query
        let mut query = String::from("UPDATE users SET ");
        let mut params: Vec<String> = Vec::new();
        let mut param_idx = 1;

        if input.name.is_some() {
            params.push(format!("name = ${param_idx}"));
            param_idx += 1;
        }
        if input.mail.is_some() {
            params.push(format!("mail = ${param_idx}"));
            param_idx += 1;
        }
        if input.status.is_some() {
            params.push(format!("status = ${param_idx}"));
            param_idx += 1;
        }
        if input.timezone.is_some() {
            params.push(format!("timezone = ${param_idx}"));
            param_idx += 1;
        }
        if input.language.is_some() {
            params.push(format!("language = ${param_idx}"));
            param_idx += 1;
        }
        if input.data.is_some() {
            params.push(format!("data = ${param_idx}"));
            param_idx += 1;
        }
        if input.display_name.is_some() {
            params.push(format!("display_name = ${param_idx}"));
            param_idx += 1;
        }
        if input.data_retention_days.is_some() {
            params.push(format!("data_retention_days = ${param_idx}"));
            param_idx += 1;
        }

        if params.is_empty() {
            // Nothing to update: the account as it is, unchanged.
            let user = sqlx::query_as::<_, User>("SELECT * FROM users WHERE id = $1")
                .bind(id)
                .fetch_optional(&mut *conn)
                .await
                .context("failed to fetch user by id")?;
            return Ok(user.map(|u| {
                let before = AccountBefore::of(&u);
                (u, before)
            }));
        }

        query.push_str(&params.join(", "));
        query.push_str(&format!(
            " FROM (SELECT id, name, mail, status FROM users WHERE id = ${param_idx} \
             FOR NO KEY UPDATE) \
             AS before WHERE users.id = before.id \
             RETURNING users.*, before.name AS before_name, before.mail AS before_mail, \
             before.status AS before_status"
        ));

        let mut query_builder = sqlx::query(AssertSqlSafe(query));

        if let Some(ref name) = input.name {
            query_builder = query_builder.bind(name);
        }
        if let Some(ref mail) = input.mail {
            query_builder = query_builder.bind(mail);
        }
        if let Some(status) = input.status {
            query_builder = query_builder.bind(status);
        }
        if let Some(ref timezone) = input.timezone {
            query_builder = query_builder.bind(timezone);
        }
        if let Some(ref language) = input.language {
            query_builder = query_builder.bind(language);
        }
        if let Some(ref data) = input.data {
            query_builder = query_builder.bind(data);
        }
        if let Some(ref display_name) = input.display_name {
            query_builder = query_builder.bind(display_name);
        }
        if let Some(days) = input.data_retention_days {
            query_builder = query_builder.bind(days);
        }
        query_builder = query_builder.bind(id);

        let Some(row) = query_builder
            .fetch_optional(&mut *conn)
            .await
            .context("failed to update user")?
        else {
            return Ok(None);
        };
        use sqlx::{FromRow, Row};
        let user = User::from_row(&row).context("failed to read the updated user")?;
        let before = AccountBefore {
            name: row.try_get("before_name")?,
            mail: row.try_get("before_mail")?,
            status: row.try_get("before_status")?,
        };
        Ok(Some((user, before)))
    }

    /// Update the user's password.
    pub async fn update_password(pool: &PgPool, id: Uuid, new_password: &str) -> Result<bool> {
        let pass = hash_password(new_password)?;

        let result = sqlx::query("UPDATE users SET pass = $1, pass_changed = NOW() WHERE id = $2")
            .bind(&pass)
            .bind(id)
            .execute(pool)
            .await
            .context("failed to update password")?;

        Ok(result.rows_affected() > 0)
    }

    /// Store `hashed` (from [`hash_password`], made before the caller's
    /// transaction began) as the account's password, on `conn`, and record
    /// `pass_changed` as now: the password policy's maximum age runs from
    /// here (`PasswordPolicy::expired`). With `same_password` (the caller
    /// found it is the password the account already had, [`Self::has_password`])
    /// `pass_changed` is left as it was: the same credential keeps its age.
    ///
    /// Returns whether the account had a password before, read in the same
    /// statement (from the row as last committed, locked as
    /// [`Self::update_returning_before`] locks it), or `None` when there is
    /// no such account.
    pub(crate) async fn replace_password<'e, E: sqlx::PgExecutor<'e>>(
        executor: E,
        id: Uuid,
        hashed: &str,
        same_password: bool,
    ) -> Result<Option<bool>> {
        sqlx::query_scalar(
            "UPDATE users SET pass = $1, \
             pass_changed = CASE WHEN $3 THEN users.pass_changed ELSE NOW() END \
             FROM (SELECT id, pass <> '' AS had_password FROM users WHERE id = $2 FOR UPDATE) \
             AS before \
             WHERE users.id = before.id RETURNING before.had_password",
        )
        .bind(hashed)
        .bind(id)
        .bind(same_password)
        .fetch_optional(executor)
        .await
        .context("failed to update password")
    }

    /// Clear the user's password, leaving their passkeys as the way in.
    ///
    /// Whether they may go without one is the caller's to decide
    /// (`AccountAccess::can_remove_password`). Clears `pass_changed` too:
    /// there is no password left for its age to be the age of.
    pub async fn clear_password<'e, E: sqlx::PgExecutor<'e>>(pool: E, id: Uuid) -> Result<bool> {
        let result = sqlx::query("UPDATE users SET pass = '', pass_changed = NULL WHERE id = $1")
            .bind(id)
            .execute(pool)
            .await
            .context("failed to remove password")?;

        Ok(result.rows_affected() > 0)
    }

    /// Update the user's last access time.
    pub async fn touch_access(pool: &PgPool, id: Uuid) -> Result<()> {
        sqlx::query("UPDATE users SET access = NOW() WHERE id = $1")
            .bind(id)
            .execute(pool)
            .await
            .context("failed to update access time")?;

        Ok(())
    }

    /// Update the user's last login time.
    pub async fn touch_login(pool: &PgPool, id: Uuid) -> Result<()> {
        sqlx::query("UPDATE users SET login = NOW(), access = NOW() WHERE id = $1")
            .bind(id)
            .execute(pool)
            .await
            .context("failed to update login time")?;

        Ok(())
    }

    /// List all users.
    pub async fn list(pool: &PgPool) -> Result<Vec<Self>> {
        let users = sqlx::query_as::<_, User>(AssertSqlSafe(crate::tenant_scope::scoped_sql(
            "SELECT * FROM users WHERE 1=1/*TENANT*/ ORDER BY name",
        )))
        .fetch_all(pool)
        .await
        .context("failed to list users")?;

        Ok(users)
    }

    /// One page of the admin people listing, and how many accounts match.
    ///
    /// `like` is an `ILIKE` pattern matched against the name and the email
    /// address, bound as a parameter; `role` keeps the holders of one role and
    /// `status` the active (1) or blocked (0) accounts. `order_by` must come
    /// from the listing's own list of sortable columns (see
    /// `routes::admin_list`), never from the request.
    pub async fn admin_page(
        pool: &PgPool,
        like: Option<&str>,
        role: Option<Uuid>,
        status: Option<i16>,
        order_by: &str,
        limit: i64,
        offset: i64,
    ) -> Result<(Vec<Self>, i64)> {
        let mut condition = format!(" WHERE 1=1{}", crate::tenant_scope::sql_filter("tenant_id"));
        let mut n = 0;
        if like.is_some() {
            n += 1;
            condition.push_str(&format!(" AND (name ILIKE ${n} OR mail ILIKE ${n})"));
        }
        if role.is_some() {
            n += 1;
            // On a site's own host the roles are the site's own, held through
            // an active membership.
            condition.push_str(&if crate::services::people::site().is_some() {
                format!(
                    " AND EXISTS (SELECT 1 FROM user_tenant_role utr JOIN user_tenant ut \
                     ON ut.user_id = utr.user_id AND ut.tenant_id = utr.tenant_id AND ut.is_active \
                     WHERE utr.user_id = users.id AND utr.tenant_id = users.tenant_id \
                     AND utr.role_id = ${n})"
                )
            } else {
                format!(
                    " AND EXISTS (SELECT 1 FROM user_roles ur WHERE ur.user_id = users.id AND ur.role_id = ${n})"
                )
            });
        }
        if status.is_some() {
            n += 1;
            condition.push_str(&format!(" AND status = ${n}"));
        }
        // Ties: by name, then the id; a sort by name needs only the id.
        let ties = if order_by.starts_with("lower(name) ") {
            "id"
        } else {
            "lower(name), id"
        };
        let list_sql = format!(
            "SELECT * FROM users{condition} ORDER BY {order_by}, {ties} \
             LIMIT ${} OFFSET ${}",
            n + 1,
            n + 2
        );
        let count_sql = format!("SELECT COUNT(*) FROM users{condition}");

        let mut list = sqlx::query_as::<_, User>(AssertSqlSafe(list_sql));
        let mut count = sqlx::query_scalar::<_, i64>(AssertSqlSafe(count_sql));
        if let Some(l) = like {
            list = list.bind(l);
            count = count.bind(l);
        }
        if let Some(r) = role {
            list = list.bind(r);
            count = count.bind(r);
        }
        if let Some(s) = status {
            list = list.bind(s);
            count = count.bind(s);
        }
        let users = list
            .bind(limit)
            .bind(offset)
            .fetch_all(pool)
            .await
            .context("failed to list the admin people page")?;
        let total = count
            .fetch_one(pool)
            .await
            .context("failed to count the admin people page")?;
        Ok((users, total))
    }

    /// List users with pagination.
    pub async fn list_paginated(pool: &PgPool, limit: i64, offset: i64) -> Result<Vec<Self>> {
        let users = sqlx::query_as::<_, User>(AssertSqlSafe(crate::tenant_scope::scoped_sql(
            "SELECT * FROM users WHERE 1=1/*TENANT*/ ORDER BY name LIMIT $1 OFFSET $2",
        )))
        .bind(limit)
        .bind(offset)
        .fetch_all(pool)
        .await
        .context("failed to list users")?;

        Ok(users)
    }

    /// Count all users.
    pub async fn count(pool: &PgPool) -> Result<i64> {
        let count: i64 = sqlx::query_scalar(AssertSqlSafe(crate::tenant_scope::scoped_sql(
            "SELECT COUNT(*) FROM users WHERE 1=1/*TENANT*/",
        )))
        .fetch_one(pool)
        .await
        .context("failed to count users")?;

        Ok(count)
    }

    /// Delete a user.
    pub async fn delete(pool: &PgPool, id: Uuid) -> Result<bool> {
        let mut tx = pool
            .begin()
            .await
            .context("failed to start the account deletion transaction")?;
        let deleted = Self::delete_in(&mut tx, id).await?;
        tx.commit()
            .await
            .context("failed to commit the account deletion")?;
        Ok(deleted)
    }

    /// [`Self::delete`] inside `tx`, which the caller commits.
    pub async fn delete_in(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        id: Uuid,
    ) -> Result<bool> {
        crate::services::user_erasure::hold_whole(tx, id).await?;
        crate::services::user_erasure::plugin_rows(tx, id, &[]).await?;
        crate::content::profile_kind::delete_of(tx, id).await?;
        crate::services::user_erasure::erase(tx, id, None).await?;
        crate::services::user_erasure::handle_audit(tx, id, None, None).await?;
        Self::delete_row(tx, id).await
    }

    pub(crate) async fn delete_row(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        id: Uuid,
    ) -> Result<bool> {
        let service: Option<String> =
            sqlx::query_scalar("SELECT service_kind FROM users WHERE id = $1")
                .bind(id)
                .fetch_optional(&mut **tx)
                .await
                .context("failed to read the account")?
                .flatten();
        anyhow::ensure!(service.is_none(), "cannot delete a service account");
        // Deleting the last active holder of an administrator role is
        // refused, on every path that deletes an account.
        let guard = crate::models::role::AdminGuard::begin(tx).await?;
        let result = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(&mut **tx)
            .await
            .context("failed to delete user")?;
        guard.finish(tx, "deleting this user").await?;

        Ok(result.rows_affected() > 0)
    }

    /// Hand an account's authored rows to the `deleted user` account, so the account can
    /// be deleted without taking the content with it.
    ///
    /// # Why reattribute rather than delete
    ///
    /// Content integrity wins. A comment thread with holes in it, or an article
    /// that vanishes because its author closed their account, damages every other
    /// participant's record of a conversation they took part in. The account, its
    /// credentials, its tokens and its sessions go; the writing stays, under the
    /// tenant's `deleted user` service account.
    ///
    /// # Why this is a fix and not only a feature
    ///
    /// `item.author_id`, `item_revision.author_id`, `comment.author_id` and
    /// `file_managed.owner_id` are `NOT NULL REFERENCES users(id)` with **no**
    /// `ON DELETE` clause, which is `NO ACTION`. So before this, deleting any
    /// account that had ever written anything failed on a foreign key — including
    /// through the admin screen, which offered the button and reported "Failed to
    /// delete user". Two nullable references (`config_revision.author_id`,
    /// `stage_deletion.deleted_by`) are cleared instead: those record who did an
    /// administrative act, and attributing that act to the deleted user account would
    /// be a false statement rather than a neutral one.
    ///
    /// # Errors
    ///
    /// Returns the first write error. The caller's transaction is what makes the
    /// partial state impossible.
    pub async fn reattribute_content(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        user_id: Uuid,
    ) -> Result<()> {
        let tenant: Uuid = sqlx::query_scalar("SELECT tenant_id FROM users WHERE id = $1")
            .bind(user_id)
            .fetch_one(&mut **tx)
            .await
            .context("failed to read the account's tenant")?;
        let deleted = Self::service_account_id(tx, tenant, ServiceKind::Deleted).await?;
        // Authored content: reattributed, because it is part of the site's record.
        for (table, column) in [
            ("item", "author_id"),
            ("item_revision", "author_id"),
            ("file_managed", "owner_id"),
        ] {
            // Table and column are from this fixed list, never from input.
            let sql = format!("UPDATE {table} SET {column} = $1 WHERE {column} = $2");
            sqlx::query(AssertSqlSafe(sql))
                .bind(deleted)
                .bind(user_id)
                .execute(&mut **tx)
                .await
                .with_context(|| format!("failed to reattribute {table}.{column}"))?;
        }

        // Administrative provenance: cleared, not reattributed. "The deleted user
        // author published this revision" would be a claim, and a false one.
        for (table, column) in [
            ("config_revision", "author_id"),
            ("stage_deletion", "deleted_by"),
        ] {
            let sql = format!("UPDATE {table} SET {column} = NULL WHERE {column} = $1");
            sqlx::query(AssertSqlSafe(sql))
                .bind(user_id)
                .execute(&mut **tx)
                .await
                .with_context(|| format!("failed to clear {table}.{column}"))?;
        }

        Ok(())
    }

    /// How many active users hold a network role with `is_admin`.
    ///
    /// Service accounts are not administrators and are blocked, so none is counted.
    pub async fn active_admin_count(pool: &PgPool) -> Result<i64> {
        let count: i64 = sqlx::query_scalar(crate::models::role::ACTIVE_ADMIN_COUNT)
            .fetch_one(pool)
            .await
            .context("failed to count active administrators")?;

        Ok(count)
    }

    /// This account's e-mail address, or `None` when it has none.
    ///
    /// An empty (or whitespace-only) stored value is the one representation of
    /// "no address"; every caller that would mail this account reads the
    /// address through here rather than repeating the emptiness check, so none
    /// of them can send to, or log about, an address that is not there.
    pub fn mail_address(&self) -> Option<&str> {
        let mail = self.mail.trim();
        if mail.is_empty() { None } else { Some(mail) }
    }

    /// The name to show a reader for this account: `display_name` (trimmed),
    /// when set, else `name`. Never the identifier: sign in, admin lists and
    /// `/user/<name>` style paths use `name` directly, not this.
    ///
    /// The one place a name is resolved for a reader, so the page it is shown
    /// on records the account's tag (B644), which a change to its name or
    /// picture purges.
    pub fn shown_name(&self) -> &str {
        crate::edge_cache::tags::record_user(self.id);
        let trimmed = self.display_name.trim();
        if trimmed.is_empty() {
            &self.name
        } else {
            trimmed
        }
    }

    /// Verify a password against this user's hash.
    pub fn verify_password(&self, password: &str) -> bool {
        verify_against(&self.pass, password)
    }

    /// Verify a password against `hash`, a stored hash the caller read
    /// itself; never for an empty one (an account with no password).
    pub fn verify_against_hash(hash: &str, password: &str) -> bool {
        verify_against(hash, password)
    }

    /// Whether the stored hash is a Drupal one an import wrote
    /// ([`legacy_password`]), which a successful sign in replaces.
    #[must_use]
    pub fn has_legacy_password(&self) -> bool {
        legacy_password::is_legacy_hash(&self.pass)
    }

    /// Replace the legacy hash `old_hash` of account `id` with an Argon2id
    /// hash of `password`, which the caller has just verified against it.
    ///
    /// Guarded on the stored hash still being `old_hash`, so a password
    /// changed in the meantime is never overwritten; `pass_changed` is left
    /// as it was, because the credential is the same one. Returns whether a
    /// row was changed.
    pub async fn upgrade_legacy_password(
        pool: &PgPool,
        id: Uuid,
        old_hash: &str,
        password: &str,
    ) -> Result<bool> {
        let hashed = hash_password(password)?;
        let result = sqlx::query("UPDATE users SET pass = $1 WHERE id = $2 AND pass = $3")
            .bind(&hashed)
            .bind(id)
            .bind(old_hash)
            .execute(pool)
            .await
            .context("failed to upgrade the password hash")?;
        Ok(result.rows_affected() > 0)
    }

    /// Whether `password` is the password account `id` already has, checked
    /// against its stored hash. `false` for no such account or no password.
    ///
    /// Asked before storing a password, so that storing the same one again
    /// does not renew its age (`pass_changed`): a password the policy found
    /// expired stays expired until it is actually replaced.
    pub(crate) async fn has_password(pool: &PgPool, id: Uuid, password: &str) -> Result<bool> {
        let stored: Option<String> = sqlx::query_scalar("SELECT pass FROM users WHERE id = $1")
            .bind(id)
            .fetch_optional(pool)
            .await
            .context("failed to read the stored password")?;
        Ok(stored.is_some_and(|hash| verify_against(&hash, password)))
    }
}

/// Whether `password` matches the stored `hash`; never for an empty hash (an
/// account with no password).
fn verify_against(hash: &str, password: &str) -> bool {
    if hash.is_empty() {
        return false;
    }
    if let Ok(parsed_hash) = PasswordHash::new(hash)
        && argon2_verify(password, &parsed_hash)
    {
        return true;
    }
    if legacy_password::is_legacy_hash(hash) {
        // A Drupal hash costs far less than Argon2id, so one Argon2id
        // verification is spent as well, whatever the outcome: a legacy
        // account takes the time any other does, and response time does not
        // say which accounts are legacy.
        let matched = legacy_password::verify(hash, password);
        verify_against_dummy(password);
        return matched;
    }
    false
}

/// One Argon2id verification of `password` against `hash`.
fn argon2_verify(password: &str, hash: &PasswordHash<'_>) -> bool {
    #[cfg(test)]
    ARGON2_VERIFICATIONS.with(|n| n.set(n.get() + 1));
    argon2_instance()
        .verify_password(password.as_bytes(), hash)
        .is_ok()
}

// Argon2id verifications this thread has made, for the tests that pin the
// equal time guarantee of `User::verify_password_or_dummy`.
#[cfg(test)]
thread_local! {
    static ARGON2_VERIFICATIONS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// A password hash nobody's password matches, built once with the production
/// parameters, to verify against when there is no real hash to check.
///
/// Its only job is to cost exactly what a real verification costs.
#[allow(clippy::expect_used)] // Hashing with hardcoded, valid params cannot fail.
static DUMMY_HASH: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    hash_password(&hex::encode(rand::random::<[u8; 32]>()))
        .expect("hashing a random string with fixed parameters succeeds")
});

impl User {
    /// Verify `password` for a sign-in, doing one full Argon2id verification
    /// whatever the outcome.
    ///
    /// With a user that has a password hash, this is [`User::verify_password`].
    /// With no user (an unknown username, or one the caller has already decided
    /// to refuse, such as a blocked account), or a user with no password, it
    /// verifies against `DUMMY_HASH` and returns `false`. The point is that
    /// the three sign-in failures (no such user, blocked user, wrong password)
    /// take the same time, so response time does not reveal which usernames
    /// exist.
    pub fn verify_password_or_dummy(user: Option<&User>, password: &str) -> bool {
        match user {
            Some(user) if !user.pass.is_empty() => user.verify_password(password),
            _ => {
                verify_against_dummy(password);
                false
            }
        }
    }
}

/// Spend one production-cost Argon2id verification on a hash no password
/// matches. Returns whether it matched, which is never.
fn verify_against_dummy(password: &str) -> bool {
    PasswordHash::new(&DUMMY_HASH)
        .map(|hash| argon2_verify(password, &hash))
        .unwrap_or(false)
}

/// Create an Argon2id instance with RFC 9106 recommended parameters.
///
/// Parameters: 64 MiB memory, 3 iterations, 4 lanes of parallelism.
///
/// # Panics
///
/// Panics if the hardcoded Argon2 parameters are invalid (should never happen).
#[allow(clippy::expect_used)] // Infallible: hardcoded params are within valid ranges.
fn argon2_instance() -> Argon2<'static> {
    let params = Params::new(
        64 * 1024, // 64 MiB memory cost (in KiB)
        3,         // 3 iterations (time cost)
        4,         // 4 lanes of parallelism
        None,      // default output length (32 bytes)
    )
    .expect("hardcoded Argon2 params are valid");

    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
}

/// Hash a password using Argon2id.
///
/// Also the hash of an OAuth client secret a config import supplies
/// (`config_storage::plugin_config::hash_secret`).
/// What `users.pass` holds for a new account's `password`: its hash, or
/// nothing for an empty one, which is an account with no password (it cannot
/// sign in with one until a password is set, as after `clear_password`). Not
/// the hash of the empty string, which an empty password would match.
pub(crate) fn stored_password(password: &str) -> Result<String> {
    if password.is_empty() {
        return Ok(String::new());
    }
    hash_password(password)
}

pub(crate) fn hash_password(password: &str) -> Result<String> {
    let salt = SaltString::generate(&mut OsRng);
    let argon2 = argon2_instance();

    let hash = argon2
        .hash_password(password.as_bytes(), &salt)
        .map_err(|e| anyhow::anyhow!("failed to hash password: {e}"))?;

    Ok(hash.to_string())
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    //! Tests marked `SECURITY REGRESSION TEST` verify fixes for specific security
    //! findings from Epic 27. Do not remove without security review.

    use super::*;

    /// The dummy hash costs what a real one costs: it is Argon2id with exactly
    /// the production parameters, so verifying against it runs the full
    /// Argon2 path. And it never matches.
    #[test]
    fn the_dummy_verification_runs_production_argon2_and_returns_false() {
        let parsed = PasswordHash::new(&DUMMY_HASH).expect("the dummy hash parses");
        assert_eq!(parsed.algorithm, argon2::Algorithm::Argon2id.ident());
        let params = Params::try_from(&parsed).expect("the dummy hash carries Argon2 params");
        let production = argon2_instance();
        assert_eq!(params.m_cost(), production.params().m_cost());
        assert_eq!(params.t_cost(), production.params().t_cost());
        assert_eq!(params.p_cost(), production.params().p_cost());

        assert!(!User::verify_password_or_dummy(None, "anything"));
        assert!(!User::verify_password_or_dummy(None, ""));
        assert!(!verify_against_dummy("password"));
    }

    /// A user row for the verification tests, with `pass` as its hash.
    fn user_with(pass: &str) -> User {
        User {
            id: Uuid::new_v4(),
            name: "u".to_string(),
            pass: pass.to_string(),
            mail: "u@example.com".to_string(),
            display_name: String::new(),
            created: Utc::now(),
            access: None,
            login: None,
            status: 1,
            timezone: None,
            language: None,
            data: serde_json::json!({}),
            consent_given: None,
            consent_date: None,
            consent_version: None,
            data_retention_days: None,
            pass_changed: None,
            service_kind: None,
            tenant_id: crate::models::tenant::DEFAULT_TENANT_ID,
            credential_grant: None,
        }
    }

    /// Argon2id verifications `f` makes on this thread.
    fn argon2_count(f: impl FnOnce()) -> u32 {
        let before = ARGON2_VERIFICATIONS.with(std::cell::Cell::get);
        f();
        ARGON2_VERIFICATIONS.with(std::cell::Cell::get) - before
    }

    /// A legacy account spends exactly one Argon2id verification, as an
    /// Argon2 account, an unknown name and a blocked account each do, so
    /// the time of a sign in does not say which accounts are legacy.
    #[test]
    fn every_sign_in_outcome_costs_one_argon2_verification() {
        let drupal = "$S$7abcdefghVlN8QUJsB/yphZcPoBD0ZQWAjUbSR75Cm7eZ4DAs9Ja";
        let legacy = user_with(drupal);
        assert_eq!(
            argon2_count(|| assert!(legacy.verify_password("correct horse"))),
            1
        );
        assert_eq!(
            argon2_count(|| assert!(!legacy.verify_password("wrong"))),
            1
        );
        assert!(legacy.has_legacy_password());

        let native = user_with(&hash_password("correct horse").unwrap());
        assert!(!native.has_legacy_password());
        assert_eq!(
            argon2_count(|| assert!(native.verify_password("correct horse"))),
            1
        );
        assert_eq!(
            argon2_count(|| assert!(!native.verify_password("wrong"))),
            1
        );
        assert_eq!(
            argon2_count(|| assert!(User::verify_password_or_dummy(
                Some(&native),
                "correct horse"
            ))),
            1
        );
        assert_eq!(
            argon2_count(|| assert!(!User::verify_password_or_dummy(None, "x"))),
            1
        );
    }

    /// A hash in no known format never verifies.
    #[test]
    fn an_unrecognised_hash_does_not_verify() {
        assert!(!user_with("$9$whatever").verify_password("whatever"));
        assert!(!user_with("plaintext").verify_password("plaintext"));
    }

    // SECURITY REGRESSION TEST — Story 27.4 Finding #1: Argon2id with RFC 9106 params
    #[test]
    fn test_password_hashing() {
        let password = "test_password_123";
        let hash = hash_password(password).unwrap();

        // Hash should use Argon2id (not Argon2i or Argon2d)
        assert!(hash.starts_with("$argon2id$"));

        // Verify params are RFC 9106 recommended, not crate defaults.
        // Hash format: $argon2id$v=19$m=65536,t=3,p=4$...
        assert!(
            hash.contains("m=65536"),
            "memory cost should be 64 MiB (65536 KiB), got: {hash}"
        );
        assert!(
            hash.contains("t=3"),
            "time cost should be 3 iterations, got: {hash}"
        );
        assert!(
            hash.contains("p=4"),
            "parallelism should be 4 lanes, got: {hash}"
        );

        // Verify should work with our configured instance
        let parsed = PasswordHash::new(&hash).unwrap();
        assert!(
            argon2_instance()
                .verify_password(password.as_bytes(), &parsed)
                .is_ok()
        );

        // Wrong password should fail
        assert!(
            argon2_instance()
                .verify_password(b"wrong_password", &parsed)
                .is_err()
        );
    }
}
