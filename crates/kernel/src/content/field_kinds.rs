//! Field kinds a plugin declares (B314): the registry of declared kinds, the
//! declaration check, the structural value check and the default display.
//!
//! A plugin declares a kind as data (`tap_field_kinds`): a short ordered list
//! of named parts, each one of the kernel's existing inputs. Everything a
//! field needs on every path is built from that declaration here, without a
//! WASM call: the form (`content::form` and `content::submission` read the
//! parts), the stored shape, the check every write reaches
//! ([`check_value`], called from `content::field_values::check_field_values`
//! and from the form parse) and the display ([`default_html`]). The two
//! optional taps (`tap_field_validate`, `tap_field_render`) are dispatched by
//! `content::item_service` and `routes::item`, once per plugin per item.
//!
//! The registry ([`FieldKinds`]) is built once at boot from the plugins that
//! loaded, which is the set the operator enabled: enabling or disabling a
//! plugin takes effect when the server restarts, as every plugin change does.
//! A kind whose plugin is not in it cannot be checked, so a write that
//! changes such a field is refused ([`unavailable_message`]) and the stored
//! value is shown as escaped text ([`stored_html`]).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde_json::{Map, Value};
use trovato_sdk::types::{FieldKind, FieldKindPart, PartInput};

use crate::routes::helpers::html_escape;

/// The most parts a kind may declare.
pub const MAX_PARTS: usize = 16;

/// The most options a select part may declare.
pub const MAX_OPTIONS: usize = 256;

/// The most bytes one serialised value may take.
pub const MAX_VALUE_BYTES: usize = 16 * 1024;

/// The longest a text part may be when it declares no `max_length`.
pub const DEFAULT_MAX_LENGTH: usize = 4096;

/// The largest `max_length` a text part may declare.
pub const MAX_DECLARED_LENGTH: usize = 16 * 1024;

/// The longest label or option key a declaration may carry.
const MAX_LABEL_LENGTH: usize = 128;

/// The longest part or kind name.
const MAX_NAME_LENGTH: usize = 32;

/// The most bytes one fragment a plugin renders may take.
pub const MAX_FRAGMENT_BYTES: usize = 64 * 1024;

/// A declared kind and the plugin that declared it.
#[derive(Debug, Clone)]
pub struct RegisteredKind {
    /// The declaring plugin's machine name.
    pub plugin: String,
    /// The declaration.
    pub kind: FieldKind,
}

/// Every kind the loaded plugins declared, by full name (`<plugin>:<name>`).
///
/// Cheap to clone: the map is shared.
#[derive(Debug, Clone, Default)]
pub struct FieldKinds {
    by_name: Arc<BTreeMap<String, RegisteredKind>>,
}

impl FieldKinds {
    /// The registry for `declared` (plugin name, its kinds), and one message
    /// for every kind refused. A refused kind is left out; the plugin's
    /// other kinds and the plugin itself are unaffected.
    pub fn build(declared: Vec<(String, Vec<FieldKind>)>) -> (Self, Vec<String>) {
        let mut by_name = BTreeMap::new();
        let mut problems = Vec::new();
        for (plugin, kinds) in declared {
            for kind in kinds {
                if let Err(reason) = check_declaration(&plugin, &kind) {
                    problems.push(format!(
                        "plugin '{plugin}' field kind '{}' refused: {reason}",
                        kind.name
                    ));
                } else if by_name.contains_key(&kind.name) {
                    problems.push(format!(
                        "plugin '{plugin}' field kind '{}' refused: declared twice",
                        kind.name
                    ));
                } else {
                    by_name.insert(
                        kind.name.clone(),
                        RegisteredKind {
                            plugin: plugin.clone(),
                            kind,
                        },
                    );
                }
            }
        }
        (
            Self {
                by_name: Arc::new(by_name),
            },
            problems,
        )
    }

    /// The kind named `name`, when its plugin is loaded, declared it and runs
    /// in the current scope: on a site that does not run the plugin (hosted
    /// tenancy part 10) its kinds are unavailable, as an absent plugin's are.
    pub fn get(&self, name: &str) -> Option<&RegisteredKind> {
        self.by_name
            .get(name)
            .filter(|k| crate::plugin::site_plugins::active_here(&k.plugin))
    }

    /// Every kind of a plugin that runs in the current scope, in name order.
    pub fn iter(&self) -> impl Iterator<Item = &RegisteredKind> {
        self.by_name
            .values()
            .filter(|k| crate::plugin::site_plugins::active_here(&k.plugin))
    }

    /// Whether no plugin that runs in the current scope declared a kind.
    pub fn is_empty(&self) -> bool {
        self.iter().next().is_none()
    }

    /// The kinds of the plugins `keep` accepts.
    #[must_use]
    pub fn retain_plugins(&self, keep: impl Fn(&str) -> bool) -> Self {
        Self {
            by_name: Arc::new(
                self.by_name
                    .iter()
                    .filter(|(_, k)| keep(&k.plugin))
                    .map(|(n, k)| (n.clone(), k.clone()))
                    .collect(),
            ),
        }
    }
}

/// The plugin a kind name is prefixed with.
pub fn plugin_of(kind_name: &str) -> &str {
    kind_name.split_once(':').map_or(kind_name, |(p, _)| p)
}

/// What a write is told when it changes a field whose kind is not available.
pub fn unavailable_message(kind_name: &str) -> String {
    format!(
        "The field kind '{kind_name}' comes from the plugin '{}', which is not enabled, \
         so this field cannot be changed.",
        plugin_of(kind_name)
    )
}

/// Whether `name` is a machine name: `[a-z][a-z0-9_]{0,31}`.
fn is_machine_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && name.len() <= MAX_NAME_LENGTH
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// The declaration check: `Ok` when `plugin` may declare `kind`, otherwise
/// the reason. The one place a declaration is judged.
pub fn check_declaration(plugin: &str, kind: &FieldKind) -> Result<(), String> {
    let Some(rest) = kind
        .name
        .strip_prefix(plugin)
        .and_then(|r| r.strip_prefix(':'))
    else {
        return Err(format!(
            "'{}' must be named '{plugin}:<name>', prefixed by the declaring plugin's own name",
            kind.name
        ));
    };
    if !is_machine_name(rest) {
        return Err(format!(
            "'{rest}' is not a kind name ([a-z][a-z0-9_] up to {MAX_NAME_LENGTH} characters)"
        ));
    }
    check_label("the kind's label", &kind.label)?;
    if kind.parts.is_empty() || kind.parts.len() > MAX_PARTS {
        return Err(format!(
            "it must have 1 to {MAX_PARTS} parts, not {}",
            kind.parts.len()
        ));
    }
    let mut seen = BTreeSet::new();
    for part in &kind.parts {
        if !is_machine_name(&part.name) {
            return Err(format!(
                "part name '{}' is not valid ([a-z][a-z0-9_] up to {MAX_NAME_LENGTH} characters)",
                part.name
            ));
        }
        if !seen.insert(part.name.as_str()) {
            return Err(format!("part '{}' is declared twice", part.name));
        }
        check_label(&format!("the label of part '{}'", part.name), &part.label)?;
        match &part.input {
            PartInput::Text { max_length } | PartInput::Textarea { max_length } => {
                if max_length.is_some_and(|m| m == 0 || m > MAX_DECLARED_LENGTH) {
                    return Err(format!(
                        "part '{}' max_length must be 1 to {MAX_DECLARED_LENGTH}",
                        part.name
                    ));
                }
            }
            PartInput::Number { min, max, step } => {
                if [min, max, step]
                    .into_iter()
                    .flatten()
                    .any(|n| !n.is_finite())
                {
                    return Err(format!(
                        "part '{}' has a bound that is not finite",
                        part.name
                    ));
                }
                if let (Some(min), Some(max)) = (min, max)
                    && min > max
                {
                    return Err(format!("part '{}' has min above max", part.name));
                }
                if step.is_some_and(|s| s <= 0.0) {
                    return Err(format!("part '{}' step must be above 0", part.name));
                }
            }
            PartInput::Select { options } => {
                if options.is_empty() || options.len() > MAX_OPTIONS {
                    return Err(format!(
                        "select part '{}' must have 1 to {MAX_OPTIONS} options, not {}",
                        part.name,
                        options.len()
                    ));
                }
                let mut keys = BTreeSet::new();
                for option in options {
                    if option.key.is_empty() || option.key.chars().count() > MAX_LABEL_LENGTH {
                        return Err(format!(
                            "select part '{}' has an empty or overlong option key",
                            part.name
                        ));
                    }
                    if !keys.insert(option.key.as_str()) {
                        return Err(format!(
                            "select part '{}' repeats the option key '{}'",
                            part.name, option.key
                        ));
                    }
                    check_label(
                        &format!("an option label of '{}'", part.name),
                        &option.label,
                    )?;
                }
            }
            PartInput::Date | PartInput::Checkbox | PartInput::Email | PartInput::Tel => {}
        }
    }
    Ok(())
}

fn check_label(what: &str, label: &str) -> Result<(), String> {
    if label.trim().is_empty() || label.chars().count() > MAX_LABEL_LENGTH {
        return Err(format!("{what} must be 1 to {MAX_LABEL_LENGTH} characters"));
    }
    Ok(())
}

/// One thing wrong with a value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartProblem {
    /// The part it belongs beside; `None` for the value as a whole.
    pub part: Option<String>,
    /// What is wrong, naming the part by its label.
    pub message: String,
}

fn whole(message: impl Into<String>) -> PartProblem {
    PartProblem {
        part: None,
        message: message.into(),
    }
}

fn about(part: &FieldKindPart, message: impl AsRef<str>) -> PartProblem {
    PartProblem {
        part: Some(part.name.clone()),
        message: format!("{} {}", part.label, message.as_ref()),
    }
}

/// The structural check: every problem `value` has as a value of `kind`.
///
/// An object holding only declared parts, every required part present and
/// not empty, each of the JSON type its input stores, numbers within `min`
/// and `max`, select values among the options, text within `max_length`,
/// and the serialised value at most [`MAX_VALUE_BYTES`]. The one place it is
/// judged: the form parse, the JSON check and the one write check every
/// path reaches call it.
pub fn check_value(kind: &FieldKind, value: &Value) -> Vec<PartProblem> {
    let Some(object) = value.as_object() else {
        return vec![whole(format!(
            "must be an object holding the parts of a {}.",
            kind.label
        ))];
    };
    if serde_json::to_vec(value).map_or(usize::MAX, |bytes| bytes.len()) > MAX_VALUE_BYTES {
        return vec![whole(format!(
            "is too large: at most {} KiB.",
            MAX_VALUE_BYTES / 1024
        ))];
    }
    let mut problems = Vec::new();
    for key in object.keys() {
        if !kind.parts.iter().any(|p| &p.name == key) {
            problems.push(PartProblem {
                part: Some(key.clone()),
                message: format!("'{key}' is not a part of {}.", kind.label),
            });
        }
    }
    for part in &kind.parts {
        match object.get(&part.name) {
            None | Some(Value::Null) => {
                if part.required {
                    problems.push(about(part, "is required."));
                }
            }
            Some(v) => {
                if let Some(message) = check_part(part, v) {
                    problems.push(about(part, message));
                }
            }
        }
    }
    problems
}

/// What is wrong with one present part value, or `None`.
fn check_part(part: &FieldKindPart, value: &Value) -> Option<String> {
    let empty_required = || part.required.then(|| "is required.".to_string());
    match &part.input {
        PartInput::Text { max_length } | PartInput::Textarea { max_length } => {
            let Some(text) = value.as_str() else {
                return Some("must be text.".into());
            };
            let max = max_length.unwrap_or(DEFAULT_MAX_LENGTH);
            if text.chars().count() > max {
                return Some(format!("must be at most {max} characters."));
            }
            text.trim().is_empty().then(empty_required).flatten()
        }
        PartInput::Number { min, max, .. } => {
            let Some(n) = value.as_f64().filter(|n| n.is_finite()) else {
                return Some("must be a number.".into());
            };
            if min.is_some_and(|m| n < m) {
                return Some(format!("must be at least {}.", min.unwrap_or_default()));
            }
            if max.is_some_and(|m| n > m) {
                return Some(format!("must be at most {}.", max.unwrap_or_default()));
            }
            None
        }
        PartInput::Date => {
            let Some(text) = value.as_str() else {
                return Some("must be a date.".into());
            };
            if text.is_empty() {
                return empty_required();
            }
            (!(text.len() == 10 && chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d").is_ok()))
                .then(|| "must be a date as YYYY-MM-DD.".to_string())
        }
        PartInput::Checkbox => match value {
            Value::Bool(true) => None,
            Value::Bool(false) => empty_required(),
            _ => Some("must be true or false.".into()),
        },
        PartInput::Email => {
            let Some(text) = value.as_str() else {
                return Some("must be an email address.".into());
            };
            if text.is_empty() {
                return empty_required();
            }
            (!(text.len() <= 254 && text.contains('@') && !text.chars().any(char::is_whitespace)))
                .then(|| "must be a valid email address.".to_string())
        }
        PartInput::Tel => {
            let Some(text) = value.as_str() else {
                return Some("must be a telephone number.".into());
            };
            if text.is_empty() {
                return empty_required();
            }
            (!crate::content::field_value::is_valid_telephone_text(text))
                .then(|| "must hold only digits, spaces and + ( ) - . /".to_string())
        }
        PartInput::Select { options } => {
            let Some(key) = value.as_str() else {
                return Some("must be one of the allowed values.".into());
            };
            if key.is_empty() {
                return empty_required();
            }
            (!options.iter().any(|o| o.key == key))
                .then(|| "is not one of the allowed values.".to_string())
        }
    }
}

/// Put `value` in its canonical shape before it is checked: an empty
/// optional part (null, an empty string, an unchecked checkbox) is omitted,
/// as the form never writes one. Anything that is not an object is left for
/// [`check_value`] to refuse. Applies to one value or an array of them.
pub fn canonicalize_value(kind: &FieldKind, value: &mut Value) {
    match value {
        Value::Array(values) => values.iter_mut().for_each(|v| canonicalize_value(kind, v)),
        Value::Object(object) => {
            for part in kind.parts.iter().filter(|p| !p.required) {
                let empty = match object.get(&part.name) {
                    Some(Value::Null) => true,
                    Some(Value::String(s)) => s.is_empty(),
                    Some(Value::Bool(false)) => matches!(part.input, PartInput::Checkbox),
                    _ => false,
                };
                if empty {
                    object.remove(&part.name);
                }
            }
        }
        _ => {}
    }
}

/// What a part's input shows for a stored part value.
pub fn part_text(part: &FieldKindPart, value: Option<&Value>) -> String {
    match value {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n
            .as_i64()
            .map(|i| i.to_string())
            .or_else(|| n.as_f64().map(|f| f.to_string()))
            .unwrap_or_default(),
        Some(Value::Bool(true)) if matches!(part.input, PartInput::Checkbox) => "1".to_string(),
        _ => String::new(),
    }
}

/// A part's posted text as comparable with [`part_text`]: a browser returns a
/// textarea's newlines as CRLF and a line input drops them.
pub fn normalized_part_text(part: &FieldKindPart, raw: &str) -> String {
    match &part.input {
        PartInput::Textarea { .. } => raw.replace("\r\n", "\n").replace('\r', "\n"),
        PartInput::Checkbox => {
            if crate::content::field_value::is_truthy(raw) {
                "1".to_string()
            } else {
                String::new()
            }
        }
        _ => raw.replace(['\r', '\n'], "").trim().to_string(),
    }
}

/// Read one posted part as the value it stores: `Ok(None)` for an empty
/// optional part, which is omitted.
pub fn parse_part(part: &FieldKindPart, raw: &str) -> Result<Option<Value>, String> {
    let trimmed = raw.trim();
    match &part.input {
        PartInput::Checkbox => {
            Ok(crate::content::field_value::is_truthy(raw).then_some(Value::Bool(true)))
        }
        _ if trimmed.is_empty() => Ok(None),
        PartInput::Number { .. } => {
            let number = trimmed.parse::<i64>().ok().map(Value::from).or_else(|| {
                trimmed
                    .parse::<f64>()
                    .ok()
                    .and_then(serde_json::Number::from_f64)
                    .map(Value::Number)
            });
            number
                .map(Some)
                .ok_or_else(|| format!("{} must be a number.", part.label))
        }
        PartInput::Textarea { .. } => Ok(Some(Value::String(raw.replace("\r\n", "\n")))),
        _ => Ok(Some(Value::String(trimmed.to_string()))),
    }
}

/// The part names of a posted multi value field's deltas, `name[<n>]_<part>`:
/// every `n` posted, in order.
pub fn posted_deltas<'a>(names: impl Iterator<Item = &'a str>, field: &str) -> Vec<usize> {
    let prefix = format!("{field}[");
    let mut deltas: Vec<usize> = names
        .filter_map(|n| {
            let rest = n.strip_prefix(&prefix)?;
            let (index, tail) = rest.split_once(']')?;
            tail.starts_with('_').then(|| index.parse().ok())?
        })
        .collect();
    deltas.sort_unstable();
    deltas.dedup();
    deltas
}

/// Build one value from posted parts. `posted(part)` is the raw text posted
/// for a part, `stored` the value the form showed. A part posted as it was
/// shown keeps its stored value exactly; `None` when every part is empty.
pub fn build_value(
    kind: &FieldKind,
    stored: Option<&Value>,
    posted: &dyn Fn(&str) -> String,
) -> (Option<Value>, Vec<PartProblem>) {
    let mut object = Map::new();
    let mut problems = Vec::new();
    for part in &kind.parts {
        let before = stored
            .and_then(|s| s.get(&part.name))
            .filter(|v| !v.is_null());
        let raw = posted(&part.name);
        if normalized_part_text(part, &raw) == normalized_part_text(part, &part_text(part, before))
        {
            if let Some(v) = before {
                object.insert(part.name.clone(), v.clone());
            }
            continue;
        }
        match parse_part(part, &raw) {
            Ok(Some(v)) => {
                object.insert(part.name.clone(), v);
            }
            Ok(None) => {}
            Err(message) => problems.push(PartProblem {
                part: Some(part.name.clone()),
                message,
            }),
        }
    }
    (
        (!object.is_empty()).then_some(Value::Object(object)),
        problems,
    )
}

/// The label a stored part shows under when its kind is not available:
/// the part name with underscores as spaces and a capital.
fn humanised(name: &str) -> String {
    let spaced = name.replace('_', " ");
    let mut chars = spaced.chars();
    chars
        .next()
        .map(|c| c.to_uppercase().collect::<String>() + chars.as_str())
        .unwrap_or_default()
}

fn part_html(label: &str, text: &str) -> String {
    format!(
        "<span class=\"field-kind-part\"><strong class=\"field__label\">{}:</strong> {}</span>",
        html_escape(label),
        html_escape(text)
    )
}

/// The default display of one value: each non empty part as escaped text
/// after its label. No plugin call. A part the declaration does not know is
/// left out.
pub fn default_html(kind: &FieldKind, value: &Value) -> String {
    let parts: Vec<String> = kind
        .parts
        .iter()
        .filter_map(|part| {
            let v = value.get(&part.name).filter(|v| !v.is_null())?;
            let text = match (&part.input, v) {
                (PartInput::Select { options }, Value::String(key)) => options
                    .iter()
                    .find(|o| &o.key == key)
                    .map_or_else(|| key.clone(), |o| o.label.clone()),
                (PartInput::Checkbox, Value::Bool(true)) => "Yes".to_string(),
                (PartInput::Checkbox, Value::Bool(false)) => "No".to_string(),
                _ => part_text(part, Some(v)),
            };
            (!text.is_empty()).then(|| part_html(&part.label, &text))
        })
        .collect();
    format!("<div class=\"field-kind-value\">{}</div>", parts.join(" "))
}

/// The display of one stored value whose kind is not available: every
/// scalar part as escaped text after its humanised name.
pub fn stored_html(value: &Value) -> String {
    let parts: Vec<String> = value
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(name, v)| {
            let text = match v {
                Value::String(s) => s.clone(),
                Value::Number(n) => n.to_string(),
                Value::Bool(b) => if *b { "Yes" } else { "No" }.to_string(),
                _ => return None,
            };
            (!text.is_empty()).then(|| part_html(&humanised(name), &text))
        })
        .collect();
    format!("<div class=\"field-kind-value\">{}</div>", parts.join(" "))
}

/// Ask every loaded plugin for its kinds (`tap_field_kinds`) and build the
/// registry. A declaration that fails the check, or an answer that is not a
/// list of kinds, is logged at error with the reason and left out: the plugin
/// still loads, without it.
pub async fn load(dispatcher: &crate::tap::TapDispatcher) -> FieldKinds {
    use crate::tap::{RequestState, UserContext};

    let state = RequestState::without_services(UserContext::anonymous());
    let mut declared = Vec::new();
    for result in dispatcher.dispatch("tap_field_kinds", "{}", state).await {
        match serde_json::from_str::<Vec<FieldKind>>(&result.output) {
            Ok(kinds) => declared.push((result.plugin_name, kinds)),
            Err(e) => tracing::error!(
                plugin = %result.plugin_name,
                error = %e,
                "tap_field_kinds did not answer a list of field kinds; the plugin's kinds are not available"
            ),
        }
    }
    let (kinds, problems) = FieldKinds::build(declared);
    for problem in problems {
        tracing::error!("{problem}");
    }
    kinds
}

/// The kinds the enabled plugins declare, for a command line process that
/// has no running server: loads only the enabled plugins whose manifest
/// implements `tap_field_kinds` (none, usually, which costs nothing).
pub async fn load_for_cli(
    pool: &sqlx::PgPool,
    path: impl Into<crate::plugin::PluginPath>,
    enabled: &std::collections::HashSet<String>,
) -> FieldKinds {
    use crate::plugin::{PluginConfig, PluginRuntime};
    use crate::tap::{TapDispatcher, TapRegistry};

    let discovery = crate::plugin::discovery::discover(&path.into()).await;
    let wanted: std::collections::HashSet<String> = discovery
        .found
        .iter()
        .filter(|(name, (info, _))| {
            enabled.contains(*name) && info.taps.implements.iter().any(|t| t == "tap_field_kinds")
        })
        .map(|(name, _)| name.clone())
        .collect();
    if wanted.is_empty() {
        return FieldKinds::default();
    }
    let mut runtime = match PluginRuntime::new(&PluginConfig::from_env()) {
        Ok(runtime) => runtime,
        Err(e) => {
            tracing::error!(error = %e, "could not start the plugin runtime to read field kinds");
            return FieldKinds::default();
        }
    };
    if let Err(e) = runtime.load_discovered(&discovery, &wanted).await {
        tracing::error!(error = %e, "could not load the plugins that declare field kinds");
        return FieldKinds::default();
    }
    // The refusal a server makes: no tap of such a plugin runs here either.
    if let Err(e) = runtime.refuse_unknown_item_kinds(pool).await {
        tracing::error!(error = %e, "could not check the plugins that declare field kinds");
        return FieldKinds::default();
    }
    let runtime = Arc::new(runtime);
    let registry = Arc::new(TapRegistry::from_plugins(&runtime));
    load(&TapDispatcher::new(runtime, registry)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn kind() -> FieldKind {
        FieldKind::new("p:k", "K")
            .part(FieldKindPart::new("a", "A", PartInput::number()).required())
            .part(FieldKindPart::new("b", "B", PartInput::text()))
    }

    /// On a site that does not run the declaring plugin (hosted tenancy part
    /// 10) its kinds are not found and not listed, as an absent plugin's;
    /// on the site that runs it, and outside a site, they are.
    #[tokio::test]
    async fn a_kind_is_unavailable_on_a_site_that_does_not_run_its_plugin() {
        use crate::plugin::site_plugins::{self, SitePolicy};
        let (kinds, problems) = FieldKinds::build(vec![(
            "bg4m_unit_kinds".to_string(),
            vec![
                FieldKind::new("bg4m_unit_kinds:point", "Point")
                    .part(FieldKindPart::new("lat", "Latitude", PartInput::number()).required()),
            ],
        )]);
        assert!(problems.is_empty(), "{problems:?}");
        let (a, b) = (uuid::Uuid::now_v7(), uuid::Uuid::now_v7());
        site_plugins::set_for_tests(
            &[("bg4m_unit_kinds", SitePolicy::SiteChoice)],
            &[(a, "bg4m_unit_kinds")],
        );
        let on = |site: uuid::Uuid| {
            let kinds = kinds.clone();
            crate::tenant_scope::scope(
                crate::tenant_scope::Scope {
                    tenant: site,
                    network_host: false,
                },
                async move {
                    (
                        kinds.get("bg4m_unit_kinds:point").is_some(),
                        kinds.iter().count(),
                        kinds.is_empty(),
                    )
                },
            )
        };
        assert_eq!(on(a).await, (true, 1, false), "the site that runs it");
        assert_eq!(on(b).await, (false, 0, true), "a site that does not");
        assert!(
            kinds.get("bg4m_unit_kinds:point").is_some(),
            "outside a site"
        );
    }

    #[test]
    fn default_html_escapes_text() {
        let html = default_html(&kind(), &json!({"a": 1, "b": "<script>x</script>"}));
        assert!(html.contains("&lt;script&gt;"), "{html}");
        assert!(!html.contains("<script>"), "{html}");
        assert!(html.contains("A:"), "{html}");
    }

    #[test]
    fn an_unavailable_kind_shows_its_stored_parts_escaped() {
        let html = stored_html(&json!({"place_name": "<b>x</b>", "lat": 4.5}));
        assert!(html.contains("Place name:"), "{html}");
        assert!(html.contains("&lt;b&gt;"), "{html}");
    }

    #[test]
    fn deltas_are_read_from_posted_names() {
        let names = ["f[0]_a", "f[2]_b", "f[2]_a", "f_a", "g[1]_a", "f[x]_a"];
        assert_eq!(posted_deltas(names.into_iter(), "f"), vec![0, 2]);
    }

    #[test]
    fn a_part_posted_as_shown_keeps_its_stored_value() {
        let stored = json!({"a": 5, "b": "x"});
        let (value, problems) = build_value(&kind(), Some(&stored), &|part| match part {
            "a" => "5".into(),
            _ => "x".into(),
        });
        assert!(problems.is_empty());
        assert_eq!(value, Some(stored));
    }

    #[test]
    fn empty_optional_parts_are_dropped_on_canonicalize() {
        let mut v = json!({"a": 1, "b": ""});
        canonicalize_value(&kind(), &mut v);
        assert_eq!(v, json!({"a": 1}));
    }
}
