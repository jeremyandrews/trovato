//! A field's declared constraints, and the one function that judges a write
//! against them ([`check`]).
//!
//! The constraints live in the field definition's `settings.constraints`, a
//! JSON object, so a definition built as a struct literal keeps compiling and
//! a stored type needs no migration:
//!
//! | Key | Field types | Meaning |
//! |---|---|---|
//! | `min_length`, `max_length` | `Text`, `TextLong` (the text, not the markup), `Email`, `Link` (the URI), `Telephone` | Unicode scalar count, after trimming |
//! | `min`, `max` | `Integer`, `Float`, `Date` (compared as dates) | inclusive bounds |
//! | `pattern` | `Text`, `Email`, `Telephone`, `Link` | a `regex` expression, anchored, at most 1 KB |
//! | `allowed_values` | `Text`, `Integer` | the value is one of a list |
//!
//! `required` is the definition's own `required` flag, and a `Text` field's
//! `max_length` in its type is the default `max_length`. A `List` field keeps
//! its own `settings.allowed_values`, judged with its shape.
//!
//! A field holding several values has each judged. On an update only a field
//! the write changes is judged, so an item stored before a constraint was set
//! stays editable while the edit leaves the value alone.
//!
//! A definition whose constraints the kernel cannot use is refused when it is
//! saved ([`definition_problem`], through
//! [`crate::content::field_values::field_definition_problem`]). One stored
//! before that check is judged without the unusable constraint, with a
//! warning, never refused for it.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};

use chrono::NaiveDate;
use regex::Regex;
use serde_json::Value;
use tracing::warn;
use trovato_sdk::types::{FieldDefinition, FieldType};

use crate::content::field_value::form_values;
use crate::content::field_values::FieldValueError;

/// The code of a refusal for a missing or empty required value.
pub const REQUIRED: &str = "required";
/// The code of a refusal for a text shorter than `min_length`.
pub const MIN_LENGTH: &str = "min_length";
/// The code of a refusal for a text longer than `max_length`.
pub const MAX_LENGTH: &str = "max_length";
/// The code of a refusal for a value below `min`.
pub const MIN: &str = "min";
/// The code of a refusal for a value above `max`.
pub const MAX: &str = "max";
/// The code of a refusal for a text `pattern` does not match.
pub const PATTERN: &str = "pattern";
/// The code of a refusal for a value outside `allowed_values`.
pub const ALLOWED_VALUES: &str = "allowed_values";
/// The code of a refusal for more values than the field's cardinality.
pub const CARDINALITY: &str = "cardinality";
/// The code of a refusal of a value's shape: a malformed value, a tag of
/// another category, a plugin kind's own refusal.
pub const SHAPE: &str = "shape";

/// The longest `pattern` a definition may hold, in bytes.
pub const MAX_PATTERN_BYTES: usize = 1024;

/// The keys `settings.constraints` may hold.
const KEYS: [&str; 6] = [
    "min_length",
    "max_length",
    "min",
    "max",
    "pattern",
    "allowed_values",
];

/// The message for a missing required value: the submission builder's own
/// wording, so a form shows one message whichever check refuses first.
pub fn required_message(label: &str) -> String {
    format!("{label} is required.")
}

/// The message for a text shorter than `min` characters.
pub fn min_length_message(label: &str, min: usize) -> String {
    format!("{label} must be at least {}.", characters(min))
}

/// The message for a text longer than `max` characters.
pub fn max_length_message(label: &str, max: usize) -> String {
    format!("{label} must be at most {}.", characters(max))
}

/// The message for a value below `bound`.
pub fn min_message(label: &str, bound: &Bound) -> String {
    match bound {
        Bound::Number(n) => format!("{label} must be at least {}.", number_text(*n)),
        Bound::Date(d) => format!("{label} must be on or after {d}."),
    }
}

/// The message for a value above `bound`.
pub fn max_message(label: &str, bound: &Bound) -> String {
    match bound {
        Bound::Number(n) => format!("{label} must be at most {}.", number_text(*n)),
        Bound::Date(d) => format!("{label} must be on or before {d}."),
    }
}

/// The message for a text its field's `pattern` does not match.
pub fn pattern_message(label: &str) -> String {
    format!("{label} is not in the required format.")
}

/// The message for `value`, which is not one of the field's allowed values.
pub fn allowed_values_message(label: &str, value: &str) -> String {
    format!("{label}: {value} is not one of the allowed values.")
}

fn characters(n: usize) -> String {
    if n == 1 {
        "1 character".to_string()
    } else {
        format!("{n} characters")
    }
}

/// A bound as written: a whole number without a fraction.
fn number_text(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 1e15 {
        format!("{}", n as i64)
    } else {
        n.to_string()
    }
}

/// An inclusive `min` or `max`.
#[derive(Debug, Clone, PartialEq)]
pub enum Bound {
    /// A number, for `Integer` and `Float`.
    Number(f64),
    /// A calendar date, for `Date`.
    Date(NaiveDate),
}

/// A field's usable constraints, read from its definition.
#[derive(Debug, Default)]
struct Constraints {
    min_length: Option<usize>,
    max_length: Option<usize>,
    min: Option<Bound>,
    max: Option<Bound>,
    pattern: Option<Arc<Regex>>,
    allowed_values: Option<Vec<Value>>,
}

/// Which constraints a field type takes.
fn takes_length(t: &FieldType) -> bool {
    matches!(
        t,
        FieldType::Text { .. }
            | FieldType::TextLong
            | FieldType::Email
            | FieldType::Link
            | FieldType::Telephone
    )
}

fn takes_bounds(t: &FieldType) -> bool {
    matches!(t, FieldType::Integer | FieldType::Float | FieldType::Date)
}

fn takes_pattern(t: &FieldType) -> bool {
    matches!(
        t,
        FieldType::Text { .. } | FieldType::Email | FieldType::Telephone | FieldType::Link
    )
}

fn takes_allowed_values(t: &FieldType) -> bool {
    matches!(t, FieldType::Text { .. } | FieldType::Integer)
}

/// Read a length: a whole number, not negative.
fn read_length(value: &Value) -> Result<usize, String> {
    value
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .ok_or_else(|| "must be a whole number, not negative".to_string())
}

/// Read a bound for `field_type`: a number for a number field, an ISO date
/// (`YYYY-MM-DD`) for a date field.
fn read_bound(field_type: &FieldType, value: &Value) -> Result<Bound, String> {
    match field_type {
        FieldType::Date => value
            .as_str()
            .and_then(date_of_text)
            .map(Bound::Date)
            .ok_or_else(|| "must be a date, YYYY-MM-DD".to_string()),
        FieldType::Integer => value
            .as_i64()
            .map(|n| Bound::Number(n as f64))
            .ok_or_else(|| "must be a whole number".to_string()),
        _ => value
            .as_f64()
            .map(Bound::Number)
            .ok_or_else(|| "must be a number".to_string()),
    }
}

/// The date an ISO date or date time names, read from its first ten bytes.
fn date_of_text(text: &str) -> Option<NaiveDate> {
    let date = text.trim().get(..10)?;
    NaiveDate::parse_from_str(date, "%Y-%m-%d").ok()
}

/// Compiled patterns, shared by the whole process and keyed by the pattern
/// as written; cleared whole when it reaches [`PATTERN_CACHE_LIMIT`].
static PATTERNS: LazyLock<Mutex<HashMap<String, Arc<Regex>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// How many compiled patterns [`PATTERNS`] holds at most.
const PATTERN_CACHE_LIMIT: usize = 256;

/// `pattern` compiled, anchored to the whole value, from the cache when it
/// was compiled before.
fn compiled(pattern: &str) -> Result<Arc<Regex>, String> {
    if pattern.len() > MAX_PATTERN_BYTES {
        return Err(format!("is longer than {MAX_PATTERN_BYTES} bytes"));
    }
    // A poisoned lock only means another thread panicked holding it; the map
    // is still a valid cache.
    if let Some(hit) = PATTERNS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(pattern)
    {
        return Ok(Arc::clone(hit));
    }
    let regex = regex::RegexBuilder::new(&format!("^(?:{pattern})$"))
        .size_limit(1 << 20)
        .build()
        .map(Arc::new)
        .map_err(|e| format!("does not compile: {e}"))?;
    let mut cache = PATTERNS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if cache.len() >= PATTERN_CACHE_LIMIT {
        cache.clear();
    }
    cache.insert(pattern.to_string(), Arc::clone(&regex));
    Ok(regex)
}

/// Read `field`'s constraints: the usable ones, and a description of each
/// unusable one.
fn read(field: &FieldDefinition) -> (Constraints, Vec<String>) {
    let mut constraints = Constraints::default();
    let mut problems = Vec::new();
    if let FieldType::Text {
        max_length: Some(max),
    } = &field.field_type
    {
        constraints.max_length = usize::try_from(*max).ok();
    }
    let Some(declared) = field.settings.get("constraints") else {
        return (constraints, problems);
    };
    let Some(declared) = declared.as_object() else {
        problems.push("constraints must be an object".to_string());
        return (constraints, problems);
    };
    let t = &field.field_type;
    for (key, value) in declared {
        if value.is_null() {
            continue;
        }
        let applies = match key.as_str() {
            "min_length" | "max_length" => takes_length(t),
            "min" | "max" => takes_bounds(t),
            "pattern" => takes_pattern(t),
            "allowed_values" => takes_allowed_values(t),
            _ => {
                problems.push(format!("'{key}' is not a constraint"));
                continue;
            }
        };
        if !applies {
            problems.push(format!("'{key}' does not apply to this field type"));
            continue;
        }
        let read = match key.as_str() {
            "min_length" => read_length(value).map(|n| constraints.min_length = Some(n)),
            "max_length" => read_length(value).map(|n| constraints.max_length = Some(n)),
            "min" => read_bound(t, value).map(|b| constraints.min = Some(b)),
            "max" => read_bound(t, value).map(|b| constraints.max = Some(b)),
            "pattern" => value
                .as_str()
                .ok_or_else(|| "must be text".to_string())
                .and_then(compiled)
                .map(|r| constraints.pattern = Some(r)),
            _ => match value.as_array() {
                Some(list) if list.iter().all(|v| v.is_string() || v.is_i64()) => {
                    constraints.allowed_values = Some(list.clone());
                    Ok(())
                }
                _ => Err("must be a list of values".to_string()),
            },
        };
        if let Err(problem) = read {
            problems.push(format!("'{key}' {problem}"));
        }
    }
    if let (Some(min), Some(max)) = (constraints.min_length, constraints.max_length)
        && min > max
    {
        problems.push("'min_length' is above 'max_length'".to_string());
        constraints.min_length = None;
        constraints.max_length = None;
    }
    let inverted = match (&constraints.min, &constraints.max) {
        (Some(Bound::Number(a)), Some(Bound::Number(b))) => a > b,
        (Some(Bound::Date(a)), Some(Bound::Date(b))) => a > b,
        _ => false,
    };
    if inverted {
        problems.push("'min' is above 'max'".to_string());
        constraints.min = None;
        constraints.max = None;
    }
    (constraints, problems)
}

/// Why `field`'s constraints cannot be used, or `None` when they can: an
/// unknown key, a constraint on a field type it does not apply to, a value of
/// the wrong kind, a pattern over 1 KB or that does not compile, a minimum
/// above its maximum.
pub fn definition_problem(field: &FieldDefinition) -> Option<String> {
    if field.settings.get("constraints").is_none_or(Value::is_null) {
        return None;
    }
    let (_, problems) = read(field);
    (!problems.is_empty()).then(|| format!("constraints: {}.", problems.join("; ")))
}

/// Whether `value` holds nothing: null, blank text, an empty list, a
/// `{"value": …}` wrapper (a `TextLong`, a `Telephone`) around nothing, a
/// `Link` without a URI.
pub fn is_empty(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => true,
        Some(Value::String(s)) => s.trim().is_empty(),
        Some(Value::Array(values)) => values.iter().all(|v| is_empty(Some(v))),
        Some(Value::Object(obj)) => {
            if let Some(inner) = obj.get("value") {
                is_empty(Some(inner))
            } else if let Some(uri) = obj.get("uri") {
                is_empty(Some(uri))
            } else {
                obj.is_empty()
            }
        }
        Some(_) => false,
    }
}

/// The text a length or pattern judges in one value of `field_type`: the
/// text without markup of a `TextLong`, the URI of a `Link`, the entered
/// number of a `Telephone`; `None` when the value holds no text.
fn text_of(field_type: &FieldType, value: &Value) -> Option<String> {
    let inner = match field_type {
        FieldType::Link => value.get("uri").unwrap_or(value),
        _ => value.get("value").unwrap_or(value),
    };
    let text = inner.as_str()?;
    Some(match field_type {
        FieldType::TextLong => crate::content::page_meta::text_of(text),
        _ => text.to_string(),
    })
}

/// The number one value of a number field holds: a number, or a number
/// written as text.
fn number_of(value: &Value) -> Option<f64> {
    let inner = value.get("value").unwrap_or(value);
    match inner {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// The date one value of a `Date` field holds: an ISO date or date time, or
/// unix seconds.
fn date_of(value: &Value) -> Option<NaiveDate> {
    let inner = value.get("value").unwrap_or(value);
    match inner {
        Value::String(s) => date_of_text(s),
        Value::Number(n) => {
            chrono::DateTime::from_timestamp(n.as_i64()?, 0).map(|d| d.date_naive())
        }
        _ => None,
    }
}

/// Where `value` stands against `bound`: `Less`, `Equal` or `Greater`;
/// `None` when the value is not of the bound's kind (its shape is another
/// check's to refuse).
fn compare(value: &Value, bound: &Bound) -> Option<std::cmp::Ordering> {
    match bound {
        Bound::Number(b) => number_of(value)?.partial_cmp(b),
        Bound::Date(b) => Some(date_of(value)?.cmp(b)),
    }
}

/// Whether `value` is one of `allowed`, for a `Text` (the text) or `Integer`
/// (the number) field.
fn is_allowed(field_type: &FieldType, value: &Value, allowed: &[Value]) -> Option<bool> {
    match field_type {
        FieldType::Integer => {
            let n = number_of(value)?;
            Some(allowed.iter().any(|a| match a {
                Value::Number(a) => a.as_f64() == Some(n),
                Value::String(a) => a.trim().parse::<f64>().ok() == Some(n),
                _ => false,
            }))
        }
        _ => {
            let text = text_of(field_type, value)?;
            let text = text.trim();
            Some(allowed.iter().any(|a| match a {
                Value::String(a) => a == text,
                Value::Number(a) => a.to_string() == text,
                _ => false,
            }))
        }
    }
}

/// The value as a refusal names it.
fn shown(value: &Value) -> String {
    match value.get("value").unwrap_or(value) {
        Value::String(s) => s.trim().to_string(),
        other => other.to_string(),
    }
}

/// Judge `field` against its constraints for one write: every refusal, or
/// none.
///
/// `stored` is the stored field map on an update (`None` on a create) and
/// `input` the field map the write stores. On an update a field whose value
/// the write leaves as it was is not judged. An empty value is judged by
/// `required` alone.
pub fn check(
    field: &FieldDefinition,
    stored: Option<&Value>,
    input: &Value,
) -> Vec<FieldValueError> {
    let name = &field.field_name;
    let value = input.get(name);
    if stored.is_some_and(|p| p.get(name) == value) {
        return Vec::new();
    }
    if is_empty(value) {
        return if field.required {
            vec![FieldValueError::coded(
                name,
                REQUIRED,
                required_message(&field.label),
            )]
        } else {
            Vec::new()
        };
    }
    let (constraints, problems) = read(field);
    if !problems.is_empty() {
        warn!(
            field = %name,
            problems = ?problems,
            "a field's stored constraints cannot all be used; judging without them"
        );
    }

    let label = &field.label;
    let t = &field.field_type;
    let mut errors: Vec<FieldValueError> = Vec::new();
    let mut refuse = |code: &'static str, message: String| {
        let error = FieldValueError::coded(name, code, message);
        if !errors.contains(&error) {
            errors.push(error);
        }
    };
    for v in form_values(value) {
        if is_empty(Some(v)) {
            continue;
        }
        if takes_length(t)
            && let Some(text) = text_of(t, v)
        {
            let count = text.trim().chars().count();
            if let Some(min) = constraints.min_length.filter(|min| count < *min) {
                refuse(MIN_LENGTH, min_length_message(label, min));
            }
            if let Some(max) = constraints.max_length.filter(|max| count > *max) {
                refuse(MAX_LENGTH, max_length_message(label, max));
            }
        }
        if let Some(min) = &constraints.min
            && compare(v, min) == Some(std::cmp::Ordering::Less)
        {
            refuse(MIN, min_message(label, min));
        }
        if let Some(max) = &constraints.max
            && compare(v, max) == Some(std::cmp::Ordering::Greater)
        {
            refuse(MAX, max_message(label, max));
        }
        if let Some(pattern) = &constraints.pattern
            && let Some(text) = text_of(t, v)
            && !pattern.is_match(text.trim())
        {
            refuse(PATTERN, pattern_message(label));
        }
        if let Some(allowed) = &constraints.allowed_values
            && is_allowed(t, v, allowed) == Some(false)
        {
            refuse(ALLOWED_VALUES, allowed_values_message(label, &shown(v)));
        }
    }
    errors
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn field(field_type: FieldType, constraints: Value) -> FieldDefinition {
        let mut f = FieldDefinition::new("f", field_type).label("F");
        f.settings = json!({ "constraints": constraints });
        f
    }

    fn text(constraints: Value) -> FieldDefinition {
        field(FieldType::Text { max_length: None }, constraints)
    }

    /// The codes `check` answers for `value` as a create.
    fn codes(field: &FieldDefinition, value: Value) -> Vec<&'static str> {
        check(field, None, &json!({ "f": value }))
            .into_iter()
            .map(|e| e.code)
            .collect()
    }

    #[test]
    fn each_code_has_its_message() {
        assert_eq!(required_message("Name"), "Name is required.");
        assert_eq!(
            min_length_message("Code", 2),
            "Code must be at least 2 characters."
        );
        assert_eq!(
            min_length_message("Code", 1),
            "Code must be at least 1 character."
        );
        assert_eq!(
            max_length_message("Code", 5),
            "Code must be at most 5 characters."
        );
        assert_eq!(
            min_message("Rank", &Bound::Number(1.0)),
            "Rank must be at least 1."
        );
        assert_eq!(
            max_message("Weight", &Bound::Number(2.5)),
            "Weight must be at most 2.5."
        );
        let day = NaiveDate::from_ymd_opt(2026, 1, 31).unwrap();
        assert_eq!(
            min_message("Opens", &Bound::Date(day)),
            "Opens must be on or after 2026-01-31."
        );
        assert_eq!(
            max_message("Opens", &Bound::Date(day)),
            "Opens must be on or before 2026-01-31."
        );
        assert_eq!(
            pattern_message("Code"),
            "Code is not in the required format."
        );
        assert_eq!(
            allowed_values_message("Size", "xl"),
            "Size: xl is not one of the allowed values."
        );
    }

    #[test]
    fn required_refuses_every_empty_shape() {
        let mut f = text(json!({}));
        f.required = true;
        for empty in [json!(null), json!(""), json!("   "), json!([]), json!([""])] {
            assert_eq!(codes(&f, empty.clone()), vec![REQUIRED], "{empty}");
        }
        assert_eq!(
            check(&f, None, &json!({})),
            vec![FieldValueError::coded("f", REQUIRED, "F is required.")]
        );
        let mut long = field(FieldType::TextLong, json!({}));
        long.required = true;
        assert_eq!(
            codes(&long, json!({ "value": "  ", "format": "plain_text" })),
            vec![REQUIRED]
        );
        assert!(codes(&long, json!({ "value": "x", "format": "plain_text" })).is_empty());
        let mut flag = field(FieldType::Boolean, json!({}));
        flag.required = true;
        assert!(codes(&flag, json!(false)).is_empty(), "false is a value");
    }

    #[test]
    fn an_empty_value_is_judged_by_required_alone() {
        let f = text(json!({ "min_length": 3, "pattern": "^[a-z]+$" }));
        assert!(codes(&f, json!("")).is_empty());
        assert!(codes(&f, json!(null)).is_empty());
        assert!(check(&f, None, &json!({})).is_empty());
    }

    #[test]
    fn length_counts_unicode_scalars_after_trimming() {
        let f = text(json!({ "min_length": 2, "max_length": 5 }));
        assert!(codes(&f, json!("  héllo  ")).is_empty(), "five, trimmed");
        assert!(
            codes(&f, json!("ééééé")).is_empty(),
            "five scalars, ten bytes"
        );
        assert_eq!(codes(&f, json!("éééééé")), vec![MAX_LENGTH]);
        assert_eq!(codes(&f, json!(" a ")), vec![MIN_LENGTH]);
        assert!(codes(&f, json!("ab")).is_empty(), "the bound is inclusive");
    }

    #[test]
    fn the_text_type_max_length_is_the_default() {
        let f = field(
            FieldType::Text {
                max_length: Some(3),
            },
            json!({}),
        );
        assert_eq!(codes(&f, json!("abcd")), vec![MAX_LENGTH]);
        let over = field(
            FieldType::Text {
                max_length: Some(3),
            },
            json!({ "max_length": 5 }),
        );
        assert!(
            codes(&over, json!("abcd")).is_empty(),
            "the constraint wins"
        );
    }

    #[test]
    fn text_long_counts_the_text_not_the_markup() {
        let f = field(FieldType::TextLong, json!({ "max_length": 5 }));
        assert!(
            codes(
                &f,
                json!({ "value": "<p><strong>hello</strong></p>", "format": "basic_html" })
            )
            .is_empty()
        );
        assert!(codes(&f, json!({ "value": "a &amp; b", "format": "basic_html" })).is_empty());
        assert_eq!(
            codes(
                &f,
                json!({ "value": "<p>hello!</p>", "format": "basic_html" })
            ),
            vec![MAX_LENGTH]
        );
    }

    #[test]
    fn link_and_telephone_judge_their_text() {
        let link = field(
            FieldType::Link,
            json!({ "max_length": 20, "pattern": "https://.*" }),
        );
        assert!(
            codes(
                &link,
                json!({ "uri": "https://a.org/", "title": "A very long title indeed" })
            )
            .is_empty()
        );
        assert_eq!(
            codes(&link, json!({ "uri": "http://a.org/" })),
            vec![PATTERN]
        );
        let tel = field(FieldType::Telephone, json!({ "min_length": 6 }));
        assert_eq!(
            codes(&tel, json!({ "value": "123", "e164": "+123" })),
            vec![MIN_LENGTH]
        );
    }

    #[test]
    fn number_bounds_are_inclusive() {
        let f = field(FieldType::Integer, json!({ "min": 1, "max": 10 }));
        assert!(codes(&f, json!(1)).is_empty());
        assert!(codes(&f, json!(10)).is_empty());
        assert!(codes(&f, json!("10")).is_empty(), "a number as text");
        assert_eq!(codes(&f, json!(0)), vec![MIN]);
        assert_eq!(codes(&f, json!(11)), vec![MAX]);
        assert!(
            codes(&f, json!("abc")).is_empty(),
            "shape is not judged here"
        );
        let float = field(FieldType::Float, json!({ "min": 0.5 }));
        assert!(codes(&float, json!(0.5)).is_empty());
        assert_eq!(codes(&float, json!(0.49)), vec![MIN]);
    }

    #[test]
    fn dates_are_compared_as_dates() {
        let f = field(
            FieldType::Date,
            json!({ "min": "2026-01-01", "max": "2026-12-31" }),
        );
        assert!(codes(&f, json!("2026-01-01")).is_empty());
        assert!(
            codes(&f, json!("2026-12-31T23:59:59Z")).is_empty(),
            "a date time on the last day is that day"
        );
        assert_eq!(codes(&f, json!("2025-12-31T23:59:59Z")), vec![MIN]);
        assert_eq!(codes(&f, json!("2027-01-01")), vec![MAX]);
        assert!(
            codes(&f, json!(1_767_225_600)).is_empty(),
            "unix seconds, 2026-01-01"
        );
    }

    #[test]
    fn a_pattern_is_anchored() {
        let f = text(json!({ "pattern": "[a-z]+" }));
        assert!(codes(&f, json!("abc")).is_empty());
        assert_eq!(codes(&f, json!("abc1")), vec![PATTERN]);
        assert_eq!(codes(&f, json!("ABC")), vec![PATTERN]);
        let alternation = text(json!({ "pattern": "a|b" }));
        assert_eq!(codes(&alternation, json!("ab")), vec![PATTERN]);
    }

    #[test]
    fn allowed_values_for_text_and_integer() {
        let size = text(json!({ "allowed_values": ["s", "m"] }));
        assert!(codes(&size, json!("m")).is_empty());
        assert_eq!(
            check(&size, None, &json!({ "f": "xl" })),
            vec![FieldValueError::coded(
                "f",
                ALLOWED_VALUES,
                "F: xl is not one of the allowed values."
            )]
        );
        let level = field(FieldType::Integer, json!({ "allowed_values": [1, 2, 3] }));
        assert!(codes(&level, json!(2)).is_empty());
        assert_eq!(codes(&level, json!(4)), vec![ALLOWED_VALUES]);
    }

    #[test]
    fn each_value_of_a_multi_value_field_is_judged() {
        let f = text(json!({ "max_length": 2 }));
        assert_eq!(codes(&f, json!(["ab", "abc", "abcd"])), vec![MAX_LENGTH]);
        assert!(codes(&f, json!(["ab", "", "c"])).is_empty());
    }

    #[test]
    fn an_unchanged_value_is_not_judged_again() {
        let mut f = text(json!({ "max_length": 2 }));
        f.required = true;
        let stored = json!({ "f": "toolong" });
        assert!(check(&f, Some(&stored), &stored).is_empty());
        assert_eq!(
            check(&f, Some(&stored), &json!({ "f": "longer" }))[0].code,
            MAX_LENGTH
        );
        assert!(
            check(&f, Some(&json!({})), &json!({})).is_empty(),
            "a required value missing before stays missing"
        );
        assert_eq!(
            check(&f, Some(&stored), &json!({}))[0].code,
            REQUIRED,
            "removing it is a change"
        );
    }

    #[test]
    fn unusable_constraints_are_definition_problems() {
        let cases = [
            text(json!({ "pattern": "(" })),
            text(json!({ "pattern": "a".repeat(MAX_PATTERN_BYTES + 1) })),
            text(json!({ "min_length": 5, "max_length": 2 })),
            field(FieldType::Integer, json!({ "min": 5, "max": 2 })),
            field(
                FieldType::Date,
                json!({ "min": "2026-02-01", "max": "2026-01-01" }),
            ),
            field(FieldType::Date, json!({ "min": "soon" })),
            field(FieldType::Boolean, json!({ "max_length": 5 })),
            field(FieldType::Integer, json!({ "pattern": "[0-9]+" })),
            field(FieldType::TextLong, json!({ "allowed_values": ["a"] })),
            text(json!({ "min": 1 })),
            text(json!({ "max_length": -1 })),
            text(json!({ "unique": true })),
            text(json!("max_length")),
        ];
        for f in &cases {
            assert!(
                definition_problem(f).is_some(),
                "{:?} must be refused",
                f.settings
            );
        }
        assert!(
            definition_problem(&text(json!({ "max_length": 5, "pattern": "^[a-z]+$" }))).is_none()
        );
        assert!(definition_problem(&field(FieldType::Integer, json!({}))).is_none());
        assert!(definition_problem(&FieldDefinition::new("f", FieldType::Integer)).is_none());
    }

    #[test]
    fn an_unusable_stored_constraint_is_skipped_not_refused() {
        let f = text(json!({ "pattern": "(", "max_length": 3 }));
        assert!(
            codes(&f, json!("abc")).is_empty(),
            "the bad pattern is skipped"
        );
        assert_eq!(
            codes(&f, json!("abcd")),
            vec![MAX_LENGTH],
            "the rest still holds"
        );
        let inverted = field(FieldType::Integer, json!({ "min": 5, "max": 2 }));
        assert!(codes(&inverted, json!(3)).is_empty());
    }

    #[test]
    fn a_pattern_compiles_once() {
        let pattern = format!("cache-probe-{}", uuid::Uuid::now_v7().simple());
        let first = compiled(&pattern).unwrap();
        let second = compiled(&pattern).unwrap();
        assert!(Arc::ptr_eq(&first, &second));
    }
}
