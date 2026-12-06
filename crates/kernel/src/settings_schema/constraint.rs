//! Cross setting rules, declared as data in a closed vocabulary
//! (`docs/design/display.md`, "1. Settings schema, one mechanism", Rules):
//! no schema carries Rust code of its own.
//!
//! ```toml
//! [[constraints]]
//! rule = "forces"          # autoplay on: the pause control is shown
//! when = "autoplay"
//! then = "pause_control"
//!
//! [[constraints]]
//! rule = "requires"        # also written "implies"
//! when = "autoplay"
//! then = "muted"
//!
//! [[constraints]]
//! rule = "excludes"
//! when = "show_title"
//! then = "title_as_link"
//! value = true
//!
//! [[constraints]]
//! rule = "min_le_max"
//! min = "min_columns"
//! max = "max_columns"
//!
//! [[constraints]]
//! rule = "requires_one_of"
//! settings = ["show_title", "show_image"]
//! ```
//!
//! `is` and `value` default to `true`, so the common boolean rules need
//! neither.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::validate::is_empty;

fn yes() -> Value {
    Value::Bool(true)
}

/// Whether `a` is `b`, numbers compared by value: JSON `1.0` and `1` are
/// the same number setting, though `serde_json` tells them apart.
pub fn same(a: Option<&Value>, b: &Value) -> bool {
    match (a, b) {
        (Some(x), y) if x.is_number() && y.is_number() => {
            compare(x, y) == Some(std::cmp::Ordering::Equal)
        }
        (Some(x), y) => x == y,
        (None, _) => false,
    }
}

/// Two JSON numbers in order: exactly when both are whole numbers (so two
/// integers past 2^53 that a float cannot tell apart still compare
/// correctly), as floats otherwise. `None` for anything else.
pub fn compare(a: &Value, b: &Value) -> Option<std::cmp::Ordering> {
    let whole = |v: &Value| -> Option<i128> {
        v.as_i64()
            .map(i128::from)
            .or_else(|| v.as_u64().map(i128::from))
    };
    match (whole(a), whole(b)) {
        (Some(x), Some(y)) => Some(x.cmp(&y)),
        _ => a.as_f64()?.partial_cmp(&b.as_f64()?),
    }
}

/// One declared rule between settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "rule", rename_all = "snake_case", deny_unknown_fields)]
pub enum Constraint {
    /// When `when` is `is`, `then` must be `value`.
    #[serde(alias = "implies")]
    Requires {
        /// The setting whose value triggers the rule.
        when: String,
        /// The value that triggers it.
        #[serde(default = "yes")]
        is: Value,
        /// The setting the rule constrains.
        then: String,
        /// The value `then` must hold.
        #[serde(default = "yes")]
        value: Value,
    },
    /// When `when` is `is`, `then` is set to `value`: a save stores the
    /// forced value whatever was submitted, a read gives it, and the form
    /// shows `then`'s control disabled while the stored `when` triggers it.
    /// Carousel autoplay forces a visible pause control (WCAG 2.2.2).
    Forces {
        /// The setting whose value triggers the rule.
        when: String,
        /// The value that triggers it.
        #[serde(default = "yes")]
        is: Value,
        /// The setting the rule sets.
        then: String,
        /// The value `then` is set to.
        #[serde(default = "yes")]
        value: Value,
    },
    /// When `when` is `is`, `then` must not be `value`.
    Excludes {
        /// The setting whose value triggers the rule.
        when: String,
        /// The value that triggers it.
        #[serde(default = "yes")]
        is: Value,
        /// The setting the rule constrains.
        then: String,
        /// The value `then` may not hold.
        #[serde(default = "yes")]
        value: Value,
    },
    /// When both are set, `min` is at most `max`. Both are number, integer
    /// or duration settings.
    MinLeMax {
        /// The lower setting.
        min: String,
        /// The upper setting.
        max: String,
    },
    /// At least one of `settings` holds a value other than empty or `false`.
    RequiresOneOf {
        /// The settings, at least two.
        settings: Vec<String>,
    },
}

impl Constraint {
    /// Every setting the rule names, in declaration order.
    pub fn settings(&self) -> Vec<&str> {
        match self {
            Self::Requires { when, then, .. }
            | Self::Forces { when, then, .. }
            | Self::Excludes { when, then, .. } => vec![when, then],
            Self::MinLeMax { min, max } => vec![min, max],
            Self::RequiresOneOf { settings } => settings.iter().map(String::as_str).collect(),
        }
    }

    /// The setting a broken rule is reported against: the one the author
    /// should change.
    pub fn reported_on(&self) -> &str {
        match self {
            Self::Requires { then, .. }
            | Self::Forces { then, .. }
            | Self::Excludes { then, .. } => then,
            Self::MinLeMax { max, .. } => max,
            Self::RequiresOneOf { settings } => settings.first().map_or("", String::as_str),
        }
    }

    /// Whether `values` (the effective settings, defaults filled in) keep
    /// the rule; `Err` says how they break it.
    pub fn check(&self, values: &serde_json::Map<String, Value>) -> Result<(), String> {
        let get = |name: &str| values.get(name).filter(|v| !is_empty(v));
        match self {
            Self::Requires {
                when,
                is,
                then,
                value,
            }
            | Self::Forces {
                when,
                is,
                then,
                value,
            } => {
                if same(get(when), is) && !same(get(then), value) {
                    return Err(format!("must be {value} when {when} is {is}"));
                }
            }
            Self::Excludes {
                when,
                is,
                then,
                value,
            } => {
                if same(get(when), is) && same(get(then), value) {
                    return Err(format!("cannot be {value} when {when} is {is}"));
                }
            }
            Self::MinLeMax { min, max } => {
                if let (Some(lo), Some(hi)) = (get(min), get(max))
                    && compare(lo, hi) == Some(std::cmp::Ordering::Greater)
                {
                    return Err(format!("must be at least {min} ({lo})"));
                }
            }
            Self::RequiresOneOf { settings } => {
                if !settings
                    .iter()
                    .any(|s| get(s).is_some_and(|v| *v != Value::Bool(false)))
                {
                    return Err(format!("one of {} must be set", settings.join(", ")));
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn map(v: Value) -> serde_json::Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn implies_is_requires_with_true_by_default() {
        let c: Constraint =
            toml::from_str("rule = \"implies\"\nwhen = \"autoplay\"\nthen = \"pause_control\"\n")
                .unwrap();
        assert!(matches!(c, Constraint::Requires { .. }));
        assert!(
            c.check(&map(json!({ "autoplay": true, "pause_control": false })))
                .is_err()
        );
        assert!(
            c.check(&map(json!({ "autoplay": true, "pause_control": true })))
                .is_ok()
        );
        assert!(c.check(&map(json!({ "autoplay": false }))).is_ok());
    }

    #[test]
    fn excludes_min_le_max_and_requires_one_of() {
        let excludes = Constraint::Excludes {
            when: "a".into(),
            is: json!(true),
            then: "b".into(),
            value: json!("x"),
        };
        assert!(
            excludes
                .check(&map(json!({ "a": true, "b": "x" })))
                .is_err()
        );
        assert!(excludes.check(&map(json!({ "a": true, "b": "y" }))).is_ok());

        let range = Constraint::MinLeMax {
            min: "lo".into(),
            max: "hi".into(),
        };
        assert!(range.check(&map(json!({ "lo": 3, "hi": 2 }))).is_err());
        assert!(range.check(&map(json!({ "lo": 2, "hi": 2 }))).is_ok());
        assert!(range.check(&map(json!({ "lo": 3 }))).is_ok());

        let one = Constraint::RequiresOneOf {
            settings: vec!["a".into(), "b".into()],
        };
        assert!(one.check(&map(json!({ "a": false, "b": "" }))).is_err());
        assert!(one.check(&map(json!({ "a": false, "b": "x" }))).is_ok());
    }

    #[test]
    fn an_unknown_rule_or_key_is_refused() {
        assert!(toml::from_str::<Constraint>("rule = \"when_dark\"\n").is_err());
        assert!(
            toml::from_str::<Constraint>(
                "rule = \"requires\"\nwhen = \"a\"\nthen = \"b\"\ncode = \"x\"\n"
            )
            .is_err()
        );
    }
}
