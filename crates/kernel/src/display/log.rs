//! What a log entry shows beside its title (docs/design/themes.md, "Content
//! fields themes read"): the date with its weekday, the place, the
//! conditions and a map link built from the position. Every theme's list
//! rows and post page get it as `log`; a theme that lays it out (Bolina)
//! reads it, and every other theme draws nothing more.

use chrono::Datelike;
use serde_json::Value;

/// The cells of a log entry, each `None` when the item has nothing for it.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize)]
pub struct Log {
    /// The day it was written, `YYYY-MM-DD`, for a `time` element.
    pub date: Option<String>,
    /// That day's weekday, in the render's language.
    pub weekday: Option<String>,
    /// That day as the render's language writes a date.
    pub day: Option<String>,
    /// `field_place`, else the item's first category.
    pub place: Option<String>,
    /// `field_conditions`.
    pub conditions: Option<String>,
    /// An OpenStreetMap address for `field_position`, when it is a valid
    /// latitude and longitude.
    pub map_url: Option<String>,
}

impl Log {
    /// The log of an item with `fields`, written at `created`, whose first
    /// category is `category`.
    pub fn of(fields: &Value, created: Option<i64>, category: Option<&str>) -> Self {
        let day = created.and_then(|t| chrono::DateTime::from_timestamp(t, 0));
        Self {
            date: day.map(|d| d.format("%Y-%m-%d").to_string()),
            weekday: day.map(|d| weekday(d.weekday())),
            day: day.map(|d| {
                let locale = crate::i18n::current_language().unwrap_or_else(|| "en".to_string());
                crate::theme::format_date_localized(&d, &locale)
            }),
            place: place(fields).or_else(|| category.map(str::to_string)),
            conditions: text(fields, "field_conditions"),
            map_url: text(fields, "field_position")
                .and_then(|p| Position::parse(&p))
                .map(Position::map_url),
        }
    }
}

/// `field_place`, the place an item names itself; `None` when it names none.
pub fn place(fields: &Value) -> Option<String> {
    text(fields, "field_place")
}

/// A short text field's trimmed value, `None` when it is absent or blank.
fn text(fields: &Value, name: &str) -> Option<String> {
    let text = crate::content::field_value::form_text(
        &trovato_sdk::types::FieldType::Text { max_length: None },
        fields.get(name),
    );
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// `day`'s name in the render's language.
fn weekday(day: chrono::Weekday) -> String {
    use crate::i18n::text;
    use chrono::Weekday;
    match day {
        Weekday::Mon => text("Monday", &[]),
        Weekday::Tue => text("Tuesday", &[]),
        Weekday::Wed => text("Wednesday", &[]),
        Weekday::Thu => text("Thursday", &[]),
        Weekday::Fri => text("Friday", &[]),
        Weekday::Sat => text("Saturday", &[]),
        Weekday::Sun => text("Sunday", &[]),
    }
}

/// A latitude and longitude in decimal degrees, each in range.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Position {
    latitude: f64,
    longitude: f64,
}

impl Position {
    /// `latitude, longitude` as plain decimals (`-?digits[.digits]`), the
    /// shape `field_position` holds; anything else is no position.
    fn parse(text: &str) -> Option<Self> {
        let (latitude, longitude) = text.split_once(',')?;
        let degrees = |part: &str, limit: u32| {
            let part = part.trim();
            let digits = part.strip_prefix('-').unwrap_or(part);
            let (whole, fraction) = digits.split_once('.').unwrap_or((digits, "0"));
            let plain = [whole, fraction]
                .iter()
                .all(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()));
            // The range is judged on the digits: as a float, 90 and a hair
            // past it are the same number.
            let whole: u32 = whole.parse().ok().filter(|_| plain)?;
            let inside = whole < limit || (whole == limit && fraction.bytes().all(|b| b == b'0'));
            part.parse::<f64>().ok().filter(|_| inside)
        };
        Some(Self {
            latitude: degrees(latitude, 90)?,
            longitude: degrees(longitude, 180)?,
        })
    }

    /// The place on OpenStreetMap: a plain link, so the page itself asks
    /// nothing of another host. Built from the numbers, never the text.
    fn map_url(self) -> String {
        format!(
            "https://www.openstreetmap.org/?mlat={}&mlon={}",
            self.latitude, self.longitude
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// 2025-05-03 06:40 UTC, a Saturday.
    const SATURDAY: i64 = 1_746_254_400;

    #[test]
    fn a_log_reads_each_cell_and_leaves_out_a_missing_one() {
        let full = json!({
            "field_place": "Marina di Pisa, Tuscany",
            "field_conditions": { "value": "NW 8 kn, slight sea" },
            "field_position": "43.6741, 10.2733",
        });
        assert_eq!(
            Log::of(&full, Some(SATURDAY), Some("Corsica")),
            Log {
                date: Some("2025-05-03".into()),
                weekday: Some("Saturday".into()),
                day: Some("May 3, 2025".into()),
                place: Some("Marina di Pisa, Tuscany".into()),
                conditions: Some("NW 8 kn, slight sea".into()),
                map_url: Some("https://www.openstreetmap.org/?mlat=43.6741&mlon=10.2733".into()),
            }
        );
        let cases: [(Value, Option<&str>, Option<&str>); 4] = [
            (json!({}), None, None),
            (json!({}), Some("Corsica"), Some("Corsica")),
            (
                json!({ "field_place": "  " }),
                Some("Corsica"),
                Some("Corsica"),
            ),
            (
                json!({ "field_place": "Capraia" }),
                Some("Corsica"),
                Some("Capraia"),
            ),
        ];
        for (fields, category, place) in cases {
            let log = Log::of(&fields, None, category);
            assert_eq!(log.place.as_deref(), place, "{fields} under {category:?}");
            assert_eq!(
                (log.date, log.weekday, log.day, log.conditions, log.map_url),
                (None, None, None, None, None)
            );
        }
    }

    #[test]
    fn the_map_link_comes_only_from_a_valid_position() {
        let link =
            |position: &str| Log::of(&json!({ "field_position": position }), None, None).map_url;
        for (position, query) in [
            ("43.6741, 10.2733", "mlat=43.6741&mlon=10.2733"),
            ("-33.9,18.42", "mlat=-33.9&mlon=18.42"),
            ("90, -180", "mlat=90&mlon=-180"),
            ("0.000001, 0", "mlat=0.000001&mlon=0"),
            ("-90.000, 180.0", "mlat=-90&mlon=180"),
            ("89.999999999999999, 0", "mlat=90&mlon=0"),
        ] {
            assert_eq!(
                link(position).as_deref(),
                Some(format!("https://www.openstreetmap.org/?{query}").as_str()),
                "{position}"
            );
        }
        for malformed in [
            "",
            "43.6741",
            "43.6741, 10.2733, 5",
            "91, 10",
            "43, 180.5",
            "90.000000000000001, 0",
            "-90.000000000000001, 0",
            "0, 180.000000000000001",
            "0, -180.000000000000001",
            "99999999999999999999, 0",
            "NaN, 1",
            "inf, 0",
            "1e1, 2",
            "+43, 10",
            "43.6;10.2",
            "43., 10",
            "43.6, 10.2\" onmouseover=\"x",
            "43.6, 10.2&zoom=1",
            "javascript:alert(1)",
        ] {
            assert_eq!(link(malformed), None, "{malformed:?}");
        }
        assert_eq!(
            Log::of(&json!({ "field_position": 43.6 }), None, None).map_url,
            None
        );
    }
}
