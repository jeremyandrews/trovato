//! Item kinds: what an item is, content or one of the things stored beside it.
//!
//! Content, comments, category tags, form submissions and user profiles are
//! all items in the one `item` table. A type has a kind (`item_type.kind`, the
//! name of a row of the `item_kind` registry table); the database copies the
//! row's code onto each item row (`item.kind`), so a listing filters without
//! joining `item_type`. A listing shows content only unless it asks for
//! another kind.
//!
//! The kinds are rows, not code: registering one is an `INSERT` into
//! `item_kind`. Only content, the default every listing shows, is known here,
//! as the literal `kind = 0` of [`listable_predicate`], media by name
//! ([`MEDIA_KIND`]), whose types have a source, comment ([`COMMENT_KIND`]),
//! whose items have a host, tag ([`TAG_KIND`]), whose items are in a
//! category, menu link ([`MENU_LINK_KIND`]), whose items are in a menu, tile
//! ([`TILE_KIND`]), whose types have a renderer, translation
//! ([`TRANSLATION_KIND`]), whose host is the item its words are of, and profile
//! ([`PROFILE_KIND`]), whose author is the account it is of.
//!
//! The predicates are literal SQL text, never a bound parameter, so a generic
//! plan can still prove a partial index on `kind`. An explicit list of kinds
//! names rows of the registry, and only names of the shape [`is_kind_name`]
//! accepts reach the SQL text.

use std::borrow::Cow;

use anyhow::Result;
use sqlx::PgPool;

/// The name of the content kind, the default of every type and gather.
pub const CONTENT_KIND: &str = "content";

/// The code of the content kind, which every listing shows by default.
pub const CONTENT_CODE: i16 = 0;

/// The name of the media kind (BG15 part 2a): a row of `item_kind` like any
/// other, named here because the kernel gives its types a source
/// ([`crate::content::media`]) and keeps its items on Live.
pub const MEDIA_KIND: &str = "media";

/// The code of the media kind, as `item.kind` stores it: the row
/// `20261231003600_media_kind.sql` registers. The access rule decides a media
/// item by its own rule ([`crate::access::media`]).
pub const MEDIA_CODE: i16 = 5;

/// The name of the comment kind (BG11 part 8), whose items carry a host and a
/// thread key ([`crate::content::comment_kind`]) and are decided by a rule of
/// their own ([`crate::access::comment`]).
pub const COMMENT_KIND: &str = "comment";

/// The code of the comment kind, as `item.kind` stores it: a row
/// `20261231003300_item_kinds.sql` registers.
pub const COMMENT_CODE: i16 = 1;

/// The name of the tile kind (BG15 part 13), whose types name a kernel
/// renderer ([`crate::content::tile_kind`]) and whose items are drawn in a
/// theme's regions, never listed and never given a page.
pub const TILE_KIND: &str = "tile";

/// The code of the tile kind, as `item.kind` stores it: the row
/// `20270101110847_tile_kind.sql` registers. The access rule decides a tile
/// item by its own rule ([`crate::access::tile`]).
pub const TILE_CODE: i16 = 6;

/// The name of the tag kind (BG11 part 12), whose items are in a category
/// (`item.category_id`) with their parents in `item_tag_parent`
/// ([`crate::content::tag_kind`]), and are decided by a rule of their own
/// ([`crate::access::tag`]).
pub const TAG_KIND: &str = "tag";

/// The code of the tag kind, as `item.kind` stores it: a row
/// `20261231003300_item_kinds.sql` registers.
pub const TAG_CODE: i16 = 2;

/// The name of the profile kind (BG11 part 14): an account's profile, one for
/// each account, shown at `/user/{id}` ([`crate::content::profile_kind`]) and
/// decided by a rule of its own ([`crate::access::profile`]).
pub const PROFILE_KIND: &str = "profile";

/// The code of the profile kind, as `item.kind` stores it: a row
/// `20261231003300_item_kinds.sql` registers.
pub const PROFILE_CODE: i16 = 4;

/// The machine name of the one type of the profile kind, which the
/// `profile_items_type_and_rules` migration makes.
pub const PROFILE_TYPE: &str = "profile";

/// The name of the menu link kind (BG15 part 18), whose items are each in one
/// menu of their site ([`crate::content::menu_link_kind`]) and are decided by a
/// rule of their own ([`crate::access::menu_link`]).
pub const MENU_LINK_KIND: &str = "menu_link";

/// The code of the menu link kind, as `item.kind` stores it: the row the
/// `menu_link_items` migration registers.
pub const MENU_LINK_CODE: i16 = 7;

/// The code of the form kind: a form submission.
const FORM_CODE: i16 = 3;

/// The name of the translation kind (BG167): the words of another item, its
/// host, in one language. Decided by a rule of its own
/// ([`crate::access::translation`]).
pub const TRANSLATION_KIND: &str = "translation";

/// The code of the translation kind, as `item.kind` stores it: the row the
/// `translation_items` migration registers.
pub const TRANSLATION_CODE: i16 = 8;

/// The machine name of the one type of the translation kind, which the
/// `translation_items` migration makes. It has no fields of its own: a
/// translation's fields are checked by its original's type.
pub const TRANSLATION_TYPE: &str = "translation";

/// Whether a type of the kind `name` is the kernel's own, seeded on every site
/// and offered to no editor: its items are made on another item, in a menu or in
/// a category or with an account, never by themselves.
pub fn is_kernels_own(name: &str) -> bool {
    matches!(
        name,
        COMMENT_KIND | TAG_KIND | MENU_LINK_KIND | TRANSLATION_KIND | PROFILE_KIND
    )
}

/// Whether an item of `kind` is shown, by its id, as an item of its own: not a menu
/// link, nor a translation, whose words are shown with its original, nor a profile,
/// which is shown at `/user/{id}`.
pub(crate) const fn shown_alone(kind: i16) -> bool {
    !matches!(kind, PROFILE_CODE | MENU_LINK_CODE | TRANSLATION_CODE)
}

/// Whether an item of kind `kind` can be translated. A comment and a form
/// submission are what one person said, in the language they said it in, and a
/// translation is not translated again. The database holds the same
/// (`item_translation_of`).
pub const fn translatable(kind: i16) -> bool {
    !matches!(kind, COMMENT_CODE | FORM_CODE | TRANSLATION_CODE)
}

/// The status an item of kind `kind` gets from a stored revision's `status`.
/// Statuses 2 and 3 are a comment's alone, and the database refuses them
/// elsewhere; revisions from before that rule may hold them, and every reader
/// took them for unpublished.
pub fn status_of_item(kind: i16, status: i16) -> i16 {
    if kind != COMMENT_CODE && matches!(status, 2 | 3) {
        0
    } else {
        status
    }
}

/// The constraint name the kind triggers raise a refused change under, so a
/// caller can tell it from any other check violation.
pub const KIND_CHANGE_CONSTRAINT: &str = "item_type_keep_kind";

/// The predicate every listing that is not about another kind adds: content
/// only. For a statement over `item` alone.
pub const fn listable_predicate() -> &'static str {
    "kind = 0"
}

/// [`listable_predicate`] for a statement that names its tables, where a bare
/// `kind` would be ambiguous.
pub const fn listable_predicate_qualified() -> &'static str {
    "item.kind = 0"
}

/// An item that stands on its own: not a comment and not a translation (code
/// 8, `docs/design/translations-as-items.md`), which both belong to the item
/// they hang on, not a menu link, which belongs to its menu, and not a profile,
/// which belongs to its account and goes with it. For a
/// statement over `item` alone that lists, counts or deletes a person's or a
/// site's items of every other kind, or asks which of them can have a page.
///
/// Write this, never `kind <> 1`: `translation_guard_test` refuses that by hand.
/// PostgreSQL proves the partial indexes that leave translations and profiles
/// out from it.
pub const fn standalone_predicate() -> &'static str {
    "kind NOT IN (1, 4, 7, 8)"
}

/// [`standalone_predicate`] for a statement that aliases `item`, or names it
/// beside other tables (`alias` is then `item`): a name written in code, never
/// request text.
pub fn standalone_predicate_on(alias: &str) -> String {
    format!("{alias}.{}", standalone_predicate())
}

/// Whether an item of kind `kind` stands on its own: [`standalone_predicate`]
/// of a loaded row.
pub const fn stands_alone(kind: i16) -> bool {
    !matches!(
        kind,
        COMMENT_CODE | PROFILE_CODE | MENU_LINK_CODE | TRANSLATION_CODE
    )
}

/// Every item but a comment, translations, menu links and profiles included: for what follows a
/// person's words wherever they are (a data export, a link rewrite), where the
/// comments have a statement of their own.
pub const fn not_comment_predicate() -> &'static str {
    "kind <> 1"
}

/// [`not_comment_predicate`] for a statement that aliases `item`.
pub fn not_comment_predicate_on(alias: &str) -> String {
    format!("{alias}.{}", not_comment_predicate())
}

/// What a reference field can suggest by title: every item but a profile, a
/// menu link and a translation, which no field refers to. The field's target type says which
/// of the others.
pub const fn referable_predicate() -> &'static str {
    "kind NOT IN (4, 7, 8)"
}

/// Translations only, for a statement that names its tables: the literal
/// `item.kind = 8`, so the partial index on an item's translations applies.
pub const fn translation_predicate_qualified() -> &'static str {
    "item.kind = 8"
}

/// Profiles only, for a statement that names its tables: the literal
/// `item.kind = 4`, so the unique index on an account's profile applies.
pub const fn profile_predicate_qualified() -> &'static str {
    "item.kind = 4"
}

/// Media only, for a statement that names its tables: the literal
/// `item.kind = 5`, never a bound parameter.
pub const fn media_predicate_qualified() -> &'static str {
    "item.kind = 5"
}

/// Tiles only, for a statement that names its tables: the literal
/// `item.kind = 6`, never a bound parameter.
pub const fn tile_predicate_qualified() -> &'static str {
    "item.kind = 6"
}

/// Comments only, for a statement that names its tables: the literal
/// `item.kind = 1`, never a bound parameter.
pub const fn comment_predicate_qualified() -> &'static str {
    "item.kind = 1"
}

/// Menu links only, for a statement that names its tables: the literal
/// `item.kind = 7`, so the partial index on a menu's links applies.
pub const fn menu_link_predicate_qualified() -> &'static str {
    "item.kind = 7"
}

/// [`menu_link_predicate_qualified`] for a statement that aliases `item`:
/// `alias` is a name written in code, never request text.
pub fn menu_link_predicate_on(alias: &str) -> String {
    format!("{alias}.kind = 7")
}

/// [`listable_predicate`] for a statement that aliases `item` (`alias.kind = 0`):
/// `alias` is a name written in code, never request text.
pub fn listable_predicate_on(alias: &str) -> String {
    format!("{alias}.kind = 0")
}

/// Whether `name` has the shape of a kind name: lowercase letters, digits and
/// underscores, starting with a letter, at most 32 characters. Whether a row
/// of that name exists is [`kind_exists`].
pub fn is_kind_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// The predicate for an explicit list of kind names (`item.kind` always
/// qualified). An empty list is content only, the default of a gather. The
/// codes come from the registry in the same statement, so a kind added as a
/// row needs no code; names that are not [`is_kind_name`]-shaped are dropped,
/// and a list of only such names matches nothing. A list that does not name
/// [`TRANSLATION_KIND`] says so in a literal too, and the same of
/// [`PROFILE_KIND`]: the indexes that serve listings hold neither, and
/// PostgreSQL uses one only where the statement itself leaves them out.
pub fn kinds_predicate(names: &[String]) -> String {
    if names.is_empty() {
        return listable_predicate_qualified().to_string();
    }
    let quoted: Vec<String> = names
        .iter()
        .filter(|n| is_kind_name(n))
        .map(|n| format!("'{n}'"))
        .collect();
    if quoted.is_empty() {
        return "1 = 0".to_string();
    }
    let codes = format!(
        "item.kind IN (SELECT code FROM item_kind WHERE name IN ({}))",
        quoted.join(", ")
    );
    let names = |kind: &str| names.iter().any(|n| n == kind);
    match (names(TRANSLATION_KIND), names(PROFILE_KIND)) {
        (false, false) => format!("item.kind NOT IN (4, 8) AND {codes}"),
        (false, true) => format!("item.kind <> 8 AND {codes}"),
        (true, _) => codes,
    }
}

/// The refusal of a save in a stage, or a move to one, of an item that is not
/// content: a stage holds content only (BG11 part 5b; the stage work for the
/// other kinds is part 20). The form, the API, MCP and a plugin's `save-item`
/// all show this message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveOnly {
    /// The name of the item's kind.
    pub kind: String,
}

impl std::fmt::Display for LiveOnly {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let kind = &self.kind;
        write!(
            f,
            "{kind} items are Live only: a {kind} item cannot be saved in a stage or moved to one"
        )
    }
}

impl std::error::Error for LiveOnly {}

/// The name of the kind with this code; `None` when none is registered.
/// Content, comments, profiles, media, menu links and translations, whose codes
/// the kernel knows, are answered without a statement.
pub async fn name_of(pool: &PgPool, code: i16) -> Result<Option<Cow<'static, str>>> {
    let known = match code {
        CONTENT_CODE => Some(CONTENT_KIND),
        COMMENT_CODE => Some(COMMENT_KIND),
        PROFILE_CODE => Some(PROFILE_KIND),
        MEDIA_CODE => Some(MEDIA_KIND),
        MENU_LINK_CODE => Some(MENU_LINK_KIND),
        TRANSLATION_CODE => Some(TRANSLATION_KIND),
        _ => None,
    };
    if let Some(known) = known {
        return Ok(Some(Cow::Borrowed(known)));
    }
    let name = sqlx::query_scalar::<_, String>("SELECT name FROM item_kind WHERE code = $1")
        .bind(code)
        .fetch_optional(pool)
        .await?;
    Ok(name.map(Cow::Owned))
}

/// The name of the kind of the type `item_type` of the request's site: content
/// for a type that is not there.
pub async fn name_of_type(pool: &PgPool, item_type: &str) -> Result<Cow<'static, str>> {
    let name = sqlx::query_scalar::<_, String>("SELECT kind FROM item_type_of($1, $2)")
        .bind(crate::tenant_scope::write_tenant())
        .bind(item_type)
        .fetch_optional(pool)
        .await?;
    Ok(name.map_or(Cow::Borrowed(CONTENT_KIND), Cow::Owned))
}

/// Every registered kind's name.
pub async fn all_names(pool: &PgPool) -> Result<std::collections::HashSet<String>> {
    Ok(sqlx::query_scalar("SELECT name FROM item_kind")
        .fetch_all(pool)
        .await?
        .into_iter()
        .collect())
}

/// Whether a kind of this name is registered.
pub async fn kind_exists(pool: &PgPool, name: &str) -> Result<bool> {
    Ok(
        sqlx::query_scalar::<_, bool>("SELECT EXISTS (SELECT 1 FROM item_kind WHERE name = $1)")
            .bind(name)
            .fetch_one(pool)
            .await?,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kind_names_have_a_shape() {
        for ok in ["content", "form", "my_kind2"] {
            assert!(is_kind_name(ok), "{ok}");
        }
        for bad in ["", "Form", "1x", "a b", "a'b", "x;--", &"a".repeat(33)] {
            assert!(!is_kind_name(bad), "{bad}");
        }
    }

    #[test]
    fn the_stage_refusal_names_the_kind() {
        let refused = |kind: &str| LiveOnly { kind: kind.into() }.to_string();
        assert_eq!(
            refused(MEDIA_KIND),
            "media items are Live only: a media item cannot be saved in a stage or moved to one"
        );
        assert!(refused("tag").starts_with("tag items are Live only: a tag item"));
    }

    #[test]
    fn no_predicate_binds_a_parameter() {
        let names = vec!["form".to_string(), "tag".to_string()];
        let texts = [
            listable_predicate().to_string(),
            listable_predicate_qualified().to_string(),
            listable_predicate_on("i"),
            standalone_predicate().to_string(),
            standalone_predicate_on("i"),
            not_comment_predicate().to_string(),
            not_comment_predicate_on("i"),
            menu_link_predicate_qualified().to_string(),
            menu_link_predicate_on("l"),
            translation_predicate_qualified().to_string(),
            profile_predicate_qualified().to_string(),
            kinds_predicate(&[]),
            kinds_predicate(&names),
        ];
        for text in texts {
            assert!(!text.contains('$'), "{text}");
        }
        assert_eq!(kinds_predicate(&[]), "item.kind = 0");
        assert_eq!(
            kinds_predicate(&names),
            "item.kind NOT IN (4, 8) AND \
             item.kind IN (SELECT code FROM item_kind WHERE name IN ('form', 'tag'))"
        );
        assert_eq!(
            kinds_predicate(&["profile".to_string()]),
            "item.kind <> 8 AND item.kind IN (SELECT code FROM item_kind WHERE name IN ('profile'))"
        );
        assert_eq!(
            kinds_predicate(&["translation".to_string()]),
            "item.kind IN (SELECT code FROM item_kind WHERE name IN ('translation'))"
        );
    }

    /// What a statement and a loaded row say of each kind.
    #[test]
    fn what_belongs_to_an_item_a_menu_or_an_account_does_not_stand_alone() {
        assert_eq!(standalone_predicate_on("i"), "i.kind NOT IN (1, 4, 7, 8)");
        assert_eq!(not_comment_predicate_on("i"), "i.kind <> 1");
        for kind in 0..=9 {
            assert_eq!(stands_alone(kind), !matches!(kind, 1 | 4 | 7 | 8), "{kind}");
        }
    }

    /// What one person said, and a translation itself, are not translated.
    #[test]
    fn the_kinds_that_are_not_translated() {
        for kind in 0..=9 {
            assert_eq!(translatable(kind), !matches!(kind, 1 | 3 | 8), "{kind}");
        }
    }

    #[test]
    fn a_name_that_could_inject_never_reaches_the_text() {
        let names = vec!["x') OR 1=1 --".to_string()];
        assert_eq!(kinds_predicate(&names), "1 = 0");
    }
}
