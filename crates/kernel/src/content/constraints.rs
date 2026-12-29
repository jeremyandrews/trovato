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
//! | `unique` | `Text`, `Email`, `Integer`, `Link`, `Telephone`, `Date` | no other item of the type on the site holds the value ([`crate::content::unique`]) |
//!
//! `unique` is not judged here: the database judges it when the claims are
//! written ([`crate::content::item_write::apply_row_effects`]); its setting is
//! checked with the rest ([`crate::content::unique::setting_problem`]).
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

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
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
/// The code of a refusal of an item with none of the fields an `at_least_one`
/// rule names ([`crate::content::rules`]).
pub const AT_LEAST_ONE: &str = "at_least_one";
/// The code of a refusal of a menu link under itself or under a link below it
/// ([`crate::content::menu_tree`]).
pub const CYCLE: &str = "cycle";
/// The code of a refusal of a menu link deeper than its menu allows
/// ([`crate::content::menu_tree`]).
pub const MAX_DEPTH: &str = "max_depth";
/// The code of a refusal of two fields a `compare` rule orders the other way.
pub const COMPARE: &str = "compare";
/// The code of a refusal of an empty field a `required_when` rule requires.
pub const REQUIRED_WHEN: &str = "required_when";

/// Whether a refusal with `code` is about the item rather than one field: a
/// form shows it above the form, not beside its `field` (the rule's first).
pub fn is_form_level(code: &str) -> bool {
    code == AT_LEAST_ONE || code == COMPARE
}

/// The longest `pattern` a definition may hold, in bytes.
pub const MAX_PATTERN_BYTES: usize = 1024;

/// The keys `settings.constraints` may hold.
const KEYS: [&str; 7] = [
    "min_length",
    "max_length",
    "min",
    "max",
    "pattern",
    "allowed_values",
    "unique",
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
        Bound::Integer(n) => format!("{label} must be at least {n}."),
        Bound::Number(n) => format!("{label} must be at least {}.", number_text(*n)),
        Bound::Date(d) => format!("{label} must be on or after {d}."),
    }
}

/// The message for a value above `bound`.
pub fn max_message(label: &str, bound: &Bound) -> String {
    match bound {
        Bound::Integer(n) => format!("{label} must be at most {n}."),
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

/// The message for an item with none of `labels` (an `at_least_one` rule).
pub fn at_least_one_message(labels: &[&str]) -> String {
    match labels {
        [] => "Enter a value.".to_string(),
        [one] => format!("Enter {one}."),
        [init @ .., last] => format!("Enter at least one of {} or {last}.", init.join(", ")),
    }
}

/// The message for `left`, which does not stand `op` against `right` (a
/// `compare` rule); dates are worded as dates.
pub fn compare_message(
    left: &str,
    op: trovato_sdk::types::CompareOp,
    right: &str,
    dates: bool,
) -> String {
    use trovato_sdk::types::CompareOp;
    let relation = match (op, dates) {
        (CompareOp::Lt, true) => "before",
        (CompareOp::Le, true) => "on or before",
        (CompareOp::Gt, true) => "after",
        (CompareOp::Ge, true) => "on or after",
        (CompareOp::Eq, true) => "the same date as",
        (CompareOp::Ne, true) => "a different date from",
        (CompareOp::Lt, false) => "less than",
        (CompareOp::Le, false) => "at most",
        (CompareOp::Gt, false) => "greater than",
        (CompareOp::Ge, false) => "at least",
        (CompareOp::Eq, false) => "the same as",
        (CompareOp::Ne, false) => "different from",
    };
    format!("{left} must be {relation} {right}.")
}

/// The message for an empty `field` a `required_when` rule requires while
/// each of `conditions` holds, each in words (`"Topic is other"`, `"the item
/// is published"`): `"Alternative text is required when Decorative is not
/// checked and the item is published."`.
pub fn required_when_all_message(field: &str, conditions: &[String]) -> String {
    let joined = match conditions {
        [] => return format!("{field} is required."),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    };
    format!("{field} is required when {joined}.")
}

pub(crate) fn characters(n: usize) -> String {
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
    /// A whole number, for `Integer`: compared exactly, at any magnitude.
    Integer(i64),
    /// A number, for `Float`.
    Number(f64),
    /// A calendar date, for `Date`.
    Date(NaiveDate),
}

/// A field's usable constraints, read from its definition; the allowed
/// values are borrowed from it.
#[derive(Debug, Default)]
struct Constraints<'a> {
    min_length: Option<usize>,
    max_length: Option<usize>,
    min: Option<Bound>,
    max: Option<Bound>,
    pattern: Option<Arc<Regex>>,
    allowed_values: Option<&'a [Value]>,
}

impl Constraints<'_> {
    /// Whether any constraint reads a value's text.
    fn reads_text(&self) -> bool {
        self.min_length.is_some()
            || self.max_length.is_some()
            || self.pattern.is_some()
            || self.allowed_values.is_some()
    }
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
            .filter(|text| text.len() == 10)
            .and_then(|text| NaiveDate::parse_from_str(text, "%Y-%m-%d").ok())
            .map(Bound::Date)
            .ok_or_else(|| "must be a date, YYYY-MM-DD".to_string()),
        FieldType::Integer => value
            .as_i64()
            .map(Bound::Integer)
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
/// as written, with the refusal of one that does not compile, so a stored
/// unusable pattern is not compiled again on every write; cleared whole when
/// it reaches [`PATTERN_CACHE_LIMIT`].
type CompiledPattern = Result<Arc<Regex>, String>;
static PATTERNS: LazyLock<Mutex<HashMap<String, CompiledPattern>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// How many compiled patterns [`PATTERNS`] holds at most.
const PATTERN_CACHE_LIMIT: usize = 256;

/// `pattern` compiled, anchored to the whole value, from the cache when it
/// was compiled before.
pub(crate) fn compiled(pattern: &str) -> Result<Arc<Regex>, String> {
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
        return hit.clone();
    }
    // Compiled outside the lock: two writers missing at once may both
    // compile, and the first one stored is kept.
    let compiled = regex::RegexBuilder::new(&format!("^(?:{pattern})$"))
        .size_limit(1 << 20)
        .build()
        .map(Arc::new)
        .map_err(|e| format!("does not compile: {e}"));
    let mut cache = PATTERNS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if cache.len() >= PATTERN_CACHE_LIMIT && !cache.contains_key(pattern) {
        cache.clear();
    }
    cache.entry(pattern.to_string()).or_insert(compiled).clone()
}

/// Read `field`'s constraints: the usable ones, and a description of each
/// unusable one.
fn read(field: &FieldDefinition) -> (Constraints<'_>, Vec<String>) {
    let (constraints, problems) = read_keyed(field);
    (constraints, problems.into_iter().map(|p| p.text).collect())
}

/// One unusable constraint of a definition: the key it is about (`None` for
/// the constraints as a whole) and what is wrong, in words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefinitionProblem {
    /// The constraint the problem is with (`"min"` for a minimum above its
    /// maximum), `None` when `settings.constraints` is not an object.
    pub key: Option<String>,
    /// The problem as [`definition_problem`] words it.
    pub text: String,
}

/// [`read`], each problem with the key it is about.
fn read_keyed(field: &FieldDefinition) -> (Constraints<'_>, Vec<DefinitionProblem>) {
    let mut constraints = Constraints::default();
    let mut problems: Vec<DefinitionProblem> = Vec::new();
    let keyed = |key: &str, text: String| DefinitionProblem {
        key: Some(key.to_string()),
        text,
    };
    if let FieldType::Text {
        max_length: Some(max),
    } = &field.field_type
    {
        constraints.max_length = Some(*max);
    }
    let Some(declared) = field.settings.get("constraints") else {
        return (constraints, problems);
    };
    let Some(declared) = declared.as_object() else {
        problems.push(DefinitionProblem {
            key: None,
            text: "constraints must be an object".to_string(),
        });
        return (constraints, problems);
    };
    let t = &field.field_type;
    for (key, value) in declared {
        let applies = match key.as_str() {
            "min_length" | "max_length" => takes_length(t),
            "min" | "max" => takes_bounds(t),
            "pattern" => takes_pattern(t),
            "allowed_values" => takes_allowed_values(t),
            // Judged by its own rule, which covers the field types it takes.
            "unique" => {
                if let Some(problem) = crate::content::unique::setting_problem(t, value) {
                    problems.push(keyed(key, problem));
                }
                continue;
            }
            _ => {
                problems.push(keyed(key, format!("'{key}' is not a constraint")));
                continue;
            }
        };
        if value.is_null() {
            continue;
        }
        if !applies {
            problems.push(keyed(
                key,
                format!("'{key}' does not apply to this field type"),
            ));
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
                Some(list)
                    if matches!(t, FieldType::Integer)
                        && list.iter().all(|v| integer_of(v).is_some()) =>
                {
                    constraints.allowed_values = Some(list.as_slice());
                    Ok(())
                }
                Some(_) if matches!(t, FieldType::Integer) => {
                    Err("must be a list of whole numbers".to_string())
                }
                Some(list) if list.iter().all(|v| v.is_string() || v.is_i64()) => {
                    constraints.allowed_values = Some(list.as_slice());
                    Ok(())
                }
                _ => Err("must be a list of values".to_string()),
            },
        };
        if let Err(problem) = read {
            problems.push(keyed(key, format!("'{key}' {problem}")));
        }
    }
    if let (Some(min), Some(max)) = (constraints.min_length, constraints.max_length)
        && min > max
    {
        problems.push(keyed(
            MIN_LENGTH,
            "'min_length' is above 'max_length'".to_string(),
        ));
        constraints.min_length = None;
        constraints.max_length = None;
    }
    let inverted = match (&constraints.min, &constraints.max) {
        (Some(Bound::Integer(a)), Some(Bound::Integer(b))) => a > b,
        (Some(Bound::Number(a)), Some(Bound::Number(b))) => a > b,
        (Some(Bound::Date(a)), Some(Bound::Date(b))) => a > b,
        _ => false,
    };
    if inverted {
        problems.push(keyed(MIN, "'min' is above 'max'".to_string()));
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

/// [`definition_problem`], one entry per problem with the constraint it is
/// about, for a form that shows each beside its own control. Empty when the
/// constraints can be used.
pub fn definition_problems(field: &FieldDefinition) -> Vec<DefinitionProblem> {
    if field.settings.get("constraints").is_none_or(Value::is_null) {
        return Vec::new();
    }
    read_keyed(field).1
}

/// Whether a field of type `t` can hold the constraint `key`
/// (`min_length`, `max_length`, `min`, `max`, `pattern`, `allowed_values`):
/// the table at the top of this module. A form offers a control only for
/// the constraints this answers yes for.
pub fn applies(key: &str, t: &FieldType) -> bool {
    match key {
        MIN_LENGTH | MAX_LENGTH => takes_length(t),
        MIN | MAX => takes_bounds(t),
        PATTERN => takes_pattern(t),
        ALLOWED_VALUES => takes_allowed_values(t),
        _ => false,
    }
}

/// Whether `value` holds nothing: null, blank text, an empty list, a
/// `Link` without a URI or an item, a `{"value": …}` wrapper (a `TextLong`, a
/// `Telephone`) around nothing. A Link is judged by its `uri` or `target_item`
/// alone, whatever other members it carries.
pub fn is_empty(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => true,
        Some(Value::String(s)) => s.trim().is_empty(),
        Some(Value::Array(values)) => values.iter().all(|v| is_empty(Some(v))),
        Some(Value::Object(obj)) => {
            if obj.get("target_item").is_some_and(|id| !id.is_null()) {
                false
            } else if let Some(uri) = obj.get("uri") {
                is_empty(Some(uri))
            } else if let Some(inner) = obj.get("value") {
                is_empty(Some(inner))
            } else {
                obj.is_empty()
            }
        }
        Some(_) => false,
    }
}

/// The text a length, pattern or allowed value judges in one value of
/// `field_type`: the text without markup of a `TextLong`, the URI of a
/// `Link` (the item's own path, `/item/<id>`, of one that names an item), the
/// entered number of a `Telephone`, a number as it is written
/// (the text a `Text` field shows for one); `None` when the value holds no
/// text. Borrowed unless markup had to be removed or a number written out.
fn text_of<'v>(field_type: &FieldType, value: &'v Value) -> Option<Cow<'v, str>> {
    if matches!(field_type, FieldType::Link)
        && let Some(id) = crate::content::field_value::link_target(value)
    {
        return Some(Cow::Owned(format!("/item/{id}")));
    }
    let inner = match field_type {
        FieldType::Link => value.get("uri").unwrap_or(value),
        _ => value.get("value").unwrap_or(value),
    };
    match inner {
        Value::String(text) => Some(match field_type {
            FieldType::TextLong => Cow::Owned(crate::content::page_meta::text_of(text)),
            _ => Cow::Borrowed(text.as_str()),
        }),
        Value::Number(n) => Some(Cow::Owned(n.to_string())),
        _ => None,
    }
}

/// The whole number one value (or one allowed value) of an `Integer` field
/// holds: a number without a fraction, or one written as text.
pub(crate) fn integer_of(value: &Value) -> Option<i64> {
    let inner = value.get("value").unwrap_or(value);
    match inner {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// The number one value of a number field holds: a number, or a number
/// written as text.
pub(crate) fn number_of(value: &Value) -> Option<f64> {
    let inner = value.get("value").unwrap_or(value);
    match inner {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// The date one value of a `Date` field holds: an ISO date or date time, or
/// unix seconds.
pub(crate) fn date_of(value: &Value) -> Option<NaiveDate> {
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
        // Exact for a whole number; a value with a fraction is compared as a
        // number (its shape is another check's to refuse).
        Bound::Integer(b) => match integer_of(value) {
            Some(n) => Some(n.cmp(b)),
            None => number_of(value)?.partial_cmp(&(*b as f64)),
        },
        Bound::Number(b) => number_of(value)?.partial_cmp(b),
        Bound::Date(b) => Some(date_of(value)?.cmp(b)),
    }
}

/// Whether `value` is one of `allowed`, for a `Text` (its `text`) or
/// `Integer` (the number) field.
fn is_allowed(
    field_type: &FieldType,
    value: &Value,
    text: Option<&str>,
    allowed: &[Value],
) -> Option<bool> {
    match field_type {
        FieldType::Integer => {
            let n = integer_of(value)?;
            Some(allowed.iter().any(|a| integer_of(a) == Some(n)))
        }
        _ => {
            let text = text?.trim();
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
    let mut seen: HashSet<(&'static str, String)> = HashSet::new();
    let mut refuse = |code: &'static str, message: String| {
        if seen.insert((code, message.clone())) {
            errors.push(FieldValueError::coded(name, code, message));
        }
    };
    let reads_text = constraints.reads_text();
    for v in form_values(value) {
        if is_empty(Some(v)) {
            continue;
        }
        // The text is read once per value, and only when a constraint reads it.
        let text = if reads_text { text_of(t, v) } else { None };
        if takes_length(t)
            && let Some(text) = &text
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
            && let Some(text) = &text
            && !pattern.is_match(text.trim())
        {
            refuse(PATTERN, pattern_message(label));
        }
        if let Some(allowed) = constraints.allowed_values
            && is_allowed(t, v, text.as_deref(), allowed) == Some(false)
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
            text(json!({ "distinct": true })),
            field(FieldType::TextLong, json!({ "unique": true })),
            field(
                FieldType::Email,
                json!({ "unique": { "case_insensitive": true } }),
            ),
            text(json!({ "unique": "yes" })),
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

    #[test]
    fn integer_bounds_and_allowed_values_are_exact_at_any_magnitude() {
        let top = 9_007_199_254_740_992_i64; // 2^53: the next integer has no f64 of its own
        let f = field(FieldType::Integer, json!({ "max": top }));
        assert!(codes(&f, json!(top)).is_empty());
        assert_eq!(codes(&f, json!(top + 1)), vec![MAX]);
        let one = field(FieldType::Integer, json!({ "allowed_values": [top] }));
        assert_eq!(codes(&one, json!(top + 1)), vec![ALLOWED_VALUES]);
        let inverted = field(FieldType::Integer, json!({ "min": top + 1, "max": top }));
        assert!(definition_problem(&inverted).is_some());
    }

    #[test]
    fn a_number_in_a_text_field_is_judged_as_its_text() {
        let f = text(json!({ "pattern": "[a-z]+", "max_length": 3 }));
        assert_eq!(codes(&f, json!(42)), vec![PATTERN]);
        assert_eq!(codes(&f, json!(12345)), vec![MAX_LENGTH, PATTERN]);
        let size = text(json!({ "allowed_values": ["7"] }));
        assert!(codes(&size, json!(7)).is_empty());
    }

    #[test]
    fn a_link_is_judged_by_its_uri_whatever_else_it_carries() {
        let link = field(FieldType::Link, json!({ "max_length": 10 }));
        assert_eq!(
            codes(
                &link,
                json!({ "uri": "https://example.org/long", "value": "" })
            ),
            vec![MAX_LENGTH]
        );
        let mut required = field(FieldType::Link, json!({}));
        required.required = true;
        assert_eq!(
            codes(&required, json!({ "uri": "", "value": "x" })),
            vec![REQUIRED]
        );
    }

    #[test]
    fn a_date_bound_is_a_whole_date() {
        for bound in ["2026-01-01garbage", "2026-01-01T00:00:00Z", "2026-1-1"] {
            let f = field(FieldType::Date, json!({ "min": bound }));
            assert!(definition_problem(&f).is_some(), "{bound}");
        }
        assert!(
            definition_problem(&field(FieldType::Date, json!({ "min": "2026-01-01" }))).is_none()
        );
    }

    #[test]
    fn an_unknown_key_is_refused_even_when_null_and_integer_lists_hold_integers() {
        assert!(definition_problem(&text(json!({ "distinct": null }))).is_some());
        assert!(definition_problem(&text(json!({ "unique": true }))).is_none());
        assert!(
            definition_problem(&text(json!({ "unique": { "case_insensitive": true } }))).is_none()
        );
        assert!(definition_problem(&text(json!({ "max_length": null }))).is_none());
        let words = field(
            FieldType::Integer,
            json!({ "allowed_values": ["one", "two"] }),
        );
        assert!(definition_problem(&words).is_some());
        let numbers = field(FieldType::Integer, json!({ "allowed_values": [1, "2"] }));
        assert!(definition_problem(&numbers).is_none());
        assert!(codes(&numbers, json!(2)).is_empty());
    }

    #[test]
    fn a_pattern_that_does_not_compile_is_remembered() {
        let pattern = format!("(unclosed-{}", uuid::Uuid::now_v7().simple());
        let first = compiled(&pattern).unwrap_err();
        assert_eq!(compiled(&pattern).unwrap_err(), first);
    }
}
