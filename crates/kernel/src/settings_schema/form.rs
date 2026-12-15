//! The admin form for any settings schema, generated on the server with the
//! Form API (`crate::form`), and the way back from its submission to
//! settings values.
//!
//! [`build_form`] makes one element per setting, in schema order: a text
//! field, text area, number input, checkbox or select by kind; a fieldset
//! for an image, a link, a list (one row per entry and one empty row) and a
//! `responsive` setting (one control per breakpoint the theme declares);
//! token pickers listing the theme's gap scale, colour tokens or the fixed
//! aspect ratios. Each input is named by the setting's path with `.` between
//! the parts (`gap.md`, `cards.1.title`, `image.alt`), so
//! [`values_from_post`] reads the submission back and [`form_errors`] puts
//! each refusal beside the control it is about.
//!
//! The form carries CSRF, `tap_form_alter` and the admin form templates as
//! every Form API form does; [`render_and_submit`] is the test helper that
//! renders a schema's form and submits it as a browser would.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value};

use super::kind::{FieldDefinition, FieldKind};
use super::validate::{ValidationContext, seconds};
use super::{SettingError, SettingsSchema};
use crate::content::submission::PostedForm;
use crate::form::{Form, FormElement, ValidationError};
use crate::theme::tokens::{ASPECT_RATIOS, Breakpoint};

/// The input name of a value at `path`: `cards[1].title` is
/// `cards.1.title`.
pub fn input_name(path: &str) -> String {
    path.replace('[', ".").replace(']', "")
}

/// The Form API errors for `errors`, each on the input its path names.
pub fn form_errors(errors: &[SettingError]) -> Vec<ValidationError> {
    errors
        .iter()
        .map(|e| {
            if e.path.is_empty() {
                ValidationError::form(e.message.clone())
            } else {
                ValidationError::field(input_name(&e.path), e.message.clone())
            }
        })
        .collect()
}

/// The form for `schema`, showing `values` (the stored settings, read
/// leniently; an absent setting shows its default). Hidden settings are
/// left out and keep their stored value on submission. The caller adds
/// the submit button, named `op`, and finishes it with `FormService::build`.
pub fn build_form(
    schema: &SettingsSchema,
    values: &Map<String, Value>,
    ctx: &ValidationContext<'_>,
    form_id: &str,
    action: &str,
) -> Form {
    let mut form = Form::new(form_id).action(action);
    let mut items: Vec<(&FieldDefinition, FormElement)> = Vec::new();
    for (weight, setting) in schema.settings().iter().enumerate() {
        if setting.hidden {
            continue;
        }
        let value = values
            .get(&setting.name)
            .or(setting.default.as_ref())
            .filter(|v| !v.is_null());
        let mut element = element_for(setting, &setting.kind, &setting.name, value, ctx, false);
        element.weight = i32::try_from(weight).unwrap_or(i32::MAX);
        // A setting a `forces` rule sets while the shown values trigger it
        // is drawn disabled, showing the forced value; the save sets it
        // whatever is posted (`SettingsSchema::validate`).
        let shown = |name: &str| {
            values
                .get(name)
                .or(schema.setting(name).and_then(|s| s.default.as_ref()))
        };
        for constraint in schema.constraints() {
            if let super::Constraint::Forces {
                when,
                is,
                then,
                value,
            } = constraint
                && *then == setting.name
                && super::constraint::same(shown(when), is)
            {
                element = element_for(
                    setting,
                    &setting.kind,
                    &setting.name,
                    Some(value),
                    ctx,
                    false,
                )
                .disabled()
                .attribute("data-forced-by", format!("{when}={is}"));
                element.weight = i32::try_from(weight).unwrap_or(i32::MAX);
            }
        }
        items.push((setting, element));
    }
    let (advanced, plain): (Vec<_>, Vec<_>) = items.into_iter().partition(|(s, _)| s.advanced);
    let mut weight = 0;
    for (name, element) in group_by_section(plain) {
        form = form.element(name, element.weight(weight));
        weight += 1;
    }
    if !advanced.is_empty() {
        let mut details = FormElement::fieldset_collapsible(true).title("Advanced settings");
        for (i, (name, element)) in group_by_section(advanced).into_iter().enumerate() {
            details = details.child(name, element.weight(i32::try_from(i).unwrap_or(i32::MAX)));
        }
        form = form.element("advanced.group", details.weight(weight));
    }
    form
}

/// `items` in order, the ones that share a `section` drawn in one fieldset
/// whose legend is the section label, placed where the section first appears.
fn group_by_section(items: Vec<(&FieldDefinition, FormElement)>) -> Vec<(String, FormElement)> {
    let mut out: Vec<(String, FormElement)> = Vec::new();
    let mut sections: Vec<(String, usize)> = Vec::new();
    for (setting, element) in items {
        let Some(label) = &setting.section else {
            out.push((setting.name.clone(), element));
            continue;
        };
        let at = match sections.iter().find(|(l, _)| l == label) {
            Some((_, at)) => *at,
            None => {
                // A key no setting name can have, so it never collides.
                let key = format!("section.{}", sections.len());
                out.push((key, FormElement::fieldset().title(label.clone())));
                sections.push((label.clone(), out.len() - 1));
                out.len() - 1
            }
        };
        let group = &mut out[at].1;
        let weight = i32::try_from(group.children.len()).unwrap_or(i32::MAX);
        group
            .children
            .insert(setting.name.clone(), element.weight(weight));
    }
    out
}

/// The title a setting's control shows: its label, or its name.
fn title_of(setting: &FieldDefinition) -> String {
    setting
        .label
        .clone()
        .unwrap_or_else(|| setting.name.clone())
}

/// Text for an input's value: a string as it is, anything else as JSON.
fn text_of(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        other => Some(other.to_string()),
    }
}

/// The control for one value of `kind` named `name`. `optional_choice` is
/// set for a breakpoint other than `base`, which may be left to inherit.
fn element_for(
    setting: &FieldDefinition,
    kind: &FieldKind,
    name: &str,
    value: Option<&Value>,
    ctx: &ValidationContext<'_>,
    optional_choice: bool,
) -> FormElement {
    let mut element = match kind {
        FieldKind::Text {
            max_length,
            multiline,
            ..
        } => {
            let mut e = if *multiline {
                FormElement::textarea(4)
            } else {
                FormElement::textfield()
            };
            if let Some(max) = max_length {
                e = e.max_length(*max);
            }
            e
        }
        FieldKind::RichText { .. } => FormElement::textarea(8),
        FieldKind::Number { min, max, integer } => {
            let mut e =
                FormElement::input("number").attribute("step", if *integer { "1" } else { "any" });
            if let Some(min) = min {
                e = e.attribute("min", min.to_string());
            }
            if let Some(max) = max {
                e = e.attribute("max", max.to_string());
            }
            e
        }
        FieldKind::Integer { min, max, step } => {
            let mut e = FormElement::input("number").attribute("step", step.to_string());
            if let Some(min) = min {
                e = e.attribute("min", min.to_string());
            }
            if let Some(max) = max {
                e = e.attribute("max", max.to_string());
            }
            e
        }
        FieldKind::Duration { min, max } => FormElement::input("number")
            .attribute("step", "0.001")
            .attribute("min", seconds(*min))
            .attribute("max", seconds(*max))
            .unit("seconds"),
        FieldKind::HeadingLevel => FormElement::select(
            (2..=6)
                .map(|l| (l.to_string(), format!("Heading {l}")))
                .collect(),
        ),
        FieldKind::Url | FieldKind::Reference { .. } => FormElement::textfield(),
        FieldKind::Email => FormElement::input("email"),
        FieldKind::Secret { max_length } => {
            // Only whether a value is stored, never the value.
            let set = value
                .and_then(Value::as_str)
                .is_some_and(|text| !text.is_empty());
            FormElement::fieldset()
                .child(
                    format!("{name}.status"),
                    FormElement::markup(format!(
                        r#"<p class="description">{}</p>"#,
                        if set { "Set" } else { "Not set" }
                    )),
                )
                .child(
                    name,
                    FormElement::password()
                        .title("New value")
                        .description("Leave blank to keep the current value.")
                        .attribute("maxlength", max_length.to_string())
                        .attribute("autocomplete", "new-password"),
                )
                .child(
                    format!("{name}.clear"),
                    FormElement::checkbox()
                        .title("Clear")
                        .description("Remove the stored value."),
                )
        }
        FieldKind::Image { .. } => {
            let part = |key: &str| value.and_then(|v| v.get(key));
            FormElement::fieldset()
                .child(
                    format!("{name}.src"),
                    with_value(FormElement::textfield().title("Image URL"), part("src")),
                )
                .child(
                    format!("{name}.alt"),
                    with_value(FormElement::textfield().title("Alt text"), part("alt")),
                )
                .child(
                    format!("{name}.decorative"),
                    FormElement::checkbox()
                        .title("Decorative: no alt text")
                        .default_value(part("decorative").and_then(Value::as_bool) == Some(true)),
                )
        }
        FieldKind::Link { .. } => {
            let part = |key: &str| value.and_then(|v| v.get(key));
            FormElement::fieldset()
                .child(
                    format!("{name}.url"),
                    with_value(FormElement::textfield().title("URL"), part("url")),
                )
                .child(
                    format!("{name}.label"),
                    with_value(FormElement::textfield().title("Label"), part("label")),
                )
                .child(
                    format!("{name}.new_tab"),
                    FormElement::checkbox()
                        .title("Open in a new tab")
                        .default_value(part("new_tab").and_then(Value::as_bool) == Some(true)),
                )
        }
        FieldKind::Select { options } => FormElement::select(
            options
                .iter()
                .map(|o| {
                    (
                        o.value.clone(),
                        o.label.clone().unwrap_or_else(|| o.value.clone()),
                    )
                })
                .collect(),
        ),
        FieldKind::Boolean if optional_choice => FormElement::select(vec![
            ("true".into(), "Yes".into()),
            ("false".into(), "No".into()),
        ]),
        FieldKind::Boolean => FormElement::checkbox(),
        FieldKind::List {
            fields, max_items, ..
        } => {
            let entries = value.and_then(Value::as_array).cloned().unwrap_or_default();
            let rows = (entries.len() + 1).min(max_items.unwrap_or(usize::MAX).max(entries.len()));
            let mut e = FormElement::fieldset();
            for i in 0..rows {
                let entry = entries.get(i);
                let mut row = FormElement::fieldset()
                    .title(format!("Entry {}", i + 1))
                    .weight(i32::try_from(i).unwrap_or(i32::MAX));
                // A stored entry says so, so one whose only values are
                // unticked checkboxes is kept; the empty row added for a
                // new entry carries no mark.
                if entry.is_some() {
                    row = row.child(
                        format!("{name}.{i}.{ENTRY_MARK}"),
                        FormElement::hidden().default_value("1"),
                    );
                }
                for (j, field) in fields.iter().enumerate() {
                    let child_name = format!("{name}.{i}.{}", field.name);
                    let mut child = element_for(
                        field,
                        &field.kind,
                        &child_name,
                        entry.and_then(|e| e.get(&field.name)),
                        ctx,
                        false,
                    );
                    child.weight = i32::try_from(j).unwrap_or(i32::MAX);
                    // The empty row may be left empty: a browser must not
                    // demand its fields. The save checks an entry made.
                    if entry.is_none() {
                        child.required = false;
                    }
                    row = row.child(child_name, child);
                }
                e = e.child(format!("{name}.{i}"), row);
            }
            e
        }
        FieldKind::Spacing => FormElement::select(
            ctx.tokens
                .gaps
                .iter()
                .map(|(g, rem)| (g.clone(), format!("{g} ({rem}rem)")))
                .collect(),
        )
        .data_options(),
        FieldKind::AspectRatio => FormElement::select(
            ASPECT_RATIOS
                .iter()
                .map(|r| ((*r).to_string(), (*r).to_string()))
                .collect(),
        )
        .data_options(),
        FieldKind::Color => FormElement::select(
            ctx.tokens
                .colors
                .iter()
                .map(|c| (c.clone(), c.clone()))
                .collect(),
        )
        .data_options(),
        FieldKind::Field { types } => match ctx.item_fields {
            Some(fields) => FormElement::select(
                fields
                    .iter()
                    .filter(|f| types.is_empty() || types.contains(&f.field_type))
                    .map(|f| (f.name.clone(), f.name.clone()))
                    .collect(),
            )
            .data_options(),
            None => FormElement::textfield(),
        },
        FieldKind::Lens => names_or_text(ctx.lenses.map(|s| s.iter().cloned().collect())),
        FieldKind::ImageSet => names_or_text(ctx.image_sets.map(|s| s.iter().cloned().collect())),
        FieldKind::Look => names_or_text(ctx.looks.map(|looks| {
            looks
                .iter()
                .filter(|(_, accepts)| match ctx.field_type {
                    Some(t) => accepts.is_empty() || accepts.iter().any(|a| a == t),
                    None => true,
                })
                .map(|(name, _)| name.clone())
                .collect()
        })),
        FieldKind::Responsive { of } => {
            let mut e = FormElement::fieldset();
            for (i, breakpoint) in ctx.tokens.declared().into_iter().enumerate() {
                let key = breakpoint.as_str();
                let child_name = format!("{name}.{key}");
                let inner_value = value.and_then(|v| v.get(key));
                let base = breakpoint == Breakpoint::Base;
                let mut child = element_for(setting, of, &child_name, inner_value, ctx, !base);
                child.title = Some(if base {
                    "Every width".to_string()
                } else {
                    let width = ctx
                        .tokens
                        .breakpoints
                        .iter()
                        .find(|(b, _)| *b == breakpoint)
                        .map_or(0, |(_, w)| *w);
                    format!("{width}px and wider")
                });
                child.description = None;
                // A checkbox is never required: unticked is its value.
                child.required = base && setting.required && !matches!(**of, FieldKind::Boolean);
                child.weight = i32::try_from(i).unwrap_or(i32::MAX);
                e = e.child(child_name, child);
            }
            // A value for a breakpoint this theme does not declare is kept
            // (another theme may), carried through the form unseen.
            let declared = ctx.tokens.declared();
            for breakpoint in Breakpoint::ALL {
                if declared.contains(&breakpoint) {
                    continue;
                }
                let key = breakpoint.as_str();
                // Written as the visible control would post it: a duration
                // in seconds, so it reads back as the same milliseconds.
                let carried = value.and_then(|v| v.get(key));
                let text = match (&**of, carried.and_then(Value::as_u64)) {
                    (FieldKind::Duration { .. }, Some(ms)) => Some(seconds(ms)),
                    _ => text_of(carried),
                };
                if let Some(text) = text {
                    e = e.child(
                        format!("{name}.{key}"),
                        FormElement::hidden().default_value(text),
                    );
                }
            }
            e
        }
    };
    if !matches!(
        kind,
        FieldKind::Image { .. }
            | FieldKind::Link { .. }
            | FieldKind::List { .. }
            | FieldKind::Secret { .. }
            | FieldKind::Responsive { .. }
    ) {
        element = match kind {
            FieldKind::Boolean if !optional_choice => {
                element.default_value(value.and_then(Value::as_bool) == Some(true))
            }
            FieldKind::Duration { .. } => match value.and_then(Value::as_u64) {
                Some(ms) => element.default_value(seconds(ms)),
                None => element,
            },
            _ => with_value(element, value),
        };
    }
    element.title = Some(title_of(setting));
    element.description = setting.help.clone();
    // A checkbox is never required: unchecked is its value.
    element.required = setting.required && !optional_choice && !matches!(kind, FieldKind::Boolean);
    element
}

/// `element` showing `value` as text, if there is one.
fn with_value(element: FormElement, value: Option<&Value>) -> FormElement {
    match text_of(value) {
        Some(text) => element.default_value(text),
        None => element,
    }
}

/// A select of `names` when the registry exists, a text field otherwise.
fn names_or_text(names: Option<Vec<String>>) -> FormElement {
    match names {
        Some(names) => {
            FormElement::select(names.into_iter().map(|n| (n.clone(), n)).collect()).data_options()
        }
        None => FormElement::textfield(),
    }
}

/// The settings a submission of [`build_form`]'s form gives, checked
/// strictly ([`SettingsSchema::validate`]). `current` supplies the values of
/// hidden settings, which the form does not show. A posted name that is not
/// an input of the form (an unknown setting, `gap.xxl`, a list field the
/// entry does not declare) is refused, naming it; the Form API's own inputs
/// (`_token`, `_form_build_id`) and a submit button named `op` are not
/// settings and pass.
pub fn values_from_post(
    schema: &SettingsSchema,
    posted: &PostedForm,
    current: &Map<String, Value>,
    ctx: &ValidationContext<'_>,
) -> Result<Map<String, Value>, Vec<SettingError>> {
    let mut unknown = Vec::new();
    for (posted_name, _) in &posted.0 {
        // The Form API's own inputs (`_token`, `_form_build_id`) and the
        // submit button, which a settings form names `op`.
        if posted_name.starts_with('_')
            || posted_name == "op"
            || unknown
                .iter()
                .any(|e: &SettingError| e.path == *posted_name)
        {
            continue;
        }
        let mut parts = posted_name.split('.');
        let head = parts.next().unwrap_or("");
        let rest: Vec<&str> = parts.collect();
        let known = schema
            .setting(head)
            .filter(|s| !s.hidden)
            .is_some_and(|s| is_input_of(&s.kind, &rest));
        if !known {
            unknown.push(SettingError {
                path: posted_name.clone(),
                message: "is not a setting of this form".into(),
            });
        }
    }
    let mut values = Map::new();
    for setting in schema.settings() {
        let value = if let FieldKind::Secret { .. } = setting.kind {
            // Cleared on request, replaced when something is typed, and
            // otherwise kept: the form never shows the stored value, so an
            // empty field means no change.
            if posted.contains(&format!("{}.clear", setting.name)) {
                Value::Null
            } else {
                match decode(&setting.kind, &setting.name, posted, false) {
                    Value::Null => current.get(&setting.name).cloned().unwrap_or(Value::Null),
                    typed => typed,
                }
            }
        } else if setting.hidden {
            current.get(&setting.name).cloned().unwrap_or(Value::Null)
        } else {
            decode(&setting.kind, &setting.name, posted, false)
        };
        if !value.is_null() {
            values.insert(setting.name.clone(), value);
        }
    }
    match schema.validate(&Value::Object(values), ctx) {
        Ok(values) if unknown.is_empty() => Ok(values),
        Ok(_) => Err(unknown),
        Err(errors) => {
            unknown.extend(errors);
            Err(unknown)
        }
    }
}

/// What a submission shows when its form is drawn again with errors: each
/// shown setting as it was entered, unchecked, so a refused value stays in
/// its control for the person to correct. A secret is never taken from the
/// submission, so a typed secret is not echoed back: it shows `current`'s
/// state, or "Not set" when Clear was ticked. Hidden settings show `current`.
pub fn posted_values(
    schema: &SettingsSchema,
    posted: &PostedForm,
    current: &Map<String, Value>,
) -> Map<String, Value> {
    let mut values = Map::new();
    for setting in schema.settings() {
        let value = match setting.kind {
            FieldKind::Secret { .. } if posted.contains(&format!("{}.clear", setting.name)) => {
                Value::Null
            }
            FieldKind::Secret { .. } => current.get(&setting.name).cloned().unwrap_or(Value::Null),
            _ if setting.hidden => current.get(&setting.name).cloned().unwrap_or(Value::Null),
            _ => decode(&setting.kind, &setting.name, posted, false),
        };
        if !value.is_null() {
            values.insert(setting.name.clone(), value);
        }
    }
    values
}

/// The hidden input that marks a list row as a stored entry.
const ENTRY_MARK: &str = "_entry";

/// Whether `rest` (an input name's parts after the setting's name) names an
/// input [`build_form`] draws for a value of `kind`: nothing for a single
/// value, a part of an image or link, a breakpoint, or a list row's field
/// or mark.
fn is_input_of(kind: &FieldKind, rest: &[&str]) -> bool {
    match kind {
        FieldKind::Secret { .. } => matches!(rest, [] | ["clear"]),
        FieldKind::Image { .. } => matches!(rest, ["src" | "alt" | "decorative"]),
        FieldKind::Link { .. } => matches!(rest, ["url" | "label" | "new_tab"]),
        FieldKind::Responsive { .. } => {
            matches!(rest, [key] if Breakpoint::parse(key).is_some())
        }
        FieldKind::List { fields, .. } => match rest {
            [row, tail @ ..] if row.parse::<usize>().is_ok() => match tail {
                [mark] if *mark == ENTRY_MARK => true,
                [field, more @ ..] => fields
                    .iter()
                    .find(|f| f.name == *field)
                    .is_some_and(|f| is_input_of(&f.kind, more)),
                [] => false,
            },
            _ => false,
        },
        _ => rest.is_empty(),
    }
}

/// What the inputs named for a `kind` value at `name` posted, as the JSON
/// the validator checks: `null` when nothing was entered. Text that does
/// not parse as the number a numeric kind wants is passed on as text, so
/// the validator names what is wrong with it.
fn decode(kind: &FieldKind, name: &str, posted: &PostedForm, optional_choice: bool) -> Value {
    let text = || posted.get(name).unwrap_or("").trim().to_string();
    let string_or_null = |s: String| {
        if s.is_empty() {
            Value::Null
        } else {
            Value::String(s)
        }
    };
    match kind {
        FieldKind::Text { .. } | FieldKind::RichText { .. } => {
            string_or_null(posted.get(name).unwrap_or("").to_string())
        }
        FieldKind::Number { .. } => {
            let s = text();
            match s.parse::<i64>() {
                Ok(n) => Value::from(n),
                Err(_) => s
                    .parse::<f64>()
                    .ok()
                    .and_then(serde_json::Number::from_f64)
                    .map_or_else(|| string_or_null(s.clone()), Value::Number),
            }
        }
        FieldKind::Integer { .. } | FieldKind::HeadingLevel => {
            let s = text();
            match s.parse::<i64>() {
                Ok(n) => Value::from(n),
                Err(_) => s
                    .parse::<f64>()
                    .ok()
                    .and_then(serde_json::Number::from_f64)
                    .map_or_else(|| string_or_null(s.clone()), Value::Number),
            }
        }
        FieldKind::Duration { .. } => {
            let s = text();
            match parse_seconds(&s) {
                Some(ms) => Value::from(ms),
                None => string_or_null(s),
            }
        }
        FieldKind::Boolean if optional_choice => match text().as_str() {
            "true" => Value::Bool(true),
            "false" => Value::Bool(false),
            "" => Value::Null,
            other => Value::String(other.to_string()),
        },
        FieldKind::Boolean => Value::Bool(posted.contains(name)),
        FieldKind::Email | FieldKind::Secret { .. } => string_or_null(text()),
        FieldKind::Url
        | FieldKind::Reference { .. }
        | FieldKind::Select { .. }
        | FieldKind::Spacing
        | FieldKind::AspectRatio
        | FieldKind::Color
        | FieldKind::Field { .. }
        | FieldKind::Lens
        | FieldKind::Look
        | FieldKind::ImageSet => string_or_null(text()),
        FieldKind::Image { .. } => {
            let src = posted.get(&format!("{name}.src")).unwrap_or("").trim();
            let alt = posted.get(&format!("{name}.alt")).unwrap_or("");
            let decorative = posted.contains(&format!("{name}.decorative"));
            if src.is_empty() && alt.is_empty() && !decorative {
                Value::Null
            } else {
                serde_json::json!({ "src": src, "alt": alt, "decorative": decorative })
            }
        }
        FieldKind::Link { .. } => {
            let url = posted.get(&format!("{name}.url")).unwrap_or("").trim();
            let label = posted.get(&format!("{name}.label")).unwrap_or("");
            let new_tab = posted.contains(&format!("{name}.new_tab"));
            if url.is_empty() && label.is_empty() {
                Value::Null
            } else {
                serde_json::json!({ "url": url, "label": label, "new_tab": new_tab })
            }
        }
        FieldKind::List { fields, .. } => {
            let prefix = format!("{name}.");
            let mut rows: Vec<usize> = posted
                .0
                .iter()
                .filter_map(|(k, _)| k.strip_prefix(&prefix)?.split('.').next()?.parse().ok())
                .collect();
            rows.sort_unstable();
            rows.dedup();
            let mut entries = Vec::new();
            for i in rows {
                let mut entry = Map::new();
                for field in fields {
                    let value = decode(
                        &field.kind,
                        &format!("{name}.{i}.{}", field.name),
                        posted,
                        false,
                    );
                    if !value.is_null() {
                        entry.insert(field.name.clone(), value);
                    }
                }
                // A stored entry is kept as posted. A new row's unticked
                // checkboxes alone (the empty row) make no entry; in a row
                // with anything else, unticked is false.
                let stored = posted.contains(&format!("{name}.{i}.{ENTRY_MARK}"));
                if stored || entry.values().any(|v| *v != Value::Bool(false)) {
                    entries.push(Value::Object(entry));
                }
            }
            if entries.is_empty() {
                Value::Null
            } else {
                Value::Array(entries)
            }
        }
        FieldKind::Responsive { of } => {
            let mut out = Map::new();
            for breakpoint in Breakpoint::ALL {
                let key = breakpoint.as_str();
                let input = format!("{name}.{key}");
                // `base` of a boolean is a checkbox: unticked is false. A
                // larger breakpoint's is a choice that may be left empty.
                if matches!(**of, FieldKind::Boolean) && breakpoint == Breakpoint::Base {
                    out.insert(key.to_string(), Value::Bool(posted.contains(&input)));
                    continue;
                }
                let value = decode(of, &input, posted, breakpoint != Breakpoint::Base);
                if !value.is_null() {
                    out.insert(key.to_string(), value);
                }
            }
            if out.is_empty() {
                Value::Null
            } else {
                Value::Object(out)
            }
        }
    }
}

/// Seconds as written in the form (`1.5`) as whole milliseconds; `None`
/// for anything else, more than three decimals included.
fn parse_seconds(text: &str) -> Option<u64> {
    let (whole, frac) = text.split_once('.').unwrap_or((text, ""));
    if whole.is_empty() && frac.is_empty() {
        return None;
    }
    if !whole.chars().all(|c| c.is_ascii_digit())
        || !frac.chars().all(|c| c.is_ascii_digit())
        || frac.len() > 3
    {
        return None;
    }
    let whole: u64 = if whole.is_empty() {
        0
    } else {
        whole.parse().ok()?
    };
    let frac: u64 = format!("{frac:0<3}").parse().ok()?;
    whole.checked_mul(1000)?.checked_add(frac)
}

// ---------------------------------------------------------------------------
// Rendering and submitting, as a browser would (the test helper)
// ---------------------------------------------------------------------------

// Infallible: hard-coded valid regex patterns.
#[allow(clippy::expect_used)]
static CONTROL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?s)<(?:(input)\b([^>]*)>|(select|textarea)\b([^>]*)>(.*?)</(?:select|textarea)>)"#,
    )
    .expect("hard-coded regex")
});
#[allow(clippy::expect_used)]
static ATTR_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"([a-zA-Z_:][-a-zA-Z0-9_:.]*)(?:\s*=\s*"([^"]*)")?"#).expect("hard-coded regex")
});
#[allow(clippy::expect_used)]
static OPTION_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"<option\b([^>]*)>"#).expect("hard-coded regex"));

/// Undo Tera's HTML escaping of an attribute or text value.
fn unescape(text: &str) -> String {
    text.replace("&quot;", "\"")
        .replace("&#x27;", "'")
        .replace("&#x2F;", "/")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

fn attrs(text: &str) -> BTreeMap<String, Option<String>> {
    ATTR_RE
        .captures_iter(text)
        .map(|c| (c[1].to_string(), c.get(2).map(|v| unescape(v.as_str()))))
        .collect()
}

/// One control a rendered form holds.
#[derive(Debug, Clone)]
struct Control {
    name: String,
    kind: &'static str,
    value: String,
    checked: bool,
    options: Vec<String>,
}

/// The controls of a rendered form, in document order, disabled ones and
/// the CSRF and build id inputs left out.
fn controls(html: &str) -> Vec<Control> {
    let mut out = Vec::new();
    for cap in CONTROL_RE.captures_iter(html) {
        let (tag, attr_text, body) = match cap.get(1) {
            Some(input) => (input.as_str(), cap.get(2), None),
            None => (
                cap.get(3).map_or("", |m| m.as_str()),
                cap.get(4),
                cap.get(5),
            ),
        };
        let attributes = attrs(attr_text.map_or("", |m| m.as_str()));
        let Some(Some(name)) = attributes.get("name") else {
            continue;
        };
        if attributes.contains_key("disabled") || name.starts_with('_') || name == "form_build_id" {
            continue;
        }
        let body = body.map_or("", |m| m.as_str());
        let control = match tag {
            "select" => {
                let options: Vec<(String, bool)> = OPTION_RE
                    .captures_iter(body)
                    .map(|o| {
                        let a = attrs(&o[1]);
                        (
                            a.get("value").cloned().flatten().unwrap_or_default(),
                            a.contains_key("selected"),
                        )
                    })
                    .collect();
                let value = options
                    .iter()
                    .find(|(_, s)| *s)
                    .or(options.first())
                    .map(|(v, _)| v.clone())
                    .unwrap_or_default();
                Control {
                    name: name.clone(),
                    kind: "select",
                    value,
                    checked: false,
                    options: options.into_iter().map(|(v, _)| v).collect(),
                }
            }
            "textarea" => Control {
                name: name.clone(),
                kind: "textarea",
                value: unescape(body),
                checked: false,
                options: Vec::new(),
            },
            _ => {
                let ty = attributes
                    .get("type")
                    .cloned()
                    .flatten()
                    .unwrap_or_default();
                if ty == "submit" {
                    continue;
                }
                Control {
                    name: name.clone(),
                    kind: if ty == "checkbox" {
                        "checkbox"
                    } else {
                        "input"
                    },
                    value: attributes
                        .get("value")
                        .cloned()
                        .flatten()
                        .unwrap_or_default(),
                    checked: attributes.contains_key("checked"),
                    options: Vec::new(),
                }
            }
        };
        out.push(control);
    }
    out
}

/// What a browser posts for `html` (a rendered form) after the user makes
/// `changes`: for a checkbox `Some(_)` ticks it and `None` clears it; for
/// any other control `Some(v)` sets its value (a select's must be one of its
/// options). A change naming no control, or an option a select lacks, is an
/// error: a browser could not post it.
pub fn submission(html: &str, changes: &[(&str, Option<&str>)]) -> Result<PostedForm, String> {
    let mut controls = controls(html);
    for (name, change) in changes {
        let Some(control) = controls.iter_mut().find(|c| c.name == *name) else {
            return Err(format!("the form has no control named {name}"));
        };
        match control.kind {
            "checkbox" => control.checked = change.is_some(),
            "select" => {
                let v = change.unwrap_or("");
                if !control.options.iter().any(|o| o == v) {
                    return Err(format!("select {name} has no option {v:?}"));
                }
                control.value = v.to_string();
            }
            _ => control.value = change.unwrap_or("").to_string(),
        }
    }
    Ok(PostedForm(
        controls
            .into_iter()
            .filter(|c| c.kind != "checkbox" || c.checked)
            .map(|c| {
                let value = if c.kind == "checkbox" && c.value.is_empty() {
                    "1".to_string()
                } else {
                    c.value
                };
                (c.name, value)
            })
            .collect(),
    ))
}

/// What [`render_and_submit`] gives: the rendered form, the outcome of its
/// submission, and on refusal the form rendered again with the errors.
pub type Submitted = (
    String,
    Result<Map<String, Value>, Vec<SettingError>>,
    Option<String>,
);

/// The test helper: render `schema`'s admin form showing `current` with
/// `engine`, submit it as a browser would after `changes` ([`submission`]),
/// and read the submission back ([`values_from_post`]). Returns the HTML
/// and the outcome; on refusal, the form rendered again with the errors
/// beside their controls is the third element.
///
/// # Errors
///
/// When the form does not render, or a change names no control.
pub fn render_and_submit(
    engine: &crate::theme::ThemeEngine,
    schema: &SettingsSchema,
    current: &Map<String, Value>,
    ctx: &ValidationContext<'_>,
    changes: &[(&str, Option<&str>)],
) -> anyhow::Result<Submitted> {
    let form = build_form(
        schema,
        current,
        ctx,
        "settings_schema_test",
        "/admin/settings-test",
    );
    let html = engine.render_form(&form)?;
    let posted = submission(&html, changes).map_err(anyhow::Error::msg)?;
    let outcome = values_from_post(schema, &posted, current, ctx);
    let again = match &outcome {
        Err(errors) => Some(engine.render_form_with_errors(&form, &form_errors(errors))?),
        Ok(_) => None,
    };
    Ok((html, outcome, again))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn seconds_parse_to_whole_milliseconds() {
        assert_eq!(parse_seconds("1.5"), Some(1500));
        assert_eq!(parse_seconds("2"), Some(2000));
        assert_eq!(parse_seconds(".25"), Some(250));
        assert_eq!(parse_seconds("0.001"), Some(1));
        assert_eq!(parse_seconds("0.0005"), None);
        assert_eq!(parse_seconds("-1"), None);
        assert_eq!(parse_seconds(""), None);
        assert_eq!(parse_seconds("abc"), None);
    }

    #[test]
    fn input_names_use_dots() {
        assert_eq!(input_name("cards[1].link.url"), "cards.1.link.url");
        assert_eq!(input_name("gap.md"), "gap.md");
    }
}
