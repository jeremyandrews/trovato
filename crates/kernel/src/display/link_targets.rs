//! The items `Link` fields name, as a page prints them (BG15 part 18).
//!
//! A `Link` value names either an address (`uri`) or an item of the site
//! (`target_item`). The item's address is not stored with the link, so what is
//! drawn is read here: [`LinkTargets::settle`] turns each such value into one
//! with a `uri`, the address the item has now in the page's language, before
//! anything else reads the fields. The looks, the plan and the templates then
//! know one shape of link only.
//!
//! A link to an item the viewer may not view, or to none, is taken out of the
//! fields: nothing of it is drawn, not its own text either. The JSON API shows an
//! item's fields the same way ([`settle_items`]); a tool, whose caller may write
//! back what it reads, and a gather, whose rows a listing settles when it draws
//! them, get the values that are left as they are stored ([`drop_hidden`]).

use std::collections::{BTreeSet, HashMap, HashSet};

use serde_json::{Map, Value};
use trovato_sdk::types::{FieldDefinition, FieldType};
use uuid::Uuid;

use crate::content::ItemService;
use crate::content::constraints::is_empty;
use crate::content::field_value::{form_values, link_target};
use crate::models::stage::LIVE_STAGE_ID;
use crate::models::{Item, UrlAlias};
use crate::state::AppState;
use crate::tap::UserContext;

/// An item a link leads to.
#[derive(Debug)]
struct Target {
    /// Where it is in the page's language, behind that language's prefix, as
    /// every other address the front end draws.
    address: String,
    /// What it is called there: the text of a link without one of its own.
    title: String,
}

/// The items a page's `Link` fields name that its viewer may view.
#[derive(Debug, Default)]
pub(crate) struct LinkTargets(HashMap<Uuid, Target>);

/// Add the items the `Link` fields of `fields` name to `ids`.
pub(crate) fn named(fields: &Value, definitions: &[FieldDefinition], ids: &mut BTreeSet<Uuid>) {
    for name in link_fields(definitions) {
        match fields.get(name) {
            Some(Value::Array(values)) => ids.extend(values.iter().filter_map(link_target)),
            Some(value) => ids.extend(link_target(value)),
            None => {}
        }
    }
}

/// The names of the `Link` fields among `definitions`.
pub(crate) fn link_fields(definitions: &[FieldDefinition]) -> impl Iterator<Item = &str> {
    definitions
        .iter()
        .filter(|d| matches!(d.field_type, FieldType::Link))
        .map(|d| d.field_name.as_str())
}

/// The fields of each of `items` with every link to an item settled for
/// `viewer`, in one batch for all of them.
pub(crate) async fn settle_items(
    state: &AppState,
    viewer: &UserContext,
    items: &mut [Item],
    language: &str,
) {
    let types = state.content_types();
    let definitions: Vec<Vec<FieldDefinition>> = items
        .iter()
        .map(|item| {
            types
                .get(&item.item_type)
                .map_or_else(Vec::new, |t| t.fields)
        })
        .collect();
    let mut ids = BTreeSet::new();
    for (item, definitions) in items.iter().zip(&definitions) {
        named(&item.fields, definitions, &mut ids);
    }
    if ids.is_empty() {
        return;
    }
    let targets = LinkTargets::load(state, viewer, &ids, language).await;
    for (item, definitions) in items.iter_mut().zip(&definitions) {
        targets.settle(&mut item.fields, definitions);
    }
}

/// Take out of the fields of `item` every link to an item `viewer` may not
/// view, or to none, and leave the rest as they are stored.
pub(crate) async fn without_hidden(state: &AppState, viewer: &UserContext, item: &mut Item) {
    let Some(definitions) = state.content_types().get(&item.item_type).map(|t| t.fields) else {
        return;
    };
    let mut ids = BTreeSet::new();
    named(&item.fields, &definitions, &mut ids);
    if ids.is_empty() {
        return;
    }
    let shown = viewable(state.items(), viewer, &ids).await;
    drop_hidden(&mut item.fields, &definitions, &shown);
}

/// Which of the items `ids` `viewer` may view, in a fixed number of statements.
/// None when they cannot be read.
pub(crate) async fn viewable(
    items: &ItemService,
    viewer: &UserContext,
    ids: &BTreeSet<Uuid>,
) -> HashSet<Uuid> {
    let shown = shown_items(items, viewer, ids).await;
    shown.into_iter().map(|item| item.id).collect()
}

/// [`viewable`], for a caller that says so when the items cannot be read.
pub(crate) async fn try_viewable(
    items: &ItemService,
    viewer: &UserContext,
    ids: &BTreeSet<Uuid>,
) -> anyhow::Result<HashSet<Uuid>> {
    let shown = try_shown_items(items, viewer, ids).await?;
    Ok(shown.into_iter().map(|item| item.id).collect())
}

/// Take out of `fields` every link to an item that is not in `shown`.
pub(crate) fn drop_hidden(
    fields: &mut Value,
    definitions: &[FieldDefinition],
    shown: &HashSet<Uuid>,
) {
    each_link(fields, definitions, |value| {
        link_target(value).is_none_or(|id| shown.contains(&id))
    });
}

/// Put back into `sent`, the fields a write gives, the links of `stored` that its
/// writer may not open, so that a save loses none they were not told of: a field
/// left out or sent as they read it is as it is stored, and one sent otherwise has
/// those links after what is sent. A field of one value has room for no second: a
/// value sent for it takes its place, and an empty one leaves it.
pub(crate) async fn keep_hidden(
    items: &ItemService,
    writer: &UserContext,
    definitions: &[FieldDefinition],
    stored: &Map<String, Value>,
    sent: &mut Map<String, Value>,
) {
    let linking: Vec<(&FieldDefinition, &Value)> = definitions
        .iter()
        .filter(|d| matches!(d.field_type, FieldType::Link))
        .filter_map(|d| Some((d, stored.get(&d.field_name)?)))
        .filter(|(d, value)| sent.get(&d.field_name) != Some(value))
        .collect();
    let named: BTreeSet<Uuid> = linking
        .iter()
        .flat_map(|(_, value)| form_values(Some(value)))
        .filter_map(link_target)
        .collect();
    if named.is_empty() {
        return;
    }
    // One that is gone is hidden from nobody, and the save would be refused for it.
    // When the items cannot be read, every one is kept.
    let hidden: HashSet<Uuid> = match items.load_many(&Vec::from_iter(named.clone())).await {
        Ok(found) => {
            let allowed = items.access_batch(&found, "view", writer).await;
            let found = found.into_iter().zip(allowed);
            found
                .filter_map(|(item, allowed)| (!allowed).then_some(item.id))
                .collect()
        }
        Err(e) => {
            tracing::warn!(error = %e, "failed to load the items a comment's links name");
            named.into_iter().collect()
        }
    };
    let is_hidden = |value: &&Value| link_target(value).is_some_and(|id| hidden.contains(&id));
    for (field, before) in linking {
        let held = form_values(Some(before));
        if !held.iter().any(is_hidden) {
            continue;
        }
        let mut given: Vec<Value> = form_values(sent.get(&field.field_name))
            .into_iter()
            .filter(|value| !is_empty(Some(value)))
            .cloned()
            .collect();
        let as_read = held.iter().filter(|value| !is_hidden(value));
        if !sent.contains_key(&field.field_name) || given.iter().eq(as_read.copied()) {
            sent.insert(field.field_name.clone(), before.clone());
            continue;
        }
        if field.cardinality == 1 && !given.is_empty() {
            continue;
        }
        for kept in held.iter().filter(|value| is_hidden(value)) {
            if !given.iter().any(|v| link_target(v) == link_target(kept)) {
                given.push((*kept).clone());
            }
        }
        sent.insert(field.field_name.clone(), Value::Array(given));
    }
}

/// `fields` for a reader who is to know what `viewer` is shown and not what it
/// leads to: each link to an item has the text a page prints, its own or else the
/// item's title in the item's own language, and no item. One to an item `viewer`
/// may not view, or to none, is taken out.
pub(crate) async fn as_texts(
    items: &ItemService,
    viewer: &UserContext,
    fields: &mut Value,
    definitions: &[FieldDefinition],
) {
    let mut ids = BTreeSet::new();
    named(fields, definitions, &mut ids);
    let titles: HashMap<Uuid, String> = if ids.is_empty() {
        HashMap::new()
    } else {
        shown_items(items, viewer, &ids)
            .await
            .into_iter()
            .map(|item| (item.id, item.title))
            .collect()
    };
    each_link(fields, definitions, |value| {
        let target = link_target(value);
        let Some(link) = value.as_object_mut() else {
            return true;
        };
        if let Some(id) = target {
            let Some(title) = titles.get(&id) else {
                return false;
            };
            if is_untitled(link) {
                link.insert("title".to_string(), Value::String(title.clone()));
            }
        }
        // One that names an item in a way a write refuses leads nowhere.
        link.remove("target_item").is_none() || target.is_some() || link.contains_key("uri")
    });
}

/// Whether a link has no text of its own.
fn is_untitled(link: &serde_json::Map<String, Value>) -> bool {
    link.get("title")
        .and_then(Value::as_str)
        .is_none_or(|title| title.trim().is_empty())
}

/// The items `ids` that `viewer` may view, none when they cannot be read.
async fn shown_items(items: &ItemService, viewer: &UserContext, ids: &BTreeSet<Uuid>) -> Vec<Item> {
    try_shown_items(items, viewer, ids)
        .await
        .unwrap_or_else(|e| {
            tracing::warn!(error = %e, "failed to load the items links name");
            Vec::new()
        })
}

/// The items `ids` that `viewer` may view.
async fn try_shown_items(
    items: &ItemService,
    viewer: &UserContext,
    ids: &BTreeSet<Uuid>,
) -> anyhow::Result<Vec<Item>> {
    // The page is drawn again when one of them changes, one that is not shown
    // now included.
    for id in ids {
        crate::edge_cache::tags::record_item(*id);
    }
    let ids: Vec<Uuid> = ids.iter().copied().collect();
    let found = items.load_many(&ids).await?;
    let allowed = items.access_batch(&found, "view", viewer).await;
    Ok(found
        .into_iter()
        .zip(allowed)
        .filter_map(|(item, allowed)| allowed.then_some(item))
        .collect())
}

/// Give each value of the `Link` fields of `fields` to `keep`, and take out
/// those it says no to.
fn each_link(
    fields: &mut Value,
    definitions: &[FieldDefinition],
    keep: impl Fn(&mut Value) -> bool,
) {
    let Some(fields) = fields.as_object_mut() else {
        return;
    };
    for name in link_fields(definitions) {
        let kept = match fields.get_mut(name) {
            Some(Value::Array(values)) if !values.is_empty() => {
                values.retain_mut(&keep);
                !values.is_empty()
            }
            Some(Value::Array(_)) | None => continue,
            Some(value) => keep(value),
        };
        if !kept {
            fields.remove(name);
        }
    }
}

/// `fields` with every link to an item settled for `viewer`, `None` when they
/// name none, which costs no statement.
pub(crate) async fn settled(
    state: &AppState,
    viewer: &UserContext,
    fields: &Value,
    definitions: &[FieldDefinition],
    language: &str,
) -> Option<Value> {
    let mut ids = BTreeSet::new();
    named(fields, definitions, &mut ids);
    if ids.is_empty() {
        return None;
    }
    let targets = LinkTargets::load(state, viewer, &ids, language).await;
    let mut fields = fields.clone();
    targets.settle(&mut fields, definitions);
    Some(fields)
}

impl LinkTargets {
    /// Read the items `ids` that `viewer` may view: the items, the decisions,
    /// their addresses and, in a language other than the site's own, their
    /// titles in it, each in a fixed number of statements. None for no ids.
    ///
    /// A read that fails leaves its links undrawn, or, for a title, in the
    /// item's own language.
    pub(crate) async fn load(
        state: &AppState,
        viewer: &UserContext,
        ids: &BTreeSet<Uuid>,
        language: &str,
    ) -> Self {
        if ids.is_empty() {
            return Self::default();
        }
        let shown = shown_items(state.items(), viewer, ids).await;
        if shown.is_empty() {
            return Self::default();
        }

        let sources: Vec<String> = shown.iter().map(|i| format!("/item/{}", i.id)).collect();
        let mut aliases =
            UrlAlias::canonical_aliases_for(state.db(), &sources, LIVE_STAGE_ID, language)
                .await
                .unwrap_or_else(|e| {
                    tracing::warn!(error = %e, "failed to read the addresses links lead to");
                    HashMap::new()
                });
        // Only the content translation plugin has the table.
        let mut titles = HashMap::new();
        if language != state.default_language()
            && state.is_plugin_enabled(crate::plugin::names::CONTENT_TRANSLATION)
        {
            let shown: Vec<Uuid> = shown.iter().map(|i| i.id).collect();
            titles = state
                .items()
                .translated_titles_for(&shown, language)
                .await
                .unwrap_or_else(|e| {
                    tracing::warn!(error = %e, "failed to read the titles of the items links name");
                    HashMap::new()
                });
        }
        let prefix = state.languages().prefix(language);
        Self(
            shown
                .into_iter()
                .zip(sources)
                .map(|(item, source)| {
                    let title = titles
                        .remove(&item.id)
                        .map(|(translated, _)| translated)
                        .filter(|title| !title.is_empty())
                        .unwrap_or(item.title);
                    let address = aliases.remove(&source).unwrap_or(source);
                    let address = format!("{prefix}{address}");
                    (item.id, Target { address, title })
                })
                .collect(),
        )
    }

    /// Give each link of `fields` to an item its address, and a text when it has
    /// none, and take out each link to an item that is not shown.
    pub(crate) fn settle(&self, fields: &mut Value, definitions: &[FieldDefinition]) {
        each_link(fields, definitions, |value| self.settle_one(value));
    }

    /// Settle one value, saying whether there is still a link to draw.
    fn settle_one(&self, value: &mut Value) -> bool {
        let Some(id) = link_target(value) else {
            return true;
        };
        let (Some(target), Some(link)) = (self.0.get(&id), value.as_object_mut()) else {
            return false;
        };
        link.remove("target_item");
        link.insert("uri".to_string(), Value::String(target.address.clone()));
        if is_untitled(link) {
            link.insert("title".to_string(), Value::String(target.title.clone()));
        }
        true
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)] // A failed unwrap is the test's failure.
mod tests {
    use super::*;
    use serde_json::json;

    fn definitions() -> Vec<FieldDefinition> {
        serde_json::from_value(json!([
            { "field_name": "one", "field_type": "Link", "label": "One" },
            { "field_name": "many", "field_type": "Link", "label": "Many" },
            { "field_name": "text", "field_type": "TextLong", "label": "Text" },
        ]))
        .unwrap()
    }

    #[test]
    fn a_link_to_a_shown_item_gets_its_address_and_one_to_another_goes() {
        let (shown, hidden) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let targets = LinkTargets(HashMap::from([(
            shown,
            Target {
                address: "/here".to_string(),
                title: "Here".to_string(),
            },
        )]));
        let mut fields = json!({
            "one": { "target_item": hidden, "title": "Secret" },
            "many": [
                { "target_item": shown, "new_tab": true },
                { "target_item": hidden },
                { "target_item": shown, "title": "Mine" },
                { "uri": "/plain", "title": "Plain" },
            ],
            // Not a link field: whatever it holds is its own.
            "text": { "target_item": shown },
        });
        let mut ids = BTreeSet::new();
        named(&fields, &definitions(), &mut ids);
        assert_eq!(ids, BTreeSet::from([shown, hidden]));
        targets.settle(&mut fields, &definitions());
        assert_eq!(
            fields,
            json!({
                "many": [
                    { "uri": "/here", "title": "Here", "new_tab": true },
                    { "uri": "/here", "title": "Mine" },
                    { "uri": "/plain", "title": "Plain" },
                ],
                "text": { "target_item": shown },
            })
        );
    }
}
