//! The profile's half of `/user/profile`: its fields on the account's form, and what a
//! submission of the form writes of them (BG11 part 14).
//!
//! The fields are drawn and read by what draws and reads an item's form
//! ([`super::item_form`]), each in the mode its access gives the person. The account's
//! half is [`super::auth`]'s, and both are saved as one
//! ([`crate::content::ItemService::update_with_account`]).

use serde_json::{Map, Value};
use tower_sessions::Session;
use trovato_sdk::types::ContentTypeDefinition;
use uuid::Uuid;

use crate::content::kind::PROFILE_TYPE;
use crate::content::profile_kind;
use crate::content::submission::{
    PostedForm, build_item_fields_with_kinds, permitted_text_formats,
};
use crate::form::{Form, FormElement, FormState, ValidationError};
use crate::models::Item;
use crate::state::AppState;
use crate::tap::UserContext;

/// The weight of a profile's first field: after everything of the account's.
const FIRST: i32 = 10;

/// A person's own profile, as the form holds it.
struct Own {
    /// The profile. A way of being told it does not name is on, which it means.
    item: Item,
    /// Its type, without the fields the form cannot hold.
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
    if let Some(fields) = item.fields.as_object_mut() {
        for field in &content_type.fields {
            let name = &field.field_name;
            if profile_kind::is_yes_until_told(name)
                && fields.get(name).is_none_or(Value::is_null)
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
        let elements: Vec<(String, FormElement)> = builder.elements(Some(&item), FIRST);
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
                let mut fields = build_item_fields_with_kinds(
                    own.item.fields.as_object(),
                    &own.content_type,
                    &form_state.rendered_fields,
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
                // What the form filled in is said by a form that showed it, and by no
                // other.
                fields.retain(|name, _| {
                    own.stored.get(name).is_some() || form_state.rendered_fields.contains(name)
                });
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
