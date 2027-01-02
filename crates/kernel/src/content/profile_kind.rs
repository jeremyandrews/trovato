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
//! The form of an account holds its profile too, and saves both in one transaction:
//! it holds the account as its own update does from the start, writes it, and then
//! the profile (`AccountWrite`).
//!
//! # Who sees a field
//!
//! Each field of the type says by its setting `visibility` who is shown it besides the
//! person and who administers accounts ([`Visibility`]). A field that does not say is
//! private. The kernel's own fields always are. One function applies it,
//! `ItemService::field_access_decisions_on`, before any limit of the site's and before
//! any plugin is asked, so either can only take away. A gather that chooses or orders
//! profiles by a field asks the same thing before it runs
//! (`ItemService::shown_profile_fields`). Each site has its own profile type, so the
//! row's site decides: a read that crosses sites shows no field of a profile of another,
//! but to who administers the network (`shows_every_profile_to`). What is left under a
//! name the type has no field for, as of a deleted field, is shown to nobody and found
//! by nobody in a listing; it is in the person's own download, and goes with the account.
//!
//! # Not content
//!
//! No form, tool, plugin or import makes, clones or deletes a profile
//! (`ProfileRefused`), and no list, count, feed, search or export of content
//! has one: [`super::kind::standalone_predicate`]. Its page is `/user/{id}`. Who
//! may do what with it is a rule of its own ([`crate::access::profile`]), and a
//! save of one is told to plugins as a change of the account, by
//! `tap_user_update`.

use std::collections::HashSet;

use anyhow::{Context, Result};
use sea_query::{Alias, Expr, Query, SelectStatement, SimpleExpr};
use sqlx::{AssertSqlSafe, PgConnection, PgPool};
use uuid::Uuid;

use super::field_limits::FieldLimits;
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

/// That a row of `table` is a translation of a profile for which `holds` says so, which
/// is given what this calls the profile.
pub(crate) fn original_profile_that(
    table: &str,
    holds: impl FnOnce(&str) -> SimpleExpr,
) -> SimpleExpr {
    let mut original = original_profile(table, "host_id");
    original.and_where(holds(ORIGINAL));
    column(table, "kind")
        .eq(TRANSLATION_CODE)
        .and(Expr::exists(original))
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

/// The setting of a field of the profile type that says who sees it.
pub const VISIBILITY: &str = "visibility";

/// Who is shown a field of somebody else's profile, of those who may read the profile
/// at all: the field's [`VISIBILITY`] setting. The person it is of and who administers
/// accounts see every field (`shows_fields_to`).
///
/// This is the one place that decides it. Every read asks for a field through
/// `ItemService::field_access_decisions_on`, and a gather chooses and orders its rows by
/// a field only where `shown_fields` lets it, both by this.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Visibility {
    /// Everybody who may read the profile.
    Public,
    /// Everybody of them who is signed in.
    Members,
    /// Nobody else.
    Private,
}

impl Visibility {
    /// Each, the most open first.
    pub const ALL: [Self; 3] = [Self::Public, Self::Members, Self::Private];

    /// The word the setting holds.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Public => "public",
            Self::Members => "members",
            Self::Private => "private",
        }
    }

    /// The visibility `word` names.
    pub fn parse(word: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|v| v.as_str() == word)
    }

    /// What a field's `settings` say: private when they say nothing, or what the kernel
    /// does not know.
    pub fn of(settings: &serde_json::Value) -> Self {
        settings
            .get(VISIBILITY)
            .and_then(serde_json::Value::as_str)
            .and_then(Self::parse)
            .unwrap_or(Self::Private)
    }

    /// Whether `viewer`, who is not the person it is of, is shown the field.
    fn shows(self, viewer: &UserContext) -> bool {
        match self {
            Self::Public => true,
            Self::Members => viewer.authenticated && !viewer.is_background(),
            Self::Private => false,
        }
    }
}

/// The fields of the profile type, given as its `definitions`, whose visibility opens
/// them to `viewer` in somebody else's profile.
pub(crate) fn open_to(
    definitions: &[trovato_sdk::types::FieldDefinition],
    viewer: &UserContext,
) -> std::collections::HashSet<String> {
    definitions
        .iter()
        .filter(|field| Visibility::of(&field.settings).shows(viewer))
        .map(|field| field.field_name.clone())
        .collect()
}

/// The rows of `item` whose fields `viewer` may be shown, as far as profiles go:
/// no profile of another person, nor a translation of one. `None` when `viewer`
/// is shown every profile's fields ([`shows_every_profile_to`], which is told whether
/// the statement reads `every_site`). For a statement whose rows, their order or their
/// number say something of a field that is not open to them: see [`shown_open_fields`].
pub(crate) fn shown_fields(viewer: Option<&UserContext>, every_site: bool) -> Option<SimpleExpr> {
    if viewer.is_some_and(|v| shows_every_profile_to(v, every_site)) {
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

/// [`shown_fields`], for a statement that reads fields open to `viewer` alone: the
/// profiles of the request's site besides, whose type was asked. A gather of every site
/// lists others, each with a type of its own, and none of them is read by this one.
pub(crate) fn shown_open_fields(
    viewer: Option<&UserContext>,
    every_site: bool,
) -> Option<SimpleExpr> {
    let here = column("item", "tenant_id").eq(crate::tenant_scope::write_tenant());
    shown_fields(viewer, every_site).map(|rule| rule.or(here))
}

/// Whether a profile of `site`, or with `None` of any site, has a translation.
pub(crate) async fn any_translated(db: &sqlx::PgPool, site: Option<Uuid>) -> Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM item words JOIN item profile ON profile.id = words.host_id \
         WHERE words.kind = $1 AND profile.kind = $2 AND ($3::uuid IS NULL OR words.tenant_id = $3))",
    )
    .bind(TRANSLATION_CODE)
    .bind(PROFILE_CODE)
    .bind(site)
    .fetch_one(db)
    .await
    .context("failed to look for translations of profiles")
}

/// The fields the kernel made the profile type with: how an account is told of
/// things.
pub(crate) const NOTIFICATION_FIELDS: [&str; 6] = [
    "notify_email",
    "notify_site",
    "notify_push",
    "digest_frequency",
    "quiet_hours_start",
    "quiet_hours_end",
];

/// Whether `name` is one of the values the kernel keeps in every profile.
pub(crate) fn is_the_kernels(name: &str) -> bool {
    NOTIFICATION_FIELDS.contains(&name)
}

/// Whether the field `name` of a profile is something the person says: any but the
/// kernel's own, which say how an account is told of things. Those are set on the form
/// (`/user/profile`) and are on no page.
pub(crate) fn is_told_on_a_page(name: &str) -> bool {
    !is_the_kernels(name)
}

/// What `/user/profile` names its own elements, for the account and for the form: no
/// field of a profile can have one of these names there, nor start with `_`.
const FORM_NAMES: [&str; 11] = [
    "name",
    "mail",
    "display_name",
    "timezone",
    "data_retention_days",
    "current_password",
    "op",
    "title",
    "status",
    "log",
    "fields",
];

/// Whether `name` is one the form of a profile keeps for its own elements.
pub(crate) fn is_the_forms_own(name: &str) -> bool {
    FORM_NAMES.contains(&name) || name.starts_with('_')
}

/// Whether the field `name` stands for yes until the person says otherwise, as a new
/// profile has it: two of the ways a person is told of things.
pub(crate) fn is_yes_until_told(name: &str) -> bool {
    ["notify_email", "notify_site"].contains(&name)
}

/// How often a digest can be sent: the choices of `digest_frequency`.
const DIGESTS: [&str; 4] = ["immediately", "daily", "weekly", "never"];

/// The pattern of a time of day, the two quiet hours'.
const TIME_OF_DAY: &str = "([01][0-9]|2[0-3]):[0-5][0-9]";

/// Why a field of a profile that not everybody sees cannot be unique, and what to do.
pub(crate) const UNIQUE_AND_CLOSED: &str = "Only a field that everybody who may see the profile \
     sees can be unique: a refused value tells whoever typed it that somebody has it. Take the \
     unique rule away, or let everybody who may see the profile see the field.";

/// Whether the settings `next` make a field unique that not everybody sees, by the rule,
/// by who sees it or by a limit on who views it, which the settings it has, `stored`, did
/// not already.
pub(crate) fn makes_closed_unique(
    stored: Option<&serde_json::Value>,
    next: &serde_json::Value,
) -> bool {
    let is = |settings: &serde_json::Value| {
        super::unique::is_declared(settings)
            && (Visibility::of(settings) != Visibility::Public
                || FieldLimits::from_settings(settings).view)
    };
    is(next) && !stored.is_some_and(is)
}

/// Where `field`, as a type stores it, holds a picture or another file: in itself, and in
/// the parts of its sections.
fn file_parts(field: &serde_json::Value) -> HashSet<String> {
    fn walk(field: &serde_json::Value, at: &str, found: &mut HashSet<String>) {
        if matches!(field_type(field).as_str(), Some("Media" | "File")) {
            found.insert(at.to_string());
        }
        let sections = field["settings"]["section_types"].as_array();
        for section in sections.into_iter().flatten() {
            for part in section["fields"].as_array().into_iter().flatten() {
                let [section, part_name] = [&section["machine_name"], &part["field_name"]]
                    .map(|name| name.as_str().unwrap_or_default());
                walk(part, &format!("{at}/{section}/{part_name}"), found);
            }
        }
    }
    let mut found = HashSet::new();
    walk(field, "", &mut found);
    found
}

/// Whether `field` holds a picture or another file.
pub(crate) fn holds_a_file(field: &trovato_sdk::types::FieldDefinition) -> bool {
    serde_json::to_value(field).is_ok_and(|field| !file_parts(&field).is_empty())
}

/// The fields `stored` with `changes` laid over them, each a value or, for one that is
/// taken away, null.
pub(crate) fn lay_over(
    stored: &serde_json::Value,
    changes: Option<serde_json::Value>,
) -> serde_json::Value {
    let mut fields = stored.as_object().cloned().unwrap_or_default();
    if let Some(serde_json::Value::Object(changes)) = changes {
        for (name, value) in changes {
            if value.is_null() {
                fields.remove(&name);
            } else {
                fields.insert(name, value);
            }
        }
    }
    serde_json::Value::Object(fields)
}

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

/// Refuse `incoming`, settings of the profile type beside those `stored`, when it turns
/// moderation on: a person's own save would wait for somebody to publish it. A type that
/// has it already is in the way of nothing, and is read as one without
/// ([`crate::content::moderation::is_moderated`]).
pub(crate) fn refuse_moderation(
    stored: &serde_json::Value,
    incoming: &serde_json::Value,
) -> Result<()> {
    use crate::content::moderation::asks_for_moderation;
    if asks_for_moderation(incoming) && !asks_for_moderation(stored) {
        anyhow::bail!("{NOT_MODERATED}");
    }
    Ok(())
}

/// What is said of a profile type that is to be moderated.
pub(crate) const NOT_MODERATED: &str = "The type 'profile' cannot be moderated: a person saves their own profile, and nobody \
     publishes it.";

/// Refuse to replace the `stored` settings of the profile type with `incoming`,
/// a config file's, when that turns moderation on, names a field twice, or drops one of the
/// kernel's
/// own fields, changes what it holds, lets it hold more or lets more people see
/// it, makes a field unique that not everybody sees, or adds one that holds a file: who
/// may open a file follows from the content that shows it, and never from a profile.
/// Fields beside them are the site's.
pub(crate) fn refuse_changing_own_fields(
    stored: &serde_json::Value,
    incoming: &serde_json::Value,
) -> Result<()> {
    refuse_moderation(stored, incoming)?;
    let fields = |settings: &serde_json::Value| -> Vec<serde_json::Value> {
        settings["fields"].as_array().cloned().unwrap_or_default()
    };
    let (stored, incoming) = (fields(stored), fields(incoming));
    // Which of two a reader takes is not the same everywhere.
    let mut names = HashSet::new();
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
    for field in &incoming {
        let name = field["field_name"].as_str().unwrap_or_default();
        let settings = &field["settings"];
        let said = settings.get(VISIBILITY);
        let known = said.is_none_or(|v| v.as_str().and_then(Visibility::parse).is_some());
        // One that is stored already is private, and in the way of no other change.
        let as_stored = || of(&stored, name).is_some_and(|f| f["settings"].get(VISIBILITY) == said);
        if !known && !as_stored() {
            anyhow::bail!(
                "field '{name}' of the item type '{PROFILE_TYPE}' has the {VISIBILITY} {}, which is \
                 none of public, members and private",
                settings[VISIBILITY]
            );
        }
        let held = of(&stored, name);
        if makes_closed_unique(held.as_ref().map(|f| &f["settings"]), settings) {
            anyhow::bail!(
                "field '{name}' of the item type '{PROFILE_TYPE}' cannot be unique as it is shown. \
                 {}",
                UNIQUE_AND_CLOSED.trim_end_matches('.')
            );
        }
        let had = held.as_ref().map(file_parts).unwrap_or_default();
        if !file_parts(field).is_subset(&had) {
            anyhow::bail!(
                "field '{name}' of the item type '{PROFILE_TYPE}' cannot hold a picture or file: \
                 who may open the file would not follow who sees the field on the profile"
            );
        }
        // One it has already stays, though the form leaves it out: only a new one is
        // refused.
        if held.is_none() && is_the_forms_own(name) {
            anyhow::bail!(
                "a field of the item type '{PROFILE_TYPE}' cannot be named '{name}': the form a \
                 profile is edited on has one of that name for the account"
            );
        }
    }
    for held in &stored {
        let name = held["field_name"].as_str().unwrap_or_default();
        if !is_the_kernels(name) {
            continue;
        }
        let kept = of(&incoming, name).is_some_and(|now| {
            field_type(&now) == field_type(held)
                && now["cardinality"].as_i64().unwrap_or(1) == 1
                && Visibility::of(&now["settings"]) == Visibility::of(&held["settings"])
                && holds_to(name, &now["settings"])
        });
        if !kept {
            anyhow::bail!(
                "field '{name}' of the item type '{PROFILE_TYPE}' is the kernel's own: it \
                 cannot be dropped, made another type, made to hold more or shown to more people"
            );
        }
    }
    Ok(())
}

/// The refusal of a profile type with a field that would show links people entered in
/// another field of its name ([`links_left`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LinksLeft {
    /// The field's name.
    pub(crate) field: String,
}

impl std::fmt::Display for LinksLeft {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Field '{}': People's profiles still hold links under this name. Give the field \
             another name",
            self.field
        )
    }
}

impl std::error::Error for LinksLeft {}

/// The type of `field` of an item type's settings, which may write `Link` or
/// `{"Link": null}`, in the one spelling the kernel writes.
fn field_type(field: &serde_json::Value) -> serde_json::Value {
    let written = &field["field_type"];
    serde_json::from_value::<trovato_sdk::types::FieldType>(written.clone())
        .and_then(serde_json::to_value)
        .unwrap_or_else(|_| written.clone())
}

/// The fields that `incoming`, settings of the profile type, has and that are no `Link`,
/// of those that could show what was entered in a link of the name: each that `stored`
/// has not, or has with another type, and each that is open to more than the person. With
/// each, whether it is one of the first.
fn no_links(stored: &serde_json::Value, incoming: &serde_json::Value) -> Vec<(String, bool)> {
    let fields =
        |settings: &serde_json::Value| settings["fields"].as_array().cloned().unwrap_or_default();
    let stored = fields(stored);
    let mut found = Vec::new();
    for field in fields(incoming) {
        let held = stored
            .iter()
            .find(|f| f["field_name"] == field["field_name"]);
        let another = held.is_none_or(|held| field_type(held) != field_type(&field));
        let open = Visibility::of(&field["settings"]) != Visibility::Private;
        if field_type(&field) != "Link"
            && (another || open)
            && let Some(name) = field["field_name"].as_str()
        {
            found.push((name.to_string(), another));
        }
    }
    found
}

/// The profiles `p` of the site `$1`, or, when that is null, of every site without a
/// profile type of its own, which reads the shared one.
const OF_THE_TYPE: &str = "p.kind = 4 AND CASE WHEN $1::uuid IS NULL \
     THEN NOT EXISTS (SELECT 1 FROM site_item_type s WHERE s.tenant_id = p.tenant_id \
                      AND s.type = p.type) \
     ELSE p.tenant_id = $1 END";

/// Why the type of the profiles of `site` (the shared one for `None`) may not have the
/// fields of `incoming` instead of those of `stored`: the first field that is no `Link`
/// under whose name a profile, a translation of one or what a stage holds of either has a
/// link to an item. Who may open the item is asked of a `Link` alone, so any other field
/// would tell everybody who sees it of the item.
///
/// # Errors
///
/// A failed read.
pub(crate) async fn links_left(
    conn: &mut PgConnection,
    site: Option<Uuid>,
    stored: &serde_json::Value,
    incoming: &serde_json::Value,
) -> Result<Option<LinksLeft>> {
    let names: Vec<String> = no_links(stored, incoming)
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    if names.is_empty() {
        return Ok(None);
    }
    let sql = format!(
        "WITH held AS ( \
             SELECT p.id, p.fields FROM item p WHERE {OF_THE_TYPE} \
             UNION ALL \
             SELECT t.id, t.fields FROM item p JOIN item t ON t.host_id = p.id AND t.kind = 8 \
             WHERE {OF_THE_TYPE}), \
         every AS ( \
             SELECT fields FROM held \
             UNION ALL \
             SELECT r.fields FROM held h JOIN stage_item_revision s ON s.item_id = h.id \
                 JOIN item_revision r ON r.id = s.revision_id) \
         SELECT n.name FROM unnest($2::text[]) WITH ORDINALITY AS n(name, place) \
         WHERE EXISTS (SELECT 1 FROM every e \
                       WHERE COALESCE(jsonb_path_exists(e.fields -> n.name, $3::jsonpath), FALSE)) \
         ORDER BY n.place LIMIT 1"
    );
    let name: Option<String> = sqlx::query_scalar(AssertSqlSafe(sql))
        .bind(site)
        .bind(names)
        .bind(crate::gather::item_links::TO_AN_ITEM)
        .fetch_optional(conn)
        .await
        .context("failed to look for links in the profiles")?;
    Ok(name.map(|field| LinksLeft { field }))
}

/// Refuse the write of the profile type of `site` that [`links_left`] tells of, in the
/// transaction of `conn`, which holds the type's row.
///
/// A field that is new, or of another type, first locks every profile of the type: a save
/// of one, and of a translation of one, holds the profile's row until it ends. One that
/// is under way is waited for, and what it wrote is found here. One that comes later waits
/// for this write, and is then held to the type as written ([`refuse_a_link_elsewhere`]).
/// So does an import that drops a field (`type_import::refuse_dropping_held`), in the same
/// order: the type, then its items.
///
/// # Errors
///
/// [`LinksLeft`], or a failed statement.
pub(crate) async fn refuse_links_left(
    conn: &mut PgConnection,
    site: Option<Uuid>,
    stored: &serde_json::Value,
    incoming: &serde_json::Value,
) -> Result<()> {
    if no_links(stored, incoming)
        .iter()
        .any(|(_, another)| *another)
    {
        let sql = format!("SELECT p.id FROM item p WHERE {OF_THE_TYPE} ORDER BY p.id FOR UPDATE");
        sqlx::query(AssertSqlSafe(sql))
            .bind(site)
            .execute(&mut *conn)
            .await
            .context("failed to hold the profiles")?;
    }
    match links_left(conn, site, stored, incoming).await? {
        Some(left) => Err(left.into()),
        None => Ok(()),
    }
}

/// Refuse `fields`, which a write gives a profile or a translation of one in place of
/// `was`, when one that is no `Link` of `definitions` would have a link to an item it has
/// not already. Asked in the write's transaction, of the type as it is there.
///
/// # Errors
///
/// The refusal, as of any value a field cannot have.
pub(crate) fn refuse_a_link_elsewhere(
    definitions: &[trovato_sdk::types::FieldDefinition],
    was: Option<&serde_json::Value>,
    fields: &serde_json::Value,
) -> Result<()> {
    use super::field_values::{FieldValueError, InvalidFieldValues};
    let odd: Vec<FieldValueError> = definitions
        .iter()
        .filter(|d| !matches!(d.field_type, trovato_sdk::types::FieldType::Link))
        .filter(|d| {
            let of = |fields: &serde_json::Value| fields.get(&d.field_name).cloned();
            let now = of(fields);
            now.as_ref()
                .is_some_and(crate::gather::item_links::names_an_item)
                && was.and_then(of) != now
        })
        .map(|d| {
            let why = format!("{} cannot hold a link to an item of the site.", d.label);
            FieldValueError::on_field(&d.field_name, why)
        })
        .collect();
    if odd.is_empty() {
        return Ok(());
    }
    Err(InvalidFieldValues(odd).into())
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

/// Whether `account` is to be told of things by mail: unless its profile says not. One
/// that never said, or has no profile, is.
///
/// # Errors
///
/// A failed read.
pub(crate) async fn wants_mail(db: &PgPool, account: Uuid) -> Result<bool> {
    let refused: bool = sqlx::query_scalar(AssertSqlSafe(crate::tenant_scope::scoped_sql(
        "SELECT EXISTS (SELECT 1 FROM item WHERE author_id = $1 AND kind = 4 \
         AND fields->'notify_email' = 'false'::jsonb /*TENANT*/)",
    )))
    .bind(account)
    .fetch_one(db)
    .await
    .context("failed to read whether the account wants mail")?;
    Ok(!refused)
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
    hold(conn, accounts, false).await
}

/// [`hold_accounts`]; with `to_change`, the accounts are held as their own update holds
/// them, from the start: two saves that each held one to refer to it and then wrote it
/// would wait for each other. No stronger: what refers to the account, as the version of
/// an item somebody saves does, goes on, and may have what the profile refers to.
async fn hold(conn: &mut PgConnection, accounts: &[Uuid], to_change: bool) -> Result<()> {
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
    let on: Vec<Uuid> = sqlx::query_scalar(if to_change {
        "SELECT tenant_id FROM users WHERE id = ANY($1) ORDER BY id FOR NO KEY UPDATE"
    } else {
        "SELECT tenant_id FROM users WHERE id = ANY($1) ORDER BY id FOR KEY SHARE"
    })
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

/// What a save of a profile writes of the account it is of, in the profile's own
/// transaction and before the profile (`/user/profile` holds both in one form).
pub struct AccountWrite<'a> {
    /// What writes an account.
    pub(crate) users: &'a crate::services::user::UserService,
    /// The account.
    pub(crate) id: Uuid,
    /// What of it is written.
    input: crate::models::UpdateUser,
    /// Who saves.
    pub(crate) actor: &'a UserContext,
    written: parking_lot::Mutex<Option<crate::services::user::AccountUpdate>>,
}

impl<'a> AccountWrite<'a> {
    /// A save by `actor` of `input` in the account `id`.
    pub fn new(
        users: &'a crate::services::user::UserService,
        id: Uuid,
        input: crate::models::UpdateUser,
        actor: &'a UserContext,
    ) -> Self {
        Self {
            users,
            id,
            input,
            actor,
            written: parking_lot::Mutex::new(None),
        }
    }

    /// Hold the account as [`hold_accounts`] does, and write it. A save that is made
    /// again writes it again.
    ///
    /// # Errors
    ///
    /// As [`hold_accounts`], and [`AccountHeld`] when the account is gone.
    pub(crate) async fn write_in(&self, conn: &mut PgConnection) -> Result<()> {
        hold(conn, &[self.id], true).await?;
        let written = self
            .users
            .update_in(conn, self.id, self.input.clone(), self.actor)
            .await?
            .ok_or(AccountHeld)?;
        *self.written.lock() = Some(written);
        Ok(())
    }

    /// What the last [`Self::write_in`] wrote, for whoever has committed it.
    pub(crate) fn written(&self) -> Option<crate::services::user::AccountUpdate> {
        self.written.lock().take()
    }
}

/// Whether `item` is `viewer`'s own profile.
pub(crate) fn is_own(item: &Item, viewer: &UserContext) -> bool {
    item.kind == PROFILE_CODE && viewer.authenticated && item.author_id == viewer.id
}

/// Whether `viewer` may be shown every field of a profile of the type
/// `item_type`: the person it is of (`own`), and who administers accounts.
/// Anyone else who may view the profile is shown the fields whose own [`Visibility`]
/// opens them, and no other.
pub(crate) fn shows_fields_to(item_type: &str, viewer: &UserContext, own: bool) -> bool {
    item_type != PROFILE_TYPE || own || viewer.is_admin() || viewer.can(ADMINISTER_USERS)
}

/// Whether `viewer` may be shown every field of every profile a read finds: of the
/// request's site, or of every site (`every_site`). Who administers the accounts of one
/// site administers no others, so there only who administers the network is.
pub(crate) fn shows_every_profile_to(viewer: &UserContext, every_site: bool) -> bool {
    match every_site {
        true => viewer.is_network_admin(),
        false => shows_fields_to(PROFILE_TYPE, viewer, false),
    }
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

    /// A file may write a type either way, and a link is a link in both.
    #[test]
    fn a_link_is_one_in_either_spelling() {
        let of = |kind: Value| {
            json!({"fields": [{"field_name": "site", "field_type": kind,
                               "settings": {"visibility": "public"}}]})
        };
        let (short, long) = (of(json!("Link")), of(json!({"Link": null})));
        assert!(no_links(&short, &long).is_empty());
        assert!(no_links(&json!({}), &long).is_empty());
        let text = of(json!({"TextLong": null}));
        assert_eq!(no_links(&long, &text), [("site".to_string(), true)]);
        assert_eq!(
            no_links(&of(json!("TextLong")), &text),
            [("site".to_string(), false)]
        );
    }

    /// So is a picture or a file, in the field itself and in a part of its sections.
    #[test]
    fn a_file_is_refused_in_either_spelling() {
        for kind in ["Media", "File"] {
            for kind in [json!(kind), json!({ kind: null })] {
                let whole = json!({"field_name": "photo", "field_type": kind, "settings": {}});
                let parts = json!({"field_name": "about", "field_type": "PageBuilder",
                    "settings": {"section_types": [{"machine_name": "top", "fields": [whole]}]}});
                for field in [whole, parts] {
                    let next = json!({"fields": [field]});
                    let refused = refuse_changing_own_fields(&json!({}), &next).unwrap_err();
                    assert!(refused.to_string().contains("picture or file"), "{refused}");
                }
            }
        }
    }

    /// A field of the kernel's own is kept when a file writes its type the other way.
    #[test]
    fn the_kernels_field_is_the_same_in_either_spelling() {
        let of =
            |kind: Value| json!({"fields": [{"field_name": "notify_email", "field_type": kind}]});
        let (short, long) = (of(json!("Boolean")), of(json!({"Boolean": null})));
        refuse_changing_own_fields(&short, &long).unwrap();
        refuse_changing_own_fields(&short, &of(json!("TextLong"))).unwrap_err();
    }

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
    fn a_visibility_opens_a_field_to_whom_it_names() {
        let member = UserContext::authenticated(Uuid::now_v7(), Vec::new());
        let visitor = UserContext::anonymous();
        for (settings, to_visitor, to_member) in [
            (json!({ "visibility": "public" }), true, true),
            (json!({ "visibility": "members" }), false, true),
            (json!({ "visibility": "private" }), false, false),
            // What it does not say, or nobody knows, is private.
            (json!({}), false, false),
            (json!({ "visibility": "Public" }), false, false),
            (json!({ "visibility": true }), false, false),
            (json!({ "visibility": null }), false, false),
            (Value::Null, false, false),
        ] {
            let visibility = Visibility::of(&settings);
            let shown = [&visitor, &member].map(|v| visibility.shows(v));
            assert_eq!(shown, [to_visitor, to_member], "{settings}");
        }
        for visibility in Visibility::ALL {
            assert_eq!(Visibility::parse(visibility.as_str()), Some(visibility));
        }
    }

    /// What a write of the type says of a field that people made: one of the three
    /// words, or nothing, and a name the form of an account does not have.
    #[test]
    fn a_field_says_who_sees_it_in_a_word_the_kernel_knows() {
        let type_with = |name: &str, settings: Value| {
            json!({ "fields": [{ "field_name": name, "field_type": "TextLong",
                "cardinality": 1, "settings": settings }] })
        };
        let none = json!({ "fields": [] });
        let write = |name: &str, settings: Value| {
            refuse_changing_own_fields(&none, &type_with(name, settings)).map_err(|e| e.to_string())
        };
        write("field_town", json!({})).expect("private");
        write("field_town", json!({ "visibility": "members" })).expect("a word it knows");
        for odd in [
            json!("everybody"),
            json!("Public"),
            json!(null),
            json!(true),
        ] {
            let refused = write("field_town", json!({ "visibility": odd })).unwrap_err();
            assert!(refused.contains("'field_town'"), "{refused}");
        }
        for name in FORM_NAMES.into_iter().chain(["_token"]) {
            let refused = write(name, json!({})).unwrap_err();
            assert!(refused.contains(name), "{refused}");
        }
        // What is stored already is in the way of no other change, and opens nothing.
        let odd = type_with("timezone", json!({ "visibility": "everybody" }));
        refuse_changing_own_fields(&odd, &odd).expect("it was there");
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
