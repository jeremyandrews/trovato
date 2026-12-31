//! The fields a comment type adds, on the comment forms, pages and API (BG11
//! part 10).
//!
//! Every comment form asks here for the elements of its comment type's own
//! fields and for what a submission says of them ([`FieldForm`]); every page
//! and answer that shows comments asks for their values and their markup
//! ([`shown`]). Which fields those are is `content::comment_fields`; the
//! widgets, the checks and the looks are those of any item's fields. A comment
//! type with no field of its own costs none of them a statement.

use std::collections::{BTreeSet, HashMap};

use serde_json::{Map, Value};
use tower_sessions::Session;
use trovato_sdk::types::{ContentTypeDefinition, FieldDefinition, FieldType};
use uuid::Uuid;

use crate::content::FieldMode;
use crate::content::comment_fields;
use crate::content::comment_kind::{CommentFields, CommentItem};
use crate::content::field_value::{form_link_new_tab, form_link_title, form_text, is_truthy};
use crate::content::submission::{
    PostedForm, build_item_fields_with_kinds, is_visible, permitted_text_formats,
};
use crate::display::{lens, link_targets, listing};
use crate::form::{Form, FormElement, FormState, ValidationError};
use crate::state::AppState;
use crate::tap::UserContext;

/// The attribute of a comment form that asks for more than a subject and a
/// body: `comment-post.js` leaves its submission to the browser.
const HAS_FIELDS: &str = "data-comment-fields";

/// The weight of the first field a comment type adds: after the subject (0) and
/// the body (1).
const FIRST_WEIGHT: i32 = 2;

/// The weight of the last field a comment type may add: before the buttons.
const LAST_WEIGHT: i32 = 98;

/// What a form's own element between the body and the buttons weighs more once
/// there are fields to show before it.
const PAST_THE_FIELDS: i32 = 200;

/// `item_type`'s definition with the fields it adds alone; `None` when it adds
/// none. A type that cannot be read adds none, and says so in the log.
async fn definition_of(state: &AppState, item_type: &str) -> Option<ContentTypeDefinition> {
    match state.content_types().get_or_load(item_type).await {
        Ok(found) => found.and_then(comment_fields::extra_definition),
        Err(e) => {
            tracing::error!(error = %e, item_type, "failed to read a comment type");
            None
        }
    }
}

/// The fields a comment type adds, for one viewer's form: a new comment's or
/// an edit's.
pub(crate) struct FieldForm {
    item_type: String,
    /// The fields, `None` when the type adds none.
    definition: Option<ContentTypeDefinition>,
    modes: HashMap<String, FieldMode>,
    /// What the comment edited holds, without the links the viewer may not see, now or
    /// when the form posted was drawn.
    stored: Option<Map<String, Value>>,
    /// The links an edit form shows, or showed when it was drawn as posted. One that
    /// comes back as it was shown, or empty where none was, is no change.
    links: Map<String, Value>,
    /// What the server kept of the form `posted` when it was drawn for the viewer:
    /// `None` when nothing was posted, it is not theirs or it could not be read.
    drawn: Option<FormState>,
}

/// The entry of a form's saved state that holds its [`FieldForm::links`].
const LINKS: &str = "comment_links";

impl FieldForm {
    /// The fields a new comment of `item_type` asks `viewer` for, or asked them for
    /// when the form was drawn as `posted`.
    pub(crate) async fn of_new(
        state: &AppState,
        viewer: &UserContext,
        item_type: &str,
        posted: Option<&PostedForm>,
    ) -> Self {
        Self::open(state, viewer, item_type, None, posted).await
    }

    /// The fields the edit form of `comment` shows `viewer`, or showed them when it
    /// was drawn as `posted`: none to fill in when that is not known.
    pub(crate) async fn of_edit(
        state: &AppState,
        viewer: &UserContext,
        comment: &CommentItem,
        posted: Option<&PostedForm>,
    ) -> Self {
        let stored = Some(comment.fields.clone());
        Self::open(state, viewer, &comment.item_type, stored, posted).await
    }

    async fn open(
        state: &AppState,
        viewer: &UserContext,
        item_type: &str,
        mut stored: Option<Map<String, Value>>,
        posted: Option<&PostedForm>,
    ) -> Self {
        let mut definition = definition_of(state, item_type).await;
        let mut modes = HashMap::new();
        let mut links = Map::new();
        let drawn = match posted {
            Some(posted) => {
                let build_id = posted.get("_form_build_id").unwrap_or_default();
                state.forms().recall(build_id, viewer.id).await
            }
            None => None,
        };
        if let (Some(definition), Some(stored)) = (&definition, &mut stored) {
            let held = Value::Object(stored.clone());
            let hidden =
                link_targets::hidden_in(state.items(), viewer, &definition.fields, &held).await;
            stored.retain(|name, _| !hidden.contains(name));
            let named: Vec<&str> = link_targets::link_fields(&definition.fields).collect();
            links = match &drawn {
                Some(drawn) => drawn.extra.get(LINKS).and_then(Value::as_object).cloned(),
                None => None,
            }
            .unwrap_or_else(|| {
                let shown = stored
                    .iter()
                    .filter(|(name, _)| named.contains(&name.as_str()));
                shown
                    .map(|(name, value)| (name.clone(), value.clone()))
                    .collect()
            });
            stored.retain(|name, _| links.contains_key(name) || !named.contains(&name.as_str()));
        }
        if let Some(definition) = &mut definition {
            let names: Vec<String> = definition
                .fields
                .iter()
                .map(|f| f.field_name.clone())
                .collect();
            let items = state.items();
            let may_view = items
                .field_access_decisions(viewer, item_type, &names, "view")
                .await;
            let may_edit = items
                .field_access_decisions(viewer, item_type, &names, "edit")
                .await;
            modes = names
                .into_iter()
                .map(|name| {
                    let mode = FieldMode::from_decisions(
                        may_view.get(&name).copied().unwrap_or(true),
                        may_edit.get(&name).copied().unwrap_or(true),
                        stored.is_none(),
                    );
                    (name, mode)
                })
                .collect();
            // A comment from before a field was required can be edited without
            // it: a value it never had is not asked for now. Nor is one the
            // viewer is not shown, which looks the same.
            if let Some(stored) = &stored {
                for field in &mut definition.fields {
                    field.required &= stored.contains_key(&field.field_name);
                }
                // A field the form posted did not offer is not left empty in it, and
                // must not look so when the form is drawn again: it is shown only.
                for (name, mode) in &mut modes {
                    if posted.is_some()
                        && *mode == FieldMode::Editable
                        && !offered(drawn.as_ref(), name)
                    {
                        *mode = FieldMode::ReadOnly;
                    }
                }
            }
        }
        Self {
            item_type: item_type.to_string(),
            definition,
            modes,
            stored,
            links,
            drawn,
        }
    }

    /// The comment type the form is of.
    pub(crate) fn item_type(&self) -> &str {
        &self.item_type
    }

    /// `form` with the fields after its body, showing what is stored or, on a
    /// form shown again, what was `posted`.
    pub(crate) async fn add_to(
        &self,
        state: &AppState,
        session: &Session,
        viewer: &UserContext,
        form: Form,
        posted: Option<&PostedForm>,
    ) -> Form {
        let Some(definition) = &self.definition else {
            return form;
        };
        let stored = self.stored.clone().map(Value::Object);
        let mut fields = Form::new("comment_fields").elements(
            super::item_form::field_elements(
                state,
                session,
                viewer,
                definition,
                self.modes.clone(),
                stored.as_ref(),
                posted,
            )
            .await,
        );
        if let Some(posted) = posted {
            super::item_form::redisplay(&mut fields, posted);
        }
        let elements: Vec<(String, FormElement)> = fields
            .elements
            .into_iter()
            .map(|(name, element)| {
                // In the type's order.
                let weight = element.weight.saturating_add(FIRST_WEIGHT).min(LAST_WEIGHT);
                (name, element.weight(weight))
            })
            .collect();
        if elements.is_empty() {
            return form;
        }
        after_the_body(form.attribute(HAS_FIELDS, ""), elements)
    }

    /// Whether `element` of the form is of one of the fields.
    pub(crate) fn holds(&self, element: &str) -> bool {
        self.definition.iter().flat_map(|d| &d.fields).any(|field| {
            element
                .strip_prefix(field.field_name.as_str())
                .is_some_and(|rest| rest.is_empty() || rest.starts_with(['[', '_']))
        })
    }

    /// What the form's saved state says of it, for the "Add another" of a field
    /// that holds several values, and for the save which links it shows.
    pub(crate) fn state(&self) -> HashMap<String, Value> {
        let mut state = HashMap::new();
        if self.definition.is_some() {
            let of_type = comment_fields::COMMENT_TYPE_SETTING.to_string();
            state.insert(of_type, Value::String(self.item_type.clone()));
        }
        if self.stored.is_some() {
            state.insert(LINKS.to_string(), Value::Object(self.links.clone()));
        }
        state
    }

    /// Whether `posted` leaves `field`, a link of an edit form, as it was drawn. It is
    /// compared with what the form showed, not with what is stored now, so a typed
    /// guess is answered alike whatever is there.
    fn as_drawn(&self, field: &FieldDefinition, posted: &PostedForm) -> bool {
        let (Some(stored), FieldType::Link) = (&self.stored, &field.field_type) else {
            return false;
        };
        let name = &field.field_name;
        let shown = self.links.get(name);
        let text = |name: &str| posted.get(name).unwrap_or_default().trim().to_string();
        let (address, drawn) = (text(name), form_text(&field.field_type, shown));
        // No address is no link, whatever else is said of it, and takes away only the
        // one that was shown.
        if address.is_empty() {
            return drawn.trim().is_empty() || stored.get(name) != shown;
        }
        address == drawn.trim()
            && text(&format!("{name}_title")) == form_link_title(shown).trim()
            && posted
                .get(&format!("{name}_new_tab"))
                .is_some_and(is_truthy)
                == form_link_new_tab(shown)
    }

    /// The links the edit form shows, or showed when it was drawn: a save that changes
    /// the text alone of one leaves it a link to its item, whatever became of that.
    pub(crate) fn links(&self) -> &Map<String, Value> {
        &self.links
    }

    /// Remember that the form in `drawn` was saved with `values` ([`Self::read`]): posted
    /// again, it is compared with the links it was saved with.
    pub(crate) async fn saved(self, state: &AppState, mut drawn: FormState, values: CommentFields) {
        let (Some(definition), Some(values)) = (&self.definition, values) else {
            return;
        };
        let mut links = self.links.clone();
        for name in link_targets::link_fields(&definition.fields) {
            match values.get(name) {
                Some(Value::Null) => links.remove(name),
                Some(value) => links.insert(name.to_string(), value.clone()),
                None => None,
            };
        }
        if links == self.links {
            return;
        }
        drawn.extra.insert(LINKS.to_string(), Value::Object(links));
        let kept = state.forms().save_state(&drawn.form_build_id, &drawn).await;
        if let Err(e) = kept {
            tracing::error!(error = %e, "failed to keep the links a comment form was saved with");
        }
    }

    /// The value `posted` gives each field the form offered to be filled in, a
    /// null for one left empty. A value for any other field is not read, as on
    /// an item's form, nor one its condition hides, nor a link left as it was drawn
    /// ([`Self::as_drawn`]).
    ///
    /// # Errors
    ///
    /// What is wrong with each value, beside its field.
    pub(crate) async fn read(
        &self,
        state: &AppState,
        viewer: &UserContext,
        posted: &PostedForm,
    ) -> Result<CommentFields, Vec<ValidationError>> {
        let Some(mut definition) = self.definition.clone() else {
            return Ok(None);
        };
        // The fields as the form was built: one that is on the type since then
        // was not asked for, and is not read as left empty. A form that is not
        // this viewer's is refused as a whole after this.
        let offered: Vec<String> = definition
            .fields
            .iter()
            .map(|f| f.field_name.clone())
            .filter(|name| offered(self.drawn.as_ref(), name))
            .filter(|name| self.modes.get(name) == Some(&FieldMode::Editable))
            .collect();
        // A link whose text alone was changed still names the item it was shown with,
        // which may be hidden by now.
        let mut stored = self.stored.clone();
        if let Some(stored) = &mut stored {
            stored.extend(self.links.clone());
        }
        definition
            .fields
            .retain(|field| !self.as_drawn(field, posted));
        let shown = |f: &&FieldDefinition| {
            offered.contains(&f.field_name)
                && is_visible(f, &definition, stored.as_ref(), &offered, Some(posted))
        };
        let sent: Vec<String> = definition
            .fields
            .iter()
            .filter(shown)
            .map(|f| f.field_name.clone())
            .collect();
        let mut built = build_item_fields_with_kinds(
            stored.as_ref(),
            &definition,
            &offered,
            posted,
            &permitted_text_formats(viewer),
            state.field_kinds(),
        )?;
        Ok(Some(
            sent.into_iter()
                .map(|name| {
                    let value = built.remove(&name).unwrap_or(Value::Null);
                    (name, value)
                })
                .collect(),
        ))
    }

    /// `values`, a JSON request's, as `tap_form_validate` is sent a form's: with
    /// those of `sent` for the fields the form would offer.
    pub(crate) fn as_posted(&self, sent: &CommentFields, values: &mut Value) {
        let Some(values) = values.as_object_mut() else {
            return;
        };
        let offered = |name: &str| self.modes.get(name) == Some(&FieldMode::Editable);
        let stored = self.stored.iter().flatten();
        for (name, value) in stored.chain(sent.iter().flatten()) {
            if offered(name) {
                values.insert(name.clone(), value.clone());
            }
        }
    }
}

/// Whether the form `drawn` had the field `name` to fill in.
fn offered(drawn: Option<&FormState>, name: &str) -> bool {
    drawn.is_some_and(|drawn| drawn.rendered_fields.iter().any(|field| field == name))
}

/// `form` with `elements` after its subject and body: whatever it has between
/// them and its buttons (the moderation form's status) comes after them. A form
/// of a type that adds nothing is never here, and keeps its order.
fn after_the_body(mut form: Form, elements: Vec<(String, FormElement)>) -> Form {
    for element in form.elements.values_mut() {
        if (FIRST_WEIGHT..=LAST_WEIGHT).contains(&element.weight) {
            element.weight += PAST_THE_FIELDS;
        }
    }
    form.elements(elements)
}

/// What a page shows of the fields a comment's type adds.
#[derive(Debug, Clone, Default)]
pub(crate) struct Shown {
    /// The values the viewer may see, by field name.
    pub(crate) fields: Map<String, Value>,
    /// Them, through the display settings of the comment's type; empty for none.
    pub(crate) html: String,
}

/// The comments of a page, in order, with what drawing them needs.
#[derive(Debug, Default)]
pub(crate) struct ShownPage {
    /// One for each comment.
    pub(crate) comments: Vec<Shown>,
    /// The stylesheets their looks need.
    pub(crate) stylesheets: Vec<String>,
    /// The scripts their looks need.
    pub(crate) scripts: Vec<String>,
}

/// The values `viewer` may see of the fields the types of `comments` add, one
/// map for each: field access decided once for the page, and a link to an item
/// they may not see left out.
pub(crate) async fn values(
    state: &AppState,
    viewer: &UserContext,
    comments: &[CommentItem],
) -> Vec<Map<String, Value>> {
    let mut shown = vec![Map::new(); comments.len()];
    let mut definitions: HashMap<&str, Option<ContentTypeDefinition>> = HashMap::new();
    let mut asked: Vec<(Uuid, String, Vec<String>)> = Vec::new();
    let mut rows: Vec<usize> = Vec::new();
    for (at, comment) in comments.iter().enumerate() {
        if comment.fields.is_empty() || comment.comment.tombstone {
            continue;
        }
        let item_type = comment.item_type.as_str();
        if !definitions.contains_key(item_type) {
            definitions.insert(item_type, definition_of(state, item_type).await);
        }
        let Some(Some(definition)) = definitions.get(item_type) else {
            continue;
        };
        let names: Vec<String> = definition
            .fields
            .iter()
            .map(|f| f.field_name.clone())
            .filter(|name| comment.fields.contains_key(name))
            .collect();
        if !names.is_empty() {
            asked.push((comment.comment.id, item_type.to_string(), names));
            rows.push(at);
        }
    }
    if asked.is_empty() {
        return shown;
    }
    let decided = state
        .items()
        .field_access_decisions_page(viewer, &asked, "view")
        .await;
    let mut named = BTreeSet::new();
    let fields_of = |comment: &CommentItem| {
        definitions
            .get(comment.item_type.as_str())
            .and_then(Option::as_ref)
            .map(|d| d.fields.as_slice())
            .unwrap_or_default()
    };
    let mut seen: Vec<(usize, Value)> = Vec::with_capacity(rows.len());
    for ((at, (_, _, names)), may) in rows.into_iter().zip(asked).zip(decided) {
        let comment = &comments[at];
        let fields: Map<String, Value> = names
            .into_iter()
            .filter(|name| may.get(name).copied().unwrap_or(true))
            .filter_map(|name| comment.fields.get(&name).cloned().map(|v| (name, v)))
            .collect();
        let fields = Value::Object(fields);
        link_targets::named(&fields, fields_of(comment), &mut named);
        seen.push((at, fields));
    }
    let targets = if named.is_empty() {
        Default::default()
    } else {
        link_targets::viewable(state.items(), viewer, &named).await
    };
    for (at, mut fields) in seen {
        if !named.is_empty() {
            link_targets::drop_hidden(&mut fields, fields_of(&comments[at]), &targets);
        }
        if let Value::Object(fields) = fields {
            shown[at] = fields;
        }
    }
    shown
}

/// `comments` as a page shows the fields their types add: [`values`], drawn
/// through each type's `full` lens with every lookup made once for the page.
pub(crate) async fn shown(
    state: &AppState,
    viewer: &UserContext,
    comments: &[CommentItem],
) -> ShownPage {
    let values = values(state, viewer, comments).await;
    let rows: Vec<listing::Row> = comments
        .iter()
        .zip(&values)
        .filter(|(_, fields)| !fields.is_empty())
        .map(|(comment, fields)| listing::Row {
            id: Some(comment.comment.id),
            item_type: comment.item_type.clone(),
            title: comment.comment.subject.clone().unwrap_or_default(),
            fields: Value::Object(fields.clone()),
            meta: Default::default(),
            files: HashMap::new(),
            media_read: false,
            comments: None,
            comment_mode: None,
        })
        .collect();
    let mut page = ShownPage {
        comments: values
            .into_iter()
            .map(|fields| Shown {
                fields,
                html: String::new(),
            })
            .collect(),
        ..ShownPage::default()
    };
    if rows.is_empty() {
        return page;
    }
    let language = crate::i18n::request_language().unwrap_or_else(|| state.default_language());
    let mut options = listing::Options::new(
        lens::FULL,
        &language,
        &[crate::models::stage::LIVE_STAGE_ID],
    );
    options.templates = false;
    options.heading_level = 3;
    options.every_value = true;
    let drawn = listing::render(state, viewer, rows, options).await;
    page.stylesheets = drawn.stylesheets();
    page.scripts = drawn.scripts();
    let mut html: HashMap<Uuid, String> = drawn
        .rows
        .into_iter()
        .filter_map(|row| Some((row.id?, row.tree.lens.html())))
        .collect();
    for (comment, shown) in comments.iter().zip(&mut page.comments) {
        if let Some(drawn) = html.remove(&comment.comment.id) {
            shown.html = drawn;
        }
    }
    page
}

#[cfg(test)]
mod tests {
    use super::*;

    fn order(form: &Form) -> Vec<&str> {
        let sorted = form.sorted_elements();
        sorted.into_iter().map(|(name, _)| name.as_str()).collect()
    }

    /// The fields come after the body, and what a form has between its body and
    /// its buttons after them; nothing else moves.
    #[test]
    fn the_added_fields_push_the_status_and_not_the_buttons() {
        let form = Form::new("comment_edit")
            .element("subject", FormElement::textfield().weight(0))
            .element("body", FormElement::textarea(6).weight(1))
            .element("status", FormElement::select(Vec::new()).weight(2))
            .element("op", FormElement::submit("Save").weight(10));
        let before = form.clone();
        let fields = ["mood", "place"].map(|name| {
            let weight = if name == "mood" {
                FIRST_WEIGHT
            } else {
                LAST_WEIGHT
            };
            (name.to_string(), FormElement::textfield().weight(weight))
        });
        let form = after_the_body(form, fields.to_vec());
        assert_eq!(
            order(&form),
            ["subject", "body", "mood", "place", "status", "op"]
        );
        for kept in ["subject", "body"] {
            assert_eq!(form.elements[kept].weight, before.elements[kept].weight);
        }
    }
}
