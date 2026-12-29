//! A translation's words: how they are put over the item they translate, and
//! what a write of them says.
//!
//! [`overlay`] is the only code that puts a translation's words over its
//! original. A listing merges in its own statement
//! (`gather/query_builder.rs`), by the same rule.
//!
//! [`TranslationWrite`] is what every writer of a translation hands to
//! [`ItemService::write_translation`](super::ItemService), the only code that
//! stores one. The design is `docs/design/translations-as-items.md`.

use serde_json::Value;
use uuid::Uuid;

use super::kind::{COMMENT_CODE, TAG_CODE, translatable};
use super::{ItemTranslation, TranslationRefused};
use crate::models::Item;

/// Put the words of `translation` over `item`: its title, and each field it
/// has. What it does not have stays the original's.
///
/// The fields are the stored ones. A caller that shows them to someone decides
/// field access after this, on the merged item: a translation can hold a field
/// the viewer may not see.
pub fn overlay(item: &mut Item, translation: &ItemTranslation) {
    overlay_title(&mut item.title, &translation.title);
    if let Some(words) = translation.fields.as_object() {
        overlay_fields(
            &mut item.fields,
            words
                .iter()
                .map(|(name, value)| (name.clone(), value.clone())),
        );
    }
}

/// The title's part of [`overlay`], for a reader that has only a title (a menu
/// link, a breadcrumb): an empty one shows the original's.
pub fn overlay_title(title: &mut String, translated: &str) {
    if !translated.is_empty() {
        *title = translated.to_string();
    }
}

/// The fields' part of [`overlay`], for a reader that holds only some of the
/// words (a card of the docs menu): each of `words` replaces the whole field.
pub fn overlay_fields(fields: &mut Value, words: impl IntoIterator<Item = (String, Value)>) {
    if let Some(fields) = fields.as_object_mut() {
        fields.extend(words);
    }
}

/// One write of an item's words in one language.
#[derive(Debug, Clone, Copy)]
pub struct TranslationWrite<'a> {
    /// The item that is translated.
    pub item_id: Uuid,
    /// The language of the words.
    pub language: &'a str,
    /// What becomes of them.
    pub change: TranslationChange<'a>,
    /// Whether the words are copied from a stored translation, as a clone's
    /// are: they are then stored as they are, and only an item that cannot be
    /// translated at all is refused. A rule that came after the words were
    /// stored must not lose them.
    pub copied: bool,
    /// The Unix time the words are dated, now when `None`.
    pub at: Option<i64>,
}

/// What a [`TranslationWrite`] does.
#[derive(Debug, Clone, Copy)]
pub enum TranslationChange<'a> {
    /// These words replace what is stored in the language.
    Save {
        /// The title.
        title: &'a str,
        /// The fields, by name.
        fields: &'a Value,
        /// Whether the words started from a machine draft; `None` leaves the
        /// mark as it is.
        machine_draft: Option<bool>,
    },
    /// The language is taken away.
    Remove,
}

/// What a [`TranslationWrite`] did.
#[derive(Debug, Clone)]
pub struct TranslationWritten {
    /// The translation as stored now, `None` once it is removed.
    pub translation: Option<ItemTranslation>,
    /// Whether the words differ from what was stored before: `false` for a
    /// save of the same title and fields, and a removal that found nothing.
    pub changed: bool,
}

/// What a translation is refused by: the item it is of.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Original {
    /// The language the item is written in.
    pub language: String,
    /// `item.kind`.
    pub kind: i16,
}

/// Why nobody may store these words of `original`, whoever asks: the one list
/// of what a translation is refused, for a write and for a check before it.
/// `known` is whether the site has `language`.
pub fn refusal(
    original: Option<&Original>,
    known: bool,
    language: &str,
    title: &str,
    fields: &Value,
) -> Option<TranslationRefused> {
    let Some(original) = original else {
        return Some(TranslationRefused::NoItem);
    };
    if original.kind == COMMENT_CODE {
        Some(TranslationRefused::Comment)
    } else if original.kind == TAG_CODE {
        // Nor is a tag yet: a translation would be a label no term tap heard
        // of, and a tag of `category_tag` has none.
        Some(TranslationRefused::Denied)
    } else if !translatable(original.kind) {
        Some(TranslationRefused::Kind)
    } else if !known {
        Some(TranslationRefused::Language)
    } else if original.language == language {
        Some(TranslationRefused::OwnLanguage)
    } else if title.trim().is_empty() {
        Some(TranslationRefused::Title)
    } else if !(fields.is_object() || fields.is_null()) {
        Some(TranslationRefused::Fields)
    } else {
        None
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn put(title: &str, words: &Value) -> (String, Value) {
        let mut shown = (
            "Farmhouse".to_string(),
            json!({ "body": { "value": "old", "format": "plain_text" }, "price": 3 }),
        );
        overlay_title(&mut shown.0, title);
        if let Some(words) = words.as_object() {
            overlay_fields(&mut shown.1, words.clone());
        }
        shown
    }

    #[test]
    fn words_replace_whole_fields_and_the_rest_is_the_originals() {
        let (title, fields) = put("Casale", &json!({ "body": { "value": "nuovo" } }));
        assert_eq!(title, "Casale");
        assert_eq!(fields, json!({ "body": { "value": "nuovo" }, "price": 3 }));
    }

    #[test]
    fn a_word_that_is_not_there_shows_the_originals() {
        let (title, fields) = put("", &json!({}));
        assert_eq!(title, "Farmhouse");
        assert_eq!(fields["body"]["value"], "old");
        // What only an old import could have stored.
        assert_eq!(put("", &Value::Null).1["price"], 3);
    }

    #[test]
    fn what_nobody_may_store_is_refused_in_one_order() {
        let page = Original {
            language: "en".to_string(),
            kind: 0,
        };
        let comment = Original {
            kind: COMMENT_CODE,
            ..page.clone()
        };
        let tag = Original {
            kind: TAG_CODE,
            ..page.clone()
        };
        let ask = |original, known, language: &str, title: &str, fields: Value| {
            refusal(original, known, language, title, &fields)
        };
        for (got, want) in [
            (
                ask(None, true, "it", "T", json!({})),
                Some(TranslationRefused::NoItem),
            ),
            (
                ask(Some(&comment), true, "it", "T", json!({})),
                Some(TranslationRefused::Comment),
            ),
            (
                ask(Some(&tag), true, "it", "T", json!({})),
                Some(TranslationRefused::Denied),
            ),
            (
                ask(Some(&page), false, "xx", "T", json!({})),
                Some(TranslationRefused::Language),
            ),
            (
                ask(Some(&page), true, "en", "T", json!({})),
                Some(TranslationRefused::OwnLanguage),
            ),
            (
                ask(Some(&page), true, "it", " ", json!({})),
                Some(TranslationRefused::Title),
            ),
            (
                ask(Some(&page), true, "it", "T", json!(["a"])),
                Some(TranslationRefused::Fields),
            ),
            (ask(Some(&page), true, "it", "T", json!({})), None),
            (ask(Some(&page), true, "it", "T", Value::Null), None),
        ] {
            assert_eq!(got, want);
        }
    }
}
