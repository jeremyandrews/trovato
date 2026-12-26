//! The value checks every setting kind has: one validator for page builder
//! props and display settings alike.
//!
//! [`check_value`] reports every way a value is outside its kind's domain,
//! as `(path, message)` pairs. The page builder's save check
//! (`content::page_builder_components::validate`) and [`super::SettingsSchema`]
//! both call it, so a value one accepts the other accepts too. The checks
//! for the page builder's kinds are the ones it has always made, message for
//! message.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use serde_json::Value;

use super::kind::{FieldDefinition, FieldKind, ReferenceTarget, is_machine_name};
use crate::theme::tokens::{ASPECT_RATIOS, Breakpoint, ThemeTokens};

/// The URL schemes a `url`, `link` or `image` value may use; anything else
/// with a scheme (`javascript:`, `data:`) is refused.
const URL_SCHEMES: &[&str] = &["http", "https", "mailto", "tel"];

/// Longest URL accepted.
const MAX_URL_LENGTH: usize = 2048;

/// Whether `url` is safe to put in an `href` or `src`: relative, or one of
/// `URL_SCHEMES`, with no whitespace or control characters.
pub fn is_safe_url(url: &str) -> bool {
    if url.len() > MAX_URL_LENGTH || url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    // A scheme is whatever precedes the first ':' when no '/', '?' or '#'
    // comes before it; `/a:b` and `?x=a:b` are relative.
    let first_special = url.find(['/', '?', '#']).unwrap_or(url.len());
    match url[..first_special].find(':') {
        None => true,
        Some(colon) => {
            let scheme = url[..colon].to_ascii_lowercase();
            URL_SCHEMES.contains(&scheme.as_str())
        }
    }
}

/// A gather query id as the gather admin accepts it.
pub fn is_gather_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// Absent, `null`, or an empty string: what an editor leaves in a field the
/// author did not fill in.
pub fn is_empty(value: &Value) -> bool {
    value.is_null() || value.as_str().is_some_and(str::is_empty)
}

/// One field of the item type a display draws rows of, for checking a
/// `field` setting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemField {
    /// The field's machine name.
    pub name: String,
    /// Its type, as the content type names it (`text`, `file`, …).
    pub field_type: String,
}

/// The stock tokens, for a context that names no theme.
static STOCK_TOKENS: LazyLock<ThemeTokens> = LazyLock::new(ThemeTokens::default);

/// What a value is checked against beyond its own kind: the active theme's
/// tokens, the row's item type, and the display registries.
///
/// A registry left `None` is one that does not exist yet: lenses, looks and
/// image sets arrive in later runs (`docs/design/display.md`, "The plan",
/// B478c onward), and until then a `lens`, `look` or `image_set` value is
/// checked as a well formed name only. Likewise a `field` value with no
/// item type given (a schema's defaults, checked when it is loaded) is
/// checked as a well formed name only.
#[derive(Debug, Clone, Copy)]
pub struct ValidationContext<'a> {
    /// The active theme's breakpoints, gap scale and colour tokens.
    pub tokens: &'a ThemeTokens,
    /// The fields of the row's item type, when the display has one.
    pub item_fields: Option<&'a [ItemField]>,
    /// The type of the field a `look` setting draws, when known.
    pub field_type: Option<&'a str>,
    /// The lenses that exist.
    pub lenses: Option<&'a BTreeSet<String>>,
    /// The looks that exist, each with the field types it accepts (empty:
    /// any).
    pub looks: Option<&'a BTreeMap<String, Vec<String>>>,
    /// The image sets that exist.
    pub image_sets: Option<&'a BTreeSet<String>>,
}

impl Default for ValidationContext<'_> {
    /// The stock theme's tokens, no item type, no registries.
    fn default() -> Self {
        Self::new(&STOCK_TOKENS)
    }
}

impl<'a> ValidationContext<'a> {
    /// A context with `tokens`, no item type and no registries.
    pub fn new(tokens: &'a ThemeTokens) -> Self {
        Self {
            tokens,
            item_fields: None,
            field_type: None,
            lenses: None,
            looks: None,
            image_sets: None,
        }
    }
}

/// Where the check writes what it refuses: `(path, message)`.
pub type Issues = Vec<(String, String)>;

fn push(out: &mut Issues, path: &str, message: impl Into<String>) {
    out.push((path.to_string(), message.into()));
}

/// Check every declared field of `props` (an object, or `null`).
///
/// Props the definition does not declare are left alone here: the page
/// builder editor adds `id`, and a page saved by an older editor may carry
/// keys no field declares any more. [`super::SettingsSchema::validate`]
/// refuses them itself.
pub fn check_props(
    fields: &[FieldDefinition],
    props: &Value,
    prefix: &str,
    ctx: &ValidationContext<'_>,
    out: &mut Issues,
) {
    for field in fields {
        let path = if prefix.is_empty() {
            field.name.clone()
        } else {
            format!("{prefix}.{}", field.name)
        };
        let value = props.get(&field.name).unwrap_or(&Value::Null);
        check_value(field, value, &path, ctx, out);
    }
}

/// Check one field's value, an empty one included: an empty value is
/// refused only when the field is required.
pub fn check_value(
    field: &FieldDefinition,
    value: &Value,
    path: &str,
    ctx: &ValidationContext<'_>,
    out: &mut Issues,
) {
    if is_empty(value) {
        if field.required {
            push(out, path, "is required");
        }
        return;
    }
    // A field declared decorative needs no alt text, whatever the value says.
    if field.decorative
        && matches!(field.kind, FieldKind::Image { .. })
        && let Some(obj) = value.as_object()
    {
        let mut patched = obj.clone();
        patched.insert("decorative".to_string(), Value::Bool(true));
        return check_kind(
            &field.kind,
            field.required,
            &Value::Object(patched),
            path,
            ctx,
            out,
        );
    }
    check_kind(&field.kind, field.required, value, path, ctx, out);
}

/// Whether `value`, not empty, is within `kind`'s domain: the value check
/// and [`check_shape`] both find nothing.
pub fn is_valid(kind: &FieldKind, value: &Value, ctx: &ValidationContext<'_>) -> bool {
    if is_empty(value) {
        return false;
    }
    let mut out = Issues::new();
    check_kind(kind, false, value, "", ctx, &mut out);
    check_shape(kind, value, "", &mut out);
    out.is_empty()
}

/// The exact shape a settings schema requires of an object value, beyond
/// what the page builder's save check has always asked (`check_value`): an
/// image is `{ src, alt?, decorative? }` with a non empty `src` and no other
/// key, a link `{ url, label?, new_tab? }` with a non empty `url`, every
/// part its type; a list entry holds only its declared fields, each in
/// shape. The page builder keeps its own looser rule (a stored page may
/// carry keys an older editor wrote, and its renderer drops them), so only
/// [`super::SettingsSchema`] and [`is_valid`] apply this.
pub fn check_shape(kind: &FieldKind, value: &Value, path: &str, out: &mut Issues) {
    let object_shape = |out: &mut Issues, required: &str, parts: &[(&str, fn(&Value) -> bool)]| {
        let Some(obj) = value.as_object() else {
            return;
        };
        for key in obj.keys() {
            if !parts.iter().any(|(k, _)| k == key) {
                push(out, &format!("{path}.{key}"), "is not a part of this value");
            }
        }
        for (key, ok) in parts {
            if let Some(v) = obj.get(*key)
                && !v.is_null()
                && !ok(v)
            {
                push(out, &format!("{path}.{key}"), "has the wrong type");
            }
        }
        if obj
            .get(required)
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
        {
            push(out, &format!("{path}.{required}"), "is required");
        }
    };
    match kind {
        FieldKind::Image { .. } => object_shape(
            out,
            "src",
            &[
                ("src", Value::is_string),
                ("alt", Value::is_string),
                ("decorative", Value::is_boolean),
            ],
        ),
        FieldKind::Link { .. } => object_shape(
            out,
            "url",
            &[
                ("url", Value::is_string),
                ("label", Value::is_string),
                ("new_tab", Value::is_boolean),
            ],
        ),
        FieldKind::List { fields, .. } => {
            let Some(items) = value.as_array() else {
                return;
            };
            for (i, item) in items.iter().enumerate() {
                let Some(entry) = item.as_object() else {
                    continue;
                };
                let entry_path = format!("{path}[{i}]");
                for key in entry.keys() {
                    if !fields.iter().any(|f| f.name == *key) {
                        push(
                            out,
                            &format!("{entry_path}.{key}"),
                            "is not a field of this list",
                        );
                    }
                }
                for field in fields {
                    if let Some(v) = entry.get(&field.name).filter(|v| !is_empty(v)) {
                        check_shape(&field.kind, v, &format!("{entry_path}.{}", field.name), out);
                    }
                }
            }
        }
        _ => {}
    }
}

/// Check a non empty value against `kind`. `required` matters to the image
/// and link kinds, which have their own notion of an empty value.
fn check_kind(
    kind: &FieldKind,
    required: bool,
    value: &Value,
    path: &str,
    ctx: &ValidationContext<'_>,
    out: &mut Issues,
) {
    match kind {
        FieldKind::Text {
            max_length,
            min_length,
            ..
        } => {
            let Some(text) = value.as_str() else {
                return push(out, path, "must be text");
            };
            let len = text.chars().count();
            if let Some(max) = max_length
                && len > *max
            {
                push(
                    out,
                    path,
                    format!("must be at most {max} characters (has {len})"),
                );
            }
            if let Some(min) = min_length
                && len < *min
            {
                push(
                    out,
                    path,
                    format!("must be at least {min} characters (has {len})"),
                );
            }
        }
        FieldKind::RichText { max_length, .. } => {
            let Some(text) = value.as_str() else {
                return push(out, path, "must be text");
            };
            let len = text.chars().count();
            if let Some(max) = max_length
                && len > *max
            {
                push(
                    out,
                    path,
                    format!("must be at most {max} characters (has {len})"),
                );
            }
        }
        FieldKind::Number { min, max, integer } => {
            let Some(n) = value.as_f64() else {
                return push(out, path, "must be a number");
            };
            if *integer && n.fract() != 0.0 {
                push(out, path, "must be a whole number");
            }
            if let Some(min) = min
                && n < *min
            {
                push(out, path, format!("must be at least {min}"));
            }
            if let Some(max) = max
                && n > *max
            {
                push(out, path, format!("must be at most {max}"));
            }
        }
        FieldKind::HeadingLevel => match value.as_u64() {
            Some(2..=6) => {}
            _ => push(
                out,
                path,
                "must be a heading level from 2 to 6 (the page title is the level 1 heading)",
            ),
        },
        FieldKind::Url => match value.as_str() {
            Some(url) if is_safe_url(url) => {}
            Some(_) => push(
                out,
                path,
                "must be a relative URL or an http, https, mailto or tel URL",
            ),
            None => push(out, path, "must be a URL"),
        },
        FieldKind::Image { alt_max_length } => {
            let Some(obj) = value.as_object() else {
                return push(out, path, "must be an image: { src, alt, decorative }");
            };
            let src = obj.get("src").and_then(Value::as_str).unwrap_or("");
            let alt = obj.get("alt").and_then(Value::as_str).unwrap_or("");
            let decorative = obj
                .get("decorative")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if src.is_empty() {
                if required {
                    push(out, path, "needs an image");
                }
                return;
            }
            if !is_safe_url(src) {
                push(
                    out,
                    &format!("{path}.src"),
                    "must be a relative URL or an http or https URL",
                );
            }
            if !decorative && alt.trim().is_empty() {
                push(
                    out,
                    &format!("{path}.alt"),
                    "an image needs alt text, or must be marked decorative (WCAG 1.1.1)",
                );
            }
            let len = alt.chars().count();
            if len > *alt_max_length {
                push(
                    out,
                    &format!("{path}.alt"),
                    format!("must be at most {alt_max_length} characters (has {len})"),
                );
            }
        }
        FieldKind::Link { label_max_length } => {
            let Some(obj) = value.as_object() else {
                return push(out, path, "must be a link: { url, label, new_tab }");
            };
            let url = obj.get("url").and_then(Value::as_str).unwrap_or("");
            let label = obj.get("label").and_then(Value::as_str).unwrap_or("");
            if let Some(new_tab) = obj.get("new_tab")
                && !new_tab.is_boolean()
                && !new_tab.is_null()
            {
                push(out, &format!("{path}.new_tab"), "must be true or false");
            }
            if url.is_empty() {
                if required {
                    push(out, &format!("{path}.url"), "is required");
                }
                return;
            }
            if !is_safe_url(url) {
                push(
                    out,
                    &format!("{path}.url"),
                    "must be a relative URL or an http, https, mailto or tel URL",
                );
            }
            if label.trim().is_empty() {
                push(
                    out,
                    &format!("{path}.label"),
                    "a link needs a label a screen reader can announce",
                );
            }
            let len = label.chars().count();
            if len > *label_max_length {
                push(
                    out,
                    &format!("{path}.label"),
                    format!("must be at most {label_max_length} characters (has {len})"),
                );
            }
        }
        FieldKind::Select { options } => {
            let Some(choice) = value.as_str() else {
                return push(out, path, "must be one of the listed values");
            };
            if !options.iter().any(|o| o.value == choice) {
                let allowed: Vec<&str> = options.iter().map(|o| o.value.as_str()).collect();
                push(
                    out,
                    path,
                    format!("'{choice}' is not one of: {}", allowed.join(", ")),
                );
            }
        }
        FieldKind::Boolean => {
            if !value.is_boolean() {
                push(out, path, "must be true or false");
            }
        }
        FieldKind::List {
            fields,
            min_items,
            max_items,
            ..
        } => {
            let Some(items) = value.as_array() else {
                return push(out, path, "must be a list");
            };
            if let Some(max) = max_items
                && items.len() > *max
            {
                push(
                    out,
                    path,
                    format!("may hold at most {max} entries (has {})", items.len()),
                );
            }
            if let Some(min) = min_items
                && items.len() < *min
            {
                push(
                    out,
                    path,
                    format!("needs at least {min} entries (has {})", items.len()),
                );
            }
            for (i, item) in items.iter().enumerate() {
                if !item.is_object() {
                    push(out, &format!("{path}[{i}]"), "must be an object");
                    continue;
                }
                check_props(fields, item, &format!("{path}[{i}]"), ctx, out);
            }
        }
        FieldKind::Reference { target, .. } => match target {
            ReferenceTarget::Item => {
                let Some(id) = value.as_str() else {
                    return push(out, path, "must be an id");
                };
                if uuid::Uuid::parse_str(id).is_err() {
                    push(out, path, "must be a content item id (a UUID)");
                }
            }
            ReferenceTarget::Gather => {
                // A gather id, or `{ "id": …, "args": { name: value } }`.
                let (id, args) = match value {
                    Value::String(id) => (id.as_str(), None),
                    Value::Object(map) => {
                        if let Some(key) = map.keys().find(|k| *k != "id" && *k != "args") {
                            return push(
                                out,
                                path,
                                format!("'{key}' is not part of a gather reference"),
                            );
                        }
                        let Some(id) = map.get("id").and_then(Value::as_str) else {
                            return push(out, path, "must name a gather query id");
                        };
                        (id, map.get("args"))
                    }
                    _ => return push(out, path, "must be an id"),
                };
                if !is_gather_id(id) {
                    push(out, path, "must be a gather query id");
                }
                if let Some(args) = args {
                    check_gather_arguments(args, &format!("{path}.args"), out);
                }
            }
        },
        FieldKind::Integer { min, max, step } => {
            // A JSON float, even 2.0, is not a stored integer.
            let Some(n) = value.as_i64().filter(|_| !value.is_f64()) else {
                return push(out, path, "must be a whole number");
            };
            if let Some(min) = min
                && n < *min
            {
                push(out, path, format!("must be at least {min}"));
            }
            if let Some(max) = max
                && n > *max
            {
                push(out, path, format!("must be at most {max}"));
            }
            let from = i128::from(min.unwrap_or(0));
            if *step > 1 && (i128::from(n) - from).rem_euclid(i128::from(*step)) != 0 {
                push(
                    out,
                    path,
                    format!("must be {} plus a multiple of {step}", min.unwrap_or(0)),
                );
            }
        }
        FieldKind::Duration { min, max } => {
            let Some(ms) = value.as_u64().filter(|_| !value.is_f64()) else {
                return push(out, path, "must be a whole number of milliseconds");
            };
            if ms < *min {
                push(
                    out,
                    path,
                    format!("must be at least {} seconds", seconds(*min)),
                );
            }
            if ms > *max {
                push(
                    out,
                    path,
                    format!("must be at most {} seconds", seconds(*max)),
                );
            }
        }
        FieldKind::Spacing => match value.as_str() {
            Some(token) if ctx.tokens.has_gap(token) => {}
            _ => push(
                out,
                path,
                format!(
                    "must be a gap token: {}",
                    ctx.tokens
                        .gaps
                        .iter()
                        .map(|(g, _)| g.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            ),
        },
        FieldKind::AspectRatio => match value.as_str() {
            Some(ratio) if ASPECT_RATIOS.contains(&ratio) => {}
            _ => push(
                out,
                path,
                format!("must be an aspect ratio: {}", ASPECT_RATIOS.join(", ")),
            ),
        },
        FieldKind::Color => match value.as_str() {
            Some(token) if ctx.tokens.has_color(token) => {}
            _ => push(
                out,
                path,
                format!(
                    "must be a colour token of the theme: {}",
                    ctx.tokens.colors.join(", ")
                ),
            ),
        },
        FieldKind::Field { types } => {
            let Some(name) = value.as_str().filter(|n| is_machine_name(n)) else {
                return push(out, path, "must be a field machine name");
            };
            if let Some(fields) = ctx.item_fields {
                match fields.iter().find(|f| f.name == name) {
                    None => push(out, path, format!("the item type has no field '{name}'")),
                    Some(f) if !types.is_empty() && !types.contains(&f.field_type) => push(
                        out,
                        path,
                        format!(
                            "field '{name}' is a {} field; it must be one of: {}",
                            f.field_type,
                            types.join(", ")
                        ),
                    ),
                    Some(_) => {}
                }
            }
        }
        FieldKind::Email => match value.as_str() {
            Some(address) if is_one_email(address) => {}
            Some(_) => push(out, path, "must be one email address"),
            None => push(out, path, "must be text"),
        },
        FieldKind::Secret { max_length } => {
            let Some(text) = value.as_str() else {
                return push(out, path, "must be text");
            };
            if text.chars().count() > *max_length {
                push(
                    out,
                    path,
                    format!("must be at most {max_length} characters"),
                );
            }
            if text.chars().any(char::is_control) {
                push(out, path, "must not contain control characters");
            }
        }
        FieldKind::Lens => check_registered(value, "lens", ctx.lenses, path, out),
        FieldKind::ImageSet => check_registered(value, "image set", ctx.image_sets, path, out),
        FieldKind::Look => {
            let Some(name) = value.as_str().filter(|n| is_machine_name(n)) else {
                return push(out, path, "must be a look name");
            };
            if let Some(looks) = ctx.looks {
                match looks.get(name) {
                    None => push(out, path, format!("there is no look '{name}'")),
                    Some(accepts) => {
                        if let Some(field_type) = ctx.field_type
                            && !accepts.is_empty()
                            && !accepts.iter().any(|t| t == field_type)
                        {
                            push(
                                out,
                                path,
                                format!("look '{name}' does not draw a {field_type} field"),
                            );
                        }
                    }
                }
            }
        }
        FieldKind::Responsive { of } => {
            let Some(obj) = value.as_object() else {
                return push(
                    out,
                    path,
                    "must be a value per breakpoint: { base, sm, md, lg, xl }",
                );
            };
            for key in obj.keys() {
                if Breakpoint::parse(key).is_none() {
                    push(
                        out,
                        &format!("{path}.{key}"),
                        "is not a breakpoint (base, sm, md, lg, xl)",
                    );
                }
            }
            for breakpoint in Breakpoint::ALL {
                let key = breakpoint.as_str();
                let inner = obj.get(key).unwrap_or(&Value::Null);
                let inner_path = format!("{path}.{key}");
                if is_empty(inner) {
                    if breakpoint == Breakpoint::Base {
                        push(out, &inner_path, "is required");
                    } else if obj.contains_key(key) {
                        // Stored as written, an empty entry would reach a
                        // template; inheriting is leaving the key out.
                        push(
                            out,
                            &inner_path,
                            "is empty; leave the breakpoint out to inherit",
                        );
                    }
                    continue;
                }
                check_kind(of, false, inner, &inner_path, ctx, out);
            }
        }
    }
}

/// A `lens` or `image_set` value: a well formed name, and one the registry
/// holds when there is a registry.
fn check_registered(
    value: &Value,
    what: &str,
    registry: Option<&BTreeSet<String>>,
    path: &str,
    out: &mut Issues,
) {
    let Some(name) = value.as_str().filter(|n| is_machine_name(n)) else {
        return push(out, path, format!("must be a {what} name"));
    };
    if let Some(registry) = registry
        && !registry.contains(name)
    {
        push(out, path, format!("there is no {what} '{name}'"));
    }
}

/// Milliseconds as seconds, with no trailing zeros: `1500` is `1.5`.
pub(crate) fn seconds(ms: u64) -> String {
    let whole = ms / 1000;
    let frac = ms % 1000;
    if frac == 0 {
        whole.to_string()
    } else {
        format!("{whole}.{}", format!("{frac:03}").trim_end_matches('0'))
    }
}

/// One email address as the kernel checks an account's, and no list of them:
/// no whitespace, comma or semicolon.
pub(crate) fn is_one_email(address: &str) -> bool {
    !address.contains(|c: char| c.is_whitespace() || c == ',' || c == ';')
        && crate::routes::helpers::is_valid_email(address)
}

/// Most arguments one gather reference may carry.
pub const MAX_GATHER_ARGUMENTS: usize = 16;

/// Most characters of a fixed gather argument value.
pub const MAX_GATHER_ARGUMENT_LENGTH: usize = 255;

/// The prefix of a gather argument read from the page's item: `item.<field>`.
pub const FROM_ITEM_PREFIX: &str = "item.";

/// Check a gather reference's `args`: an object from argument name to a
/// fixed string or `{ "from": "item.<field>" }`. Whether the gather declares
/// each name, and the page's type each field, is checked where both are
/// known (`ItemService`, on save).
fn check_gather_arguments(args: &Value, path: &str, out: &mut Issues) {
    let Some(args) = args.as_object() else {
        return push(out, path, "must be an object of argument values");
    };
    if args.len() > MAX_GATHER_ARGUMENTS {
        push(
            out,
            path,
            format!("may hold at most {MAX_GATHER_ARGUMENTS} arguments"),
        );
    }
    for (name, value) in args {
        let at = format!("{path}.{name}");
        if !is_argument_name(name) {
            push(
                out,
                &at,
                "an argument name is letters, digits and underscores",
            );
            continue;
        }
        match value {
            Value::String(text) => {
                if text.chars().count() > MAX_GATHER_ARGUMENT_LENGTH {
                    push(
                        out,
                        &at,
                        format!("must be at most {MAX_GATHER_ARGUMENT_LENGTH} characters"),
                    );
                }
            }
            Value::Object(map) => {
                let from = map.get("from").and_then(Value::as_str);
                let field = from.and_then(|f| f.strip_prefix(FROM_ITEM_PREFIX));
                if map.len() != 1 || field.is_none_or(|f| !is_machine_name(f)) {
                    push(
                        out,
                        &at,
                        "must be a fixed value or { \"from\": \"item.<field>\" }",
                    );
                }
            }
            _ => push(
                out,
                &at,
                "must be a fixed value or { \"from\": \"item.<field>\" }",
            ),
        }
    }
}

/// Whether `name` may name a gather argument: what a URL argument's name is,
/// ASCII letters, digits and underscores, at most 64.
pub fn is_argument_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}
#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn safe_urls() {
        for ok in [
            "/about",
            "about",
            "#top",
            "?q=a:b",
            "/a:b",
            "https://example.com/x",
            "HTTP://example.com",
            "mailto:a@example.com",
            "tel:+15551234",
        ] {
            assert!(is_safe_url(ok), "{ok}");
        }
        for bad in [
            "javascript:alert(1)",
            "JavaScript:alert(1)",
            "data:text/html,x",
            "vbscript:x",
            "/a b",
            "java\tscript:x",
        ] {
            assert!(!is_safe_url(bad), "{bad}");
        }
    }

    #[test]
    fn gather_ids() {
        assert!(is_gather_id("recent_posts"));
        assert!(!is_gather_id("Recent"));
        assert!(!is_gather_id("a/b"));
        assert!(!is_gather_id(""));
    }

    #[test]
    fn seconds_are_written_without_trailing_zeros() {
        assert_eq!(seconds(0), "0");
        assert_eq!(seconds(1500), "1.5");
        assert_eq!(seconds(5000), "5");
        assert_eq!(seconds(1), "0.001");
    }
}
