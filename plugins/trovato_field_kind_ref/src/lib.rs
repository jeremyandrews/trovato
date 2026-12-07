//! Reference plugin for plugin declared field kinds.
//!
//! Declares `trovato_field_kind_ref:point` (parts `lat`, `lon`, `label`) and
//! implements both optional taps: `tap_field_validate` checks the ranges and
//! normalises coordinates to six decimals, `tap_field_render` answers markup
//! the kernel must sanitise. The labels `trap`, `spin`, `short` and `broken`
//! trigger the failures the kernel has to survive (`null`, `array` and `extra`
//! answer a value of the wrong shape); they are for tests.

use serde_json::{Value, json};
use trovato_sdk::plugin_tap;
use trovato_sdk::types::{
    FieldKind, FieldKindPart, FieldKindRequest, FieldRenderResponse, FieldValidateResponse,
    FieldValueRefusal, PartInput,
};

/// The kind this plugin declares.
const POINT: &str = "trovato_field_kind_ref:point";

/// Declare the `point` kind.
#[plugin_tap]
pub fn tap_field_kinds() -> Vec<FieldKind> {
    vec![
        FieldKind::new(POINT, "Geographic point")
            .part(FieldKindPart::new("lat", "Latitude", PartInput::number()).required())
            .part(FieldKindPart::new("lon", "Longitude", PartInput::number()).required())
            .part(FieldKindPart::new("label", "Place name", PartInput::text())),
    ]
}

/// Round to six decimals.
fn six(n: f64) -> Value {
    let rounded = (n * 1_000_000.0).round() / 1_000_000.0;
    // A whole number stays an integer, as the form and an API client write it.
    if rounded.fract() == 0.0 && rounded.abs() < 1e15 {
        return Value::from(rounded as i64);
    }
    serde_json::Number::from_f64(rounded).map_or(Value::Null, Value::Number)
}

/// Validate and normalise every point of the item.
#[plugin_tap]
pub fn tap_field_validate(request: FieldKindRequest) -> FieldValidateResponse {
    let mut errors = Vec::new();
    let mut values = Vec::new();
    for entry in &request.values {
        let label = entry.value.get("label").and_then(Value::as_str);
        match label {
            Some("trap") => panic!("the fixture was asked to trap"),
            // The fixture runs past its time budget on purpose, so a test can
            // watch the kernel cut it off.
            #[allow(clippy::empty_loop)]
            Some("spin") => loop {},
            _ => {}
        }
        let lat = entry.value.get("lat").and_then(Value::as_f64);
        let lon = entry.value.get("lon").and_then(Value::as_f64);
        let mut refuse = |part: &str, message: &str| {
            errors.push(FieldValueRefusal {
                field: entry.field.clone(),
                delta: entry.delta,
                part: Some(part.to_string()),
                message: message.to_string(),
            });
        };
        match lat {
            Some(v) if (-90.0..=90.0).contains(&v) => {}
            _ => refuse("lat", "Latitude must be between -90 and 90."),
        }
        match lon {
            Some(v) if (-180.0..=180.0).contains(&v) => {}
            _ => refuse("lon", "Longitude must be between -180 and 180."),
        }
        let mut value = entry.value.clone();
        if let (Some(lat), Some(lon), Some(object)) = (lat, lon, value.as_object_mut()) {
            object.insert("lat".into(), six(lat));
            object.insert("lon".into(), six(lon));
        }
        // Answers the kernel must not store: a value that is not an object,
        // and one with a part the declaration lacks.
        match label {
            Some("null") => value = Value::Null,
            Some("array") => value = json!([value]),
            Some("extra") => {
                if let Some(object) = value.as_object_mut() {
                    object.insert("altitude".into(), json!(3));
                }
            }
            _ => {}
        }
        values.push(value);
    }
    if !errors.is_empty() {
        return FieldValidateResponse::refuse(errors);
    }
    if request
        .values
        .iter()
        .any(|v| v.value.get("label") == Some(&json!("short")))
    {
        values.pop();
    }
    FieldValidateResponse::accept(values)
}

/// Render every point as markup of the plugin's own, deliberately including a
/// script and an event handler the kernel must remove.
#[plugin_tap]
pub fn tap_field_render(request: FieldKindRequest) -> FieldRenderResponse {
    if request
        .values
        .iter()
        .any(|v| v.value.get("label") == Some(&json!("rtrap")))
    {
        panic!("the fixture was asked to trap in its render tap");
    }
    let mut html: Vec<String> = request
        .values
        .iter()
        .map(|entry| {
            let lat = entry
                .value
                .get("lat")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            let lon = entry
                .value
                .get("lon")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            let label = entry
                .value
                .get("label")
                .and_then(Value::as_str)
                .unwrap_or("");
            format!(
                "<div class=\"point\" onclick=\"steal()\"><script>alert(1)</script>\
                 <strong>{label}</strong> \
                 <span class=\"point__coords\">{lat:.6}, {lon:.6}</span></div>"
            )
        })
        .collect();
    if request
        .values
        .iter()
        .any(|v| v.value.get("label") == Some(&json!("broken")))
    {
        html.pop();
    }
    FieldRenderResponse { html }
}
