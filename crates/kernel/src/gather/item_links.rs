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
//!
//! What a profile holds under a name its type has no field for, as of a field that was
//! deleted, reads as empty by the same rule: with the field went who may see it.

use std::collections::BTreeMap;

use sea_query::{Alias, Expr, SimpleExpr};
use trovato_sdk::types::FieldDefinition;
use uuid::Uuid;

use super::handlers::is_safe_identifier;
use crate::content::kind::{COMMENT_CODE, PROFILE_CODE, PROFILE_TYPE, TRANSLATION_TYPE};
use crate::content::profile_kind::{is_the_kernels, original_profile_that};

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
    /// Every field a profile has: on a site whose type is the shared one, or in a
    /// gather of one site on that one.
    profiles_have: Vec<String>,
    /// The same of each site with a type of its own, in a gather of every site.
    own_profiles_have: BTreeMap<Uuid, Vec<String>>,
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
    /// What the base rows of `definition` may be: of a gather of one type, rows of it
    /// alone, whatever kinds it names, so that the index of a field serves it.
    pub(crate) fn base_of(definition: &super::types::QueryDefinition) -> Self {
        let kind = crate::content::kind::COMMENT_KIND;
        let lists = super::access::ListedKinds::of(definition);
        let items = definition.base_table == "item";
        let of = |name: &str| definition.item_type.as_deref().is_none_or(|t| t == name);
        Self {
            comments: items && definition.kinds.iter().any(|k| k == kind),
            profiles: items && lists.profiles && of(PROFILE_TYPE),
            translations: items && lists.translations && of(TRANSLATION_TYPE),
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

    /// Note `definitions`, the fields of the profile type of the site `owner`, or of the
    /// one for every site without its own.
    pub(crate) fn of_profiles(&mut self, owner: Option<Uuid>, definitions: &[FieldDefinition]) {
        self.profiles.extend(names_of(definitions));
        let all = definitions.iter().map(|f| f.field_name.clone()).collect();
        match owner {
            Some(site) => drop(self.own_profiles_have.insert(site, all)),
            None => self.profiles_have = all,
        }
    }

    /// Those of `item`, a row's, whose kind has the rule.
    pub(crate) fn of_row(&self, item: &super::access::RowItem) -> Option<&Vec<String>> {
        match item.kind {
            COMMENT_CODE => self.comments.get(&item.item_type),
            _ => item.holds_a_profile().then_some(&self.profiles),
        }
    }

    /// Whether `name` is no `Link` of a profile and `value` is a link to an item all the
    /// same, as of a field that was made again with another type: nobody is asked about
    /// the item, so it is as none.
    pub(crate) fn is_misplaced(&self, name: &str, value: &serde_json::Value) -> bool {
        names_an_item(value) && !self.profiles.iter().any(|f| f == name)
    }

    /// [`Self::is_misplaced`] of the field `name` of a row of `table` in a statement, for
    /// what it selects: an index of the field is not read there.
    pub(crate) fn misplaced(&self, table: &str, name: &str, may: MayHold) -> Option<SimpleExpr> {
        let asks = may.profiles || may.translations;
        let safe = is_safe_identifier(table) && is_safe_identifier(name);
        if !asks || !safe || self.profiles.iter().any(|f| f == name) {
            return None;
        }
        let profile = Expr::col((Alias::new(table), Alias::new("kind"))).eq(PROFILE_CODE);
        let of_one = profile.or(original_profile_that(table, |_| Expr::val(true).into()));
        Some(holds_one(table, name).and(of_one))
    }

    /// Whether the profiles of the site `tenant` have the field `name`.
    pub(crate) fn a_profile_has(&self, tenant: Uuid, name: &str) -> bool {
        let of_site = self.own_profiles_have.get(&tenant);
        let names = of_site.unwrap_or(&self.profiles_have);
        is_the_kernels(name) || names.iter().any(|n| n == name)
    }

    /// That the profile `of` is of a site whose profiles have no field `name`; `None`
    /// when they all have it.
    fn undeclared(&self, of: &str, name: &str) -> Option<SimpleExpr> {
        let has = |names: &Vec<String>| names.iter().any(|n| n == name);
        let shared = has(&self.profiles_have) || is_the_kernels(name);
        let others = self.own_profiles_have.iter();
        let others = others.filter(|(_, names)| (has(names) || is_the_kernels(name)) != shared);
        let others: Vec<Uuid> = others.map(|(site, _)| *site).collect();
        let site = Expr::col((Alias::new(of), Alias::new("tenant_id")));
        match (shared, others.is_empty()) {
            (true, true) => None,
            (true, false) => Some(site.is_in(others)),
            (false, true) => Some(Expr::val(true).into()),
            (false, false) => Some(site.is_not_in(others)),
        }
    }

    /// That a row of `table` is a profile or a translation of one, as far as it `may` be,
    /// in which any field at all reads as empty.
    pub(crate) fn hold_any(&self, table: &str, may: MayHold) -> Option<SimpleExpr> {
        let fields = |of: &str| Expr::col((Alias::new(of), Alias::new("fields")));
        // A translation has words by the field they are of (`_words`).
        let words = || {
            let all = "($1 - '_words') || COALESCE($1 -> '_words', '{}'::jsonb)";
            Expr::cust_with_exprs(all, [fields(table).into()])
        };
        let of_a_profile = may.profiles.then(|| {
            let kind = Expr::col((Alias::new(table), Alias::new("kind")));
            kind.eq(PROFILE_CODE)
                .and(self.any_in(table, fields(table).into()))
        });
        let of_a_translation = may.translations.then(|| {
            original_profile_that(table, |profile| {
                let whole = self.any_in(profile, fields(profile).into());
                whole.or(self.any_in(profile, words()))
            })
        });
        of_a_profile
            .into_iter()
            .chain(of_a_translation)
            .reduce(SimpleExpr::or)
    }

    /// That `fields`, of the profile `of`, hold a link to an item or a value its type has
    /// no field for.
    fn any_in(&self, of: &str, fields: SimpleExpr) -> SimpleExpr {
        let with_the_kernels = |names: &Vec<String>| {
            let own = crate::content::profile_kind::NOTIFICATION_FIELDS.map(String::from);
            own.into_iter().chain(names.iter().cloned()).collect()
        };
        let shared: serde_json::Value = with_the_kernels(&self.profiles_have);
        let own = self.own_profiles_have.iter();
        let own: serde_json::Map<_, _> = own
            .map(|(site, names)| (site.to_string(), with_the_kernels(names)))
            .collect();
        Expr::cust_with_exprs(
            "EXISTS (SELECT 1 FROM jsonb_each($1) f \
              WHERE NOT jsonb_exists(COALESCE($2::jsonb -> $3::text, $4::jsonb), f.key) \
                 OR (jsonb_exists($5::jsonb, f.key) \
                     AND COALESCE(jsonb_path_exists(f.value, $6::jsonpath), FALSE)))",
            [
                fields,
                Expr::val(serde_json::Value::Object(own).to_string()).into(),
                Expr::col((Alias::new(of), Alias::new("tenant_id"))).into(),
                Expr::val(shared.to_string()).into(),
                Expr::val(serde_json::json!(self.profiles).to_string()).into(),
                Expr::val(TO_AN_ITEM).into(),
            ],
        )
    }

    /// Those each comment type adds, by its name.
    pub(crate) fn comments(&self) -> &BTreeMap<String, Vec<String>> {
        &self.comments
    }

    /// That a row of `table` is a comment, a profile or a translation of one, as far as
    /// it `may` be, whose `Link` field `name` holds a link to an item, or a profile of a
    /// type without the field; `None` where no row is one, so that a field that is no
    /// `Link` is read as its index does.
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
        let links = linking(&self.profiles);
        let empty = |profile: &str| {
            let gone = self.undeclared(profile, name).into_iter();
            gone.chain(links.then(|| holds(profile)))
                .reduce(SimpleExpr::or)
        };
        if may.profiles
            && let Some(empty) = empty(table)
        {
            found.push(column("kind").eq(PROFILE_CODE).and(empty));
        }
        if may.translations && empty(table).is_some() {
            found.push(original_profile_that(table, |profile| {
                // It holds the words of the link, and the profile where it leads.
                let words = links.then(|| holds(table));
                let all = empty(profile).into_iter().chain(words);
                all.reduce(SimpleExpr::or)
                    .unwrap_or(Expr::val(false).into())
            }));
        }
        found.into_iter().reduce(SimpleExpr::or)
    }
}

/// Whether a `Link` field's `value` holds a link to an item, alone or in a list: what
/// [`ItemLinkFields::hold`] asks in a statement, of a row that is read already.
pub(crate) fn names_an_item(value: &serde_json::Value) -> bool {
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

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;
    use trovato_sdk::types::FieldType;

    /// A gather of one type lists no row of another, whatever kinds it names: its fields
    /// are read as their index does.
    #[test]
    fn a_gather_of_one_type_asks_only_about_that_type() {
        let profiles = {
            let mut links = ItemLinkFields::default();
            links.of_profiles(None, &[FieldDefinition::new("field_site", FieldType::Link)]);
            links
        };
        for (item_type, kinds, asks) in [
            (None, json!(["content", "translation"]), true),
            (None, json!(["profile"]), true),
            (Some("translation"), json!(["translation"]), true),
            (Some("profile"), json!(["profile"]), true),
            (Some("page"), json!(["content", "translation"]), false),
            (Some("page"), json!(["content", "profile"]), false),
        ] {
            let definition = serde_json::from_value(
                json!({ "base_table": "item", "item_type": item_type, "kinds": kinds }),
            )
            .unwrap();
            let may = MayHold::base_of(&definition);
            let guard = profiles.hold("item", "field_other", may);
            assert_eq!(guard.is_some(), asks, "{item_type:?} {kinds}");
        }
    }
}
