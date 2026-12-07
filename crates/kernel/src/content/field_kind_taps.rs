//! The two optional taps of a plugin field kind (B314): `tap_field_validate`
//! on write and `tap_field_render` on display.
//!
//! Each is called at most once per plugin per item, with every value of that
//! plugin's kinds in the item and nothing else: no other field, no user. The
//! kernel never trusts the answer. A validate answer is checked structurally
//! again by the one write check; a render answer is sanitised and size
//! capped. A plugin that traps, runs out of time, answers malformed JSON or
//! the wrong number of values fails the write closed and the display safe.

use std::collections::{BTreeMap, HashMap};

use anyhow::Result;
use serde_json::Value;
use tracing::{error, warn};
use trovato_sdk::types::{
    FieldDefinition, FieldKindRequest, FieldKindValue, FieldRenderResponse, FieldType,
    FieldValidateResponse,
};

use crate::content::field_kinds::{FieldKinds, MAX_FRAGMENT_BYTES, check_value};
use crate::content::field_value::form_values;
use crate::content::field_values::{FieldValueError, InvalidFieldValues};
use crate::tap::{DispatchOutcome, RequestServices, RequestState, TapDispatcher, UserContext};

/// The validate tap's name.
pub const VALIDATE_TAP: &str = "tap_field_validate";

/// The render tap's name.
pub const RENDER_TAP: &str = "tap_field_render";

/// Every value of a registered plugin kind in `fields`, grouped by the plugin
/// that declared the kind, in field then delta order.
fn collect(
    fields: &Value,
    definitions: &[FieldDefinition],
    kinds: &FieldKinds,
    implements: &dyn Fn(&str) -> bool,
) -> BTreeMap<String, Vec<FieldKindValue>> {
    let mut by_plugin: BTreeMap<String, Vec<FieldKindValue>> = BTreeMap::new();
    for field in definitions {
        let FieldType::Plugin { kind } = &field.field_type else {
            continue;
        };
        // A plugin without the tap is never handed anything: nothing is
        // copied or serialised for it.
        let Some(registered) = kinds.get(kind).filter(|r| implements(&r.plugin)) else {
            continue;
        };
        let name = &field.field_name;
        let Some(value) = fields.get(name) else {
            continue;
        };
        for (delta, v) in form_values(Some(value)).into_iter().enumerate() {
            by_plugin
                .entry(registered.plugin.clone())
                .or_default()
                .push(FieldKindValue {
                    field: name.clone(),
                    delta,
                    kind: kind.clone(),
                    settings: field.settings.clone(),
                    value: v.clone(),
                });
        }
    }
    by_plugin
}

/// Whether `plugin` implements `tap`.
fn has_handler(dispatcher: &TapDispatcher, tap: &str, plugin: &str) -> bool {
    dispatcher
        .registry()
        .get_handlers(tap)
        .iter()
        .any(|h| h.plugin.info.name == plugin)
}

fn state(services: &RequestServices) -> RequestState {
    RequestState::new(UserContext::anonymous(), services.clone())
}

fn definition<'a>(definitions: &'a [FieldDefinition], name: &str) -> Option<&'a FieldDefinition> {
    definitions.iter().find(|d| d.field_name == name)
}

/// The refusal for a plugin that could not check its values: generic, so
/// nothing of the plugin's failure reaches the person writing.
fn could_not_check(
    definitions: &[FieldDefinition],
    values: &[FieldKindValue],
) -> InvalidFieldValues {
    let mut seen = Vec::new();
    let mut errors = Vec::new();
    for v in values {
        if seen.contains(&v.field) {
            continue;
        }
        seen.push(v.field.clone());
        let label =
            definition(definitions, &v.field).map_or(v.field.as_str(), |d| d.label.as_str());
        errors.push(FieldValueError::on_field(
            &v.field,
            format!("{label} could not be checked right now, so it was not saved."),
        ));
    }
    InvalidFieldValues(errors)
}

/// Run every involved plugin's validate tap over the values of its kinds,
/// and put the normalised values it answers into `fields`.
///
/// Order: the structural check runs first, so a plugin is only ever handed
/// values of the declared shape; each plugin is called once; the answers are
/// applied only when every plugin accepted; the one write check then runs on
/// the result, so a plugin cannot store what the declaration does not allow.
///
/// # Errors
///
/// [`InvalidFieldValues`] with the refusals a plugin gave, or a generic one
/// when a plugin trapped, ran out of time or answered something unusable.
pub(crate) async fn validate(
    dispatcher: &TapDispatcher,
    services: &RequestServices,
    kinds: &FieldKinds,
    definitions: &[FieldDefinition],
    fields: &mut Value,
    previous: Option<&Value>,
) -> Result<()> {
    let by_plugin = collect(fields, definitions, kinds, &|p| {
        has_handler(dispatcher, VALIDATE_TAP, p)
    });
    // A plugin sees every value of its kinds, but only a field the write
    // changes is checked, normalised and stored: an untouched value keeps its
    // stored bytes.
    let changed = |field: &str| previous.is_none_or(|p| p.get(field) != fields.get(field));
    if !by_plugin.values().flatten().any(|v| changed(&v.field)) {
        return Ok(());
    }

    let mut errors = Vec::new();
    for values in by_plugin.values() {
        for v in values.iter().filter(|v| changed(&v.field)) {
            let (Some(registered), Some(field)) =
                (kinds.get(&v.kind), definition(definitions, &v.field))
            else {
                continue;
            };
            for problem in check_value(&registered.kind, &v.value) {
                errors.push(FieldValueError::on_part(
                    field,
                    v.delta,
                    problem.part.as_deref(),
                    &problem.message,
                ));
            }
        }
    }
    if !errors.is_empty() {
        return Err(InvalidFieldValues(errors).into());
    }

    let mut normalised: Vec<(String, usize, Value)> = Vec::new();
    for (plugin, values) in &by_plugin {
        let request = serde_json::to_string(&FieldKindRequest {
            values: values.clone(),
        })?;
        let outcome = dispatcher
            .dispatch_to_plugin_outcome(VALIDATE_TAP, &request, plugin, state(services))
            .await;
        let output = match outcome {
            // The plugin declared kinds and leaves the checking to the kernel.
            DispatchOutcome::NoHandler => continue,
            DispatchOutcome::Ok(result) => result.output,
            other => {
                error!(plugin = %plugin, tap = VALIDATE_TAP, outcome = ?other, "field validation failed; the write is refused");
                return Err(could_not_check(definitions, values).into());
            }
        };
        let Ok(answer) = serde_json::from_str::<FieldValidateResponse>(&output) else {
            error!(plugin = %plugin, tap = VALIDATE_TAP, "field validation answered malformed JSON; the write is refused");
            return Err(could_not_check(definitions, values).into());
        };
        if !answer.errors.is_empty() {
            for refusal in &answer.errors {
                match definition(definitions, &refusal.field) {
                    Some(field) if values.iter().any(|v| v.field == refusal.field) => {
                        if changed(&refusal.field) {
                            errors.push(FieldValueError::on_part(
                                field,
                                refusal.delta,
                                refusal.part.as_deref(),
                                &refusal.message,
                            ));
                        }
                    }
                    _ => {
                        error!(plugin = %plugin, field = %refusal.field, "field validation refused a field it was not given");
                        return Err(could_not_check(definitions, values).into());
                    }
                }
            }
            continue;
        }
        match answer.values {
            // Every answered value is one object: null or a list in its place
            // would leave nothing for the structural check to look at.
            Some(answered)
                if answered.len() == values.len() && answered.iter().all(Value::is_object) =>
            {
                normalised.extend(
                    values
                        .iter()
                        .zip(answered)
                        .filter(|(v, _)| changed(&v.field))
                        .map(|(v, a)| (v.field.clone(), v.delta, a)),
                );
            }
            _ => {
                error!(plugin = %plugin, tap = VALIDATE_TAP, "field validation answered the wrong number or shape of values; the write is refused");
                return Err(could_not_check(definitions, values).into());
            }
        }
    }
    if !errors.is_empty() {
        return Err(InvalidFieldValues(errors).into());
    }
    for (field, delta, value) in normalised {
        match fields.get_mut(&field) {
            Some(Value::Array(values)) => {
                if let Some(slot) = values.get_mut(delta) {
                    *slot = value;
                }
            }
            Some(slot) => *slot = value,
            None => {}
        }
    }
    Ok(())
}

/// The sanitised HTML the plugins' render taps answer for the values in
/// `fields`, by `(field, delta)`. A value with no entry is shown by the
/// default display: its plugin has no render tap, failed, timed out, answered
/// the wrong number of fragments, or answered one over the size cap.
pub(crate) async fn render(
    dispatcher: &TapDispatcher,
    services: &RequestServices,
    kinds: &FieldKinds,
    definitions: &[FieldDefinition],
    fields: &Value,
) -> HashMap<(String, usize), String> {
    let mut rendered = HashMap::new();
    let by_plugin = collect(fields, definitions, kinds, &|p| {
        has_handler(dispatcher, RENDER_TAP, p)
    });
    for (plugin, values) in by_plugin {
        let Ok(request) = serde_json::to_string(&FieldKindRequest {
            values: values.clone(),
        }) else {
            continue;
        };
        let output = match dispatcher
            .dispatch_to_plugin_outcome(RENDER_TAP, &request, &plugin, state(services))
            .await
        {
            DispatchOutcome::NoHandler => continue,
            DispatchOutcome::Ok(result) => result.output,
            other => {
                warn!(plugin = %plugin, tap = RENDER_TAP, outcome = ?other, "field render failed; showing the default display");
                continue;
            }
        };
        let answer = serde_json::from_str::<FieldRenderResponse>(&output)
            .ok()
            .filter(|a| a.html.len() == values.len());
        let Some(answer) = answer else {
            warn!(plugin = %plugin, tap = RENDER_TAP, "field render answered the wrong shape or number of fragments; showing the default display");
            continue;
        };
        for (value, html) in values.iter().zip(answer.html) {
            if html.len() > MAX_FRAGMENT_BYTES {
                warn!(plugin = %plugin, field = %value.field, "field render fragment over the size cap; showing the default display");
                continue;
            }
            rendered.insert(
                (value.field.clone(), value.delta),
                crate::content::block_types::sanitize_html(&html),
            );
        }
    }
    rendered
}
