//! An account's profile, an item of the kind `profile` (BG11 part 14).
//!
//! Every person's account has one, on the account's site, of the one type
//! [`PROFILE_TYPE`], and its author is the account. It holds what the person
//! says about themselves and how they want to be told of things: never their
//! name, address, password or state, which stay on `users`. A service account
//! and the anonymous one have none.
//!
//! # Made and deleted with the account
//!
//! One function writes a profile, `create_profiles` in the database
//! (`profile_items_type_and_rules`). Every statement that adds an account calls
//! it, in its own `RETURNING` or through [`create_in`] in the same transaction,
//! so there is no account without one; `profile_items_test` reads the source for
//! a statement that does not. An account that a server of the release before
//! profiles made during an upgrade gets its own when its owner opens the profile
//! to edit it ([`for_editing`]), or when an operator runs
//! `CALL profiles_for_accounts(10000);`. Nobody else's read writes one.
//!
//! [`delete_of`] takes it away when the account is deleted, before anything
//! hands the account's posts to somebody else. A trigger does the same for any
//! other statement that deletes the account.
//!
//! # Not content
//!
//! No form, tool, plugin or import makes, clones or deletes a profile
//! ([`ProfileRefused`]), and no list, count, feed, search or export of content
//! has one: [`super::kind::standalone_predicate`]. Its page is `/user/{id}`. Who
//! may do what with it is a rule of its own ([`crate::access::profile`]), and a
//! save of one is told to plugins as a change of the account, by
//! `tap_user_update`.

use anyhow::{Context, Result};
use sqlx::{AssertSqlSafe, PgConnection, PgPool};
use uuid::Uuid;

use super::kind::{PROFILE_CODE, PROFILE_KIND, PROFILE_TYPE};
use crate::access::profile::ADMINISTER_USERS;
use crate::models::Item;
use crate::tap::UserContext;

/// No profile, nor a translation of one, for a statement on `item` that reads
/// what a person wrote, translations included: a profile is not their content.
pub(crate) const NO_PROFILE_SQL: &str = "kind <> 4 AND NOT (kind = 8 AND EXISTS \
     (SELECT 1 FROM item original WHERE original.id = item.host_id AND original.kind = 4))";

/// That the row a gather reaches as `alias`, of the table `table`, is neither a
/// profile nor a translation of one; `None` for a table with no item rows.
///
/// A gather decides what a viewer sees of the row it lists, not of a row it
/// joins or asks about, so for those the rule is that none is a profile, for
/// every viewer. Literal codes, so a partial index still applies. `alias` is a
/// relationship's name, which a definition may only write as an identifier.
pub(crate) fn no_joined_profile_sql(table: &str, alias: &str) -> Option<String> {
    let original = |host: &str| {
        format!(
            "NOT EXISTS (SELECT 1 FROM item original \
             WHERE original.id = \"{alias}\".\"{host}\" AND original.kind = 4)"
        )
    };
    match table {
        "item" => Some(format!(
            "\"{alias}\".\"kind\" <> 4 AND (\"{alias}\".\"kind\" <> 8 OR {})",
            original("host_id")
        )),
        "item_translation" => Some(original("item_id")),
        _ => None,
    }
}

/// The rows of `item` whose fields `viewer` may be shown, as far as profiles go:
/// no profile of another person, nor a translation of one. `None` when `viewer`
/// is shown every profile's fields ([`shows_fields_to`]). For a statement whose
/// rows, their order or their number say something of a field.
pub(crate) fn shown_fields_sql(viewer: Option<&UserContext>) -> Option<String> {
    if viewer.is_some_and(|v| shows_fields_to(PROFILE_TYPE, v, false)) {
        return None;
    }
    // The nil account has no profile.
    let own = viewer
        .filter(|v| v.authenticated)
        .map_or(Uuid::nil(), |v| v.id);
    Some(format!(
        "(item.kind <> 4 OR item.author_id = '{own}') AND (item.kind <> 8 OR NOT EXISTS \
         (SELECT 1 FROM item original WHERE original.id = item.host_id \
          AND original.kind = 4 AND original.author_id <> '{own}'))"
    ))
}

/// The fields the kernel made the profile type with: how an account is told of
/// things.
const NOTIFICATION_FIELDS: [&str; 6] = [
    "notify_email",
    "notify_site",
    "notify_push",
    "digest_frequency",
    "quiet_hours_start",
    "quiet_hours_end",
];

/// Refuse to replace the `stored` settings of the profile type with `incoming`,
/// a config file's, when that drops one of the kernel's own fields, changes what
/// it holds or lets more people see it. Fields beside them are the site's.
pub(crate) fn refuse_changing_own_fields(
    stored: &serde_json::Value,
    incoming: &serde_json::Value,
) -> Result<()> {
    let of = |settings: &serde_json::Value, name: &str| {
        let field = settings["fields"]
            .as_array()?
            .iter()
            .find(|f| f["field_name"] == name)?;
        Some((
            field["field_type"].clone(),
            field["settings"]["visibility"].clone(),
        ))
    };
    for name in NOTIFICATION_FIELDS {
        let held = of(stored, name);
        if held.is_some() && held != of(incoming, name) {
            anyhow::bail!(
                "field '{name}' of the item type '{PROFILE_TYPE}' is the kernel's own: a file can \
                 add fields beside it, and cannot drop it, change its type or change who sees it"
            );
        }
    }
    Ok(())
}

/// Why a write of a profile was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProfileRefused {
    /// A profile written as another item is made.
    MadeWithAccount,
    /// A profile deleted or taken off as another item is.
    GoesWithAccount,
}

impl std::fmt::Display for ProfileRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::MadeWithAccount => "A profile is made with its account",
            Self::GoesWithAccount => "A profile is deleted with its account",
        })
    }
}

impl std::error::Error for ProfileRefused {}

/// Give each of `accounts`, just written on `conn`, its profile. An account that
/// has one keeps it.
///
/// # Errors
///
/// The statement's failure, which must fail the caller's transaction.
pub async fn create_in(conn: &mut PgConnection, accounts: &[Uuid]) -> Result<()> {
    sqlx::query("SELECT create_profiles($1)")
        .bind(accounts)
        .execute(conn)
        .await
        .context("failed to create the account's profile")?;
    Ok(())
}

/// The id of `account`'s profile, on the request's site; `None` when it has
/// none.
///
/// # Errors
///
/// A failed read.
pub async fn id_of<'e>(db: impl sqlx::PgExecutor<'e>, account: Uuid) -> Result<Option<Uuid>> {
    sqlx::query_scalar(AssertSqlSafe(crate::tenant_scope::scoped_sql(
        "SELECT id FROM item WHERE author_id = $1 AND kind = 4 /*TENANT*/",
    )))
    .bind(account)
    .fetch_optional(db)
    .await
    .context("failed to read the account's profile")
}

/// The id of `account`'s profile, for its owner about to edit it: made now when
/// it is missing. Only the owner's own request calls this. `None` for an account
/// that has none to have: a service account, or one of another site.
///
/// # Errors
///
/// A failed read or write.
pub async fn for_editing(pool: &PgPool, account: Uuid) -> Result<Option<Uuid>> {
    if let Some(id) = id_of(pool, account).await? {
        return Ok(Some(id));
    }
    let mut conn = pool.acquire().await?;
    let here: Option<Uuid> = sqlx::query_scalar(AssertSqlSafe(crate::tenant_scope::scoped_sql(
        "SELECT id FROM users WHERE id = $1 /*TENANT*/",
    )))
    .bind(account)
    .fetch_optional(&mut *conn)
    .await
    .context("failed to read the account")?;
    if here.is_none() {
        return Ok(None);
    }
    create_in(&mut conn, &[account]).await?;
    id_of(&mut *conn, account).await
}

/// Delete `account`'s profile, with its versions, translations and references,
/// and what else counted it: before the account's posts are handed to somebody
/// else or deleted, so that none of that ever reads it. On whatever site the
/// account is: the caller holds its row.
///
/// # Errors
///
/// A failed statement.
pub(crate) async fn delete_of(conn: &mut PgConnection, account: Uuid) -> Result<()> {
    let ids: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM item WHERE author_id = $1 AND kind = 4 FOR UPDATE")
            .bind(account)
            .fetch_all(&mut *conn)
            .await
            .context("failed to read the account's profile")?;
    if ids.is_empty() {
        return Ok(());
    }
    let freed = crate::aggregate::release_everywhere(conn, &ids).await?;
    sqlx::query("DELETE FROM item WHERE id = ANY($1)")
        .bind(&ids)
        .execute(&mut *conn)
        .await
        .context("failed to delete the account's profile")?;
    freed.recount(conn).await?;
    Ok(())
}

/// Whether `item` is `viewer`'s own profile.
pub(crate) fn is_own(item: &Item, viewer: &UserContext) -> bool {
    item.kind == PROFILE_CODE && viewer.authenticated && item.author_id == viewer.id
}

/// Whether `viewer` may be shown every field of a profile of the type
/// `item_type`: the person it is of (`own`), and who administers accounts.
/// Anyone else who may view the profile is shown no field of it, until a field's
/// own visibility says otherwise.
pub(crate) fn shows_fields_to(item_type: &str, viewer: &UserContext, own: bool) -> bool {
    item_type != PROFILE_TYPE || own || viewer.is_admin() || viewer.can(ADMINISTER_USERS)
}

/// Refuse to make an item of `kind` as another item is made.
pub(crate) fn refuse_making(kind: Option<&str>) -> Result<()> {
    match kind {
        Some(PROFILE_KIND) => Err(ProfileRefused::MadeWithAccount.into()),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_profiles_fields_are_its_owners_and_who_administers_accounts() {
        let holds = |perm: &str| UserContext::authenticated(Uuid::now_v7(), vec![perm.to_string()]);
        let reader = holds("access user profiles");
        assert!(!shows_fields_to(PROFILE_TYPE, &reader, false));
        assert!(shows_fields_to(PROFILE_TYPE, &reader, true));
        assert!(!shows_fields_to(
            PROFILE_TYPE,
            &UserContext::anonymous(),
            false
        ));
        assert!(shows_fields_to(
            PROFILE_TYPE,
            &holds(ADMINISTER_USERS),
            false
        ));
        assert!(shows_fields_to("page", &reader, false));
    }

    #[test]
    fn a_profile_is_made_no_other_way() {
        assert!(refuse_making(Some(PROFILE_KIND)).is_err());
        assert!(refuse_making(Some("content")).is_ok());
        assert!(refuse_making(None).is_ok());
    }
}
