//! The profile's half of `/user/profile`: its fields on the account's form, and what a
//! submission of the form writes of them (BG11 part 14).
//!
//! The fields are drawn and read by what draws and reads an item's form
//! ([`super::item_form`]), each in the mode its access gives the person. The account's
//! half is [`super::auth`]'s, and both are saved as one
//! ([`crate::content::ItemService::update_with_account`]).

use serde_json::{Map, Value};
use tower_sessions::Session;
use trovato_sdk::types::{ContentTypeDefinition, FieldDefinition, FieldType};
use uuid::Uuid;

use crate::content::constraints;
use crate::content::field_kinds::FieldKinds;
use crate::content::field_limits::FieldLimits;
use crate::content::kind::PROFILE_TYPE;
use crate::content::profile_kind::{self, Visibility};
use crate::content::submission::{
    PostedForm, build_item_fields_with_kinds, permitted_text_formats,
};
use crate::form::{Form, FormElement, FormNote, FormState, ValidationError};
use crate::models::Item;
use crate::state::AppState;
use crate::tap::UserContext;

/// The weight of a profile's first field: after everything of the account's.
const FIRST: i32 = 10;

/// A person's own profile, as the form holds it.
struct Own {
    /// The profile. A way of being told it does not name is on, which it means.
    item: Item,
    /// Its type, without the fields the form cannot hold. A required field nobody filled
    /// in asks for nothing here: it would keep the person from the rest of their account.
    content_type: ContentTypeDefinition,
    /// The fields as they are stored.
    stored: Value,
}

/// `user`'s own profile, made now for an account that a server of the release before
/// profiles made. `None`, which is logged when it could not be read or made, leaves the
/// form with the account alone.
async fn own(state: &AppState, user: &UserContext) -> Option<Own> {
    let mut content_type = state.content_types().get(PROFILE_TYPE)?;
    content_type
        .fields
        .retain(|f| !profile_kind::is_the_forms_own(&f.field_name));
    let read = async {
        match profile_kind::for_editing(state.db(), user.id).await? {
            Some(id) => state.items().load_on_a_form(id, user).await,
            None => Ok(None),
        }
    };
    let mut item = match read.await {
        Ok(item) => item?,
        Err(e) => {
            tracing::warn!(error = %e, user_id = %user.id, "the account's profile could not be read");
            return None;
        }
    };
    let stored = item.fields.clone();
    for field in &mut content_type.fields {
        field.required &= !constraints::is_empty(stored.get(&field.field_name));
    }
    if let Some(fields) = item.fields.as_object_mut() {
        for field in &content_type.fields {
            let name = &field.field_name;
            if profile_kind::is_yes_until_told(name) && fields.get(name).is_none_or(Value::is_null)
            {
                fields.insert(name.clone(), Value::Bool(true));
            }
        }
    }
    Some(Own {
        item,
        content_type,
        stored,
    })
}

/// Make room in `item` for each value `posted` has of a field of several, so the form
/// that is shown again has an element for it.
fn make_room(item: &mut Item, content_type: &ContentTypeDefinition, posted: &PostedForm) {
    let Some(fields) = item.fields.as_object_mut() else {
        return;
    };
    let several = content_type
        .fields
        .iter()
        .filter(|f| crate::content::field_values::stores_a_list(f));
    for field in several {
        let start = format!("{}[", field.field_name);
        let last = posted
            .0
            .iter()
            .filter_map(|(name, _)| name.strip_prefix(&start)?.split_once(']')?.0.parse().ok())
            .max()
            .unwrap_or(0_usize)
            .min(MOST_SHOWN_AGAIN);
        let held = fields
            .entry(field.field_name.clone())
            .or_insert_with(|| Value::Array(Vec::new()));
        if held.is_null() {
            *held = Value::Array(Vec::new());
        }
        if let Some(values) = held.as_array_mut()
            && values.len() < last
        {
            values.resize(last, Value::String(String::new()));
        }
    }
}

/// The most elements a field of several values gets for what was posted of it.
const MOST_SHOWN_AGAIN: usize = 200;

/// The name of the element that says the form showed the field `name`.
fn shown(name: &str) -> String {
    format!("_shown_{name}")
}

/// Whether a browser may post nothing at all of `field` though the form showed it: a box
/// that is not ticked, a list with nothing in it.
fn may_post_nothing(field: &FieldDefinition) -> bool {
    matches!(
        field.field_type,
        FieldType::Boolean | FieldType::Plugin { .. }
    ) || crate::content::field_values::stores_a_list(field)
}

/// Whether `posted` says something of `field`: it has an element of it, or says that the
/// form showed one that may post nothing. A program that posts the account's elements, or
/// one field's, says nothing of the others, and they stay.
fn is_said(field: &FieldDefinition, posted: &PostedForm, kinds: &FieldKinds) -> bool {
    let name = field.field_name.as_str();
    let part = |rest: &str| match &field.field_type {
        FieldType::Plugin { kind } => rest.strip_prefix('_').is_some_and(|rest| {
            kinds
                .get(kind)
                .is_some_and(|held| held.kind.parts.iter().any(|p| p.name == rest))
        }),
        _ => false,
    };
    posted.0.iter().any(|(key, _)| {
        key.strip_prefix(name)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('[') || part(rest))
    }) || (may_post_nothing(field) && posted.contains(&shown(name)))
}

/// The id of the sentence that says who sees the field `name`: one for all the kernel's
/// own.
fn note_id(name: &str) -> String {
    match profile_kind::is_told_on_a_page(name) {
        true => format!("seen-by-{name}"),
        false => "seen-by-notifications".to_string(),
    }
}

/// Say of `element`, an input of the field `name`, that the sentence who sees the field
/// describes it.
pub(super) fn describe(element: &mut FormElement, name: &str) {
    element.note = Some(FormNote {
        id: note_id(name),
        text: None,
    });
    for child in element.children.values_mut() {
        describe(child, name);
    }
}

/// Who sees a field of `settings`, said to the person who fills it in. `narrowed` says
/// that a plugin may keep it from more.
fn who_sees(settings: &Value, narrowed: bool) -> &'static str {
    let at_most = narrowed || FieldLimits::from_settings(settings).view;
    match (Visibility::of(settings), at_most) {
        (Visibility::Public, false) => "Everybody who may see your profile sees this.",
        (Visibility::Public, true) => "At most everybody who may see your profile sees this.",
        (Visibility::Members, false) => "People who are signed in see this.",
        (Visibility::Members, true) => "At most the people who are signed in see this.",
        (Visibility::Private, _) => "Only you and who administers accounts see this.",
    }
}

/// Say under each field of `elements` who sees it, and once, before the first of them,
/// who sees the kernel's own. The type that is read is in memory.
fn say_who_sees(
    elements: &mut Vec<(String, FormElement)>,
    content_type: &ContentTypeDefinition,
    narrowed: bool,
) {
    let mut first_of_kernel: Option<i32> = None;
    for field in &content_type.fields {
        let name = field.field_name.as_str();
        // One that is shown on a condition is within the element that has it.
        let Some(element) = elements.iter_mut().find_map(|(n, e)| match n == name {
            true => Some(e),
            false if *n == format!("{name}--when") => e.children.get_mut(name),
            false => None,
        }) else {
            continue;
        };
        describe(element, name);
        if !profile_kind::is_told_on_a_page(name) {
            first_of_kernel = Some(first_of_kernel.unwrap_or(i32::MAX).min(element.weight));
        } else if let Some(note) = &mut element.note {
            note.text = Some(who_sees(&field.settings, narrowed).to_string());
        }
    }
    let Some(at) = first_of_kernel else {
        return;
    };
    for (_, element) in elements.iter_mut().filter(|(_, e)| e.weight >= at) {
        element.weight = element.weight.saturating_add(1);
    }
    let said = FormElement::markup("").weight(at).note(FormNote {
        id: note_id("notify_email"),
        text: Some(
            "Only you and who administers accounts see how you want to be told of things."
                .to_string(),
        ),
    });
    elements.push(("_told_of".to_string(), said));
}

/// `form`, the account's, with the fields of `user`'s profile after its own elements, and
/// built: it holds what is stored, or `posted` when it is shown again.
///
/// # Errors
///
/// The choices of a field could not be read, or the form not be built.
pub(super) async fn build(
    state: &AppState,
    session: &Session,
    user: &UserContext,
    form: Form,
    posted: Option<&PostedForm>,
) -> anyhow::Result<Form> {
    let mut form_state = FormState::new(form.form_id.clone(), "");
    form_state.user_id = Some(user.id);
    let mut form = form;
    if let Some(Own {
        mut item,
        content_type,
        ..
    }) = own(state, user).await
    {
        if let Some(posted) = posted {
            make_room(&mut item, &content_type, posted);
        }
        let builder = super::item_form::field_builder(
            state,
            session,
            user,
            &content_type,
            Some(&item),
            posted,
        )
        .await?;
        let mut elements = builder.elements(Some(&item), FIRST);
        let narrowed = state.items().field_access_is_decided();
        say_who_sees(&mut elements, &content_type, narrowed);
        for field in content_type.fields.iter().filter(|f| may_post_nothing(f)) {
            let said = FormElement::hidden().default_value("1").weight(FIRST);
            elements.push((shown(&field.field_name), said));
        }
        let mut fields = Form::new(form.form_id.clone()).elements(elements);
        if let Some(posted) = posted {
            super::item_form::redisplay(&mut fields, posted);
        }
        form = form.elements(fields.elements);
        form_state.item_id = Some(item.id);
        form_state.item_type = Some(PROFILE_TYPE.to_string());
    }
    state
        .forms()
        .build(
            form,
            session,
            &super::item_form::tap_state(state, user),
            form_state,
        )
        .await
}

/// What a submission of the form says of the profile, checked.
#[derive(Default)]
pub(super) struct Checked {
    /// The form it is a submission of; `None` when something is wrong.
    pub form_state: Option<FormState>,
    /// The profile and all its fields as they are to be stored; `None` when they stay.
    pub profile: Option<(Uuid, Map<String, Value>)>,
    /// What is wrong, each beside its field.
    pub errors: Vec<ValidationError>,
}

/// Check `posted`, a submission of the form `form_id` by `user`: its token, that the form
/// was built for them, and each value of a profile field it showed.
///
/// # Errors
///
/// The answer to send as it is: the form has expired.
pub(super) async fn check(
    state: &AppState,
    session: &Session,
    user: &UserContext,
    posted: &PostedForm,
    form_id: &str,
) -> Result<Checked, axum::response::Response> {
    let own = own(state, user).await;
    let formats = permitted_text_formats(user);
    let result = state
        .forms()
        .process(
            posted.get("_form_build_id").unwrap_or_default(),
            posted,
            session,
            &super::item_form::tap_state(state, user),
            |form_state| {
                let expired = || vec![ValidationError::form(crate::form::FORM_EXPIRED)];
                if form_state.form_id != form_id {
                    return Err(expired());
                }
                // A form that showed no profile leaves it as it is.
                let Some(id) = form_state.item_id else {
                    return Ok(None);
                };
                let Some(own) = own.as_ref().filter(|own| own.item.id == id) else {
                    return Err(expired());
                };
                let said: Vec<String> = own
                    .content_type
                    .fields
                    .iter()
                    .filter(|f| form_state.rendered_fields.contains(&f.field_name))
                    .filter(|f| is_said(f, posted, state.field_kinds()))
                    .map(|f| f.field_name.clone())
                    .collect();
                let mut fields = build_item_fields_with_kinds(
                    own.item.fields.as_object(),
                    &own.content_type,
                    &said,
                    posted,
                    &formats,
                    state.field_kinds(),
                )?;
                let errors = super::item_form::page_builder_errors(
                    state.page_builder_components(),
                    &own.content_type,
                    &fields,
                    Some(&own.stored),
                );
                if !errors.is_empty() {
                    return Err(errors);
                }
                // What the form filled in is said by a post of it, and by no other.
                fields.retain(|name, _| own.stored.get(name).is_some() || said.contains(name));
                // What was empty and is, stays in the shape it had.
                for name in &said {
                    let held = own.stored.get(name);
                    if constraints::is_empty(held) && constraints::is_empty(fields.get(name)) {
                        match held {
                            Some(held) => fields.insert(name.clone(), held.clone()),
                            None => fields.remove(name),
                        };
                    }
                }
                let same = own.stored.as_object() == Some(&fields);
                Ok((!same).then_some((id, fields)))
            },
        )
        .await;
    match result {
        Ok((form_state, profile)) => Ok(Checked {
            form_state: Some(form_state),
            profile,
            errors: Vec::new(),
        }),
        Err(refused) => Ok(Checked {
            errors: super::admin_form::to_show_again(refused)?,
            ..Default::default()
        }),
    }
}
