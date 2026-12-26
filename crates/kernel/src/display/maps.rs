//! The `open_in_maps` look's values (`docs/design/display.md`, section 2):
//! a place as links that open it in a maps app, with driving directions.
//!
//! The point is read as the kernel stores one. A plugin field kind's value
//! carries it as `lat` and `lon` parts (and a `label` part), the shape the
//! `geo.geocode` slot's callers write ([`crate::services::geo`]); a Float
//! field holds a latitude, its longitude in the Float field the
//! `longitude_field` setting names. Each link is a plain address the
//! visitor's browser navigates to; nothing here or in the page loads
//! anything from another origin.
//!
//! The Apple link follows Apple's unified Maps URLs, `/directions` with
//! `source`, `destination` and `mode`
//! (<https://developer.apple.com/documentation/mapkit/unified-map-urls>);
//! the Google link Google's Maps URLs, `/maps/dir/?api=1` with `origin`,
//! `destination` and `travelmode`
//! (<https://developers.google.com/maps/documentation/urls/get-started>).
//! The destination is always the coordinates, never a name a search might
//! place elsewhere; the start is the builder's origin when one is set, and
//! left out otherwise (web Apple Maps then asks for one).

use serde_json::{Map, Value, json};

use super::plan::DisplayInput;
use super::prepare::{sibling, stored_text};

/// A latitude and a longitude, each finite and in range. [`Point::new`] is
/// the only way to make one, so every link below carries a real place.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Point {
    /// Degrees north, -90 to 90.
    lat: f64,
    /// Degrees east, -180 to 180.
    lon: f64,
}

impl Point {
    /// The point, when both are finite and in range.
    pub fn new(lat: f64, lon: f64) -> Option<Self> {
        (lat.is_finite()
            && lon.is_finite()
            && (-90.0..=90.0).contains(&lat)
            && (-180.0..=180.0).contains(&lon))
        .then_some(Self { lat, lon })
    }

    /// Degrees north, -90 to 90.
    pub fn lat(self) -> f64 {
        self.lat
    }

    /// Degrees east, -180 to 180.
    pub fn lon(self) -> f64 {
        self.lon
    }

    /// `lat,lon`, each to at most six decimals (about 11 cm), with no
    /// trailing zeros: what every link below carries.
    pub fn pair(self) -> String {
        format!("{},{}", degrees(self.lat), degrees(self.lon))
    }
}

/// One coordinate as a link or a map writes it: at most six decimals, no
/// trailing zeros.
pub(super) fn degrees(value: f64) -> String {
    let text = format!("{value:.6}");
    let text = text.trim_end_matches('0').trim_end_matches('.');
    if text == "-0" {
        "0".to_string()
    } else {
        text.to_string()
    }
}

/// A number from a stored value (`1.5`, `"1.5"`, `{value: 1.5}`).
pub(super) fn number(value: &Value) -> Option<f64> {
    let inner = value.get("value").unwrap_or(value);
    match inner {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// A number setting, when it is set.
fn number_setting(settings: &Map<String, Value>, key: &str) -> Option<f64> {
    settings.get(key).and_then(number)
}

/// The Apple Maps address: driving directions to `to`, from `from` when
/// there is one.
pub fn apple_url(to: Point, from: Option<Point>) -> String {
    match from {
        Some(from) => format!(
            "https://maps.apple.com/directions?source={}&destination={}&mode=driving",
            from.pair(),
            to.pair()
        ),
        None => format!(
            "https://maps.apple.com/directions?destination={}&mode=driving",
            to.pair()
        ),
    }
}

/// The Google Maps address: driving directions to `to`, from `from` when
/// there is one, else from wherever the visitor is.
pub fn google_url(to: Point, from: Option<Point>) -> String {
    match from {
        Some(from) => format!(
            "https://www.google.com/maps/dir/?api=1&origin={}&destination={}&travelmode=driving",
            from.pair(),
            to.pair()
        ),
        None => format!(
            "https://www.google.com/maps/dir/?api=1&destination={}&travelmode=driving",
            to.pair()
        ),
    }
}

/// The OpenStreetMap address: a driving route from `from` when there is
/// one, else the place marked on the map.
pub fn openstreetmap_url(to: Point, from: Option<Point>) -> String {
    match from {
        Some(from) => format!(
            "https://www.openstreetmap.org/directions?engine=fossgis_osrm_car&route={}%3B{}",
            from.pair().replace(',', "%2C"),
            to.pair().replace(',', "%2C")
        ),
        None => format!(
            "https://www.openstreetmap.org/?mlat={}&mlon={}#map=16/{}/{}",
            degrees(to.lat),
            degrees(to.lon),
            degrees(to.lat),
            degrees(to.lon)
        ),
    }
}

/// The builder's start for directions, when both coordinates are set.
pub fn origin(settings: &Map<String, Value>) -> Option<Point> {
    Point::new(
        number_setting(settings, "origin_latitude")?,
        number_setting(settings, "origin_longitude")?,
    )
}

/// The builder's start as a map draws it, `{lat, lon, label}`, the one its
/// directions have.
pub(super) fn start(settings: &Map<String, Value>) -> Option<Value> {
    origin(settings).map(|at| {
        json!({
            "lat": degrees(at.lat),
            "lon": degrees(at.lon),
            "label": origin_label(settings),
        })
    })
}

/// Whether a stored value is a plugin kind's point rather than a number.
fn is_point(value: &Value) -> bool {
    ["lat", "latitude"].iter().any(|k| value.get(*k).is_some())
}

/// A plugin kind's point (`lat` and `lon` parts, or `latitude` and
/// `longitude`), with its `label` part when it has one.
fn part_point(value: &Value) -> Option<(Point, Option<String>)> {
    let part = |names: &[&str]| names.iter().find_map(|n| value.get(*n)).and_then(number);
    let point = Point::new(
        part(&["lat", "latitude"])?,
        part(&["lon", "lng", "longitude"])?,
    )?;
    let label = value
        .get("label")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string);
    Some((point, label))
}

/// The places a value list holds, each with the name it is shown by
/// (`label_field`, else the point's own `label`, else the item's title). A
/// value that holds no point in range is left out.
pub fn located(
    input: &DisplayInput<'_>,
    settings: &Map<String, Value>,
    values: &[Value],
) -> Vec<(Point, String)> {
    located_by(
        &|key| sibling(input, settings, key).cloned(),
        &input.item.title,
        settings,
        values,
    )
}

/// [`located`] over any row: `sibling` gives the value of the field a
/// setting names, `None` where the viewer may not see it, and `title` names
/// a place nothing else does.
pub(crate) fn located_by(
    sibling: &dyn Fn(&str) -> Option<Value>,
    title: &str,
    settings: &Map<String, Value>,
    values: &[Value],
) -> Vec<(Point, String)> {
    let label_field = sibling("label_field")
        .as_ref()
        .and_then(stored_text)
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty());
    // A named latitude field is the latitude: when it is empty, hidden from
    // this viewer or not a number there is no place, never this field's own
    // number in its stead.
    let names_latitude = settings
        .get("latitude_field")
        .and_then(Value::as_str)
        .is_some_and(|name| !name.trim().is_empty());
    let latitude = sibling("latitude_field").as_ref().and_then(number);
    let longitude = sibling("longitude_field").as_ref().and_then(number);

    let points: Vec<(Point, Option<String>)> = if names_latitude || !values.iter().any(is_point) {
        // Numbers (`43.1`, or `{"value": 43.1}` as a Float may be stored):
        // `latitude_field` when one is named, else this field, and
        // `longitude_field`.
        let lat = if names_latitude {
            latitude
        } else {
            values.first().and_then(number)
        };
        match (lat, longitude) {
            (Some(lat), Some(lon)) => Point::new(lat, lon)
                .map(|p| (p, None))
                .into_iter()
                .collect(),
            _ => Vec::new(),
        }
    } else {
        values.iter().filter_map(part_point).collect()
    };
    points
        .into_iter()
        .map(|(point, own_label)| {
            let label = label_field
                .clone()
                .or(own_label)
                .unwrap_or_else(|| title.to_string());
            (point, label)
        })
        .collect()
}

/// The menu's links to `point`, `[{kind, href}]`, as the `apple`, `google`
/// and `openstreetmap` settings ask, with directions from the builder's
/// start when one is set.
pub fn links(point: Point, settings: &Map<String, Value>) -> Vec<Value> {
    let flag = |key: &str, fallback: bool| {
        settings
            .get(key)
            .and_then(Value::as_bool)
            .unwrap_or(fallback)
    };
    let from = origin(settings);
    let mut links = Vec::new();
    if flag("apple", true) {
        links.push(json!({ "kind": "apple", "href": apple_url(point, from) }));
    }
    if flag("google", true) {
        links.push(json!({ "kind": "google", "href": google_url(point, from) }));
    }
    if flag("openstreetmap", false) {
        links.push(json!({ "kind": "openstreetmap", "href": openstreetmap_url(point, from) }));
    }
    links
}

/// The name of the builder's start, when a start is set and named.
pub fn origin_label(settings: &Map<String, Value>) -> Option<String> {
    origin(settings)
        .and_then(|_| settings.get("origin_label").and_then(Value::as_str))
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
}

/// The values the template draws, one per point: `{label, button, lat,
/// lon, origin_label, links: [{kind, href}]}`. A value that holds no point
/// in range is left out.
pub fn prepare(
    input: &DisplayInput<'_>,
    settings: &Map<String, Value>,
    values: &[Value],
) -> Vec<Value> {
    let text = |key: &str| settings.get(key).and_then(Value::as_str).unwrap_or("");
    let origin_label = origin_label(settings);
    let shown_number = (text("button") == "number")
        .then(|| sibling(input, settings, "number_field").and_then(number))
        .flatten()
        .map(shown);

    located(input, settings, values)
        .into_iter()
        .map(|(point, label)| {
            json!({
                "label": label,
                "button": shown_number.clone().unwrap_or_else(|| label.clone()),
                "numbered": shown_number.is_some(),
                "lat": degrees(point.lat),
                "lon": degrees(point.lon),
                "origin_label": origin_label,
                "links": links(point, settings),
            })
        })
        .filter(|v| v["links"].as_array().is_some_and(|l| !l.is_empty()))
        .collect()
}

/// A number as a button shows it: a whole number without decimals, else to
/// at most six.
fn shown(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 1e15 {
        format!("{}", n as i64)
    } else {
        degrees(n)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn coordinates_keep_six_decimals_and_drop_trailing_zeros() {
        let p = Point::new(43.7695, 11.2558).unwrap();
        assert_eq!(p.pair(), "43.7695,11.2558");
        assert_eq!(
            Point::new(-0.0000001, 10.1234567).unwrap().pair(),
            "0,10.123457"
        );
        assert!(Point::new(91.0, 0.0).is_none());
        assert!(Point::new(0.0, f64::NAN).is_none());
    }

    #[test]
    fn apple_and_google_carry_destination_origin_and_driving() {
        let to = Point::new(43.1, 11.2).unwrap();
        let from = Point::new(43.3, 11.4).unwrap();
        assert_eq!(
            apple_url(to, Some(from)),
            "https://maps.apple.com/directions?source=43.3,11.4&destination=43.1,11.2&mode=driving"
        );
        assert_eq!(
            google_url(to, Some(from)),
            "https://www.google.com/maps/dir/?api=1&origin=43.3,11.4&destination=43.1,11.2&travelmode=driving"
        );
        // Without a start: no `source`, no `origin`, still the coordinates.
        assert_eq!(
            apple_url(to, None),
            "https://maps.apple.com/directions?destination=43.1,11.2&mode=driving"
        );
        assert!(!google_url(to, None).contains("origin="));
        assert!(openstreetmap_url(to, Some(from)).contains("route=43.3%2C11.4%3B43.1%2C11.2"));
    }

    #[test]
    fn a_plugin_point_is_read_from_its_parts() {
        let (p, label) =
            part_point(&json!({ "lat": "43.5", "lon": 11.0, "label": " Siena " })).unwrap();
        assert_eq!(p.pair(), "43.5,11");
        assert_eq!(label.as_deref(), Some("Siena"));
        assert!(part_point(&json!({ "lat": 1 })).is_none());
    }

    #[test]
    fn a_float_stored_as_an_object_is_a_number_not_a_point() {
        assert!(!is_point(&json!({ "value": 43.1 })));
        assert!(is_point(&json!({ "lat": 43.1, "lon": 11.0 })));
        assert_eq!(number(&json!({ "value": 43.1 })), Some(43.1));
    }

    #[test]
    fn an_origin_needs_both_coordinates() {
        let mut s = Map::new();
        s.insert("origin_latitude".into(), json!(43.0));
        assert!(origin(&s).is_none());
        s.insert("origin_longitude".into(), json!(11.0));
        assert_eq!(origin(&s).map(Point::pair).as_deref(), Some("43,11"));
    }
}
