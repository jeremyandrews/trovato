//! The profile's half of `/user/profile`: its fields on the account's form, and what a
//! submission of the form writes of them (BG11 part 14).
//!
//! The fields are drawn and read by what draws and reads an item's form
//! ([`super::item_form`]), each in the mode its access gives the person. The account's
//! half is [`super::auth`]'s, and both are saved as one
//! ([`crate::content::ItemService::update_with_account`]).

use std::collections::HashMap;

use serde_json::{Map, Value};
use tower_sessions::Session;
use trovato_sdk::types::{ContentTypeDefinition, FieldDefinition, FieldType, PartInput};
use uuid::Uuid;

use crate::content::FieldMode;
use crate::content::constraints;
use crate::content::field_kinds::{FieldKinds, part_text, posted_deltas};
use crate::content::field_limits::FieldLimits;
use crate::content::field_value;
use crate::content::kind::PROFILE_TYPE;
use crate::content::page_builder_components::root_values;
use crate::content::profile_kind::{self, Visibility};
use crate::content::submission::{
    PostedForm, build_item_fields_with_kinds, is_visible, permitted_text_formats,
};
use crate::form::as_posted::Says;
use crate::form::{Form, FormElement, FormNote, FormState, ValidationError, as_posted};
use crate::models::Item;
use crate::state::AppState;
use crate::tap::UserContext;

/// The weight of a profile's first field: after everything of the account's.
const FIRST: i32 = 10;

/// The [`FormState::extra`] key of what the form showed of each field of the profile: its
/// digest ([`digest_of`]) by the field's name.
const FIRST_SHOWN: &str = "profile_shown";

/// The fields of the profile a submission has a value of, each with the digest of what the
/// form first showed of it; `None` for a form that did not say.
pub(crate) type TypedIn = HashMap<String, Option<String>>;

/// A person's own profile, as the form holds it.
struct Own {
    /// The profile. A way of being told it does not name is on, which it means.
    item: Item,
    /// Its type, without the fields the form cannot hold. A field nobody filled in asks
    /// for nothing here, neither for a value nor for a number of sections: it would keep
    /// the person from the rest of their account.
    content_type: ContentTypeDefinition,
    /// The least number of sections of each of those that asks for some.
    least: HashMap<String, usize>,
    /// The fields as they are stored.
    stored: Value,
}

impl Own {
    /// Ask for all its sections of each field `posted` fills in.
    fn ask_of_what_is_filled_in(&mut self, posted: &PostedForm) {
        for field in &mut self.content_type.fields {
            let given = posted
                .get(&field.field_name)
                .and_then(|raw| serde_json::from_str(raw).ok());
            if let FieldType::Compound { min_items, .. } = &mut field.field_type
                && !holds_nothing(given.as_ref())
            {
                *min_items = min_items.or(self.least.get(&field.field_name).copied());
            }
        }
    }
}

/// Whether `value` holds nothing that a person gave: what the form posts of a field of
/// sections, or of a laid out page, that has nothing in it as well. A page's title and
/// every other setting of its own are something.
fn holds_nothing(value: Option<&Value>) -> bool {
    let without = |list: &str| {
        let held = value.and_then(|v| v.get(list)).and_then(Value::as_array);
        held.is_some_and(Vec::is_empty)
    };
    let says_nothing = || {
        let root = value.and_then(|v| v.get("root")).map(root_values);
        root.is_none_or(|all| all.values().all(|v| constraints::is_empty(Some(v))))
    };
    constraints::is_empty(value) || without("sections") || (without("content") && says_nothing())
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
    let mut least = HashMap::new();
    for field in &mut content_type.fields {
        if !holds_nothing(stored.get(&field.field_name)) {
            continue;
        }
        field.required = false;
        if let FieldType::Compound { min_items, .. } = &mut field.field_type
            && let Some(asked) = min_items.take()
        {
            least.insert(field.field_name.clone(), asked);
        }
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
        least,
        stored,
    })
}

/// Make room in `item` for each value `posted` has of a field of several that was
/// `typed_in`, so the form that is shown again has an element for it.
fn make_room(
    item: &mut Item,
    content_type: &ContentTypeDefinition,
    posted: &PostedForm,
    typed_in: &TypedIn,
) {
    let Some(fields) = item.fields.as_object_mut() else {
        return;
    };
    let several = content_type
        .fields
        .iter()
        .filter(|f| crate::content::field_values::stores_a_list(f))
        .filter(|f| typed_in.contains_key(&f.field_name));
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
/// that is not ticked, that of a link among them, a list with nothing in it.
fn may_post_nothing(field: &FieldDefinition) -> bool {
    matches!(
        field.field_type,
        FieldType::Boolean | FieldType::Link | FieldType::Plugin { .. }
    ) || crate::content::field_values::stores_a_list(field)
}

/// An element of one value of a field that has more than one of them.
struct Part {
    /// What its name has after the value's own; nothing for the one of that name.
    after: String,
    /// What it shows of the value that is stored.
    shows: String,
    /// Whether it is a box, which a browser posts only when it is ticked.
    is_box: bool,
}

/// The elements of a value of `field`, `held` as it is stored: none for a field with one.
fn parts(field: &FieldDefinition, held: Option<&Value>, kinds: &FieldKinds) -> Vec<Part> {
    let of = |after: &str, shows: String| Part {
        after: after.to_string(),
        shows,
        is_box: false,
    };
    let own = || of("", field_value::form_text(&field.field_type, held));
    match &field.field_type {
        FieldType::Link => {
            let new_tab = field_value::form_link_new_tab(held);
            vec![
                own(),
                of("_title", field_value::form_link_title(held)),
                Part {
                    is_box: true,
                    ..of("_new_tab", if new_tab { "1" } else { "" }.to_string())
                },
            ]
        }
        FieldType::DateTime => vec![
            own(),
            of(
                "_zone",
                field_value::form_datetime_zone(held).unwrap_or_default(),
            ),
        ],
        FieldType::TextLong if !crate::content::field_values::stores_a_list(field) => {
            vec![own(), of("_format", field_value::form_format(held))]
        }
        FieldType::Plugin { kind } => {
            let declared = kinds.get(kind).map(|k| k.kind.parts.as_slice());
            let declared = declared.unwrap_or_default().iter();
            declared
                .map(|part| Part {
                    is_box: matches!(part.input, PartInput::Checkbox),
                    ..of(
                        &format!("_{}", part.name),
                        part_text(part, held.and_then(|v| v.get(&part.name))),
                    )
                })
                .collect()
        }
        _ => Vec::new(),
    }
}

/// Whether `posted` says something of `field`, one of `all`: it has an element of it, or
/// says that the form showed one that may post nothing. A program that posts the account's
/// elements, or one field's, says nothing of the others, and they stay.
fn is_said(
    field: &FieldDefinition,
    all: &[FieldDefinition],
    posted: &PostedForm,
    kinds: &FieldKinds,
) -> bool {
    said_of(field, all, &posted.0, kinds).next().is_some()
        || (may_post_nothing(field) && posted.contains(&shown(&field.field_name)))
}

/// The elements `posted` has of `field`, one of `all`.
fn said_of<'a>(
    field: &'a FieldDefinition,
    all: &'a [FieldDefinition],
    posted: &'a [(String, String)],
    kinds: &FieldKinds,
) -> impl Iterator<Item = &'a (String, String)> {
    let name = field.field_name.as_str();
    let parts = parts(field, None, kinds);
    posted.iter().filter(move |(key, _)| {
        key.strip_prefix(name).is_some_and(|rest| {
            rest.is_empty()
                || rest.starts_with('[')
                // The name of a part may be another field's own.
                || (parts.iter().any(|p| p.after == rest)
                    && !all.iter().any(|other| other.field_name == *key))
        })
    })
}

/// The digest of what `posted` says of `field`: that of the form as it was drawn when
/// nobody changed the field. A field that somebody puts back to what the form first showed,
/// after a save and the browser's Back, is one nobody changed, so that writes nothing.
fn digest_of(
    field: &FieldDefinition,
    all: &[FieldDefinition],
    posted: &[(String, String)],
    kinds: &FieldKinds,
) -> String {
    let says = match field.field_type {
        FieldType::Blocks | FieldType::PageBuilder | FieldType::Compound { .. } => Says::Json,
        FieldType::DateTime => Says::Moment,
        _ => Says::Text,
    };
    let said = said_of(field, all, posted, kinds);
    as_posted::digest(said, says, |held| holds_nothing(Some(held)))
}

/// `posted` with the parts it leaves out of each value it has of the fields `said`, as the
/// form shows them of `stored`: a browser posts them all, so one that is not there is not
/// one that was emptied. A box that is not there was unticked in a form that was posted
/// whole, which says that it showed the field.
fn with_the_other_parts(
    posted: &PostedForm,
    content_type: &ContentTypeDefinition,
    said: &[String],
    stored: &Value,
    kinds: &FieldKinds,
) -> PostedForm {
    let mut whole = posted.clone();
    let fields = content_type.fields.iter();
    for field in fields.filter(|f| said.contains(&f.field_name)) {
        let name = &field.field_name;
        let held = field_value::form_values(stored.get(name));
        let values = if crate::content::field_values::stores_a_list(field) {
            posted_deltas(posted.0.iter().map(|(key, _)| key.as_str()), name)
                .into_iter()
                .map(|at| (format!("{name}[{at}]"), held.get(at).copied()))
                .collect()
        } else {
            vec![(name.clone(), held.first().copied())]
        };
        let whole_form = posted.contains(&shown(name));
        for (value, held) in values {
            for part in parts(field, held, kinds) {
                let key = format!("{value}{}", part.after);
                let unticked = part.is_box && (whole_form || part.shows.is_empty());
                if !unticked && !posted.contains(&key) {
                    whole.0.push((key, part.shows));
                }
            }
        }
    }
    whole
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

/// Who sees `field`, said to the person who fills it in. `narrowed` says that a plugin may
/// keep it from more. A file is opened by a rule of its own, which asks nothing of the
/// profile ([`crate::access::files`]), so the sentence of a field that holds one says both.
fn who_sees(field: &FieldDefinition, narrowed: bool) -> &'static str {
    let settings = &field.settings;
    let at_most = narrowed || FieldLimits::from_settings(settings).view;
    if profile_kind::holds_a_file(field) {
        return match (Visibility::of(settings), at_most) {
            (Visibility::Public, false) => {
                "Everybody who may see your profile sees this on it. The file itself opens for \
                 whoever added it, for who manages media and files, and for others only where \
                 the site's content shows it."
            }
            (Visibility::Public, true) => {
                "At most everybody who may see your profile sees this on it. The file itself \
                 opens for whoever added it, for who manages media and files, and for others \
                 only where the site's content shows it."
            }
            (Visibility::Members, false) => {
                "People who are signed in see this on your profile. The file itself opens for \
                 whoever added it, for who manages media and files, and for others only where \
                 the site's content shows it."
            }
            (Visibility::Members, true) => {
                "At most the people who are signed in see this on your profile. The file itself \
                 opens for whoever added it, for who manages media and files, and for others \
                 only where the site's content shows it."
            }
            (Visibility::Private, _) => {
                "Only you and who administers accounts see this on your profile. The file itself \
                 opens for whoever added it, for who manages media and files, and for others \
                 only where the site's content shows it."
            }
        };
    }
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
            note.text = Some(who_sees(field, narrowed).to_string());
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

/// Draw again the fields of `item` that `posted` typed in and nobody can say now whether
/// `user` may change: a plugin that guards fields was there when they got the form, whose
/// fields were `typed_in`, and is missing or silent as it comes back. They show what was
/// posted and nothing of what is stored, and a save still changes none of them.
fn keep_what_was_typed(
    state: &AppState,
    user: &UserContext,
    item: &mut Item,
    modes: &mut HashMap<String, FieldMode>,
    typed_in: &TypedIn,
) {
    if !state.items().hides_every_field(user) {
        return;
    }
    for name in typed_in.keys() {
        if modes.get(name) == Some(&FieldMode::Hidden) {
            modes.insert(name.clone(), FieldMode::Editable);
            if let Some(fields) = item.fields.as_object_mut() {
                fields.insert(name.clone(), Value::Null);
            }
        }
    }
}

/// `form`, the account's, with the fields of `user`'s profile after its own elements, and
/// built: it holds what is stored, or `posted` when it is shown again, with the fields
/// that were `typed_in` ([`Checked::typed_in`]). Its state says what it shows of each
/// field, and of one that was typed in what the form before it showed.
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
    typed_in: &TypedIn,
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
        let mut modes =
            super::item::field_modes_for(state, user, PROFILE_TYPE, &content_type, Some(&item))
                .await;
        if let Some(posted) = posted {
            keep_what_was_typed(state, user, &mut item, &mut modes, typed_in);
            make_room(&mut item, &content_type, posted, typed_in);
        }
        let builder = super::item_form::field_builder(
            state,
            session,
            user,
            &content_type,
            Some(&item),
            posted,
            modes,
        )
        .await?;
        let mut elements = builder.elements(Some(&item), FIRST);
        let as_shown = as_posted::untouched(&elements);
        let all = &content_type.fields;
        let first_shown: Map<String, Value> = all
            .iter()
            .filter_map(|field| {
                let digest = match typed_in.get(&field.field_name) {
                    Some(before) => before.clone()?,
                    None => digest_of(field, all, &as_shown, state.field_kinds()),
                };
                Some((field.field_name.clone(), digest.into()))
            })
            .collect();
        let first_shown = Value::Object(first_shown);
        form_state.extra.insert(FIRST_SHOWN.into(), first_shown);
        // One that did not load may keep a field from more too, once it is back.
        let items = state.items();
        let narrowed = items.field_access_is_decided() || items.field_guard_missing();
        say_who_sees(&mut elements, &content_type, narrowed);
        for field in content_type.fields.iter().filter(|f| may_post_nothing(f)) {
            let name = &field.field_name;
            if !elements
                .iter()
                .any(|(n, _)| n == name || *n == format!("{name}--when"))
            {
                continue;
            }
            let said = FormElement::hidden().default_value("1").weight(FIRST);
            elements.push((shown(name), said));
        }
        // A field that was not on the form that was posted shows what is stored: a box
        // that is not in the post was not unticked by somebody who never saw it.
        let (typed, as_stored): (Vec<_>, Vec<_>) = elements.into_iter().partition(|(name, _)| {
            let input = name.strip_suffix("--when").unwrap_or(name);
            let input = [(input.to_string(), String::new())];
            let typed = all.iter().filter(|f| typed_in.contains_key(&f.field_name));
            let mut of = typed.map(|f| said_of(f, all, &input, state.field_kinds()).count());
            of.any(|found| found > 0)
        });
        let mut typed = Form::new(form.form_id.clone()).elements(typed);
        if let Some(posted) = posted {
            super::item_form::redisplay(&mut typed, posted);
        }
        form = form.elements(as_stored).elements(typed.elements);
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
    /// The profile and those of its fields that change, null for one that is taken away;
    /// `None` when they stay.
    pub profile: Option<(Uuid, Map<String, Value>)>,
    /// What is wrong, each beside its field.
    pub errors: Vec<ValidationError>,
    /// The fields of the profile that the submission has a value of, for the form when it
    /// is shown again.
    pub typed_in: TypedIn,
    /// Whether some of them were changed and stay as they are, while a plugin that guards
    /// fields is missing or does not answer. The account is saved without them: a broken
    /// plugin keeps nobody from their own address and name.
    pub withheld: bool,
}

/// What the person is told when the account was saved and [`Checked::withheld`].
pub(super) const WITHHELD: &str = "Your account was saved. The fields of your profile cannot be \
     changed at the moment, so what you changed in them was not saved. It is still on this form: \
     save it again later.";

/// Check `posted`, a submission of the form `form_id` by `user`: its token, that the form
/// was built for them, and each value of a profile field it showed. One that came back as
/// it was shown is no change, whoever changed it meanwhile.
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
    let mut own = own(state, user).await;
    if let Some(own) = &mut own {
        own.ask_of_what_is_filled_in(posted);
    }
    let formats = permitted_text_formats(user);
    let mut typed_in = TypedIn::new();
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
                let all = &own.content_type.fields;
                let kinds = state.field_kinds();
                let said: Vec<String> = all
                    .iter()
                    .filter(|f| form_state.rendered_fields.contains(&f.field_name))
                    .filter(|f| is_said(f, all, posted, kinds))
                    .map(|f| f.field_name.clone())
                    .collect();
                let first_shown = form_state.extra.get(FIRST_SHOWN);
                typed_in.extend(said.iter().map(|name| {
                    let digest = first_shown.and_then(|all| all.get(name)?.as_str());
                    (name.clone(), digest.map(str::to_string))
                }));
                let held = &own.item.fields;
                let whole = with_the_other_parts(posted, &own.content_type, &said, held, kinds);
                // A condition is of the form as it was posted, the fields nobody changed
                // included, and no more to ask of those that are left.
                let mut content_type = own.content_type.clone();
                content_type.fields.retain(|field| {
                    let was = typed_in.get(&field.field_name).cloned().flatten();
                    said.contains(&field.field_name)
                        && was.is_none_or(|was| was != digest_of(field, all, &posted.0, kinds))
                        && is_visible(
                            field,
                            &own.content_type,
                            held.as_object(),
                            &said,
                            Some(&whole),
                        )
                });
                for field in &mut content_type.fields {
                    if let Some(settings) = field.settings.as_object_mut() {
                        settings.remove("visible_when");
                    }
                }
                let changed: Vec<String> = content_type
                    .fields
                    .iter()
                    .map(|f| f.field_name.clone())
                    .collect();
                let fields = build_item_fields_with_kinds(
                    held.as_object(),
                    &content_type,
                    &changed,
                    &whole,
                    &formats,
                    kinds,
                )?;
                let errors = super::item_form::page_builder_errors(
                    state.page_builder_components(),
                    &content_type,
                    &fields,
                    Some(&own.stored),
                );
                if !errors.is_empty() {
                    return Err(errors);
                }
                // What was empty and is, stays in the shape it had.
                let changes: Map<String, Value> = changed
                    .into_iter()
                    .filter_map(|name| {
                        let (held, now) = (own.stored.get(&name), fields.get(&name));
                        let same = held == now || (holds_nothing(held) && holds_nothing(now));
                        (!same).then(|| (name, now.cloned().unwrap_or_default()))
                    })
                    .collect();
                Ok((!changes.is_empty()).then_some((id, changes)))
            },
        )
        .await;
    let mut checked = match result {
        Ok((form_state, profile)) => Checked {
            form_state: Some(form_state),
            profile,
            ..Default::default()
        },
        Err(refused) => Checked {
            errors: super::admin_form::to_show_again(refused)?,
            ..Default::default()
        },
    };
    checked.typed_in = typed_in;
    if let Some((id, changes)) = &checked.profile {
        // What the save asks about: a plugin that does not answer about any of the
        // profile's fields closes them all.
        let stored = own.as_ref().and_then(|own| own.stored.as_object());
        let stored = stored.into_iter().flat_map(|all| all.keys());
        let others = stored.filter(|name| !changes.contains_key(*name));
        let names: Vec<String> = changes.keys().chain(others).cloned().collect();
        let items = state.items();
        if items
            .withholds_profile_fields(user, &names, "edit", Some(*id))
            .await
        {
            checked.profile = None;
            checked.withheld = true;
        }
    }
    Ok(checked)
}

/// `posted` without the profile's fields `names`, for whoever hears what was saved.
pub(super) fn without(state: &AppState, posted: &PostedForm, names: &TypedIn) -> PostedForm {
    let content_type = state.content_types().get(PROFILE_TYPE);
    let all = content_type.map(|t| t.fields).unwrap_or_default();
    let mut left = posted.clone();
    left.0.retain(|pair| {
        let one = PostedForm(vec![pair.clone()]);
        !all.iter()
            .filter(|f| names.contains_key(&f.field_name))
            .any(|f| is_said(f, &all, &one, state.field_kinds()))
    });
    left
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_page_with_a_setting_of_its_own_holds_something() {
        let page = |root: Value| json!({ "root": root, "content": [] });
        for nothing in [
            json!({}),
            json!({ "title": "" }),
            json!({ "title": " ", "props": {} }),
            json!({ "props": { "title": "", "theme": null } }),
        ] {
            assert!(holds_nothing(Some(&page(nothing.clone()))), "{nothing}");
        }
        for something in [
            json!({ "title": "Mine" }),
            json!({ "title": "", "theme": "dark" }),
            json!({ "props": { "title": "Mine" } }),
            json!({ "title": "", "props": { "wide": false } }),
        ] {
            assert!(
                !holds_nothing(Some(&page(something.clone()))),
                "{something}"
            );
        }
        let laid_out = json!({ "root": {}, "content": [{ "type": "Text" }] });
        assert!(!holds_nothing(Some(&laid_out)));
        assert!(holds_nothing(Some(&json!({ "sections": [] }))));
        assert!(holds_nothing(None));
    }
}
