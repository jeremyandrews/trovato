//! The structure half: content types, fields, vocabularies, roles and text
//! formats, built from the parsed `config` objects.
//!
//! Config shapes are cited in `docs/design/drupal-migrator.md`.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;
use serde_json::Value;
use trovato_sdk::types::FieldDefinition;
use uuid::Uuid;

use super::field_types::{Outcome, map_field_type};
use super::ids::IdSpace;
use super::php::PhpValue;
use super::report::ReportBuilder;
use crate::content::text_format::{FilterKind, TextFormat, built_in, is_reserved};
use crate::models::role::{KERNEL_PERMISSIONS, well_known};
use crate::models::{Category, ItemType};

/// Every parsed config object, by name.
pub type Configs = BTreeMap<String, PhpValue>;

/// A role file as `config import` reads it (`role.<uuid>.yml`).
#[derive(Debug, Clone, Serialize)]
pub struct RoleFile {
    /// Derived from the Drupal role id, except the two built in roles.
    pub id: Uuid,
    /// The role's machine name: the Drupal role id, or the built in role's.
    pub machine_name: String,
    /// The role's label, what a person reads.
    #[serde(rename = "label")]
    pub name: String,
    /// A fixed time, so a rerun writes the same bytes.
    pub created: String,
    /// The permissions kept, sorted.
    pub permissions: Vec<String>,
    /// Drupal's `is_admin` role property, carried straight across: a user
    /// holding the role has every permission.
    pub is_admin: bool,
}

/// What the structure half produced.
#[derive(Debug, Default)]
pub struct Structure {
    /// Content types, by machine name.
    pub item_types: Vec<ItemType>,
    /// Categories.
    pub categories: Vec<Category>,
    /// Roles.
    pub roles: Vec<RoleFile>,
    /// Text formats.
    pub text_formats: Vec<TextFormat>,
}

const FIXED_TIME: &str = "1970-01-01T00:00:00Z";

fn text(config: &PhpValue, key: &str) -> Option<String> {
    config
        .get(key)
        .and_then(PhpValue::as_str)
        .map(str::to_string)
}

/// The part of a config name after `prefix`.
fn suffix<'a>(name: &'a str, prefix: &str) -> Option<&'a str> {
    name.strip_prefix(prefix)
}

/// Build everything. Anything not carried over goes in `report`.
pub fn build(configs: &Configs, ids: &IdSpace, report: &mut ReportBuilder) -> Structure {
    let text_formats = text_formats(configs, report);
    let format_names: BTreeSet<String> = text_formats.iter().map(|f| f.format.clone()).collect();
    let item_types = item_types(configs, report);
    let categories = categories(configs, report);
    let roles = roles(configs, ids, &format_names, report);
    // Drupal config objects the extractor has no Trovato home for yet.
    for (prefix, label) in [
        ("comment.type.", "comment type"),
        ("media.type.", "media type"),
        ("paragraphs.paragraphs_type.", "paragraph type"),
    ] {
        for name in configs.keys().filter(|n| n.starts_with(prefix)) {
            let reason = match prefix {
                "paragraphs.paragraphs_type." => format!(
                    "{label}: named by a Compound field's allowed types, its own fields wait on a later part"
                ),
                _ => format!("{label} has no Trovato equivalent in this part"),
            };
            report.unmapped("config_unmapped", &reason, name);
        }
    }
    Structure {
        item_types,
        categories,
        roles,
        text_formats,
    }
}

fn item_types(configs: &Configs, report: &mut ReportBuilder) -> Vec<ItemType> {
    let mut types: BTreeMap<String, ItemType> = BTreeMap::new();
    for (name, data) in configs {
        let Some(fallback) = suffix(name, "node.type.") else {
            continue;
        };
        let machine = text(data, "type").unwrap_or_else(|| fallback.to_string());
        types.insert(
            machine.clone(),
            ItemType {
                kind: "content".to_string(),
                type_name: machine,
                label: text(data, "name").unwrap_or_else(|| fallback.to_string()),
                description: text(data, "description").filter(|d| !d.is_empty()),
                has_title: true,
                title_label: text(data, "title_label").filter(|d| !d.is_empty()),
                plugin: crate::plugin::names::CORE.to_string(),
                settings: serde_json::json!({ "fields": [] }),
            },
        );
    }

    // Field storage by (entity type, field name).
    let mut storages: BTreeMap<(String, String), &PhpValue> = BTreeMap::new();
    for (name, data) in configs {
        if let Some(rest) = suffix(name, "field.storage.")
            && let Some((entity, field)) = rest.split_once('.')
        {
            storages.insert((entity.to_string(), field.to_string()), data);
        }
    }

    let mut fields: BTreeMap<String, Vec<FieldDefinition>> = BTreeMap::new();
    for (name, data) in configs {
        let Some(rest) = suffix(name, "field.field.") else {
            continue;
        };
        let mut parts = rest.splitn(3, '.');
        let (Some(entity), Some(bundle), Some(field)) = (parts.next(), parts.next(), parts.next())
        else {
            report.unmapped(
                "config_malformed",
                "field instance name is not entity.bundle.field",
                name,
            );
            continue;
        };
        let subject = format!("{entity}.{bundle}.{field}");
        let source_type = text(data, "field_type").unwrap_or_default();
        if entity != "node" {
            report.unmapped(
                "field_other_entity",
                &format!("field on {entity} entities, not content types"),
                &format!("{subject} ({source_type})"),
            );
            continue;
        }
        if !types.contains_key(bundle) {
            report.unmapped(
                "field_orphan",
                "field of a content type that does not exist",
                &subject,
            );
            continue;
        }
        let Some(storage) = storages.get(&(entity.to_string(), field.to_string())) else {
            report.unmapped(
                "field_storage_missing",
                "field instance without field storage",
                &subject,
            );
            continue;
        };
        let empty = PhpValue::Array(Vec::new());
        let storage_settings = storage.get("settings").unwrap_or(&empty);
        let field_settings = data.get("settings").unwrap_or(&empty);
        let source_type = text(storage, "type").unwrap_or(source_type);
        match map_field_type(&source_type, storage_settings, field_settings) {
            Outcome::Mapped {
                field_type,
                settings,
                notes,
            } => {
                for (kind, reason) in notes {
                    report.note(kind, &reason, &subject);
                }
                let mut def = FieldDefinition::new(field, field_type);
                def.label = text(data, "label").unwrap_or_else(|| field.to_string());
                def.required = data
                    .get("required")
                    .and_then(PhpValue::as_bool)
                    .unwrap_or(false);
                def.cardinality = storage
                    .get("cardinality")
                    .and_then(PhpValue::as_i64)
                    .and_then(|n| i32::try_from(n).ok())
                    .unwrap_or(1);
                def.settings = settings;
                fields.entry(bundle.to_string()).or_default().push(def);
                report.mapped("fields");
            }
            Outcome::Unmapped { kind, reason } => {
                report.unmapped(kind, &reason, &format!("{subject} ({source_type})"));
            }
        }
    }

    types
        .into_iter()
        .map(|(machine, mut item_type)| {
            let mut defs = fields.remove(&machine).unwrap_or_default();
            defs.sort_by(|a, b| a.field_name.cmp(&b.field_name));
            item_type.settings = serde_json::json!({
                "fields": defs
                    .iter()
                    .map(|d| serde_json::to_value(d).unwrap_or(Value::Null))
                    .collect::<Vec<_>>(),
            });
            report.mapped("item_types");
            item_type
        })
        .collect()
}

fn categories(configs: &Configs, report: &mut ReportBuilder) -> Vec<Category> {
    let mut out = Vec::new();
    for (name, data) in configs {
        let Some(fallback) = suffix(name, "taxonomy.vocabulary.") else {
            continue;
        };
        out.push(Category {
            id: text(data, "vid").unwrap_or_else(|| fallback.to_string()),
            label: text(data, "name").unwrap_or_else(|| fallback.to_string()),
            description: text(data, "description").filter(|d| !d.is_empty()),
            // Drupal computes hierarchy from the terms; allow the widest.
            hierarchy: 2,
            weight: data
                .get("weight")
                .and_then(PhpValue::as_i64)
                .and_then(|n| i16::try_from(n).ok())
                .unwrap_or(0),
            owner_type: None,
            owner_id: None,
        });
        report.mapped("categories");
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

fn roles(
    configs: &Configs,
    ids: &IdSpace,
    formats: &BTreeSet<String>,
    report: &mut ReportBuilder,
) -> Vec<RoleFile> {
    let kernel: BTreeSet<&str> = KERNEL_PERMISSIONS.iter().copied().collect();
    let mut out = Vec::new();
    for (name, data) in configs {
        let Some(fallback) = suffix(name, "user.role.") else {
            continue;
        };
        let id = text(data, "id").unwrap_or_else(|| fallback.to_string());
        let (uuid, machine_name, role_name) = match id.as_str() {
            "anonymous" => (
                well_known::ANONYMOUS_ROLE_ID,
                well_known::ANONYMOUS_MACHINE_NAME.to_string(),
                well_known::ANONYMOUS_ROLE_LABEL.to_string(),
            ),
            "authenticated" => (
                well_known::AUTHENTICATED_ROLE_ID,
                well_known::AUTHENTICATED_MACHINE_NAME.to_string(),
                well_known::AUTHENTICATED_ROLE_LABEL.to_string(),
            ),
            _ => (
                ids.id("role", &id),
                // Drupal's role id is already a machine name: kept as it is
                // when it fits ours, derived (and reported) when it does not.
                if crate::models::role::is_valid_machine_name(&id) {
                    id.clone()
                } else {
                    report.unmapped(
                        "role_machine_name_derived",
                        "role id is not a valid machine name here, one was derived from it",
                        &id,
                    );
                    crate::models::role::machine_name_from_label(&id)
                },
                text(data, "label").unwrap_or_else(|| id.clone()),
            ),
        };
        let mut kept = BTreeSet::new();
        let granted = data
            .get("permissions")
            .map(PhpValue::string_values)
            .unwrap_or_default();
        for permission in granted {
            if kernel.contains(permission.as_str()) {
                kept.insert(permission);
            } else if let Some(format) = permission.strip_prefix("use text format ") {
                if format == "plain_text" {
                    // Everyone may use plain text in Trovato.
                } else if formats.contains(format) {
                    kept.insert(format!("use {format}"));
                } else {
                    report.unmapped(
                        "permission_unmapped",
                        &format!(
                            "permission names a text format that was not carried over or does not exist: {permission}"
                        ),
                        &id,
                    );
                }
            } else {
                report.unmapped(
                    "permission_unmapped",
                    &format!("permission has no Trovato equivalent: {permission}"),
                    &id,
                );
            }
        }
        let is_admin = data.get("is_admin").and_then(PhpValue::as_bool) == Some(true);
        if is_admin {
            report.note(
                "admin_role",
                "an is_admin role carries over as a role with the every permission setting",
                &id,
            );
        }
        out.push(RoleFile {
            id: uuid,
            machine_name,
            name: role_name,
            created: FIXED_TIME.to_string(),
            permissions: kept.into_iter().collect(),
            is_admin,
        });
        report.mapped("roles");
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn is_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 32
        && value.chars().next().is_some_and(|c| c.is_ascii_lowercase())
        && value
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// Parse Drupal's `allowed_html` (`<a href hreflang> <em> <p class="x y">`)
/// into allowed tags and attributes by tag. A `*` wildcard or a name the
/// kernel refuses is returned as a problem.
pub fn parse_allowed_html(
    allowed: &str,
) -> (Vec<String>, BTreeMap<String, Vec<String>>, Vec<String>) {
    let mut tags = BTreeSet::new();
    let mut attributes: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut problems = Vec::new();
    for segment in allowed.split('<').skip(1) {
        let inner = segment.split('>').next().unwrap_or("");
        let mut tokens = Vec::new();
        let mut in_quote = false;
        let mut current = String::new();
        for c in inner.chars() {
            match c {
                '"' => {
                    in_quote = !in_quote;
                    current.push(c);
                }
                c if c.is_whitespace() && !in_quote => {
                    if !current.is_empty() {
                        tokens.push(std::mem::take(&mut current));
                    }
                }
                c => current.push(c),
            }
        }
        if !current.is_empty() {
            tokens.push(current);
        }
        let Some(tag) = tokens.first().map(|t| t.to_ascii_lowercase()) else {
            continue;
        };
        if tag == "script" || tag == "style" {
            problems.push(format!("<{tag}> can never be allowed"));
            continue;
        }
        if !is_name(&tag) {
            problems.push(format!("<{tag}> is not a tag name Trovato accepts"));
            continue;
        }
        tags.insert(tag.clone());
        for token in &tokens[1..] {
            let attr = token.split('=').next().unwrap_or("").to_ascii_lowercase();
            if token.contains('=') {
                // Trovato allows an attribute by name only, so a value
                // restriction cannot be kept; the attribute is left out
                // rather than widened to every value.
                problems.push(format!(
                    "attribute {attr:?} of <{tag}> is restricted to values, which Trovato cannot express"
                ));
            } else if tag == "a" && attr == "rel" {
                problems.push("attribute \"rel\" of <a> is set by the filter itself".to_string());
            } else if is_name(&attr) {
                attributes.entry(tag.clone()).or_default().insert(attr);
            } else {
                problems.push(format!("attribute {attr:?} of <{tag}> is not accepted"));
            }
        }
    }
    (
        tags.into_iter().collect(),
        attributes
            .into_iter()
            .map(|(k, v)| (k, v.into_iter().collect()))
            .collect(),
        problems,
    )
}

/// Filters Trovato handles itself.
const KNOWN_FILTERS: &[&str] = &[
    "filter_html",
    "filter_html_escape",
    "filter_url",
    "filter_autop",
];

/// Filters that only tidy or decorate markup, so a format that has them and
/// no sanitizer is a format without restrictions in the source too.
const BENIGN_FILTERS: &[&str] = &[
    "filter_htmlcorrector",
    "filter_align",
    "filter_caption",
    "filter_image_lazy_load",
    "editor_file_reference",
    "media_embed",
];

fn text_formats(configs: &Configs, report: &mut ReportBuilder) -> Vec<TextFormat> {
    let shipped = built_in();
    let mut out = Vec::new();
    for (name, data) in configs {
        let Some(fallback) = suffix(name, "filter.format.") else {
            continue;
        };
        let id = text(data, "format").unwrap_or_else(|| fallback.to_string());
        if data.get("status").and_then(PhpValue::as_bool) == Some(false) {
            report.unmapped(
                "text_format_unmapped",
                "text format is disabled in the source",
                &id,
            );
            continue;
        }
        if is_reserved(&id) {
            report.unmapped(
                "text_format_unmapped",
                "text format has a name a permission here takes; rename it in the source",
                &id,
            );
            continue;
        }
        let empty = PhpValue::Array(Vec::new());
        let filters = data.get("filters").unwrap_or(&empty);
        let enabled: BTreeMap<String, &PhpValue> = filters
            .items()
            .iter()
            .filter(|(_, f)| f.get("status").and_then(PhpValue::as_bool) == Some(true))
            .map(|(k, f)| (k.as_text(), f))
            .collect();

        let mut allowed_tags = Vec::new();
        let mut allowed_attributes = BTreeMap::new();
        let filter = if let Some(html) = enabled.get("filter_html") {
            let allowed = html
                .get("settings")
                .and_then(|s| s.get("allowed_html"))
                .and_then(PhpValue::as_str)
                .unwrap_or("");
            let (tags, attrs, problems) = parse_allowed_html(allowed);
            for problem in problems {
                report.unmapped(
                    "text_format_markup_unmapped",
                    &format!("allowed HTML entry dropped: {problem}"),
                    &id,
                );
            }
            allowed_tags = tags;
            allowed_attributes = attrs;
            FilterKind::Html
        } else if enabled.contains_key("filter_html_escape") {
            FilterKind::Escape
        } else {
            // No recognized sanitizer. Filters that only tidy markup are
            // harmless; any other may be what restricts the markup, and a
            // trusted format must not stand in for it.
            let unknown: Vec<&String> = enabled
                .keys()
                .filter(|k| {
                    !BENIGN_FILTERS.contains(&k.as_str()) && !KNOWN_FILTERS.contains(&k.as_str())
                })
                .collect();
            if !unknown.is_empty() {
                report.unmapped(
                    "text_format_unmapped",
                    "format has no recognized HTML filter and an unrecognized filter that may restrict markup",
                    &id,
                );
                for filter_id in unknown {
                    report.unmapped(
                        "filter_unmapped",
                        &format!("filter {filter_id} has no Trovato equivalent"),
                        &id,
                    );
                }
                continue;
            }
            FilterKind::None
        };
        if filter == FilterKind::Html && allowed_tags.is_empty() {
            report.unmapped(
                "text_format_unmapped",
                "filter_html allows no tag Trovato accepts",
                &id,
            );
            continue;
        }
        for filter_id in enabled.keys() {
            if !matches!(
                filter_id.as_str(),
                "filter_html" | "filter_html_escape" | "filter_url" | "filter_autop"
            ) {
                report.unmapped(
                    "filter_unmapped",
                    &format!("filter {filter_id} has no Trovato equivalent"),
                    &id,
                );
            }
        }
        if let Some(built) = shipped.iter().find(|f| f.format == id)
            && built.filter != filter
        {
            report.unmapped(
                "text_format_unmapped",
                "a built in Trovato format keeps its filter kind, and this one differs",
                &id,
            );
            continue;
        }
        out.push(TextFormat {
            format: id,
            name: text(data, "name").unwrap_or_else(|| fallback.to_string()),
            weight: data
                .get("weight")
                .and_then(PhpValue::as_i64)
                .and_then(|n| i32::try_from(n).ok())
                .unwrap_or(0),
            filter,
            allowed_tags,
            allowed_attributes,
            convert_newlines: enabled.contains_key("filter_autop"),
            convert_urls: enabled.contains_key("filter_url"),
        });
        report.mapped("text_formats");
    }
    out.sort_by(|a, b| a.format.cmp(&b.format));
    out
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    use crate::drupal::php::unserialize;

    #[test]
    fn allowed_html_with_attributes_and_quotes() {
        let (tags, attrs, problems) = parse_allowed_html(
            "<a href hreflang rel> <em> <p class=\"a b\" id> <* class> <script src> <H2>",
        );
        assert_eq!(tags, vec!["a", "em", "h2", "p"]);
        assert_eq!(attrs["a"], vec!["href", "hreflang"]);
        // A value restricted attribute is left out, never widened to any value.
        assert_eq!(attrs["p"], vec!["id"]);
        // The wildcard, script, the class value restriction and a link rel.
        assert_eq!(problems.len(), 4, "{problems:?}");
    }

    fn s(v: &str) -> String {
        format!("s:{}:\"{v}\";", v.len())
    }

    fn arr(pairs: &[(&str, String)]) -> String {
        let body: String = pairs.iter().map(|(k, v)| format!("{}{v}", s(k))).collect();
        format!("a:{}:{{{body}}}", pairs.len())
    }

    fn filter(status: bool, settings: String) -> String {
        arr(&[
            ("status", format!("b:{};", u8::from(status))),
            ("settings", settings),
        ])
    }

    fn format_config(id: &str, status: bool, filters: &[(&str, String)]) -> PhpValue {
        let blob = arr(&[
            ("format", s(id)),
            ("name", s(id)),
            ("status", format!("b:{};", u8::from(status))),
            ("weight", "i:0;".to_string()),
            ("filters", arr(filters)),
        ]);
        unserialize(blob.as_bytes()).unwrap()
    }

    fn role_config(id: &str, permissions: &[&str]) -> PhpValue {
        let list: Vec<(String, String)> = permissions
            .iter()
            .enumerate()
            .map(|(i, p)| (i.to_string(), s(p)))
            .collect();
        let body: String = list.iter().map(|(i, v)| format!("i:{i};{v}")).collect();
        let blob = arr(&[
            ("id", s(id)),
            ("label", s(id)),
            ("permissions", format!("a:{}:{{{body}}}", list.len())),
        ]);
        unserialize(blob.as_bytes()).unwrap()
    }

    fn built(configs: &Configs) -> (Structure, crate::drupal::report::Report) {
        let mut report = ReportBuilder::default();
        let out = build(configs, &IdSpace::new("k"), &mut report);
        (out, report.build("k"))
    }

    #[test]
    fn withheld_formats_grant_no_permission() {
        let mut configs = Configs::new();
        let sanitizer = filter(true, "a:0:{}".to_string());
        // A restricted full_html cannot become Trovato's trusted full_html.
        configs.insert(
            "filter.format.full_html".to_string(),
            format_config(
                "full_html",
                true,
                &[(
                    "filter_html",
                    filter(true, arr(&[("allowed_html", s("<p>"))])),
                )],
            ),
        );
        // Only an unrecognized filter stands between the markup and the page.
        configs.insert(
            "filter.format.custom".to_string(),
            format_config("custom", true, &[("my_sanitizer", sanitizer.clone())]),
        );
        // Disabled in the source.
        configs.insert(
            "filter.format.old".to_string(),
            format_config("old", false, &[("filter_autop", sanitizer)]),
        );
        configs.insert(
            "user.role.writer".to_string(),
            role_config(
                "writer",
                &[
                    "use text format full_html",
                    "use text format custom",
                    "use text format old",
                ],
            ),
        );
        let (out, report) = built(&configs);
        let names: Vec<&str> = out.text_formats.iter().map(|f| f.format.as_str()).collect();
        assert_eq!(names, Vec::<&str>::new());
        assert_eq!(out.roles.len(), 1);
        assert!(out.roles[0].permissions.is_empty(), "{:?}", out.roles[0]);
        assert_eq!(
            report
                .unmapped
                .iter()
                .filter(|e| e.kind == "permission_unmapped")
                .map(|e| e.count)
                .sum::<usize>(),
            3
        );
    }

    /// Carried over, a format `ai` would turn "use text format ai" into the
    /// permission that spends the site's AI key.
    #[test]
    fn a_format_named_like_a_kernel_permission_grants_nothing() {
        let mut configs = Configs::new();
        configs.insert(
            "filter.format.ai".to_string(),
            format_config("ai", true, &[]),
        );
        configs.insert(
            "user.role.writer".to_string(),
            role_config("writer", &["use text format ai"]),
        );
        let (out, report) = built(&configs);
        assert!(out.text_formats.is_empty(), "{:?}", out.text_formats);
        assert!(out.roles[0].permissions.is_empty(), "{:?}", out.roles[0]);
        assert!(
            report
                .unmapped
                .iter()
                .any(|e| e.kind == "text_format_unmapped")
        );
    }

    #[test]
    fn an_allowed_link_rel_does_not_break_validation() {
        let mut configs = Configs::new();
        configs.insert(
            "filter.format.basic_html".to_string(),
            format_config(
                "basic_html",
                true,
                &[(
                    "filter_html",
                    filter(
                        true,
                        arr(&[("allowed_html", s("<a href rel> <p class=\"x\">"))]),
                    ),
                )],
            ),
        );
        let (out, _) = built(&configs);
        let format = &out.text_formats[0];
        assert!(crate::content::text_format::validate(format, None).is_empty());
        assert!(!format.allowed_attributes.contains_key("p"));
    }

    #[test]
    fn an_unsafe_id_is_refused_before_any_write() {
        assert!(crate::drupal::render_yaml("role", "../x", &1).is_err());
        assert!(crate::drupal::render_yaml("role", "a/b", &1).is_err());
        assert!(crate::drupal::render_yaml("role", "", &1).is_err());
        assert!(crate::drupal::render_yaml("role", "ok_name-1", &1).is_ok());
    }
}
