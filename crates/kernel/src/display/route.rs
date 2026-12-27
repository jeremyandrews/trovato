//! A place's stored driving route (`docs/design/display.md`, "Driving
//! routes"): the line, the minutes and the distance the `map` look and the
//! `map` spread write beside a place, for the `map` behaviour to draw.
//!
//! The site stores the route; nothing here or in the page asks a routing
//! service for one. A route is checked before it is written: a GeoJSON
//! `LineString` of 2 to [`MAX_POINTS`] points, each in range. One that fails
//! is left out and logged once with its item, and the place still shows.

use std::collections::HashSet;
use std::sync::LazyLock;

use serde::Serialize;
use serde_json::{Map, Value};

use super::maps::{Point, degrees, number};
use super::prepare::stored_text;

/// The most points a route may have.
pub const MAX_POINTS: usize = 2_000;

/// A place's drive from the map's start, as the templates read it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Drive {
    /// The route as a compact GeoJSON `LineString`; `None` when there is none
    /// to draw, and the time stands alone.
    pub line: Option<String>,
    /// The whole drive in minutes.
    pub total: u32,
    /// Its whole hours.
    pub hours: u32,
    /// The minutes left after them.
    pub minutes: u32,
    /// The distance in whole kilometres, when the site stores one.
    pub distance: Option<u32>,
}

/// The longest stored text read as a route, in bytes.
const MAX_TEXT: usize = 256 * 1024;

/// The longest drive said, in minutes: a week.
const MAX_MINUTES: f64 = 7.0 * 24.0 * 60.0;

/// The longest distance said, in kilometres: half way round the world.
const MAX_KILOMETRES: f64 = 20_000.0;

/// The most troubles remembered, so each is logged once.
const LOGGED_CAP: usize = 4_096;

static LOGGED: LazyLock<parking_lot::Mutex<HashSet<String>>> = LazyLock::new(Default::default);

/// A stored route checked and written again compactly (coordinates to six
/// decimals, heights dropped), or why it cannot be drawn.
fn check(text: &str) -> Result<String, &'static str> {
    const NOT_A_LINE: &str = "is not a GeoJSON LineString";
    if text.len() > MAX_TEXT {
        return Err("is too long");
    }
    let stored: Value = serde_json::from_str(text).map_err(|_| "is not JSON")?;
    if stored.get("type").and_then(Value::as_str) != Some("LineString") {
        return Err(NOT_A_LINE);
    }
    let points = stored
        .get("coordinates")
        .and_then(Value::as_array)
        .ok_or(NOT_A_LINE)?;
    if points.len() < 2 {
        return Err("has fewer than 2 points");
    }
    if points.len() > MAX_POINTS {
        return Err("has more than 2,000 points");
    }
    let mut line = String::from(r#"{"type":"LineString","coordinates":["#);
    for (index, point) in points.iter().enumerate() {
        let at = |i: usize| point.get(i).and_then(Value::as_f64);
        let (Some(lon), Some(lat)) = (at(0), at(1)) else {
            return Err("has a point that is not two numbers");
        };
        let point = Point::new(lat, lon)
            .ok_or("has a point that is out of range (GeoJSON writes longitude first)")?;
        if index > 0 {
            line.push(',');
        }
        line.push('[');
        line.push_str(&degrees(point.lon()));
        line.push(',');
        line.push_str(&degrees(point.lat()));
        line.push(']');
    }
    line.push_str("]}");
    Ok(line)
}

/// Whether `key` is said for the first time. A full memory starts again, so
/// it stays bounded and new trouble is never silent.
fn first_time(seen: &mut HashSet<String>, key: String) -> bool {
    if seen.contains(&key) {
        return false;
    }
    if seen.len() >= LOGGED_CAP {
        seen.clear();
    }
    seen.insert(key)
}

/// A stored amount above nothing and at most `most`, rounded to a whole one
/// and never to none.
fn whole(value: Option<Value>, most: f64) -> Option<u32> {
    let amount = number(&value?).filter(|n| *n > 0.0 && *n <= most)?;
    Some(amount.round().max(1.0) as u32)
}

/// The drive to the place of `item`, from the fields the `route_field`,
/// `route_minutes_field` and `route_distance_field` settings name; `sibling`
/// gives the value of the field a setting names, `None` where the viewer may
/// not see it. Without minutes in sight there is no drive; without a route,
/// or with one that cannot be drawn, its time alone.
pub(crate) fn drive(
    item: &str,
    settings: &Map<String, Value>,
    sibling: &dyn Fn(&str) -> Option<Value>,
) -> Option<Drive> {
    let line = sibling("route_field")
        .as_ref()
        .and_then(stored_text)
        .filter(|text| !text.trim().is_empty())
        .and_then(|text| {
            check(&text)
                .map_err(|why| {
                    let field = settings
                        .get("route_field")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    if first_time(&mut LOGGED.lock(), format!("{item} {field} {why}")) {
                        tracing::warn!(item, field, "a stored route {why}; it is left off the map");
                    }
                })
                .ok()
        });
    let total = whole(sibling("route_minutes_field"), MAX_MINUTES)?;
    Some(Drive {
        line,
        total,
        hours: total / 60,
        minutes: total % 60,
        distance: whole(sibling("route_distance_field"), MAX_KILOMETRES),
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn line(points: &[(f64, f64)]) -> String {
        let coordinates: Vec<_> = points.iter().map(|(lon, lat)| json!([lon, lat])).collect();
        json!({ "type": "LineString", "coordinates": coordinates }).to_string()
    }

    #[test]
    fn a_good_route_is_written_compactly() {
        // A height is dropped, a coordinate keeps six decimals.
        let stored = r#"{ "type": "LineString", "coordinates": [[11.0436001234, 43.4703, 320], [11.05, 43.5]] }"#;
        assert_eq!(
            check(stored).as_deref(),
            Ok(r#"{"type":"LineString","coordinates":[[11.0436,43.4703],[11.05,43.5]]}"#)
        );
        assert!(check(&line(&vec![(11.0, 43.0); MAX_POINTS])).is_ok());
    }

    #[test]
    fn a_bad_route_says_why() {
        for (stored, why) in [
            ("not json".to_string(), "is not JSON"),
            (
                json!({ "type": "Point", "coordinates": [11.0, 43.0] }).to_string(),
                "is not a GeoJSON LineString",
            ),
            (
                json!({ "type": "MultiLineString", "coordinates": [[[11.0, 43.0], [11.1, 43.1]]] })
                    .to_string(),
                "is not a GeoJSON LineString",
            ),
            (
                json!({ "type": "LineString" }).to_string(),
                "is not a GeoJSON LineString",
            ),
            (
                line(&[(11.0, 43.0), (181.0, 43.0)]),
                "has a point that is out of range (GeoJSON writes longitude first)",
            ),
            // Tokyo with its latitude first: 139.7 cannot be a latitude.
            (
                line(&[(35.68, 139.76), (35.7, 139.8)]),
                "has a point that is out of range (GeoJSON writes longitude first)",
            ),
            (
                json!({ "type": "LineString", "coordinates": [[11.0, 43.0], ["11.1", 43.1]] })
                    .to_string(),
                "has a point that is not two numbers",
            ),
            (line(&[(11.0, 43.0)]), "has fewer than 2 points"),
            (
                line(&vec![(11.0, 43.0); MAX_POINTS + 1]),
                "has more than 2,000 points",
            ),
            ("[".repeat(MAX_TEXT + 1), "is too long"),
        ] {
            let start: String = stored.chars().take(80).collect();
            assert_eq!(check(&stored), Err(why), "{start}");
        }
    }

    #[test]
    fn the_same_trouble_is_said_once() {
        let mut seen = HashSet::new();
        assert!(first_time(&mut seen, "a".into()));
        assert!(!first_time(&mut seen, "a".into()));
        assert!(first_time(&mut seen, "b".into()));
        // Bounded: a full memory starts again rather than going silent.
        for n in 0..LOGGED_CAP {
            first_time(&mut seen, n.to_string());
        }
        assert!(seen.len() <= LOGGED_CAP);
        assert!(first_time(&mut seen, "new".into()));
    }

    fn drive_of(fields: Value) -> Option<Drive> {
        let settings = json!({
            "route_field": "route", "route_minutes_field": "minutes", "route_distance_field": "km",
        });
        let settings = settings.as_object().unwrap();
        drive("an-item", settings, &|key| {
            fields.get(settings.get(key)?.as_str()?).cloned()
        })
    }

    #[test]
    fn a_drive_needs_minutes_and_says_hours() {
        let route = line(&[(11.0, 43.0), (11.1, 43.1)]);
        let full =
            drive_of(json!({ "route": route, "minutes": 70, "km": { "value": 61.6 } })).unwrap();
        assert_eq!((full.total, full.hours, full.minutes), (70, 1, 10));
        assert_eq!(full.distance, Some(62));
        assert_eq!(
            full.line.as_deref(),
            Some(r#"{"type":"LineString","coordinates":[[11,43],[11.1,43.1]]}"#)
        );
        // Rounded, and never "0 min".
        assert_eq!(drive_of(json!({ "minutes": 0.2 })).unwrap().total, 1);
        assert_eq!(drive_of(json!({ "minutes": 59.6 })).unwrap().hours, 1);
        // A bad route leaves the time; no time, or one no drive has, no drive.
        let bad = drive_of(json!({ "route": "{}", "minutes": 45 })).unwrap();
        assert_eq!((bad.line, bad.total), (None, 45));
        for minutes in [json!(null), json!(0), json!(-5), json!("soon"), json!(1e9)] {
            assert_eq!(
                drive_of(json!({ "route": route, "minutes": minutes })),
                None
            );
        }
    }
}
