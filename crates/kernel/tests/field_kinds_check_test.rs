#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The two checks a plugin declared field kind passes (B314): the declaration
//! check, run once when plugins load, and the structural value check, run by
//! every write path. Both are pure; no database or Redis is needed.

use serde_json::{Value, json};
use trovato_kernel::content::field_kinds::{
    FieldKinds, MAX_VALUE_BYTES, check_declaration, check_value,
};
use trovato_sdk::types::{FieldKind, FieldKindPart, PartInput};

fn point() -> FieldKind {
    FieldKind::new("geo:point", "Point")
        .part(
            FieldKindPart::new(
                "lat",
                "Latitude",
                PartInput::Number {
                    min: Some(-90.0),
                    max: Some(90.0),
                    step: None,
                },
            )
            .required(),
        )
        .part(FieldKindPart::new("lon", "Longitude", PartInput::number()).required())
        .part(FieldKindPart::new(
            "label",
            "Label",
            PartInput::Text {
                max_length: Some(10),
            },
        ))
        .part(FieldKindPart::new(
            "kind",
            "Kind",
            PartInput::select(&[("city", "City"), ("peak", "Peak")]),
        ))
}

fn parts_with_problems(value: &Value) -> Vec<(Option<String>, String)> {
    check_value(&point(), value)
        .into_iter()
        .map(|p| (p.part, p.message))
        .collect()
}

// --- declarations -----------------------------------------------------------

#[test]
fn a_well_formed_declaration_is_accepted() {
    assert_eq!(check_declaration("geo", &point()), Ok(()));
}

#[test]
fn a_kind_must_be_prefixed_by_its_own_plugin() {
    let err = check_declaration("other", &point()).unwrap_err();
    assert!(err.contains("geo:point") && err.contains("other"), "{err}");
    let mut unprefixed = point();
    unprefixed.name = "point".into();
    assert!(check_declaration("geo", &unprefixed).is_err());
    let mut bad_name = point();
    bad_name.name = "geo:Point".into();
    assert!(check_declaration("geo", &bad_name).is_err());
}

#[test]
fn part_names_are_checked() {
    for bad in ["", "Lat", "1lat", "la-t", &"a".repeat(33)] {
        let kind = FieldKind::new("geo:p", "P").part(FieldKindPart::new(
            bad,
            "Label",
            PartInput::text(),
        ));
        assert!(check_declaration("geo", &kind).is_err(), "{bad:?}");
    }
    let duplicate = FieldKind::new("geo:p", "P")
        .part(FieldKindPart::new("a", "A", PartInput::text()))
        .part(FieldKindPart::new("a", "B", PartInput::text()));
    assert!(check_declaration("geo", &duplicate).is_err());
}

#[test]
fn one_to_sixteen_parts() {
    assert!(check_declaration("geo", &FieldKind::new("geo:p", "P")).is_err());
    let mut kind = FieldKind::new("geo:p", "P");
    for i in 0..16 {
        kind = kind.part(FieldKindPart::new(&format!("p{i}"), "P", PartInput::text()));
    }
    assert_eq!(check_declaration("geo", &kind), Ok(()));
    kind = kind.part(FieldKindPart::new("p16", "P", PartInput::text()));
    assert!(check_declaration("geo", &kind).is_err(), "17 parts");
}

#[test]
fn a_select_needs_options_within_bounds() {
    let select = |options: &[(&str, &str)]| {
        FieldKind::new("geo:p", "P").part(FieldKindPart::new(
            "s",
            "S",
            PartInput::select(options),
        ))
    };
    assert!(check_declaration("geo", &select(&[])).is_err(), "no options");
    assert!(check_declaration("geo", &select(&[("a", "A"), ("a", "B")])).is_err());
    assert!(check_declaration("geo", &select(&[("", "A")])).is_err());
    assert_eq!(check_declaration("geo", &select(&[("a", "A")])), Ok(()));
    let many: Vec<(String, String)> = (0..257).map(|i| (format!("k{i}"), "L".into())).collect();
    let refs: Vec<(&str, &str)> = many.iter().map(|(k, l)| (&**k, &**l)).collect();
    assert!(check_declaration("geo", &select(&refs)).is_err(), "257");
}

#[test]
fn an_unknown_input_does_not_deserialize() {
    let bad = json!({"name": "x", "label": "X", "input": {"type": "colour_picker"}});
    assert!(serde_json::from_value::<FieldKindPart>(bad).is_err());
}

#[test]
fn the_registry_keeps_good_kinds_and_reports_bad_ones() {
    let (kinds, problems) = FieldKinds::build(vec![
        ("geo".to_string(), vec![point()]),
        ("evil".to_string(), vec![point()]),
    ]);
    assert!(kinds.get("geo:point").is_some());
    assert_eq!(kinds.get("geo:point").unwrap().plugin, "geo");
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(problems[0].contains("evil"));
}

// --- values -----------------------------------------------------------------

#[test]
fn a_good_value_passes() {
    let value = json!({"lat": 45.5, "lon": 9.2, "label": "Milan", "kind": "city"});
    assert!(parts_with_problems(&value).is_empty());
    assert!(parts_with_problems(&json!({"lat": 1, "lon": 2})).is_empty());
}

#[test]
fn only_an_object_is_a_value() {
    for bad in [json!("x"), json!(5), json!([1]), json!(true)] {
        assert!(!parts_with_problems(&bad).is_empty(), "{bad}");
    }
}

#[test]
fn an_unknown_part_is_refused() {
    let problems = parts_with_problems(&json!({"lat": 1, "lon": 2, "altitude": 3}));
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert_eq!(problems[0].0.as_deref(), Some("altitude"));
}

#[test]
fn a_required_part_must_be_present_and_not_empty() {
    let missing = parts_with_problems(&json!({"lon": 2}));
    assert_eq!(missing.len(), 1);
    assert_eq!(missing[0].0.as_deref(), Some("lat"));
    assert!(missing[0].1.contains("Latitude"), "{missing:?}");
    assert!(!parts_with_problems(&json!({"lat": null, "lon": 2})).is_empty());
    let text_required = FieldKind::new("geo:t", "T").part(
        FieldKindPart::new("name", "Name", PartInput::text()).required(),
    );
    assert!(!check_value(&text_required, &json!({"name": ""})).is_empty());
}

#[test]
fn json_types_must_match_the_input() {
    assert!(!parts_with_problems(&json!({"lat": "1", "lon": 2})).is_empty());
    assert!(!parts_with_problems(&json!({"lat": 1, "lon": 2, "label": 5})).is_empty());
    let flag = FieldKind::new("geo:f", "F").part(FieldKindPart::new(
        "on",
        "On",
        PartInput::Checkbox,
    ));
    assert!(check_value(&flag, &json!({"on": true})).is_empty());
    assert!(!check_value(&flag, &json!({"on": "yes"})).is_empty());
}

#[test]
fn numbers_stay_within_min_and_max() {
    let problems = parts_with_problems(&json!({"lat": 91, "lon": 2}));
    assert_eq!(problems.len(), 1);
    assert_eq!(problems[0].0.as_deref(), Some("lat"));
    assert!(parts_with_problems(&json!({"lat": -90, "lon": 2})).is_empty());
}

#[test]
fn a_select_value_must_be_one_of_its_options() {
    assert!(!parts_with_problems(&json!({"lat": 1, "lon": 2, "kind": "moon"})).is_empty());
    assert!(parts_with_problems(&json!({"lat": 1, "lon": 2, "kind": "peak"})).is_empty());
}

#[test]
fn text_is_held_to_its_max_length() {
    let problems = parts_with_problems(&json!({"lat": 1, "lon": 2, "label": "x".repeat(11)}));
    assert_eq!(problems.len(), 1);
    assert_eq!(problems[0].0.as_deref(), Some("label"));
    let default_cap = FieldKind::new("geo:t", "T")
        .part(FieldKindPart::new("body", "Body", PartInput::text()));
    assert!(check_value(&default_cap, &json!({"body": "x".repeat(4096)})).is_empty());
    assert!(!check_value(&default_cap, &json!({"body": "x".repeat(4097)})).is_empty());
}

#[test]
fn the_whole_value_has_a_size_cap() {
    // Sixteen parts each at the default 4096 characters would be 64 KiB.
    let mut kind = FieldKind::new("geo:big", "Big");
    for i in 0..16 {
        kind = kind.part(FieldKindPart::new(&format!("p{i}"), "P", PartInput::text()));
    }
    let mut object = serde_json::Map::new();
    for i in 0..5 {
        object.insert(format!("p{i}"), Value::String("x".repeat(4096)));
    }
    assert!(MAX_VALUE_BYTES < 5 * 4096);
    let problems = check_value(&kind, &Value::Object(object));
    assert!(
        problems
            .iter()
            .any(|p| p.part.is_none() && p.message.contains("too large")),
        "{problems:?}"
    );
}
