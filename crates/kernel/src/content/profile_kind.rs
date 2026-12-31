//! An account's profile, an item of the kind `profile` (BG11 part 14).
//!
//! Every person's account has one, on the account's site, of the one type
//! `PROFILE_TYPE`, and its author is the account. It holds what the person
//! says about themselves and how they want to be told of things: never their
//! name, address, password or state, which stay on `users`. A service account
//! and the anonymous one have none.
//!
//! # Made and deleted with the account
//!
//! One function writes a profile, `create_profiles` in the database
//! (`profile_items_type_and_rules`). Every statement that adds an account calls
//! it, in its own `RETURNING` or through `create_in` in the same transaction,
//! so there is no account without one; `profile_items_test` reads the source for
//! a statement that does not. An account that a server of the release before
//! profiles made during an upgrade gets its own when its owner opens the profile
//! to edit it (`for_editing`), or when an operator runs
//! `CALL profiles_for_accounts(10000);`. Nobody else's read writes one.
//!
//! `delete_of` takes it away when the account is deleted, before anything
//! hands the account's posts to somebody else. A trigger does the same for any
//! other statement that deletes the account.
//!
//! # The site, the account, the profile
//!
//! A deletion of an account, a site that takes one over and the trigger on its site
//! hold the account's row and then its profile, and a deletion of a site holds the
//! site before both. So a save of a profile, or of a translation of one, holds the
//! site and the account before the profile too (`hold_accounts`), though it only
//! refers to them; a save of any other item asks for nothing more. Not every writer
//! keeps to this order: a vote and `trovato domain rewrite-links` lock an item
//! before an account.
//!
//! The menus of the links to a profile come before its account (`content::menu_tree`:
//! whoever writes a link holds its menu, and then refers to an account), for each of
//! these. What writes an address of a profile, or the profile again on another site,
//! holds its language between the account and the profile (`hold_language`).
//! Before all of them, one end of an account waits for another
//! (`services::user_erasure::begin_end_of`).
//!
//! The wait for the account has a limit (`HOLD_WAIT`). A plugin that is told of
//! something while a transaction holds the whole account, and saves the profile then,
//! would wait for that transaction, which waits for the plugin: the save is refused
//! instead (`AccountHeld`).
//!
//! # Not content
//!
//! No form, tool, plugin or import makes, clones or deletes a profile
//! (`ProfileRefused`), and no list, count, feed, search or export of content
//! has one: [`super::kind::standalone_predicate`]. Its page is `/user/{id}`. Who
//! may do what with it is a rule of its own ([`crate::access::profile`]), and a
//! save of one is told to plugins as a change of the account, by
//! `tap_user_update`.

use anyhow::{Context, Result};
use sea_query::{Alias, Expr, Query, SelectStatement, SimpleExpr};
use sqlx::{AssertSqlSafe, PgConnection, PgPool};
use uuid::Uuid;

use super::kind::{PROFILE_CODE, PROFILE_KIND, PROFILE_TYPE, TRANSLATION_CODE};
use crate::access::profile::ADMINISTER_USERS;
use crate::models::Item;
use crate::tap::UserContext;

/// What the rules below call the item a translation is of. They stand in
/// statements beside a definition's own relationships, whose names are letters,
/// digits and underscores: no name with a space is one of them, so none can take
/// the place of this one, or this one of theirs.
pub(crate) const ORIGINAL: &str = "the original";

/// The column `name` of what a statement calls `table`.
fn column(table: &str, name: &str) -> Expr {
    Expr::col((Alias::new(table), Alias::new(name)))
}

/// The profile the row `host` of the table `table` names as the item it is of:
/// what a translation of a profile has.
fn original_profile(table: &str, host: &str) -> SelectStatement {
    Query::select()
        .expr(Expr::val(1))
        .from_as(Alias::new("item"), Alias::new(ORIGINAL))
        .and_where(column(ORIGINAL, "id").equals((Alias::new(table), Alias::new(host))))
        .and_where(column(ORIGINAL, "kind").eq(PROFILE_CODE))
        .take()
}

/// No profile, nor a translation of one, for a statement on `item` that reads
/// what a person wrote, translations included: a profile is not their content.
pub(crate) const NO_PROFILE_SQL: &str = "kind <> 4 AND NOT (kind = 8 AND EXISTS \
     (SELECT 1 FROM item \"the original\" \
      WHERE \"the original\".id = item.host_id AND \"the original\".kind = 4))";

/// That the row a gather reaches as `alias`, of the table `table`, is neither a
/// profile nor a translation of one; `None` for a table with no item rows.
///
/// A gather decides what a viewer sees of the row it lists, not of a row it
/// joins or asks about, so for those the rule is that none is a profile, for
/// every viewer. Literal codes, so a partial index still applies. `alias` is a
/// relationship's name, which a definition may only write as an identifier.
pub(crate) fn no_joined_profile(table: &str, alias: &str) -> Option<SimpleExpr> {
    let of_none = |host: &str| Expr::exists(original_profile(alias, host)).not();
    match table {
        "item" => Some(
            column(alias, "kind").ne(PROFILE_CODE).and(
                column(alias, "kind")
                    .ne(TRANSLATION_CODE)
                    .or(of_none("host_id")),
            ),
        ),
        "item_translation" => Some(of_none("item_id")),
        _ => None,
    }
}

/// The rows of `item` whose fields `viewer` may be shown, as far as profiles go:
/// no profile of another person, nor a translation of one. `None` when `viewer`
/// is shown every profile's fields ([`shows_fields_to`]). For a statement whose
/// rows, their order or their number say something of a field.
pub(crate) fn shown_fields(viewer: Option<&UserContext>) -> Option<SimpleExpr> {
    if viewer.is_some_and(|v| shows_fields_to(PROFILE_TYPE, v, false)) {
        return None;
    }
    // The nil account has no profile.
    let own = viewer
        .filter(|v| v.authenticated)
        .map_or(Uuid::nil(), |v| v.id);
    let mut anothers = original_profile("item", "host_id");
    anothers.and_where(column(ORIGINAL, "author_id").ne(own));
    let profile = column("item", "kind")
        .ne(PROFILE_CODE)
        .or(column("item", "author_id").eq(own));
    let translation = column("item", "kind")
        .ne(TRANSLATION_CODE)
        .or(Expr::exists(anothers).not());
    Some(profile.and(translation))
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

/// How often a digest can be sent: the choices of `digest_frequency`.
const DIGESTS: [&str; 4] = ["immediately", "daily", "weekly", "never"];

/// The pattern of a time of day, the two quiet hours'.
const TIME_OF_DAY: &str = "([01][0-9]|2[0-3]):[0-5][0-9]";

/// Whether the settings of the kernel's field `name` still hold it to what the
/// kernel reads from it: a time of day, or one of the digests. A file may leave out
/// a digest, call one something else, and add a constraint.
fn holds_to(name: &str, settings: &serde_json::Value) -> bool {
    match name {
        "digest_frequency" => settings["allowed_values"].as_array().is_some_and(|all| {
            all.iter().all(|choice| {
                let key = choice.get("key").unwrap_or(choice);
                key.as_str().is_some_and(|key| DIGESTS.contains(&key))
            })
        }),
        "quiet_hours_start" | "quiet_hours_end" => {
            settings["constraints"]["pattern"] == TIME_OF_DAY
        }
        _ => true,
    }
}

/// Refuse to replace the `stored` settings of the profile type with `incoming`,
/// a config file's, when that names a field twice, or drops one of the kernel's
/// own fields, changes what it holds, lets it hold more or lets more people see
/// it. Fields beside them are the site's.
pub(crate) fn refuse_changing_own_fields(
    stored: &serde_json::Value,
    incoming: &serde_json::Value,
) -> Result<()> {
    let fields = |settings: &serde_json::Value| -> Vec<serde_json::Value> {
        settings["fields"].as_array().cloned().unwrap_or_default()
    };
    let (stored, incoming) = (fields(stored), fields(incoming));
    // Which of two a reader takes is not the same everywhere.
    let mut names = std::collections::HashSet::new();
    for field in &incoming {
        if !names.insert(field["field_name"].as_str().unwrap_or_default()) {
            anyhow::bail!(
                "the item type '{PROFILE_TYPE}' names the field {} twice",
                field["field_name"]
            );
        }
    }
    let of = |fields: &[serde_json::Value], name: &str| {
        fields.iter().find(|f| f["field_name"] == name).cloned()
    };
    for name in NOTIFICATION_FIELDS {
        let Some(held) = of(&stored, name) else {
            continue;
        };
        let kept = of(&incoming, name).is_some_and(|now| {
            now["field_type"] == held["field_type"]
                && now["cardinality"].as_i64().unwrap_or(1) == 1
                && now["settings"]["visibility"] == held["settings"]["visibility"]
                && holds_to(name, &now["settings"])
        });
        if !kept {
            anyhow::bail!(
                "field '{name}' of the item type '{PROFILE_TYPE}' is the kernel's own: a file can \
                 add fields beside it, and cannot drop it, change its type, let it hold more or \
                 change who sees it"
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

/// The menu links that lead to an account's profile, on the site it is on: by the
/// profile's own path, by an address of it or by the person's page, `/user/{id}`.
/// None for an account that has no profile yet, one a server of the release before made
/// during an upgrade: a link to its page stays then, and leads nowhere.
pub(crate) struct LinksTo {
    links: Vec<Uuid>,
    site: Option<Uuid>,
}

impl LinksTo {
    /// Find those of `account`, before its profile goes or is on another site. The
    /// caller holds their menus.
    ///
    /// # Errors
    ///
    /// A failed statement.
    pub(crate) async fn read(conn: &mut PgConnection, account: Uuid) -> Result<Self> {
        let (profiles, paths, site): (Vec<Uuid>, Vec<String>, Option<Uuid>) = sqlx::query_as(
            "SELECT COALESCE(array_agg(DISTINCT i.id), '{}'), \
                    array_append(COALESCE(array_agg(DISTINCT p.path::text), '{}'), '/user/' || $1), \
                    (SELECT tenant_id FROM users WHERE id = $1) \
             FROM item i CROSS JOIN LATERAL (SELECT '/item/' || i.id AS path \
                 UNION SELECT a.alias FROM url_alias a WHERE a.item_id = i.id) p \
             WHERE i.author_id = $1 AND i.kind = 4",
        )
        .bind(account)
        .fetch_one(&mut *conn)
        .await
        .context("failed to read what leads to the profile")?;
        let among = crate::models::menu_link_store::Among {
            tenant: site,
            ..Default::default()
        };
        let links =
            crate::models::menu_link_store::leading_to(conn, &profiles, &paths, among).await?;
        Ok(Self {
            links: links.into_iter().map(|link| link.id).collect(),
            site,
        })
    }

    /// Delete them.
    ///
    /// # Errors
    ///
    /// A failed statement.
    pub(crate) async fn delete(self, conn: &mut PgConnection) -> Result<()> {
        for link in self.links {
            crate::models::menu_link_store::delete(&mut *conn, link, self.site).await?;
        }
        Ok(())
    }
}

/// Hold the language `account`'s profile is written in, before the profile, for a write
/// that refers to it anew: an address, or the profile written again on another site. The
/// deletion of a language holds it and then moves its profiles.
///
/// # Errors
///
/// A failed statement.
pub(crate) async fn hold_language(conn: &mut PgConnection, account: Uuid) -> Result<()> {
    sqlx::query(
        "SELECT 1 FROM language WHERE id = \
         (SELECT language FROM item WHERE author_id = $1 AND kind = 4) FOR KEY SHARE",
    )
    .bind(account)
    .execute(conn)
    .await
    .context("failed to hold the profile's language")?;
    Ok(())
}

/// Delete `account`'s profile, with its versions, translations and references,
/// and what else counted it: before the account's posts are handed to somebody
/// else or deleted, so that none of that ever reads it. On whatever site the
/// account is: the caller holds it, and the menus of the links to its
/// profile, which go too (`services::user_erasure::hold_whole`).
///
/// # Errors
///
/// A failed statement.
pub(crate) async fn delete_of(
    conn: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    account: Uuid,
) -> Result<()> {
    let ids: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM item WHERE author_id = $1 AND kind = 4 FOR UPDATE")
            .bind(account)
            .fetch_all(&mut **conn)
            .await
            .context("failed to read the account's profile")?;
    // The proposals this deletion changes or takes with it, in one order: two accounts
    // may each have asked for, or decided, what is the other's. An account the build
    // before profiles made has none, and holds them too.
    sqlx::query(
        "SELECT 1 FROM tool_proposal \
         WHERE user_id = $1 OR decided_by = $1 OR profile_id = ANY($2) ORDER BY id FOR UPDATE",
    )
    .bind(account)
    .bind(&ids)
    .execute(&mut **conn)
    .await
    .context("failed to hold the proposals of the account")?;
    if ids.is_empty() {
        return Ok(());
    }
    LinksTo::read(conn, account).await?.delete(conn).await?;
    sqlx::query("DELETE FROM url_alias WHERE item_id = ANY($1)")
        .bind(&ids)
        .execute(&mut **conn)
        .await
        .context("failed to delete the profile's addresses")?;
    // A change of an address asks for the item to be indexed again, which a profile
    // never is.
    sqlx::query("DELETE FROM search_index_queue WHERE item_id = ANY($1)")
        .bind(&ids)
        .execute(&mut **conn)
        .await
        .context("failed to take the profile out of the search queue")?;
    let freed = crate::aggregate::release_everywhere(conn, &ids).await?;
    sqlx::query("DELETE FROM item WHERE id = ANY($1)")
        .bind(&ids)
        .execute(&mut **conn)
        .await
        .context("failed to delete the account's profile")?;
    freed.recount(conn).await?;
    Ok(())
}

/// How long a save of a profile waits for what [`hold_accounts`] holds.
const HOLD_WAIT: &str = "5s";

/// A save of a profile gave up waiting for its account, or found it on another
/// site: somebody is changing or deleting it. Nothing was written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AccountHeld;

impl std::fmt::Display for AccountHeld {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the profile's account is being changed or deleted; try again")
    }
}

impl std::error::Error for AccountHeld {}

/// Hold `accounts`, whose a profile is and who writes it, and before them their sites,
/// ahead of the profile's row: a version refers to all of them. Whoever ends an
/// account or a site where it is takes them in that order, so a write that took
/// them the other way round could wait for it while it waits.
///
/// # Errors
///
/// [`AccountHeld`] when it waits longer than [`HOLD_WAIT`], or an account moves to
/// another site meanwhile; a failed statement. The caller rolls back.
pub(crate) async fn hold_accounts(conn: &mut PgConnection, accounts: &[Uuid]) -> Result<()> {
    let told = |e: sqlx::Error| match e.as_database_error().and_then(|d| d.code()) {
        // lock_not_available
        Some(code) if code == "55P03" => anyhow::Error::from(AccountHeld),
        _ => anyhow::Error::from(e).context("failed to hold the profile's account"),
    };
    let (before, _): (String, String) = sqlx::query_as(
        "SELECT b.was, set_config('lock_timeout', $1, true) \
         FROM (SELECT current_setting('lock_timeout') AS was OFFSET 0) b",
    )
    .bind(HOLD_WAIT)
    .fetch_one(&mut *conn)
    .await
    .map_err(told)?;
    let sites: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM tenant WHERE id IN (SELECT tenant_id FROM users WHERE id = ANY($1)) \
         ORDER BY id FOR KEY SHARE",
    )
    .bind(accounts)
    .fetch_all(&mut *conn)
    .await
    .map_err(told)?;
    let on: Vec<Uuid> = sqlx::query_scalar(
        "SELECT tenant_id FROM users WHERE id = ANY($1) ORDER BY id FOR KEY SHARE",
    )
    .bind(accounts)
    .fetch_all(&mut *conn)
    .await
    .map_err(told)?;
    if on.iter().any(|site| !sites.contains(site)) {
        return Err(AccountHeld.into());
    }
    sqlx::query("SELECT set_config('lock_timeout', $1, true)")
        .bind(before)
        .execute(&mut *conn)
        .await
        .map_err(told)?;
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
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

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

    /// What a file may say of the kernel's own fields: other words for the same
    /// choices, fewer of them, a further constraint, a field beside them. That
    /// the type the migration makes holds to the rule, and what is refused, is
    /// in `profile_items_test`.
    #[test]
    fn a_file_may_say_more_of_the_kernels_fields() {
        let private = |name: &str, field_type: Value, mut settings: Value| {
            settings["visibility"] = json!("private");
            json!({ "field_name": name, "field_type": field_type, "cardinality": 1,
                "settings": settings })
        };
        let stored = json!({ "fields": [
            private("notify_email", json!("Boolean"), json!({})),
            private("digest_frequency", json!("List"), json!({ "allowed_values":
                DIGESTS.map(|key| json!({ "key": key, "label": key })) })),
            private("quiet_hours_start", json!({ "Text": { "max_length": 5 } }),
                json!({ "constraints": { "pattern": TIME_OF_DAY } })),
        ] });
        let mut next = stored.clone();
        next["fields"][1]["settings"]["allowed_values"] =
            json!([{ "key": "weekly", "label": "Once a week" }]);
        next["fields"][2]["settings"]["constraints"]["min_length"] = json!(5);
        next["fields"]
            .as_array_mut()
            .unwrap()
            .push(json!({ "field_name": "field_about", "field_type": "TextLong" }));
        refuse_changing_own_fields(&stored, &next).expect("nothing is loosened");
        // And back again, though that takes the constraint away.
        refuse_changing_own_fields(&next, &stored).expect("as the kernel made it");
    }
}
