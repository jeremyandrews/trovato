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

use serde_json::{Map, Value, json};
use tower_sessions::Session;
use trovato_sdk::types::{ContentTypeDefinition, FieldDefinition, FieldType};
use uuid::Uuid;

use crate::content::FieldMode;
use crate::content::comment_fields::{self, says_something};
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
    /// `None` when nothing was posted, it is not theirs, it is of another comment or it
    /// could not be read.
    drawn: Option<FormState>,
    /// The comment edited, `None` on a new one's form.
    comment: Option<Uuid>,
    /// The other values an edit form shows to fill in, or showed when it was drawn as
    /// posted.
    shown: Map<String, Value>,
    /// The fields the form `posted` was drawn with that the viewer may not write now,
    /// where they say something other than what the form showed
    /// ([`Self::says_more_than_was_shown`]): a guard failed since, or somebody limited
    /// the field.
    unsaved: Vec<String>,
}

/// The entry of a form's saved state that names its [`FieldForm::comment`].
const COMMENT: &str = "comment";

/// The entry of a form's saved state that holds its [`FieldForm::links`].
const LINKS: &str = "comment_links";

/// The entry of a form's saved state that holds its [`FieldForm::shown`].
const SHOWN: &str = "comment_values";

/// Take away the condition on which `field` is shown.
fn unconditional(field: &mut FieldDefinition) {
    if let Some(settings) = field.settings.as_object_mut() {
        settings.remove("visible_when");
    }
}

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
        Self::open(state, viewer, &comment.item_type, Some(comment), posted).await
    }

    async fn open(
        state: &AppState,
        viewer: &UserContext,
        item_type: &str,
        comment: Option<&CommentItem>,
        posted: Option<&PostedForm>,
    ) -> Self {
        let mut stored = comment.map(|comment| comment.fields.clone());
        let comment = comment.map(|comment| comment.id);
        let mut definition = definition_of(state, item_type).await;
        let mut modes = HashMap::new();
        let mut links = Map::new();
        let drawn = match posted {
            Some(posted) => {
                let build_id = posted.get("_form_build_id").unwrap_or_default();
                let drawn = state.forms().recall(build_id, viewer.id).await;
                drawn.filter(|drawn| drawn.extra.get(COMMENT) == comment.map(|c| json!(c)).as_ref())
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
                        may_view.get(&name).copied().unwrap_or(false),
                        may_edit.get(&name).copied().unwrap_or(false),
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
        let shown = match (&drawn, &stored) {
            (Some(drawn), _) => drawn.extra.get(SHOWN).and_then(Value::as_object).cloned(),
            (None, Some(stored)) => Some(
                stored
                    .iter()
                    .filter(|(name, _)| modes.get(*name) == Some(&FieldMode::Editable))
                    .filter(|(name, _)| !links.contains_key(*name))
                    .map(|(name, value)| (name.clone(), value.clone()))
                    .collect(),
            ),
            (None, None) => None,
        }
        .unwrap_or_default();
        let mut form = Self {
            item_type: item_type.to_string(),
            definition,
            modes,
            stored,
            links,
            drawn,
            comment,
            shown,
            unsaved: Vec::new(),
        };
        if let Some(posted) = posted {
            form.keep_what_is_typed(state, viewer, posted);
        }
        form
    }

    /// Find the fields of [`Self::unsaved`] in `posted`, to be drawn again as they were
    /// sent, with nothing of what is stored.
    fn keep_what_is_typed(&mut self, state: &AppState, viewer: &UserContext, posted: &PostedForm) {
        let Some(definition) = &self.definition else {
            return;
        };
        let lost = definition
            .fields
            .iter()
            .filter(|f| offered(self.drawn.as_ref(), &f.field_name))
            .filter(|f| self.modes.get(&f.field_name) != Some(&FieldMode::Editable))
            .filter(|f| self.says_more_than_was_shown(definition, f, posted, state, viewer))
            .map(|f| f.field_name.clone());
        self.unsaved = lost.collect();
        for name in &self.unsaved {
            self.modes.insert(name.clone(), FieldMode::Editable);
            if let Some(stored) = &mut self.stored {
                stored.remove(name);
            }
        }
    }

    /// Whether `posted` gives `field` another value than the form showed: on a new
    /// comment's, any but an empty one. What the comment holds now is not asked, so
    /// the answer says nothing of it to somebody who may no longer see it.
    fn says_more_than_was_shown(
        &self,
        definition: &ContentTypeDefinition,
        field: &FieldDefinition,
        posted: &PostedForm,
        state: &AppState,
        viewer: &UserContext,
    ) -> bool {
        let editing = self.comment.is_some();
        let shown = editing.then_some(&self.shown);
        let asked = self.drawn.iter().flat_map(|drawn| &drawn.rendered_fields);
        let asked: Vec<String> = asked.cloned().collect();
        // Hidden by what was chosen on the form. One shown by a field the form did not
        // ask for was there to be filled in.
        let by_the_form = field
            .visible_when_condition()
            .is_none_or(|when| asked.contains(&when.field));
        if by_the_form && !is_visible(field, definition, shown, &asked, Some(posted)) {
            return false;
        }
        let name = &field.field_name;
        if editing && matches!(field.field_type, FieldType::Link) {
            return !same_link(field, self.links.get(name), posted);
        }
        let mut alone = definition.clone();
        alone.fields = vec![field.clone()];
        for field in &mut alone.fields {
            field.required = false;
            unconditional(field);
        }
        let formats = permitted_text_formats(viewer);
        let said = |posted: &PostedForm| {
            let kinds = state.field_kinds();
            let rendered = std::slice::from_ref(name);
            build_item_fields_with_kinds(shown, &alone, rendered, posted, &formats, kinds)
                .map(|mut built| built.remove(name).filter(says_something))
        };
        let before = if editing {
            Ok(self.shown.get(name).cloned().filter(says_something))
        } else {
            said(&PostedForm(Vec::new()))
        };
        match (said(posted), before) {
            (Ok(now), Ok(before)) => now != before,
            (Err(_), Err(_)) => false,
            _ => true,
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
        let Some(mut definition) = self.definition.clone() else {
            return form;
        };
        // One that cannot be saved is shown with what was typed: where the field that
        // shows it is not there to be changed, the form's script would hide it.
        for field in &mut definition.fields {
            let by = field.visible_when_condition().map(|when| when.field);
            if self.unsaved.contains(&field.field_name)
                && by.is_some_and(|by| self.modes.get(&by) != Some(&FieldMode::Editable))
            {
                unconditional(field);
            }
        }
        let stored = self.stored.clone().map(Value::Object);
        let mut fields = Form::new("comment_fields").elements(
            super::item_form::field_elements(
                state,
                session,
                viewer,
                &definition,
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
        if let Some(comment) = self.comment {
            state.insert(COMMENT.to_string(), json!(comment));
            state.insert(LINKS.to_string(), Value::Object(self.links.clone()));
            state.insert(SHOWN.to_string(), Value::Object(self.shown.clone()));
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
        // One left empty takes away only the link that was shown.
        let gone = posted.get(name).unwrap_or_default().trim().is_empty();
        same_link(field, shown, posted) || (gone && stored.get(name) != shown)
    }

    /// The links the edit form shows, or showed when it was drawn: a save that changes
    /// the text alone of one leaves it a link to its item, whatever became of that.
    pub(crate) fn links(&self) -> &Map<String, Value> {
        &self.links
    }

    /// The value `posted` gives each field the form offered to be filled in, a
    /// null for one left empty. A value for any other field is not read, as on
    /// an item's form, nor one its condition hides, nor a link left as it was drawn
    /// ([`Self::as_drawn`]).
    ///
    /// # Errors
    ///
    /// What is wrong with each value, beside its field, and each that was typed into a
    /// field that cannot be written any more ([`Self::unsaved`]).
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
            .filter(|name| !self.unsaved.contains(name))
            .collect();
        let unsaved: Vec<ValidationError> = definition
            .fields
            .iter()
            .filter(|field| self.unsaved.contains(&field.field_name))
            .map(|field| {
                let label = &field.label;
                ValidationError::field(
                    &field.field_name,
                    format!(
                        "{label}: This field cannot be saved at the moment. Nothing was saved, \
                         and what you typed is still here."
                    ),
                )
            })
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
        let built = build_item_fields_with_kinds(
            stored.as_ref(),
            &definition,
            &offered,
            posted,
            &permitted_text_formats(viewer),
            state.field_kinds(),
        );
        let mut built = match built {
            Ok(built) if unsaved.is_empty() => built,
            Ok(_) => return Err(unsaved),
            Err(errors) => return Err(errors.into_iter().chain(unsaved).collect()),
        };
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

/// Whether `posted` has `field`, a link, as a form showed `shown`: no address is no link,
/// whatever else is said of it.
fn same_link(field: &FieldDefinition, shown: Option<&Value>, posted: &PostedForm) -> bool {
    let name = &field.field_name;
    let text = |name: &str| posted.get(name).unwrap_or_default().trim().to_string();
    let (address, drawn) = (text(name), form_text(&field.field_type, shown));
    let new_tab = posted.get(&format!("{name}_new_tab"));
    address == drawn.trim()
        && (address.is_empty()
            || (text(&format!("{name}_title")) == form_link_title(shown).trim()
                && new_tab.is_some_and(is_truthy) == form_link_new_tab(shown)))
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
        .field_access_decisions_page(viewer, &asked, "view", &Default::default())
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
            .filter(|name| may.get(name).copied().unwrap_or(false))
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
