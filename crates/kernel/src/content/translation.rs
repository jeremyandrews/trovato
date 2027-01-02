//! A translation's words: which fields hold them, how they are put over the item
//! they translate, and what a write of them says.
//!
//! A translation is an item of kind `translation` on the item it translates
//! ([`super::kind`]). It holds a title and the fields that can be translated
//! ([`Part`]); what is the same in every language stays on the original. Of a
//! link only the title is translated, so it is kept apart, under [`WORDS`]:
//!
//! ```json
//! { "body": { "value": "..." }, "_words": { "booking": { "title": "Prenota" } } }
//! ```
//!
//! [`overlay`] is the only code that puts a translation's words over its
//! original. A listing merges in its own statement
//! (`gather/query_builder.rs`), by the same rule, and gives the words under
//! [`WORDS`] to [`put_words`].
//!
//! [`TranslationWrite`] is what every writer of a translation hands to
//! [`ItemService::write_translation`](super::ItemService), the only code that
//! stores one, and [`compose`] decides what is stored of it. The design is
//! `docs/design/translations-as-items.md`.
//!
//! A link that was translated whole, address and all, keeps its value under its
//! own name when only its title is translated any more. Its title is the
//! language's all the same (`title_of`, in SQL `title_sql`), until a save
//! writes one under [`WORDS`]. An entry there without a title says that the
//! language has none of its own now, and the original's is shown.

use std::borrow::Cow;
use std::collections::BTreeSet;

use serde_json::{Map, Value, json};
use trovato_sdk::types::{FieldDefinition, FieldType};
use uuid::Uuid;

use super::kind::{COMMENT_CODE, translatable};
use super::translation_drafts::Asked;
use super::{ItemTranslation, TranslationRefused};
use crate::menu::entries::storable;
use crate::models::Item;

/// The key of a translation's `fields` that holds the words of a field that is
/// translated in part, by field name. No field can have the name.
pub const WORDS: &str = "_words";

/// The key of a field's `settings` that turns its default ([`Part`]) over.
pub const SETTING: &str = "translatable";

/// The mark on a field that is the same in every language because of what it is
/// to its kind (`tile_kind::share_settings`), and not because a site said so.
/// It is put on definitions as they are read, and never stored: the registry
/// takes it off what it writes ([`forget_shared_by_kind`]).
pub(crate) const SHARED_BY_KIND: &str = "_shared_by_kind";

/// Take the mark [`SHARED_BY_KIND`] off `field`, before it is stored.
pub(crate) fn forget_shared_by_kind(field: &mut FieldDefinition) {
    if let Some(settings) = field.settings.as_object_mut() {
        settings.remove(SHARED_BY_KIND);
    }
}

/// How much of a field a translation holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    /// All of it.
    Whole,
    /// The title of a link, whose address is the same in every language.
    Title,
    /// Nothing: the value is the original's in every language.
    Shared,
}

impl Part {
    /// How much of `field` is translated: what its `settings.translatable`
    /// says, or else its type; a system field, which the kernel writes and no
    /// form shows, has no words, and neither has a tile's setting
    /// (`SHARED_BY_KIND`). `translation_part` in the database is the same
    /// rule, but for those two: it says which files a translation opens, and
    /// neither names one.
    ///
    /// A stored `translatable: null` is not the same as none: it is how the
    /// field form says that a field is what its type is anyway, and on a tile's
    /// setting that is the owner's choice that each language has its own. Keep
    /// it wherever definitions are read, changed and stored.
    pub fn of(field: &FieldDefinition) -> Self {
        match field.settings.get(SETTING).and_then(Value::as_bool) {
            Some(true) => Self::Whole,
            Some(false) => Self::Shared,
            None if super::media::is_system_field(field) => Self::Shared,
            None if field.settings.get(SETTING).is_none()
                && field.settings.get(SHARED_BY_KIND).is_some() =>
            {
                Self::Shared
            }
            None => Self::by_type(&field.field_type),
        }
    }

    /// What a field of this type is without a setting. Words are translated; a
    /// number, a date, a photo or a reference is a fact, the same in every
    /// language, and so is the value of a kind a plugin declares.
    pub fn by_type(field_type: &FieldType) -> Self {
        match field_type {
            FieldType::Text { .. }
            | FieldType::TextLong
            | FieldType::PageBuilder
            | FieldType::Blocks
            | FieldType::Compound { .. } => Self::Whole,
            FieldType::Link => Self::Title,
            _ => Self::Shared,
        }
    }
}

/// A translation that holds a value of a field which readers would not be shown
/// any more, were less of the field translated.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct HeldValue {
    /// The translated item.
    pub item_id: Uuid,
    /// The language of the translation.
    pub language: String,
    /// Its title.
    pub title: String,
}

/// The translations of items of `item_type` whose value of `field` is not their
/// original's, in what of it is translated `before` and not `after`: their
/// number, and the first `limit` of them, on the site `site`, whose type of the
/// name it is.
///
/// # Errors
///
/// A failed read.
pub async fn values_held(
    conn: &mut sqlx::PgConnection,
    item_type: &str,
    site: Uuid,
    field: &str,
    (before, after): (Part, Part),
    limit: i64,
) -> anyhow::Result<(i64, Vec<HeldValue>)> {
    use anyhow::Context;
    // What a link holds beside its title, and its title, under either key.
    let whole = "(t.fields ? $2 AND t.fields -> $2 IS DISTINCT FROM o.fields -> $2)";
    let address = "(t.fields ? $2 AND CASE WHEN jsonb_typeof(t.fields -> $2) = 'object' \
                       AND jsonb_typeof(o.fields -> $2) = 'object' \
                      THEN (t.fields -> $2) - 'title' <> (o.fields -> $2) - 'title' \
                      ELSE t.fields -> $2 IS DISTINCT FROM o.fields -> $2 END)";
    let own = title_sql("t.fields", "$2::text");
    let title = format!(
        "(({own}) IS NOT NULL \
          AND ({own}) IS DISTINCT FROM COALESCE(o.fields -> $2 -> 'title', '\"\"'))"
    );
    let differs = match (before, after) {
        (Part::Whole, Part::Title) => address.to_string(),
        (Part::Whole, Part::Shared) => format!("({whole} OR {title})"),
        (Part::Title, Part::Shared) => title,
        _ => return Ok((0, Vec::new())),
    };
    let from = format!(
        "FROM item t JOIN item o ON o.id = t.host_id \
         WHERE t.kind = 8 AND o.type = $1 AND o.tenant_id = $3 AND {differs}"
    );
    let count: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT count(*) {from}")))
        .bind(item_type)
        .bind(field)
        .bind(site)
        .fetch_one(&mut *conn)
        .await
        .context("failed to count the translations that hold a field")?;
    if count == 0 || limit == 0 {
        return Ok((count, Vec::new()));
    }
    let first = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT o.id AS item_id, t.language, t.title {from} \
         ORDER BY t.changed DESC, t.id LIMIT $4"
    )))
    .bind(item_type)
    .bind(field)
    .bind(site)
    .bind(limit)
    .fetch_all(conn)
    .await
    .context("failed to read the translations that hold a field")?;
    Ok((count, first))
}

/// How much of the field `name` is translated; `None` for a field the type does
/// not have (any more).
fn part_of(definitions: &[FieldDefinition], name: &str) -> Option<Part> {
    definitions
        .iter()
        .find(|d| d.field_name == name)
        .map(Part::of)
}

/// Whether a reader is shown what a translation holds under `name`: not a value
/// that is kept of a field that is shared now, nor a key that is no field.
fn shown(definitions: &[FieldDefinition], name: &str) -> bool {
    !name.starts_with('_')
        && !matches!(part_of(definitions, name), Some(Part::Title | Part::Shared))
}

/// The title the words `words` have for their link `name`: the one under
/// [`WORDS`], or else that of a whole link they hold, which is empty when the
/// link has none. `None` where the original's is shown.
fn title_of<'a>(words: &'a Value, name: &str) -> Option<&'a str> {
    if let Some(part) = words.get(WORDS).and_then(|parts| parts.get(name)) {
        return part.get("title").and_then(Value::as_str);
    }
    match words.get(name)?.as_object()?.get("title") {
        None | Some(Value::Null) => Some(""),
        Some(title) => title.as_str(),
    }
}

/// [`title_of`] in SQL, as JSON: `fields` is an expression for the words and
/// `name` one for the link's name, both written in code or validated.
pub(crate) fn title_sql(fields: &str, name: &str) -> String {
    format!(
        "CASE WHEN jsonb_exists({fields}->'{WORDS}', {name}) \
              THEN {fields}->'{WORDS}'->{name}->'title' \
              WHEN jsonb_typeof({fields}->{name}) = 'object' \
              THEN COALESCE(NULLIF({fields}->{name}->'title', 'null'::jsonb), '\"\"'::jsonb) END"
    )
}

/// `words` with the title of each link that is held whole, of a field whose
/// title alone is translated now, under [`WORDS`] too, where readers look.
fn with_held_titles<'a>(words: &'a Value, definitions: &[FieldDefinition]) -> Cow<'a, Value> {
    let held: Vec<(&str, &str)> = definitions
        .iter()
        .filter(|d| Part::of(d) == Part::Title && words.get(&d.field_name).is_some())
        .filter_map(|d| Some((d.field_name.as_str(), title_of(words, &d.field_name)?)))
        .collect();
    if held.is_empty() {
        return Cow::Borrowed(words);
    }
    let mut words = words.clone();
    let mut titles = words
        .get(WORDS)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    for (name, title) in held {
        titles.insert(name.to_string(), json!({ "title": title }));
    }
    words[WORDS] = Value::Object(titles);
    Cow::Owned(words)
}

/// Put the words of `translation` over `item`, whose fields `definitions` are:
/// its title, and each field it has that is translated. What it does not have
/// stays the original's, and so does a field that is the same in every
/// language now.
///
/// The fields are the stored ones. A caller that shows them to someone decides
/// field access after this, on the merged item: a translation can hold a field
/// the viewer may not see.
pub fn overlay(item: &mut Item, translation: &ItemTranslation, definitions: &[FieldDefinition]) {
    overlay_title(&mut item.title, &translation.title);
    overlay_words(&mut item.fields, &translation.fields, definitions);
}

/// The title's part of [`overlay`], for a reader that has only a title (a menu
/// link, a breadcrumb): an empty one shows the original's.
pub fn overlay_title(title: &mut String, translated: &str) {
    if !translated.is_empty() {
        *title = translated.to_string();
    }
}

/// The fields' part of [`overlay`].
pub fn overlay_words(fields: &mut Value, words: &Value, definitions: &[FieldDefinition]) {
    let words = with_held_titles(words, definitions);
    let Some(words) = words.as_object() else {
        return;
    };
    overlay_fields(
        fields,
        words
            .iter()
            .filter(|(name, _)| shown(definitions, name))
            .map(|(name, value)| (name.clone(), value.clone())),
    );
    if let Some(parts) = words.get(WORDS) {
        put_parts(fields, parts, definitions);
    }
}

/// [`overlay_words`] for a reader that holds only some of the words, of fields
/// that are translated whole (a card of the docs menu): each of `words` replaces
/// the whole field.
pub fn overlay_fields(fields: &mut Value, words: impl IntoIterator<Item = (String, Value)>) {
    if let Some(fields) = fields.as_object_mut() {
        fields.extend(words);
    }
}

/// Finish the merge of a listing, whose statement laid a translation's fields
/// over the original's whole and left out what is shared ([`Parts`]): take out
/// [`WORDS`], and put each part in its place.
pub fn put_words(fields: &mut Value) {
    if let Some(parts) = fields.as_object_mut().and_then(|f| f.remove(WORDS)) {
        put_parts(fields, &parts, &[]);
    }
}

/// The fields of a content type a translation does not hold whole, by name:
/// what a listing's statement needs of [`Part`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Parts {
    /// Those whose value is the original's, but for a link's title.
    pub shared: BTreeSet<String>,
    /// The links whose title is translated.
    pub titles: BTreeSet<String>,
    /// The links that are shared whole, title and all.
    pub untitled: BTreeSet<String>,
}

impl Parts {
    /// Those of a type with these fields.
    pub fn of(definitions: &[FieldDefinition]) -> Self {
        let mut parts = Self::default();
        for definition in definitions {
            let name = || definition.field_name.clone();
            let part = Part::of(definition);
            if part != Part::Whole {
                parts.shared.insert(name());
            }
            if matches!(definition.field_type, FieldType::Link) {
                if part == Part::Shared {
                    parts.untitled.insert(name());
                } else {
                    parts.titles.insert(name());
                }
            }
        }
        parts
    }
}

/// Put `parts`, the value of [`WORDS`], into the fields they belong to.
fn put_parts(fields: &mut Value, parts: &Value, definitions: &[FieldDefinition]) {
    for (name, part) in parts.as_object().into_iter().flatten() {
        if part_of(definitions, name) == Some(Part::Shared) {
            continue;
        }
        let title = part.get("title").and_then(Value::as_str);
        let link = fields.get_mut(name).and_then(Value::as_object_mut);
        if let (Some(title), Some(link)) = (title, link) {
            // A language that says the link has no title.
            if title.is_empty() {
                link.remove("title");
            } else {
                link.insert("title".to_string(), json!(title));
            }
        }
    }
}

/// `words`, the fields of a translation of an item that holds `original`, with
/// the title of each link of [`WORDS`] in the whole link: how a config file has
/// them. A title of a link the original does not have now stays where it is, and
/// so does one beside a whole link the words hold: the two can be of different
/// times, and the file says what each of them is.
pub fn whole_links(words: &Value, original: &Value) -> Value {
    links_with_titles(words, original, false)
}

/// [`whole_links`]; `own`, with the title in a whole link the words hold too.
fn links_with_titles(words: &Value, original: &Value, own: bool) -> Value {
    let mut out = words.clone();
    let Some(fields) = out.as_object_mut() else {
        return out;
    };
    let Some(Value::Object(parts)) = fields.remove(WORDS) else {
        return out;
    };
    let mut left = Map::new();
    for (name, part) in parts {
        let link = match fields.get(&name) {
            Some(held) => own.then(|| held.clone()),
            None => original.get(&name).cloned(),
        };
        match (link, part.get("title").and_then(Value::as_str)) {
            (Some(Value::Object(mut link)), Some(title)) => {
                link.insert("title".to_string(), json!(title));
                fields.insert(name, Value::Object(link));
            }
            _ => {
                left.insert(name, part);
            }
        }
    }
    if !left.is_empty() {
        fields.insert(WORDS.to_string(), Value::Object(left));
    }
    out
}

/// `words` as a caller that asks for a translation is given them, and may send
/// them back: each link whole, as readers are shown it, and nothing of a field
/// that is the same in every language.
pub fn whole_words(words: &Value, original: &Value, definitions: &[FieldDefinition]) -> Value {
    let mut out = with_held_titles(words, definitions).into_owned();
    if let Some(fields) = out.as_object_mut() {
        fields.retain(|name, _| name == WORDS || shown(definitions, name));
        if let Some(parts) = fields.get_mut(WORDS).and_then(Value::as_object_mut) {
            parts.retain(|name, _| part_of(definitions, name) != Some(Part::Shared));
        }
    }
    let mut out = links_with_titles(&out, original, true);
    if let Some(fields) = out.as_object_mut() {
        fields.remove(WORDS);
    }
    out
}

/// The value a writer sends of the field `name`: `value`, or for a link that
/// has a title beside it under [`WORDS`] of `sent` too (an export has the two
/// as they are stored), the link with that title, which is the one readers see.
/// `None` for a link whose title is said not to be translated any more.
pub(crate) fn sent_value<'a>(
    definitions: &[FieldDefinition],
    sent: &Map<String, Value>,
    name: &str,
    value: &'a Value,
) -> Option<Cow<'a, Value>> {
    let beside = sent.get(WORDS).and_then(|parts| parts.get(name));
    let part = part_of(definitions, name);
    let (Some(beside), Some(Part::Whole | Part::Title), true) = (beside, part, value.is_object())
    else {
        return Some(Cow::Borrowed(value));
    };
    match beside.get("title") {
        Some(title) => {
            let mut link = value.clone();
            link["title"] = title.clone();
            Some(Cow::Owned(link))
        }
        None if part == Some(Part::Title) => None,
        None => Some(Cow::Borrowed(value)),
    }
}

/// What [`compose`] makes of the fields of a write.
#[derive(Debug, Clone, PartialEq)]
pub struct Composed {
    /// The `fields` to store.
    pub fields: Value,
    /// The fields whose value was left out, because it is the same in every
    /// language and not the original's.
    pub left_out: Vec<String>,
}

/// The `fields` a translation stores for `sent`, the fields a writer gives, of
/// an item that holds `original`; `stored` are the ones there now.
///
/// `sent` is one language's version of the whole item, so a translated field it
/// does not name is not translated any more. But for:
///
/// - a **shared** field, which is never written; of a link the title is kept,
///   and the rest is the original's;
/// - what the writer was not shown, which is carried from `stored`: the value
///   of a field the type no longer has, or that has been made shared, and the
///   title of a link the original does not hold now. So it comes back with the
///   field or the link, and the version before this one is not the only place
///   that has it.
///
/// A link that is sent whole and has no title, where the original's has one,
/// says so: an empty title is stored, and none is shown.
///
/// Of a link whose title alone is translated, and that a translation holds
/// whole from before, not naming it says that its title is not translated any
/// more: an entry of [`WORDS`] without a title, or the held one would show. While
/// the original has no such link it says nothing, and both titles stay.
pub fn compose(
    definitions: &[FieldDefinition],
    original: &Value,
    stored: Option<&Value>,
    sent: &Value,
) -> Composed {
    let mut fields = Map::new();
    let mut titles = Map::new();
    let mut left_out = Vec::new();
    let sent = sent.as_object();
    let untitled = |v: Option<&Value>| {
        let mut v = v.cloned().unwrap_or_default();
        if let Some(o) = v.as_object_mut() {
            o.remove("title");
        }
        v
    };
    for (name, value) in sent.into_iter().flatten().filter(|(n, _)| *n != WORDS) {
        let own = original.get(name);
        let held = stored.and_then(|s| s.get(name));
        let shown = sent.and_then(|sent| sent_value(definitions, sent, name, value));
        let Some(value) = shown else {
            // Its title is said not to be translated any more. The address it
            // came with is no loss where the item or the translation has it.
            if ![own, held]
                .iter()
                .any(|v| untitled(*v) == untitled(Some(value)))
            {
                left_out.push(name.clone());
            }
            continue;
        };
        let value = &*value;
        let part = part_of(definitions, name).unwrap_or(Part::Whole);
        let mut link = None;
        match part {
            Part::Whole => {
                fields.insert(name.clone(), value.clone());
                continue;
            }
            Part::Title if value.is_null() => continue,
            Part::Title => {
                link = value.as_object().map(|sent| {
                    let title = sent.get("title").and_then(Value::as_str);
                    let had = own
                        .and_then(|o| o.get("title"))
                        .and_then(Value::as_str)
                        .is_some_and(|t| !t.is_empty());
                    if let Some(title) = title.or(had.then_some("")) {
                        titles.insert(name.clone(), json!({ "title": title }));
                    }
                    untitled(Some(value)) == untitled(own)
                });
            }
            Part::Shared => {}
        }
        // A copy of what the original, or the translation, has already is no
        // loss.
        let kept = held.is_some()
            && (held == Some(value) || link.is_some() && untitled(held) == untitled(Some(value)));
        if !(link.unwrap_or(own == Some(value)) || kept) {
            left_out.push(name.clone());
        }
    }
    for (name, part) in parts(sent.and_then(|s| s.get(WORDS))) {
        if part_of(definitions, name) != Some(Part::Shared) && !fields.contains_key(name) {
            titles.entry(name.clone()).or_insert_with(|| part.clone());
        }
    }
    for (name, value) in stored.and_then(Value::as_object).into_iter().flatten() {
        let unseen = match part_of(definitions, name) {
            None => !sent.is_some_and(|s| s.contains_key(name)),
            Some(part) => part != Part::Whole,
        };
        if name != WORDS && unseen {
            fields.insert(name.clone(), value.clone());
        }
    }
    // Whether the writer could say what becomes of a link's title: the original
    // has the link, or the write names it.
    let asked = |name: &str| {
        original.get(name).is_some_and(Value::is_object)
            || sent.is_some_and(|s| s.contains_key(name))
    };
    for (name, part) in parts(stored.and_then(|s| s.get(WORDS))) {
        let unseen = match part_of(definitions, name) {
            None | Some(Part::Shared) => true,
            Some(_) => !asked(name),
        };
        if unseen {
            titles.entry(name.clone()).or_insert_with(|| part.clone());
        }
    }
    for held in definitions.iter().filter(|d| Part::of(d) == Part::Title) {
        if asked(&held.field_name) && fields.get(&held.field_name).is_some_and(Value::is_object) {
            titles
                .entry(held.field_name.clone())
                .or_insert_with(|| json!({}));
        }
    }
    if !titles.is_empty() {
        fields.insert(WORDS.to_string(), Value::Object(titles));
    }
    Composed {
        fields: Value::Object(fields),
        left_out,
    }
}

/// Whether the words `stored` are what an import made of a record's fields `sent`,
/// whatever the original holds and the type translates since: the names of the
/// fields of which the record has something that is not stored, or the other way
/// round, or `None` for other words. `current` says that `stored` are the words
/// there are now, over which a record is written, and not an old version.
///
/// A record is not stored as it is ([`compose`]): a value that is the same in
/// every language is left out, and whether a link has no title is said only where
/// the original's has one. So a field is as the record says when it is what the
/// record would come to today, or when what is stored of it is the record's; of a
/// field nothing is stored of, the record's value was left out.
pub(crate) fn recorded(
    definitions: &[FieldDefinition],
    original: &Value,
    (stored, current): (&Value, bool),
    sent: &Value,
) -> Option<Vec<String>> {
    /// What `fields` have under a name: the value, and the title beside it. No
    /// title and an empty one are the same, but beside a whole link that is
    /// kept, where no entry says that readers see its own.
    fn kept(fields: &Value, name: &str) -> (Option<Value>, Option<String>) {
        let whole = fields.get(name).filter(|v| !v.is_null()).cloned();
        let title = fields.get(WORDS).and_then(|parts| parts.get(name));
        let title = title.map(|part| title_of(part).to_string());
        match whole {
            Some(whole) => (Some(whole), title),
            None => (None, title.filter(|t| !t.is_empty())),
        }
    }
    fn title_of(value: &Value) -> &str {
        value.get("title").and_then(Value::as_str).unwrap_or("")
    }

    if !sent.is_object() {
        return None;
    }
    let today = compose(definitions, original, current.then_some(stored), sent).fields;
    let names: std::collections::BTreeSet<&String> = [sent, stored, &today]
        .into_iter()
        .flat_map(|fields| parts(Some(fields)).chain(parts(fields.get(WORDS))))
        .map(|(name, _)| name)
        .filter(|name| *name != WORDS)
        .collect();
    let mut differ = Vec::new();
    for name in names {
        let (whole, title) = kept(stored, name);
        if kept(&today, name) == (whole.clone(), title.clone()) {
            continue;
        }
        let same = match (sent.get(name).filter(|v| !v.is_null()), whole, title) {
            (Some(_), None, None) => true,
            (Some(said), None, Some(title)) => title_of(said) == title,
            (Some(said), Some(mut whole), title) => {
                if let (Some(title), Some(link)) = (title, whole.as_object_mut()) {
                    link.remove("title");
                    if !title.is_empty() {
                        link.insert("title".to_string(), title.into());
                    }
                }
                whole == *said
            }
            // The title that the language had for a link which the original did
            // not have at the time.
            (None, None, Some(_)) => current && part_of(definitions, name) == Some(Part::Title),
            (None, ..) => false,
        };
        if !same {
            return None;
        }
        differ.push(name.clone());
    }
    Some(differ)
}

/// What of `words`, an old version of a translation, going back to it does not
/// bring back, by field name: a value of a field that is the original's in every
/// language now or that the type no longer has, and the address of a link whose
/// title alone is translated. A value that `original` or `stored`, the
/// translation now, has anyway is no loss.
pub fn left_behind(
    definitions: &[FieldDefinition],
    original: &Value,
    stored: &Value,
    words: &Value,
) -> Vec<String> {
    let address = |v: Option<&Value>| {
        let mut v = v.cloned().unwrap_or_default();
        if let Some(link) = v.as_object_mut() {
            link.remove("title");
        }
        v
    };
    let mut left = BTreeSet::new();
    for (name, value) in words.as_object().into_iter().flatten() {
        if name == WORDS {
            continue;
        }
        let held = stored.get(name);
        let lost = match part_of(definitions, name) {
            Some(Part::Whole) => false,
            Some(Part::Title) => {
                let of = address(Some(value));
                of != address(original.get(name)) && of != address(held)
            }
            Some(Part::Shared) => Some(value) != original.get(name) && Some(value) != held,
            None => Some(value) != held,
        };
        if lost {
            left.insert(name.clone());
        }
    }
    let held = stored.get(WORDS);
    for (name, part) in parts(words.get(WORDS)) {
        if matches!(part_of(definitions, name), None | Some(Part::Shared))
            && Some(part) != held.and_then(|h| h.get(name))
        {
            left.insert(name.clone());
        }
    }
    left.into_iter().collect()
}

/// `words` without those of a field that is not translated now: what a writer
/// that goes back to them sends. The rest is [`left_behind`].
pub fn declared_words(definitions: &[FieldDefinition], words: &Value) -> Value {
    let translated =
        |name: &str| matches!(part_of(definitions, name), Some(Part::Whole | Part::Title));
    let mut out = words.clone();
    if let Some(fields) = out.as_object_mut() {
        fields.retain(|name, _| name == WORDS || translated(name));
        if let Some(parts) = fields.get_mut(WORDS).and_then(Value::as_object_mut) {
            parts.retain(|name, _| translated(name));
        }
    }
    out
}

/// Make `sent`, what is stored of `old`, a version that is gone back to, say what
/// `old` said of the title of each link that `original` has not got now. Such a
/// title is in no whole link, so a write is not asked about it and would carry
/// on the one of `stored`, the translation as it is. `may_edit` is asked of a
/// field whose title would change: one that may not be changed stays as it is
/// when `old` had none, and is returned when it had another.
pub(crate) fn bring_back_titles(
    definitions: &[FieldDefinition],
    original: &Value,
    (old, stored): (&Value, &Value),
    may_edit: impl Fn(&str) -> bool,
    sent: &mut Value,
) -> Vec<String> {
    let mut refused = Vec::new();
    let links = definitions.iter().filter(|d| {
        matches!(d.field_type, FieldType::Link)
            && Part::of(d) != Part::Shared
            && !original.get(&d.field_name).is_some_and(Value::is_object)
    });
    for link in links {
        let name = link.field_name.as_str();
        let (was, is) = (title_of(old, name), title_of(stored, name));
        if was == is {
            continue;
        }
        if !may_edit(name) {
            if was.is_some() {
                refused.push(name.to_string());
            }
            continue;
        }
        // An entry without a title says that the language has none.
        let part = was.map_or_else(|| json!({}), |title| json!({ "title": title }));
        if let Some(fields) = sent.as_object_mut() {
            let parts = fields.entry(WORDS).or_insert_with(|| json!({}));
            if let Some(parts) = parts.as_object_mut() {
                parts.insert(name.to_string(), part);
            }
        }
    }
    refused
}

/// The fields a translator has something to do for when an original changes from
/// `then` to `now`, in the order of the type: those that are translated, and of
/// a link only its title.
pub fn changed_words(definitions: &[FieldDefinition], then: &Value, now: &Value) -> Vec<String> {
    let title = |v: &Value, name: &str| {
        let title = v.get(name).and_then(|link| link.get("title"));
        title
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    // A field that is missing and one that is null read alike.
    let value = |v: &Value, name: &str| v.get(name).cloned().unwrap_or_default();
    definitions
        .iter()
        .filter(|d| {
            let name = d.field_name.as_str();
            match Part::of(d) {
                Part::Whole => value(then, name) != value(now, name),
                Part::Title => title(then, name) != title(now, name),
                Part::Shared => false,
            }
        })
        .map(|d| d.field_name.clone())
        .collect()
}

/// The fields that readers of `words`, a translation, are shown differently when
/// the original's fields go from `from` to `to`, in the order of the type.
pub fn changed_under(
    definitions: &[FieldDefinition],
    words: &Value,
    from: &Value,
    to: &Value,
) -> Vec<String> {
    let differ: Vec<&FieldDefinition> = definitions
        .iter()
        .filter(|d| from.get(&d.field_name) != to.get(&d.field_name))
        .collect();
    if differ.is_empty() {
        return Vec::new();
    }
    // Only those: a page of history is compared with each language.
    let read = |fields: &Value| {
        let some = differ
            .iter()
            .filter_map(|d| Some((d.field_name.clone(), fields.get(&d.field_name)?.clone())));
        let mut page = Value::Object(some.collect());
        overlay_words(&mut page, words, definitions);
        page
    };
    let (before, after) = (read(from), read(to));
    differ
        .iter()
        .filter(|d| before.get(&d.field_name) != after.get(&d.field_name))
        .map(|d| d.field_name.clone())
        .collect()
}

/// The entries of a value of [`WORDS`].
fn parts(words: Option<&Value>) -> impl Iterator<Item = (&String, &Value)> {
    words.and_then(Value::as_object).into_iter().flatten()
}

/// The refusals of `fields`, the words to store, by the constraints of the
/// original's fields. `before` is what the words were (a first translation
/// starts from the original's own values): a value that stays is not judged.
/// Neither is a value that is missing, since a language may have only a title.
pub(crate) fn refused_values(
    definitions: &[FieldDefinition],
    before: &Value,
    fields: &Value,
) -> Vec<super::field_values::FieldValueError> {
    definitions
        .iter()
        .filter(|d| Part::of(d) == Part::Whole && fields.get(&d.field_name).is_some())
        .flat_map(|d| super::constraints::check(d, Some(before), fields))
        .filter(|e| e.code != super::constraints::REQUIRED)
        .collect()
}

/// The refusal of a record whose values of the fields `names` ([`Composed`]'s
/// `left_out`) are not the original's, though a translation cannot have its own.
pub(crate) fn not_translated(definitions: &[FieldDefinition], names: &[String]) -> anyhow::Error {
    let link = |name: &String| part_of(definitions, name) == Some(Part::Title);
    let (links, shared): (Vec<&String>, Vec<&String>) = names.iter().partition(|n| link(n));
    let list = |names: &[&String]| {
        let names: Vec<String> = names.iter().map(|n| format!("'{n}'")).collect();
        names.join(", ")
    };
    let mut why = Vec::new();
    if !shared.is_empty() {
        why.push(format!(
            "{} is the same in every language, and the record has another value than the \
             original: leave it out",
            list(&shared)
        ));
    }
    if !links.is_empty() {
        why.push(format!(
            "of the link {} only the title is translated, and the record has another address \
             than the original: give the original's",
            list(&links)
        ));
    }
    anyhow::anyhow!(
        "{}, or let the field be translated (its setting '{SETTING}')",
        why.join("; ")
    )
}

/// The longest title an item has.
pub const TITLE_MAX: usize = 255;

/// One write of an item's words in one language.
#[derive(Debug, Clone, Copy)]
pub struct TranslationWrite<'a> {
    /// The item that is translated.
    pub item_id: Uuid,
    /// The language of the words.
    pub language: &'a str,
    /// What becomes of them.
    pub change: TranslationChange<'a>,
    /// Whether readers get the words, and who asks. Words that are copied from
    /// a stored translation, as a clone's are ([`Asked::Copy`]), are stored as
    /// they are, and only an item that cannot be translated at all is refused.
    /// A rule that came after the words were stored must not lose them.
    pub asked: Asked<'a>,
    /// What the writer was shown of the translation: words that are not on the
    /// site and are others refuse the save
    /// ([`DraftUnseen`](super::translation_drafts::DraftUnseen)).
    pub seen: super::translation_drafts::Seen,
    /// The Unix time the words are dated, now when `None`.
    pub at: Option<i64>,
    /// Who wrote them: the author of the version. The site's `system` account
    /// when `None`.
    pub author: Option<Uuid>,
    /// The version of the original the words were made from.
    pub source: Source,
    /// What a record of another site's translation says besides the words; `None`
    /// for every write but an import's.
    pub record: Option<Recorded<'a>>,
}

/// What `trovato import` says of the words it brings: the ids and the dates they
/// had where they come from (`docs/design/import.md`).
///
/// [`TranslationWrite::at`] and [`TranslationWrite::author`] are those of the
/// version, which is dated as the record says. Words the site has already,
/// with these dates and this owner, are written once. What a record says and an
/// item in this language cannot hold refuses the write, where a form or a plugin
/// has it left out.
#[derive(Debug, Clone, Copy)]
pub struct Recorded<'a> {
    /// The id of the translation. One that is stored in this language has it.
    pub id: Uuid,
    /// The id of the version; a new one when `None`.
    pub version: Option<Uuid>,
    /// When the item was first translated, a Unix timestamp.
    pub created: i64,
    /// Whose the translation is.
    pub owner: Uuid,
    /// The version's log message.
    pub log: Option<&'a str>,
}

impl TranslationWrite<'_> {
    /// Whether the words are another item's, stored as they are.
    pub fn is_copy(&self) -> bool {
        matches!(self.asked, Asked::Copy)
    }
}

/// Which version of the original a write's words were made from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// The one that is current.
    Current,
    /// The one on the translator's screen; the current one when this is no
    /// version of the original.
    ///
    /// A save of the words as they are says that they still fit it, when what a
    /// translator translates changed since the version they were made from.
    Shown(Uuid),
    /// Going back: what `version`, an old version of the translation, was made
    /// from, as it says, also when it does not say or that version is gone.
    Version {
        /// The version whose words come back.
        version: Uuid,
        /// What it was made from.
        source: Option<Uuid>,
    },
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
    /// These words are an old version of a translation that is stored, which stays
    /// as it is: its history as another site had it. For a [`Recorded`] write
    /// alone.
    Past {
        /// The title.
        title: &'a str,
        /// The fields, by name.
        fields: &'a Value,
        /// Whether the version was published.
        status: i16,
    },
    /// The language is taken away from readers. Its words stay, in a version
    /// that is not published, and a draft that waits goes on waiting.
    Remove,
}

/// What a [`TranslationWrite`] did.
#[derive(Debug, Clone)]
pub struct TranslationWritten {
    /// Whether a version was made: `true` also for one that changes no word, but
    /// says that they still fit the original, or whose they are.
    pub made: bool,
    /// The words as the write left them, a draft's too; `None` once the
    /// language is removed.
    pub translation: Option<ItemTranslation>,
    /// Whether readers are shown something else than before: `false` for a
    /// draft, for a save of the same title and fields, and for a removal that
    /// found nothing.
    pub changed: bool,
    /// Whether the words are a draft, of which nobody is told.
    pub draft: bool,
    /// The items the words of a [`Recorded`] write name, which are not looked up
    /// here: a later record may bring one.
    pub links: Vec<super::field_values::LinkTarget>,
    /// The fields of which a [`TranslationChange::Past`] had a value of its own
    /// that is not kept, because it is the same in every language.
    pub left_out: Vec<String>,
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
    } else if !translatable(original.kind) {
        Some(TranslationRefused::Kind)
    } else if !known {
        Some(TranslationRefused::Language)
    } else if original.language == language {
        Some(TranslationRefused::OwnLanguage)
    } else if title.trim().is_empty() {
        Some(TranslationRefused::Title)
    } else if title.chars().count() > TITLE_MAX {
        Some(TranslationRefused::LongTitle)
    } else if !(fields.is_object() || fields.is_null()) {
        Some(TranslationRefused::Fields)
    } else if !storable(title) {
        Some(TranslationRefused::UnstorableTitle)
    } else if !all_storable(fields) {
        Some(TranslationRefused::UnstorableFields)
    } else {
        None
    }
}

/// Whether the database can hold every name and every text in `value`.
fn all_storable(value: &Value) -> bool {
    match value {
        Value::String(text) => storable(text),
        Value::Array(values) => values.iter().all(all_storable),
        Value::Object(values) => values
            .iter()
            .all(|(name, value)| storable(name) && all_storable(value)),
        Value::Null | Value::Bool(_) | Value::Number(_) => true,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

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

    /// A link whose title is said not to be translated any more is not stored,
    /// so an address of its own that came with it is named as left out, unless
    /// the item or the translation has that address already.
    #[test]
    fn an_address_that_is_not_stored_is_named() {
        let definitions: Vec<FieldDefinition> = serde_json::from_value(json!([
            { "field_name": "map", "label": "Map", "field_type": "Link" }
        ]))
        .unwrap();
        let original = json!({ "map": { "uri": "/map", "title": "Map" } });
        let held = json!({ "map": { "uri": "/mappa", "title": "Mappa" } });
        let sent =
            |uri: &str| json!({ "map": { "uri": uri, "title": "Pianta" }, (WORDS): { "map": {} } });
        for (uri, stored, named) in [
            ("/pianta", None, true),
            ("/pianta", Some(&held), true),
            ("/map", None, false),
            ("/mappa", Some(&held), false),
        ] {
            let made = compose(&definitions, &original, stored, &sent(uri));
            assert_eq!(!made.left_out.is_empty(), named, "{uri}: {made:?}");
        }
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
            (
                ask(Some(&page), true, "it", "T\0", json!({})),
                Some(TranslationRefused::UnstorableTitle),
            ),
            (
                ask(
                    Some(&page),
                    true,
                    "it",
                    "T",
                    json!({ "a": [{ "b": "\0" }] }),
                ),
                Some(TranslationRefused::UnstorableFields),
            ),
            (
                ask(Some(&page), true, "it", "T", json!({ "a": { "\0": 1 } })),
                Some(TranslationRefused::UnstorableFields),
            ),
            (ask(Some(&page), true, "it", "T", json!({})), None),
            (ask(Some(&page), true, "it", "T", Value::Null), None),
        ] {
            assert_eq!(got, want);
        }
    }
}
