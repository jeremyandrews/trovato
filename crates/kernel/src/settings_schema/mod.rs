//! One settings schema for every configurable display: page builder
//! components today, spreads, looks and lenses next
//! (`docs/design/display.md`, "1. Settings schema, one mechanism").
//!
//! A schema is an ordered list of named settings, each with a kind
//! ([`FieldKind`]), a label, help text, a default and whether it is
//! required, plus cross setting [`Constraint`]s declared as data. The module
//! holds the one implementation of each thing a schema needs:
//!
//! - **reading a definition** from TOML ([`RawField`], [`SettingsSchema::parse`]),
//!   unknown keys and keys of another kind refused; page builder component
//!   files go through the same reader ([`Surface::PageBuilder`]);
//! - **checking a value** ([`validate::check_value`]), the same checks for
//!   page builder props and display settings;
//! - **strict on write** ([`SettingsSchema::validate`]): unknown keys
//!   refused, every value in its domain, every required value present, every
//!   constraint kept;
//! - **lenient on read** ([`SettingsSchema::read`]): unknown keys dropped and
//!   a value out of its domain read as its default, each logged once, never
//!   an error page;
//! - **every default validates**: [`SettingsSchema::new`] refuses a schema
//!   whose defaults fail their own kinds or constraints, naming the setting;
//! - **responsive values** resolved per the theme's breakpoints
//!   ([`resolve_responsive`]);
//! - **relative heading levels** for displays ([`resolve_heading_level`]);
//! - **the admin form** generated on the server with the Form API
//!   ([`form`]).
//!
//! No plugin adds a setting kind before 1.0.

pub mod constraint;
pub mod form;
pub mod kind;
pub mod validate;

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::{Map, Value};

pub use constraint::Constraint;
pub use kind::{
    DEFAULT_ALT_MAX_LENGTH, DEFAULT_GATHER_LIMIT, DEFAULT_LABEL_MAX_LENGTH, FieldDefinition,
    FieldKind, MAX_DURATION_MS, MAX_GATHER_LIMIT, RawField, ReferenceTarget, SelectOption, Surface,
    is_machine_name, is_prop_name,
};
pub use validate::{ItemField, ValidationContext, is_empty, is_gather_id, is_safe_url};

use crate::theme::tokens::{Breakpoint, ThemeTokens};

/// One refused setting value.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct SettingError {
    /// Where the value is: the setting's name, with a breakpoint, list
    /// position or sub key where the error is in one (`gap.md`,
    /// `cards[1].link`, `image.alt`). Empty for the settings object itself.
    pub path: String,
    /// What is wrong, in a sentence.
    pub message: String,
}

impl SettingError {
    fn new(path: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            message: message.into(),
        }
    }

    /// The top level setting the error belongs to: the path up to its first
    /// `.` or `[`.
    pub fn setting(&self) -> &str {
        let end = self.path.find(['.', '[']).unwrap_or(self.path.len());
        &self.path[..end]
    }
}

impl std::fmt::Display for SettingError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.path.is_empty() {
            write!(f, "{}", self.message)
        } else {
            write!(f, "{}: {}", self.path, self.message)
        }
    }
}

/// Why a schema was refused when it was loaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemaError {
    /// The setting (or the first setting of the constraint) at fault; empty
    /// when the file as a whole is.
    pub setting: String,
    /// What is wrong.
    pub message: String,
}

impl std::fmt::Display for SchemaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.setting.is_empty() {
            write!(f, "{}", self.message)
        } else {
            write!(f, "setting '{}': {}", self.setting, self.message)
        }
    }
}

impl std::error::Error for SchemaError {}

/// The settings part of a display definition file as written: `[[settings]]`
/// and `[[constraints]]`. A later file format embeds these two keys and
/// hands them to [`SettingsSchema::from_raw`].
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawSettingsSchema {
    /// The settings, in form order.
    #[serde(default)]
    pub settings: Vec<RawField>,
    /// The rules between them.
    #[serde(default)]
    pub constraints: Vec<Constraint>,
}

/// A checked settings schema: ordered named settings and the rules between
/// them. Built only through [`SettingsSchema::new`], so every schema in hand
/// has defaults that validate.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize)]
pub struct SettingsSchema {
    settings: Vec<FieldDefinition>,
    constraints: Vec<Constraint>,
}

impl SettingsSchema {
    /// A schema of `settings` and `constraints`, refused when a constraint
    /// names a setting that is not there or a value outside that setting's
    /// kind, when a default is outside its kind (or missing for a required
    /// setting), or when the defaults together break a constraint. Defaults
    /// are checked against the stock theme's tokens with no registries: the
    /// names every theme has.
    pub fn new(
        settings: Vec<FieldDefinition>,
        constraints: Vec<Constraint>,
    ) -> Result<Self, SchemaError> {
        let schema = Self {
            settings,
            constraints,
        };
        schema.check_structure()?;
        schema.check()?;
        Ok(schema)
    }

    /// Check and build `raw`, a display definition's settings.
    pub fn from_raw(raw: RawSettingsSchema) -> Result<Self, SchemaError> {
        Self::from_raw_with_classes(raw, &[])
    }

    /// [`Self::from_raw`] for a definition that declares `classes`: a
    /// `select` option's `class` must be one of them, as a page builder
    /// component's must.
    pub fn from_raw_with_classes(
        raw: RawSettingsSchema,
        classes: &[String],
    ) -> Result<Self, SchemaError> {
        let settings =
            kind::check_fields(raw.settings, classes, 0, Surface::Display).map_err(|e| {
                SchemaError {
                    setting: String::new(),
                    message: format!("{e:#}"),
                }
            })?;
        Self::new(settings, raw.constraints)
    }

    /// Parse a TOML document of `[[settings]]` and `[[constraints]]`.
    pub fn parse(text: &str) -> Result<Self, SchemaError> {
        let raw: RawSettingsSchema = toml::from_str(text).map_err(|e| SchemaError {
            setting: String::new(),
            message: format!("not a valid settings schema: {e}"),
        })?;
        Self::from_raw(raw)
    }

    /// The settings, in order.
    pub fn settings(&self) -> &[FieldDefinition] {
        &self.settings
    }

    /// The declared rules.
    pub fn constraints(&self) -> &[Constraint] {
        &self.constraints
    }

    /// The setting named `name`.
    pub fn setting(&self, name: &str) -> Option<&FieldDefinition> {
        self.settings.iter().find(|s| s.name == name)
    }

    /// What the TOML reader checks of each setting, checked again for a
    /// schema built from definitions in code: names that are names and
    /// unique, and kind limits that make sense.
    fn check_structure(&self) -> Result<(), SchemaError> {
        fn walk(fields: &[FieldDefinition], depth: usize) -> Result<(), SchemaError> {
            let fail = |setting: &str, message: &str| SchemaError {
                setting: setting.to_string(),
                message: message.to_string(),
            };
            let mut seen = std::collections::HashSet::new();
            for field in fields {
                let name = field.name.as_str();
                if !is_prop_name(name) {
                    return Err(fail(name, "is not a setting name"));
                }
                if !seen.insert(name) {
                    return Err(fail(name, "is declared twice"));
                }
                check_kind_limits(&field.kind, depth).map_err(|m| fail(name, m))?;
                if let FieldKind::List { fields, .. } = &field.kind {
                    walk(fields, depth + 1)?;
                }
            }
            Ok(())
        }
        fn check_kind_limits(kind: &FieldKind, depth: usize) -> Result<(), &'static str> {
            match kind {
                FieldKind::Text {
                    min_length: Some(lo),
                    max_length: Some(hi),
                    ..
                } if lo > hi => Err("min_length is more than max_length"),
                FieldKind::Number {
                    min: Some(lo),
                    max: Some(hi),
                    ..
                } if lo > hi => Err("min is more than max"),
                FieldKind::Integer { step, .. } if *step < 1 => Err("step must be at least 1"),
                FieldKind::Integer {
                    min: Some(lo),
                    max: Some(hi),
                    ..
                } if lo > hi => Err("min is more than max"),
                FieldKind::Duration { min, max } if min > max || *max > MAX_DURATION_MS => {
                    Err("duration limits are out of order or over a day")
                }
                FieldKind::List { .. } if depth > 0 => Err("a list entry cannot hold another list"),
                FieldKind::List {
                    min_items: Some(lo),
                    max_items: Some(hi),
                    ..
                } if lo > hi => Err("min_items is more than max_items"),
                FieldKind::Select { options } if options.is_empty() => Err("declares no options"),
                FieldKind::Responsive { of } => match **of {
                    FieldKind::Responsive { .. }
                    | FieldKind::List { .. }
                    | FieldKind::Image { .. }
                    | FieldKind::Link { .. } => Err("a responsive value holds single values"),
                    ref inner => check_kind_limits(inner, depth),
                },
                _ => Ok(()),
            }
        }
        walk(&self.settings, 0)
    }

    fn check(&self) -> Result<(), SchemaError> {
        let fail = |setting: &str, message: String| SchemaError {
            setting: setting.to_string(),
            message,
        };
        let ctx = ValidationContext::default();
        for constraint in &self.constraints {
            let names = constraint.settings();
            for name in &names {
                if self.setting(name).is_none() {
                    return Err(fail(
                        name,
                        "a constraint names it, and there is no such setting".into(),
                    ));
                }
            }
            match constraint {
                Constraint::Requires {
                    when,
                    is,
                    then,
                    value,
                }
                | Constraint::Forces {
                    when,
                    is,
                    then,
                    value,
                }
                | Constraint::Excludes {
                    when,
                    is,
                    then,
                    value,
                } => {
                    for (name, v) in [(when, is), (then, value)] {
                        let kind = self.setting(name).map(|s| &s.kind);
                        if !kind.is_some_and(|k| validate::is_valid(k, v, &ctx)) {
                            return Err(fail(
                                name,
                                format!(
                                    "a constraint compares it with {v}, not a value it can hold"
                                ),
                            ));
                        }
                    }
                    if when == then {
                        return Err(fail(when, "a constraint relates it to itself".into()));
                    }
                }
                Constraint::MinLeMax { min, max } => {
                    for name in [min, max] {
                        if !self.setting(name).is_some_and(|s| s.kind.is_numeric()) {
                            return Err(fail(
                                name,
                                "min_le_max names it, and it is not a number, integer or duration"
                                    .into(),
                            ));
                        }
                    }
                }
                Constraint::RequiresOneOf { settings } => {
                    if settings.len() < 2 {
                        return Err(fail(
                            settings.first().map_or("", String::as_str),
                            "requires_one_of needs at least two settings".into(),
                        ));
                    }
                }
            }
        }
        // A list's `default_item` and its fields' own defaults are what a
        // new entry starts with, so they must make a valid entry.
        for setting in &self.settings {
            if let FieldKind::List {
                fields,
                default_item,
                ..
            } = &setting.kind
            {
                let mut issues = validate::Issues::new();
                for field in fields {
                    if let Some(d) = field.default.as_ref().filter(|d| !is_empty(d)) {
                        let path = format!("{}.{}", setting.name, field.name);
                        validate::check_value(field, d, &path, &ctx, &mut issues);
                        validate::check_shape(&field.kind, d, &path, &mut issues);
                    }
                }
                if let Some(item) = default_item {
                    let entry = Value::Array(vec![item.clone()]);
                    let mut as_list = setting.clone();
                    as_list.required = false;
                    validate::check_value(&as_list, &entry, &setting.name, &ctx, &mut issues);
                    validate::check_shape(&setting.kind, &entry, &setting.name, &mut issues);
                }
                if let Some((path, message)) = issues.into_iter().next() {
                    return Err(fail(
                        &setting.name,
                        format!("its entry default does not validate: {path}: {message}"),
                    ));
                }
            }
        }
        let defaults = Value::Object(
            self.settings
                .iter()
                .filter_map(|s| s.default.clone().map(|d| (s.name.clone(), d)))
                .collect(),
        );
        // The defaults keep every rule as they stand: a `forces` rule they
        // trigger must already hold, not be made to by the save.
        if let Value::Object(given) = &defaults
            && let Some(constraint) = self.constraints.iter().find(|c| c.check(given).is_err())
        {
            let setting = constraint.reported_on().to_string();
            return Err(fail(
                &setting,
                format!(
                    "its default does not validate: {}",
                    constraint.check(given).err().unwrap_or_default()
                ),
            ));
        }
        if let Err(errors) = self.validate(&defaults, &ctx) {
            let first = &errors[0];
            let setting = first.setting().to_string();
            return Err(fail(
                &setting,
                format!("its default does not validate: {first}"),
            ));
        }
        Ok(())
    }

    /// Every setting's default, where it has one.
    pub fn defaults(&self) -> Map<String, Value> {
        self.settings
            .iter()
            .filter_map(|s| {
                s.default
                    .clone()
                    .filter(|d| !is_empty(d))
                    .map(|d| (s.name.clone(), d))
            })
            .collect()
    }

    /// Set every `forces` rule's setting where its trigger holds, so a
    /// forced value is stored and read as forced whatever was submitted
    /// (the form shows that control disabled, [`form::build_form`]). A
    /// forced setting may trigger another rule, so this repeats until
    /// nothing changes, at most once per rule.
    /// A forced value outside `ctx`'s domain (a lens this site lacks) is not
    /// applied: the rule then stands broken, so a save is refused on the
    /// forced setting and a read resets the rule's settings.
    fn apply_forces(&self, values: &mut Map<String, Value>, ctx: &ValidationContext<'_>) {
        for _ in 0..=self.constraints.len() {
            let mut changed = false;
            for constraint in &self.constraints {
                if let Constraint::Forces {
                    when,
                    is,
                    then,
                    value,
                } = constraint
                    && constraint::same(values.get(when), is)
                    && !constraint::same(values.get(then), value)
                    && self
                        .setting(then)
                        .is_some_and(|s| validate::is_valid(&s.kind, value, ctx))
                {
                    values.insert(then.clone(), value.clone());
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
    }

    /// Strict on write: check `values` (an object; `null` is an empty one)
    /// for a save, and return the settings to store, each absent optional
    /// setting's default filled in. A required setting must be given.
    ///
    /// Refused, all at once: a key that is not a setting, a value outside
    /// its kind's domain, a required setting with no value, and a broken
    /// constraint (reported against the setting it constrains). A `forces`
    /// rule whose trigger holds sets its setting first, so it is never
    /// broken.
    pub fn validate(
        &self,
        values: &Value,
        ctx: &ValidationContext<'_>,
    ) -> Result<Map<String, Value>, Vec<SettingError>> {
        let empty = Map::new();
        let obj = match values {
            Value::Null => &empty,
            Value::Object(obj) => obj,
            _ => {
                return Err(vec![SettingError::new(
                    "",
                    "settings must be an object of setting values",
                )]);
            }
        };
        let mut errors = Vec::new();
        for key in obj.keys() {
            if self.setting(key).is_none() {
                errors.push(SettingError::new(key.clone(), "is not a setting"));
            }
        }
        let mut issues = validate::Issues::new();
        let mut effective = Map::new();
        for setting in &self.settings {
            let given = obj.get(&setting.name).filter(|v| !is_empty(v));
            // A required setting must be given; an optional one left out
            // takes its default.
            let value = if setting.required {
                given
            } else {
                given.or(setting.default.as_ref().filter(|d| !is_empty(d)))
            };
            validate::check_value(
                setting,
                value.unwrap_or(&Value::Null),
                &setting.name,
                ctx,
                &mut issues,
            );
            if let Some(value) = value {
                validate::check_shape(&setting.kind, value, &setting.name, &mut issues);
                effective.insert(setting.name.clone(), value.clone());
            }
        }
        errors.extend(
            issues
                .into_iter()
                .map(|(path, message)| SettingError::new(path, message)),
        );
        if errors.is_empty() {
            self.apply_forces(&mut effective, ctx);
            for constraint in &self.constraints {
                if let Err(message) = constraint.check(&effective) {
                    errors.push(SettingError::new(constraint.reported_on(), message));
                }
            }
        }
        if errors.is_empty() {
            Ok(effective)
        } else {
            Err(errors)
        }
    }

    /// Lenient on read: the settings a stored object gives, never an error.
    ///
    /// A key that is not a setting is dropped; a value outside its kind's
    /// domain (a theme changed, a look removed) is read as the setting's
    /// default; each is logged once, naming `owner` (the display it
    /// configures). When a declared constraint is then broken, every setting
    /// it names is reset to its default, which keeps it (the defaults keep
    /// every constraint, [`Self::new`]). A default that is itself outside
    /// `ctx`'s domain (a lens the defaults name that this site lacks) is
    /// left out, so the result is one [`Self::validate`] accepts whenever
    /// the defaults are valid in `ctx`.
    pub fn read(
        &self,
        stored: &Value,
        ctx: &ValidationContext<'_>,
        owner: &str,
    ) -> Map<String, Value> {
        let empty = Map::new();
        let obj = match stored {
            Value::Object(obj) => obj,
            Value::Null => &empty,
            _ => {
                log_once(
                    owner,
                    "",
                    "stored settings are not an object; using defaults",
                );
                &empty
            }
        };
        for key in obj.keys() {
            if self.setting(key).is_none() {
                log_once(owner, key, "is not a setting; dropped");
            }
        }
        let default_in = |setting: &FieldDefinition| -> Option<Value> {
            setting
                .default
                .clone()
                .filter(|d| validate::is_valid(&setting.kind, d, ctx))
        };
        let mut out = Map::new();
        for setting in &self.settings {
            let stored = obj.get(&setting.name).filter(|v| !is_empty(v));
            let value = match stored {
                Some(v) if validate::is_valid(&setting.kind, v, ctx) => Some(v.clone()),
                Some(_) => {
                    log_once(
                        owner,
                        &setting.name,
                        "is out of its domain; read as its default",
                    );
                    default_in(setting)
                }
                None => default_in(setting),
            };
            if let Some(value) = value {
                out.insert(setting.name.clone(), value);
            }
        }
        self.apply_forces(&mut out, ctx);
        // Each pass resets at least one setting that was not at its
        // default (a rule whose settings are all at their defaults holds),
        // so this ends within one pass per setting.
        for _ in 0..=self.settings.len() {
            let broken: Vec<&Constraint> = self
                .constraints
                .iter()
                .filter(|c| c.check(&out).is_err())
                .collect();
            if broken.is_empty() {
                break;
            }
            for constraint in broken {
                log_once(
                    owner,
                    constraint.reported_on(),
                    "breaks a declared constraint; its settings are read as their defaults",
                );
                for name in constraint.settings() {
                    let Some(setting) = self.setting(name) else {
                        continue;
                    };
                    match default_in(setting) {
                        Some(d) => out.insert(name.to_string(), d),
                        None => out.remove(name),
                    };
                }
            }
        }
        out
    }
}

/// The most distinct lenient read warnings remembered, so each is logged
/// once; kept apart from the theme settings' own memory so neither crowds
/// out the other.
const LOGGED_CAP: usize = 4096;

/// The longest owner or setting name a remembered warning keeps; a stored
/// key is anything a stored object held, so it is cut before it is kept.
const LOGGED_NAME_CHARS: usize = 64;

static LOGGED: std::sync::LazyLock<parking_lot::Mutex<std::collections::HashSet<String>>> =
    std::sync::LazyLock::new(Default::default);

/// Log a lenient read's replacement once per owner, setting and message.
/// Past [`LOGGED_CAP`] distinct warnings no new one is logged.
pub(crate) fn log_once(owner: &str, setting: &str, message: &str) {
    let cut = |s: &str| s.chars().take(LOGGED_NAME_CHARS).collect::<String>();
    let (owner, setting) = (cut(owner), cut(setting));
    let key = format!("{owner}\u{0}{setting}\u{0}{message}");
    let first = {
        let mut seen = LOGGED.lock();
        seen.len() < LOGGED_CAP && seen.insert(key)
    };
    if first {
        tracing::warn!(display = %owner, setting = %setting, "{message}");
    }
}

/// A `responsive` value resolved for `tokens`: `(breakpoint, value)` for
/// `base` and each declared breakpoint the value sets, smallest first. A
/// breakpoint with no entry inherits the one before it. A value for a
/// breakpoint the theme does not declare is folded into the next smaller
/// declared one, unless that one has a value of its own.
pub fn resolve_responsive(value: &Value, tokens: &ThemeTokens) -> Vec<(Breakpoint, Value)> {
    let Some(obj) = value.as_object() else {
        return Vec::new();
    };
    let declared = tokens.declared();
    // breakpoint -> (value, set explicitly)
    let mut resolved: BTreeMap<Breakpoint, (Value, bool)> = BTreeMap::new();
    for key in Breakpoint::ALL {
        let Some(v) = obj.get(key.as_str()).filter(|v| !is_empty(v)) else {
            continue;
        };
        let target = declared
            .iter()
            .copied()
            .filter(|d| *d <= key)
            .max()
            .unwrap_or(Breakpoint::Base);
        let explicit = target == key;
        match resolved.get(&target) {
            Some((_, true)) if !explicit => {}
            _ => {
                resolved.insert(target, (v.clone(), explicit));
            }
        }
    }
    resolved.into_iter().map(|(b, (v, _))| (b, v)).collect()
}

/// The heading level a display's `heading_level` setting draws at, where
/// the place it is drawn has a heading at `context` (`1` on a page under its
/// `h1`, `3` in a tile under an `h3` title): the setting is an offset, `2`
/// meaning one level below, and the result is clamped at 6 so an outline is
/// never broken (WCAG 1.3.1). Page builder components keep their absolute
/// levels.
pub fn resolve_heading_level(setting: u64, context: u8) -> u8 {
    let offset = setting.clamp(2, 6) - 1;
    let level = u64::from(context.clamp(1, 6)) + offset;
    u8::try_from(level.min(6)).unwrap_or(6)
}

#[cfg(test)]
mod tests;
