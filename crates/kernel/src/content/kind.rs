//! Item kinds: what an item is, content or one of the things stored beside it.
//!
//! Content, comments, category tags, form submissions and user profiles are
//! all items in the one `item` table. A type has a kind (`item_type.kind`, the
//! name); the database copies it onto each item row as a small code
//! (`item.kind`), so a listing filters without joining `item_type`. A listing
//! shows content only unless it asks for another kind.
//!
//! The predicates here are literal SQL text, never a bound parameter, so a
//! generic plan can still prove a partial index on `kind`. They are built from
//! [`ItemKind`] alone, never from request text.

use std::fmt;

/// The kind of an item type, and of every item of the type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ItemKind {
    /// Content: what the site publishes. The default.
    Content,
    /// A comment on an item.
    Comment,
    /// A category tag.
    Tag,
    /// A form submission.
    Form,
    /// A user profile.
    Profile,
}

impl ItemKind {
    /// Every kind, in the order of its code.
    pub const ALL: [ItemKind; 5] = [
        ItemKind::Content,
        ItemKind::Comment,
        ItemKind::Tag,
        ItemKind::Form,
        ItemKind::Profile,
    ];

    /// The name stored in `item_type.kind`.
    pub fn name(self) -> &'static str {
        match self {
            ItemKind::Content => "content",
            ItemKind::Comment => "comment",
            ItemKind::Tag => "tag",
            ItemKind::Form => "form",
            ItemKind::Profile => "profile",
        }
    }

    /// The code stored in `item.kind`.
    pub fn code(self) -> i16 {
        match self {
            ItemKind::Content => 0,
            ItemKind::Comment => 1,
            ItemKind::Tag => 2,
            ItemKind::Form => 3,
            ItemKind::Profile => 4,
        }
    }

    /// The kind with this name, if there is one.
    pub fn from_name(name: &str) -> Option<ItemKind> {
        Self::ALL.into_iter().find(|k| k.name() == name)
    }

    /// The kind with this code, if there is one.
    pub fn from_code(code: i16) -> Option<ItemKind> {
        Self::ALL.into_iter().find(|k| k.code() == code)
    }
}

impl fmt::Display for ItemKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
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

/// [`listable_predicate`] for a statement that aliases `item` (`alias.kind = 0`):
/// `alias` is a name written in code, never request text.
pub fn listable_predicate_on(alias: &str) -> String {
    format!("{alias}.kind = 0")
}

/// The kinds as a bit set, bit `code` for each: what the explicit-list
/// predicate is built from, so a list of any length costs no more than five
/// bits.
pub fn kinds_mask(kinds: impl IntoIterator<Item = ItemKind>) -> u8 {
    kinds.into_iter().fold(0, |mask, k| mask | 1 << k.code())
}

/// The predicate for an explicit list of kinds: a literal `IN (...)` of codes
/// (`item.kind` when `qualified`). An empty list is content only, the default
/// of a gather.
pub fn kinds_predicate(kinds: &[ItemKind], qualified: bool) -> String {
    kinds_mask_predicate(kinds_mask(kinds.iter().copied()), qualified)
}

/// [`kinds_predicate`] for a set made by [`kinds_mask`]. An empty set is
/// content only.
pub fn kinds_mask_predicate(mask: u8, qualified: bool) -> String {
    if mask == 0 || mask == 1 {
        return if qualified {
            listable_predicate_qualified().to_string()
        } else {
            listable_predicate().to_string()
        };
    }
    let codes: Vec<String> = ItemKind::ALL
        .iter()
        .filter(|k| mask & (1 << k.code()) != 0)
        .map(|k| k.code().to_string())
        .collect();
    format!(
        "{} IN ({})",
        if qualified { "item.kind" } else { "kind" },
        codes.join(", ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_kind_round_trips_by_name_and_code() {
        for kind in ItemKind::ALL {
            assert_eq!(ItemKind::from_name(kind.name()), Some(kind));
            assert_eq!(ItemKind::from_code(kind.code()), Some(kind));
            assert_eq!(kind.to_string(), kind.name());
        }
        assert_eq!(ItemKind::from_name("nonsense"), None);
        assert_eq!(ItemKind::from_code(5), None);
        let codes: Vec<i16> = ItemKind::ALL.iter().map(|k| k.code()).collect();
        assert_eq!(codes, [0, 1, 2, 3, 4]);
    }

    #[test]
    fn no_predicate_binds_a_parameter() {
        let mut texts = vec![
            listable_predicate().to_string(),
            listable_predicate_qualified().to_string(),
            kinds_predicate(&[], false),
        ];
        for qualified in [false, true] {
            texts.push(kinds_predicate(&ItemKind::ALL, qualified));
            texts.push(kinds_predicate(&[ItemKind::Form], qualified));
        }
        for text in texts {
            assert!(!text.contains('$'), "{text}");
        }
        assert_eq!(
            kinds_predicate(&[ItemKind::Form, ItemKind::Tag], true),
            "item.kind IN (2, 3)"
        );
        assert_eq!(kinds_predicate(&[ItemKind::Content], false), "kind = 0");
    }
}
