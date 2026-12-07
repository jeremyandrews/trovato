//! Draw a planned tree: fill each field's and group's `html`.
//!
//! The plan decides; this only turns each node into markup, through its
//! look. Most looks are plain functions ([`super::looks::draw_pure`]); the
//! two that draw through a theme template (`compound`, through
//! `elements/compound-section--<type>`, and `record_reference_template`,
//! through `elements/field--record-reference--<field>`) need the theme
//! engine, which is why drawing is its own step and not part of the pure
//! plan.

use super::lens::GroupKind;
use super::looks::escape;
use super::tree::{DisplayTree, FieldNode, GroupNode, LensNode, Part, Prepared, Target};
use crate::theme::ThemeEngine;

/// Draw every field and group of `tree`.
pub fn draw(tree: &mut DisplayTree, theme: &ThemeEngine) {
    draw_lens(&mut tree.lens, theme);
}

/// Draw every field and group of `node`, nested lenses first.
pub fn draw_lens(node: &mut LensNode, theme: &ThemeEngine) {
    for region in &mut node.regions {
        for part in &mut region.items {
            match part {
                Part::Field { field } => draw_field(field, theme),
                Part::Group { group } => {
                    for field in &mut group.fields {
                        draw_field(field, theme);
                    }
                    group.html = group_html(group);
                }
            }
        }
    }
}

/// Draw one field through its look.
pub fn draw_field(field: &mut FieldNode, theme: &ThemeEngine) {
    if let Prepared::Targets { targets } = &mut field.values {
        for target in targets.iter_mut() {
            if let Target::Lens { node } = target {
                draw_lens(node, theme);
            }
        }
    }
    field.html = match looks_draw(field) {
        Some(html) => html,
        None => match field.look.as_str() {
            "compound" => compound(field, theme),
            "record_reference_template" => record_reference(field, theme),
            _ => String::new(),
        },
    };
}

fn looks_draw(field: &FieldNode) -> Option<String> {
    super::looks::draw_pure(field)
}

/// A group: its fields' HTML in its wrapper. A `tabs` or `accordion` group
/// is a headed section until those behaviours ship, which is how either
/// reads without script.
fn group_html(group: &GroupNode) -> String {
    let fields: String = group.fields.iter().map(|f| f.html.as_str()).collect();
    if fields.is_empty() {
        return String::new();
    }
    let kind = match group.kind {
        GroupKind::Section => "section",
        GroupKind::Details => "details",
        GroupKind::Tabs => "tabs",
        GroupKind::Accordion => "accordion",
    };
    let label = crate::i18n::data_html(&group.label);
    let name = escape(&group.name);
    match group.kind {
        GroupKind::Details => format!(
            "<details class=\"lens-group lens-group--{kind} lens-group-{name}\"{}><summary class=\"lens-group__label\">{label}</summary>{fields}</details>",
            if group.open { " open" } else { "" }
        ),
        _ => {
            let level = group.heading_level.clamp(2, 6);
            format!(
                "<section class=\"lens-group lens-group--{kind} lens-group-{name}\"><h{level} class=\"lens-group__label\">{label}</h{level}>{fields}</section>"
            )
        }
    }
}

/// `compound`: each section through `elements/compound-section--<type>`,
/// else `elements/compound-section`, else a plain wrapper.
fn compound(field: &FieldNode, theme: &ThemeEngine) -> String {
    let Prepared::Sections { sections } = &field.values else {
        return String::new();
    };
    let mut html = String::new();
    for section in sections {
        let suggestions = [
            format!("elements/compound-section--{}", section.section_type),
            "elements/compound-section".to_string(),
        ];
        let refs: Vec<&str> = suggestions.iter().map(String::as_str).collect();
        let template = theme
            .resolve_template(&refs)
            .unwrap_or_else(|| "elements/compound-section.html".to_string());
        let mut context = tera::Context::new();
        context.insert("section_data", &section.data);
        context.insert("section_type", &section.section_type);
        context.insert("section_body", &section.body);
        html.push_str(
            &theme
                .tera()
                .render(&template, &context)
                .unwrap_or_else(|_| {
                    format!(
                        "<div class=\"compound-section compound-section--{}\">{}</div>",
                        escape(&section.section_type),
                        section.body
                    )
                }),
        );
    }
    html
}

/// `record_reference_template`: the field's viewable targets through
/// `elements/field--record-reference--<field>`, else
/// `elements/field--record-reference`. Nothing when there is no target or
/// no template; a failed template is logged and draws nothing.
fn record_reference(field: &FieldNode, theme: &ThemeEngine) -> String {
    let Prepared::References { refs, image_style } = &field.values else {
        return String::new();
    };
    if refs.is_empty() {
        return String::new();
    }
    let safe_name: String = field
        .field
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    let suggestions = [
        format!("elements/field--record-reference--{safe_name}"),
        "elements/field--record-reference".to_string(),
    ];
    let refs_names: Vec<&str> = suggestions.iter().map(String::as_str).collect();
    let Some(template) = theme.resolve_template(&refs_names) else {
        return String::new();
    };
    let mut context = tera::Context::new();
    context.insert("field_name", &field.field);
    context.insert("label", &field.label);
    context.insert("refs", refs);
    context.insert("image_style", image_style);
    theme
        .tera()
        .render(&template, &context)
        .unwrap_or_else(|e| {
            tracing::warn!(field = %field.field, error = %e, "failed to render a reference field");
            String::new()
        })
}
