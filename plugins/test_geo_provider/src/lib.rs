//! Fixture: a `geo.geocode` provider whose answer the address chooses, so the
//! slot's failure rules can be tested without a network.
//!
//! The address starts with `ok:` (found, in Paris), `none:` (not found),
//! `temp:` (temporary), `perm:` (permanent), `trap:` (the plugin traps),
//! `junk:` (an unreadable answer) or `far:` (coordinates out of range). Any
//! other address is not found.

use serde_json::{Value, json};
use trovato_sdk::plugin_tap;
use trovato_sdk::types::GeocodeRequest;

/// Answer as the address says.
#[plugin_tap]
pub fn tap_slot_geo_geocode(request: GeocodeRequest) -> Value {
    let address = request.address.as_str();
    let rest = address.split_once(':').map_or("", |(_, r)| r.trim());
    match address.split(':').next().unwrap_or("") {
        "ok" => json!({
            "result": "found", "latitude": 48.8584, "longitude": 2.2945,
            "label": format!("Scripted: {rest}"), "accuracy": "house"
        }),
        "temp" => json!({"result": "temporary", "message": "scripted outage"}),
        "perm" => json!({"result": "permanent", "message": "scripted refusal"}),
        "trap" => panic!("the fixture was asked to trap"),
        "junk" => Value::String("not an answer".into()),
        "far" => json!({
            "result": "found", "latitude": 91.5, "longitude": 0.0,
            "label": "nowhere", "accuracy": "city"
        }),
        _ => json!({"result": "not_found"}),
    }
}
