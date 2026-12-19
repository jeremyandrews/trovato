//! What a log entry shows beside its title (docs/design/themes.md, "Content
//! fields themes read"): the date with its weekday, the place, the
//! conditions and a map link built from the position. Every theme's list
//! rows and post page get it as `log`; a theme that lays it out (Bolina)
//! reads it, and every other theme draws nothing more.

use serde_json::Value;

/// The cells of a log entry, each `None` when the item has nothing for it.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize)]
pub struct Log {
    /// The day it was written, `YYYY-MM-DD`, for a `time` element.
    pub date: Option<String>,
    /// The same day with its weekday, in the render's language.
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
    pub fn of(_fields: &Value, _created: Option<i64>, _category: Option<&str>) -> Self {
        Self::default()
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
                day: Some("Saturday, May 3, 2025".into()),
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
                (log.date, log.day, log.conditions, log.map_url),
                (None, None, None, None)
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
