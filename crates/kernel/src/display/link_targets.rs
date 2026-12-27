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
//! fields: nothing of it is drawn, not its own text either.

use std::collections::{BTreeSet, HashMap};

use serde_json::Value;
use trovato_sdk::types::{FieldDefinition, FieldType};
use uuid::Uuid;

use crate::content::field_value::link_target;
use crate::models::UrlAlias;
use crate::models::stage::LIVE_STAGE_ID;
use crate::state::AppState;
use crate::tap::UserContext;

/// An item a link leads to.
#[derive(Debug)]
struct Target {
    /// Where it is, in the page's language.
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

fn link_fields(definitions: &[FieldDefinition]) -> impl Iterator<Item = &str> {
    definitions
        .iter()
        .filter(|d| matches!(d.field_type, FieldType::Link))
        .map(|d| d.field_name.as_str())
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
        // The page is drawn again when one of them changes, one that is not
        // shown now included.
        for id in ids {
            crate::edge_cache::tags::record_item(*id);
        }
        let ids: Vec<Uuid> = ids.iter().copied().collect();
        let items = match state.items().load_many(&ids).await {
            Ok(items) => items,
            Err(e) => {
                tracing::warn!(error = %e, "failed to load the items links name");
                return Self::default();
            }
        };
        let allowed = state.items().access_batch(&items, "view", viewer).await;
        let shown: Vec<_> = items
            .into_iter()
            .zip(allowed)
            .filter_map(|(item, allowed)| allowed.then_some(item))
            .collect();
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
            && state.is_plugin_enabled("trovato_content_translation")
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
                    (item.id, Target { address, title })
                })
                .collect(),
        )
    }

    /// Give each link of `fields` to an item its address, and a text when it has
    /// none, and take out each link to an item that is not shown.
    pub(crate) fn settle(&self, fields: &mut Value, definitions: &[FieldDefinition]) {
        let Some(fields) = fields.as_object_mut() else {
            return;
        };
        for name in link_fields(definitions) {
            let keep = match fields.get_mut(name) {
                Some(Value::Array(values)) => {
                    values.retain_mut(|value| self.settle_one(value));
                    !values.is_empty()
                }
                Some(value) => self.settle_one(value),
                None => continue,
            };
            if !keep {
                fields.remove(name);
            }
        }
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
        let untitled = link
            .get("title")
            .and_then(Value::as_str)
            .is_none_or(|title| title.trim().is_empty());
        if untitled {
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
