//! The `DateTime` field's value rules (B414): a wall clock time, an IANA
//! zone, and the UTC instant the kernel computes from the two.
//!
//! One place decides what a stored value means: [`resolve`] turns a local
//! time and a zone into the instant, refusing a time or zone that does not
//! exist. The form parser, the JSON check, the one write check every path
//! reaches, import, Gather's filters and the display all call it.

use chrono::{DateTime, LocalResult, NaiveDateTime, TimeZone, Utc};
use chrono_tz::Tz;
use serde_json::Value;

/// The stored shape of the local time without seconds.
const LOCAL_MINUTES: &str = "%Y-%m-%dT%H:%M";
/// The stored shape of the local time with seconds.
const LOCAL_SECONDS: &str = "%Y-%m-%dT%H:%M:%S";
/// The stored shape of the instant: always UTC, always a `Z`, so the text
/// sorts in time order.
const INSTANT: &str = "%Y-%m-%dT%H:%M:%SZ";

/// Why a local time and zone are not a moment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DateTimeError {
    /// No date and time was written.
    MissingValue,
    /// No zone was written.
    MissingZone,
    /// The text is not a `YYYY-MM-DDTHH:MM[:SS]` date and time.
    BadLocal(String),
    /// The zone is not in the time zone database.
    UnknownZone(String),
    /// The local time falls in the hour a spring forward change skips.
    Gap {
        /// The local time as written.
        local: String,
        /// The zone it was written in.
        zone: String,
    },
}

impl std::fmt::Display for DateTimeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingValue => f.write_str("needs a date and time."),
            Self::MissingZone => f.write_str("needs a time zone."),
            Self::BadLocal(text) => write!(
                f,
                "\"{text}\" is not a date and time; write it as YYYY-MM-DDTHH:MM."
            ),
            Self::UnknownZone(zone) => {
                write!(f, "\"{zone}\" is not a time zone the kernel knows.")
            }
            Self::Gap { local, zone } => write!(
                f,
                "{local} does not exist in {zone}: the clocks skip over it. \
                 Choose a time before or after the change."
            ),
        }
    }
}

impl std::error::Error for DateTimeError {}

/// A local time and zone, resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    /// The local time, `YYYY-MM-DDTHH:MM` or with `:SS` when it was written
    /// with seconds.
    pub local: String,
    /// The zone's canonical name.
    pub zone: String,
    /// The instant, RFC 3339 in UTC (`2026-12-02T03:00:00Z`).
    pub utc: String,
    /// Whether the local time happens twice in the zone (a fall back
    /// overlap): `utc` is then the earlier of the two instants.
    pub ambiguous: bool,
}

fn parse_local(text: &str) -> Result<(NaiveDateTime, &'static str), DateTimeError> {
    let text = text.trim();
    for format in [LOCAL_SECONDS, LOCAL_MINUTES] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(text, format) {
            // `%M` accepts one digit; the stored shape is fixed width.
            if text.len() == if format == LOCAL_SECONDS { 19 } else { 16 } {
                return Ok((naive, format));
            }
        }
    }
    Err(DateTimeError::BadLocal(text.to_string()))
}

fn parse_zone(zone: &str) -> Result<Tz, DateTimeError> {
    let zone = zone.trim();
    if zone.is_empty() {
        return Err(DateTimeError::MissingZone);
    }
    zone.parse::<Tz>()
        .map_err(|_| DateTimeError::UnknownZone(zone.to_string()))
}

/// The instant `local` names in `zone`.
///
/// A time inside a spring forward gap is refused ([`DateTimeError::Gap`]); a
/// time inside a fall back overlap is the earlier instant, with
/// [`Resolved::ambiguous`] set.
pub fn resolve(local: &str, zone: &str) -> Result<Resolved, DateTimeError> {
    let (naive, format) = parse_local(local)?;
    let tz = parse_zone(zone)?;
    let (moment, ambiguous) = match tz.from_local_datetime(&naive) {
        LocalResult::Single(moment) => (moment, false),
        LocalResult::Ambiguous(earlier, _) => (earlier, true),
        LocalResult::None => {
            return Err(DateTimeError::Gap {
                local: naive.format(format).to_string(),
                zone: tz.name().to_string(),
            });
        }
    };
    Ok(Resolved {
        local: naive.format(format).to_string(),
        zone: tz.name().to_string(),
        utc: moment.with_timezone(&Utc).format(INSTANT).to_string(),
        ambiguous,
    })
}

/// A stored value's `value` and `zone` members, when both are strings.
pub fn parts(value: &Value) -> (Option<&str>, Option<&str>) {
    (
        value.get("value").and_then(Value::as_str),
        value.get("zone").and_then(Value::as_str),
    )
}

/// Resolve a stored (or about to be stored) value object.
pub fn resolve_value(value: &Value) -> Result<Resolved, DateTimeError> {
    let (local, zone) = parts(value);
    let local = local.ok_or(DateTimeError::MissingValue)?;
    // A missing date is reported before a missing zone: the editor fills the
    // date first.
    if local.trim().is_empty() {
        return Err(DateTimeError::MissingValue);
    }
    resolve(local, zone.unwrap_or_default())
}

/// The value shown in the field's own zone: `Tuesday 1 December 2026, 22:00
/// EST`. `None` when `value` is not a well formed stored value.
///
/// The instant is read from `utc` when present, so the abbreviation of a
/// time that happens twice (`01:30 EDT`, not `01:30 EST`) is the stored one.
pub fn display(value: &Value) -> Option<String> {
    let (local, zone) = parts(value);
    let tz = parse_zone(zone?).ok()?;
    let moment: DateTime<Tz> = match value
        .get("utc")
        .and_then(Value::as_str)
        .and_then(|utc| DateTime::parse_from_rfc3339(utc).ok())
    {
        Some(instant) => instant.with_timezone(&tz),
        None => {
            let (naive, _) = parse_local(local?).ok()?;
            tz.from_local_datetime(&naive).earliest()?
        }
    };
    Some(moment.format("%A %-d %B %Y, %H:%M %Z").to_string())
}

/// The instant a Gather filter value names: an RFC 3339 instant, or a local
/// time and a zone separated by a space (`2026-12-01T22:00 America/New_York`).
/// `None` when it is neither, or the local time does not exist.
pub fn instant_from_filter(text: &str) -> Option<String> {
    let text = text.trim();
    if let Ok(instant) = DateTime::parse_from_rfc3339(text) {
        return Some(instant.with_timezone(&Utc).format(INSTANT).to_string());
    }
    let (local, zone) = text.rsplit_once(char::is_whitespace)?;
    resolve(local, zone).ok().map(|r| r.utc)
}

/// Every IANA zone name the kernel knows, sorted.
pub fn zone_names() -> Vec<&'static str> {
    let mut names: Vec<&'static str> = chrono_tz::TZ_VARIANTS.iter().map(|tz| tz.name()).collect();
    names.sort_unstable();
    names
}

/// The zone names grouped by region (`Europe`, `America`, …), the names
/// with no region (`UTC`, `GMT`) under `Other`, regions in alphabetical
/// order with `Other` last.
pub fn zone_groups() -> Vec<(&'static str, Vec<&'static str>)> {
    let mut groups: Vec<(&'static str, Vec<&'static str>)> = Vec::new();
    for name in zone_names() {
        let region = name.split_once('/').map_or("Other", |(region, _)| region);
        match groups.iter_mut().find(|(r, _)| *r == region) {
            Some((_, zones)) => zones.push(name),
            None => groups.push((region, vec![name])),
        }
    }
    groups.sort_by_key(|(region, _)| (*region == "Other", *region));
    groups
}

/// The zone a new value's select starts on: the field's
/// `settings.default_zone` when it names a known zone, else UTC (the kernel
/// has no site wide zone setting).
pub fn default_zone(settings: &Value) -> String {
    settings
        .get("default_zone")
        .and_then(Value::as_str)
        .and_then(|zone| parse_zone(zone).ok())
        .map_or_else(|| "UTC".to_string(), |tz| tz.name().to_string())
}

/// The zone a field's `settings.default_zone` names, as the admin form shows
/// it: empty when none is set.
pub fn default_zone_setting(settings: &Value) -> String {
    settings
        .get("default_zone")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_one_digit_minute_is_not_the_stored_shape() {
        assert!(resolve("2026-12-01T22:0", "UTC").is_err());
    }

    #[test]
    fn a_missing_zone_is_named() {
        assert_eq!(
            resolve("2026-12-01T22:00", " "),
            Err(DateTimeError::MissingZone)
        );
    }
}
