#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The value rules of the `DateTime` field (B414): a wall clock time with an
//! IANA zone, and the UTC instant the kernel computes from the two.
//!
//! No database: these exercise `content::datetime` and the one value check
//! every write path shares (`content::field_value`).

use serde_json::{Value, json};
use trovato_kernel::content::datetime::{self, DateTimeError};
use trovato_kernel::content::field_kinds::FieldKinds;
use trovato_kernel::content::field_value::{canonicalize_field_values, check_value_shape};
use trovato_sdk::types::{FieldDefinition, FieldType};

fn field() -> FieldDefinition {
    FieldDefinition::new("field_when", FieldType::DateTime).label("When")
}

/// What a write does to `fields`: canonicalise, then check.
fn write(value: Value) -> (Value, Option<String>) {
    let defs = vec![field()];
    let mut fields = json!({ "field_when": value });
    canonicalize_field_values(&mut fields, &defs, None, &FieldKinds::default());
    let stored = fields["field_when"].clone();
    let problem = check_value_shape(&defs[0], &stored);
    (stored, problem)
}

#[test]
fn a_time_in_a_known_zone_gets_its_utc_instant() {
    let r = datetime::resolve("2026-12-01T22:00", "America/New_York").unwrap();
    assert_eq!(r.local, "2026-12-01T22:00");
    assert_eq!(r.zone, "America/New_York");
    assert_eq!(r.utc, "2026-12-02T03:00:00Z");
    assert!(!r.ambiguous);

    let with_seconds = datetime::resolve("2026-12-01T22:00:30", "Asia/Tokyo").unwrap();
    assert_eq!(with_seconds.local, "2026-12-01T22:00:30");
    assert_eq!(with_seconds.utc, "2026-12-01T13:00:30Z");
}

#[test]
fn an_unknown_zone_is_refused_in_words() {
    let error = datetime::resolve("2026-12-01T22:00", "Mars/Olympus_Mons").unwrap_err();
    assert!(matches!(error, DateTimeError::UnknownZone(_)));
    let text = error.to_string();
    assert!(text.contains("Mars/Olympus_Mons"), "{text}");
    assert!(text.contains("time zone"), "{text}");
}

#[test]
fn an_unparseable_local_time_is_refused_in_words() {
    for bad in ["", "yesterday", "2026-13-01T10:00", "2026-12-01"] {
        let error = datetime::resolve(bad, "UTC").unwrap_err();
        assert!(
            matches!(error, DateTimeError::BadLocal(_)),
            "{bad}: {error}"
        );
        assert!(error.to_string().contains("date and time"), "{error}");
    }
}

#[test]
fn a_time_inside_a_spring_forward_gap_is_refused() {
    // 2026-03-08, 02:00 to 03:00 does not happen in New York.
    let error = datetime::resolve("2026-03-08T02:30", "America/New_York").unwrap_err();
    assert!(matches!(error, DateTimeError::Gap { .. }), "{error}");
    assert!(error.to_string().contains("does not exist"), "{error}");
    // The hour either side exists.
    datetime::resolve("2026-03-08T01:59", "America/New_York").unwrap();
    datetime::resolve("2026-03-08T03:00", "America/New_York").unwrap();
}

#[test]
fn a_time_inside_a_fall_back_overlap_is_the_earlier_instant_and_says_so() {
    // 2026-11-01, 01:00 to 02:00 happens twice in New York: EDT, then EST.
    let r = datetime::resolve("2026-11-01T01:30", "America/New_York").unwrap();
    assert_eq!(r.utc, "2026-11-01T05:30:00Z", "the first, EDT, occurrence");
    assert!(r.ambiguous);

    let shown = datetime::display(&json!({
        "value": r.local, "zone": r.zone, "utc": r.utc
    }))
    .unwrap();
    assert!(
        shown.ends_with("01:30 EDT"),
        "labelled with its offset: {shown}"
    );
}

#[test]
fn a_value_with_no_zone_is_refused() {
    let (_, problem) = write(json!({ "value": "2026-12-01T22:00" }));
    let problem = problem.expect("refused");
    assert!(problem.contains("time zone"), "{problem}");
    let (_, problem) = write(json!("2026-12-01T22:00"));
    assert!(problem.is_some(), "a bare string has no zone");
}

#[test]
fn a_write_computes_utc_and_ignores_the_one_the_client_sent() {
    let (stored, problem) = write(json!({
        "value": "2026-12-01T22:00", "zone": "America/New_York",
        "utc": "1999-01-01T00:00:00Z"
    }));
    assert_eq!(problem, None);
    assert_eq!(
        stored,
        json!({
            "value": "2026-12-01T22:00", "zone": "America/New_York",
            "utc": "2026-12-02T03:00:00Z"
        })
    );
    let (stored, _) = write(json!({ "value": "2026-12-01T22:00", "zone": "Europe/London" }));
    assert_eq!(stored["utc"], "2026-12-01T22:00:00Z");
}

#[test]
fn a_gap_or_a_bad_zone_in_a_write_names_the_problem() {
    let (_, problem) = write(json!({ "value": "2026-03-08T02:30", "zone": "America/New_York" }));
    assert!(problem.unwrap().contains("does not exist"));
    let (_, problem) = write(json!({ "value": "2026-03-08T02:30", "zone": "Nowhere/Land" }));
    assert!(problem.unwrap().contains("Nowhere/Land"));
}

#[test]
fn the_display_is_in_the_fields_own_zone_with_its_abbreviation() {
    let shown = datetime::display(&json!({
        "value": "2026-12-01T22:00", "zone": "America/New_York",
        "utc": "2026-12-02T03:00:00Z"
    }))
    .unwrap();
    assert_eq!(shown, "Tuesday 1 December 2026, 22:00 EST");
    let tokyo = datetime::display(&json!({
        "value": "2026-12-01T22:00", "zone": "Asia/Tokyo", "utc": "2026-12-01T13:00:00Z"
    }))
    .unwrap();
    assert_eq!(tokyo, "Tuesday 1 December 2026, 22:00 JST");
}

#[test]
fn a_gather_filter_value_with_a_zone_is_converted_to_the_instant() {
    assert_eq!(
        datetime::instant_from_filter("2026-12-01T22:00 America/New_York").as_deref(),
        Some("2026-12-02T03:00:00Z")
    );
    assert_eq!(
        datetime::instant_from_filter("2026-12-02T04:00:00+01:00").as_deref(),
        Some("2026-12-02T03:00:00Z")
    );
    assert_eq!(datetime::instant_from_filter("not a time"), None);
    assert_eq!(
        datetime::instant_from_filter("2026-03-08T02:30 America/New_York"),
        None,
        "a time that does not exist is no instant"
    );
}

#[test]
fn every_iana_zone_is_offered_and_grouped_by_region() {
    let zones = datetime::zone_names();
    assert!(zones.contains(&"America/New_York") && zones.contains(&"UTC"));
    let groups = datetime::zone_groups();
    assert!(groups.iter().any(|(region, _)| *region == "Europe"));
    assert_eq!(
        groups.iter().map(|(_, z)| z.len()).sum::<usize>(),
        zones.len()
    );
}
