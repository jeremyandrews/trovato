//! Fixture for the `geo` host interface: the pattern a plugin's address field
//! kind uses to fill a point on save (`docs/plugin-development.md`).
//!
//! The kind `test_geo_caller:address` has parts `address`, `lat`, `lon` and
//! `label`. `tap_field_validate` asks the kernel to geocode the address and, when
//! it is found, fills the point; in every other case (not found, a provider down,
//! no provider at all) it leaves the point empty and accepts the value, because a
//! geocoding failure never fails a save.

use serde_json::{Value, json};
use trovato_sdk::host;
use trovato_sdk::plugin_tap;
use trovato_sdk::types::{
    FieldKind, FieldKindPart, FieldKindRequest, FieldValidateResponse, GeocodeRequest,
    GeocodeResponse, PartInput,
};

const ADDRESS: &str = "test_geo_caller:address";

/// Declare the `address` kind.
#[plugin_tap]
pub fn tap_field_kinds() -> Vec<FieldKind> {
    vec![
        FieldKind::new(ADDRESS, "Address with a point")
            .part(FieldKindPart::new("address", "Address", PartInput::text()).required())
            .part(FieldKindPart::new("lat", "Latitude", PartInput::number()))
            .part(FieldKindPart::new("lon", "Longitude", PartInput::number()))
            .part(FieldKindPart::new("label", "Place name", PartInput::text())),
    ]
}

/// Fill the point of every address, or leave it empty.
#[plugin_tap]
pub fn tap_field_validate(request: FieldKindRequest) -> FieldValidateResponse {
    let values = request
        .values
        .iter()
        .map(|entry| {
            let mut value = entry.value.clone();
            // A point from an earlier save belongs to the old address.
            if let Some(object) = value.as_object_mut() {
                for part in ["lat", "lon", "label"] {
                    object.remove(part);
                }
            }
            let address = value.get("address").and_then(Value::as_str).unwrap_or("");
            let point = host::geocode(&GeocodeRequest::new(address));
            if let (
                Ok(GeocodeResponse::Found {
                    latitude,
                    longitude,
                    label,
                    ..
                }),
                Some(object),
            ) = (point, value.as_object_mut())
            {
                object.insert("lat".into(), json!(latitude));
                object.insert("lon".into(), json!(longitude));
                object.insert("label".into(), json!(label));
            }
            value
        })
        .collect();
    FieldValidateResponse::accept(values)
}
