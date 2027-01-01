//! The links of comments and of profiles that lead to an item.
//!
//! What a person writes of themselves or beside a page may link to an item its reader
//! may not open. A row shows such a link to who may open the item alone
//! ([`crate::display::link_targets`]), which is asked once the row is read. A statement
//! cannot ask it. So wherever one reads the field (a filter, an order, the values a
//! filter offers, a part of the link), a row that holds a link to an item in it reads as
//! one that holds none, for everybody: [`ItemLinkFields`] is that rule, for the comments
//! of any type and for profiles alike. The links of content are found as they are
//! stored.

use std::collections::BTreeMap;

use sea_query::{Alias, Expr, SimpleExpr};
use trovato_sdk::types::FieldDefinition;

use super::handlers::is_safe_identifier;
use crate::content::kind::{COMMENT_CODE, PROFILE_CODE};
use crate::content::profile_kind::original_profile_that;

/// The jsonpath of a link to an item, alone or in a list: what
/// [`crate::content::field_value::link_target`] takes for one.
pub(super) const TO_AN_ITEM: &str = "lax $.target_item";

/// The `Link` fields of the types of comments and of profiles a gather reads.
#[derive(Debug, Clone, Default)]
pub(crate) struct ItemLinkFields {
    /// Those each comment type adds, by its name.
    comments: BTreeMap<String, Vec<String>>,
    /// Those of a profile.
    profiles: Vec<String>,
}

/// Which rows of a table may be of what [`ItemLinkFields`] knows.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct MayHold {
    /// Comments.
    pub(crate) comments: bool,
    /// Profiles.
    pub(crate) profiles: bool,
    /// Translations, which may be of a profile.
    pub(crate) translations: bool,
}

impl MayHold {
    /// What the base rows of `definition` may be.
    pub(crate) fn base_of(definition: &super::types::QueryDefinition) -> Self {
        let kind = crate::content::kind::COMMENT_KIND;
        let lists = super::access::ListedKinds::of(definition);
        let items = definition.base_table == "item";
        Self {
            comments: items && definition.kinds.iter().any(|k| k == kind),
            profiles: items && lists.profiles,
            translations: items && lists.translations,
        }
    }
}

impl ItemLinkFields {
    /// Note the `Link` fields among `definitions`, a comment type's called `name`. One
    /// name may be the type of several sites.
    pub(crate) fn of_comments(&mut self, name: &str, definitions: &[FieldDefinition]) {
        let links = self.comments.entry(name.to_string()).or_default();
        links.extend(names_of(definitions));
    }

    /// Note the `Link` fields among `definitions`, a site's profile type's.
    pub(crate) fn of_profiles(&mut self, definitions: &[FieldDefinition]) {
        self.profiles.extend(names_of(definitions));
    }

    /// Those of `item`, a row's, whose kind has the rule.
    pub(crate) fn of_row(&self, item: &super::access::RowItem) -> Option<&Vec<String>> {
        match item.kind {
            COMMENT_CODE => self.comments.get(&item.item_type),
            _ => None,
        }
    }

    /// Those each comment type adds, by its name.
    pub(crate) fn comments(&self) -> &BTreeMap<String, Vec<String>> {
        &self.comments
    }

    /// That a row of `table` is a comment, a profile or a translation of one, as far as
    /// it `may` be, whose `Link` field `name` holds a link to an item; `None` where no
    /// row is one, so that a field that is no `Link` is read as its index does.
    pub(crate) fn hold(&self, table: &str, name: &str, may: MayHold) -> Option<SimpleExpr> {
        let linking = |fields: &[String]| fields.iter().any(|f| f == name);
        let types: Vec<&str> = self
            .comments
            .iter()
            .filter(|(_, fields)| may.comments && linking(fields))
            .map(|(name, _)| name.as_str())
            .collect();
        let column = |name: &str| Expr::col((Alias::new(table), Alias::new(name)));
        // A name that is not safe reads nothing of the field anyway.
        let safe = is_safe_identifier(table) && is_safe_identifier(name);
        let holds = |of: &str| match safe {
            true => holds_one(of, name),
            false => Expr::val(true).into(),
        };
        let mut found = Vec::new();
        if !types.is_empty() {
            let comment = column("kind").eq(COMMENT_CODE);
            found.push(comment.and(column("type").is_in(types)).and(holds(table)));
        }
        if linking(&self.profiles) {
            if may.profiles {
                found.push(column("kind").eq(PROFILE_CODE).and(holds(table)));
            }
            if may.translations {
                // It holds the words of the link, and the profile where it leads.
                found.push(original_profile_that(table, |profile| {
                    holds(profile).or(holds(table))
                }));
            }
        }
        found.into_iter().reduce(SimpleExpr::or)
    }
}

/// Whether a `Link` field's `value` holds a link to an item, alone or in a list: what
/// [`ItemLinkFields::hold`] asks in a statement, of a row that is read already.
pub(super) fn names_an_item(value: &serde_json::Value) -> bool {
    let names = |value: &serde_json::Value| value.get("target_item").is_some();
    names(value) || value.as_array().is_some_and(|all| all.iter().any(names))
}

/// The names of the `Link` fields among `definitions`.
fn names_of(definitions: &[FieldDefinition]) -> impl Iterator<Item = String> {
    crate::display::link_targets::link_fields(definitions).map(str::to_string)
}

/// That the field `name` of `table` holds a link to an item, alone or in a list.
fn holds_one(table: &str, name: &str) -> SimpleExpr {
    Expr::cust_with_exprs(
        "COALESCE(jsonb_path_exists($1 -> $2::text, $3::jsonpath), FALSE)",
        [
            Expr::col((Alias::new(table), Alias::new("fields"))).into(),
            Expr::val(name).into(),
            Expr::val(TO_AN_ITEM).into(),
        ],
    )
}
