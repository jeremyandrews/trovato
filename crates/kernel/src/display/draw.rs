//! Draw a planned tree: fill each field's and group's `html`.
//!
//! The plan decides; this only turns each node into markup, through its
//! look. The kernel looks are plain functions ([`super::looks::draw_pure`]);
//! the catalogue's template looks draw through `looks/<name>.html`, once per
//! value or once for all, and the kernel wraps what they draw with the
//! generic per field settings: the label where the lens puts it, the values
//! joined by a separator or as a list, nothing at all when there is nothing
//! to show (unless the lens says otherwise), the lens's class. Two kernel
//! looks draw through a theme template (`compound`, through
//! `elements/compound-section--<type>`, and `record_reference_template`,
//! through `elements/field--record-reference--<field>`). All of it needs
//! the theme engine, which is why drawing is its own step and not part of
//! the pure plan.

use super::lens::{GroupKind, LabelPosition};
use super::looks::{Draw, ValuesMode, escape};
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
    node.layout_html = plugin_layout(node, theme);
}

/// A plugin layout's drawing of `node`'s regions: its template, given the
/// lens with each field's and group's markup as a slot, its output cleaned
/// with the display policy and the slots put back ([`super::walls`]).
/// `None` for a kernel layout, and for a plugin layout whose template
/// fails (logged), which then draws as the kernel's region wrappers.
fn plugin_layout(node: &LensNode, theme: &ThemeEngine) -> Option<String> {
    let layout = node.layout.plugin_layout()?;
    let mut slots = super::walls::Slots::new();
    let mut slotted = node.clone();
    for region in &mut slotted.regions {
        for part in &mut region.items {
            match part {
                Part::Field { field } => field.html = slots.slot(std::mem::take(&mut field.html)),
                Part::Group { group } => {
                    group.html = slots.slot(std::mem::take(&mut group.html));
                    for field in &mut group.fields {
                        field.html = String::new();
                    }
                }
            }
        }
    }
    let mut context = tera::Context::new();
    context.insert("display", &serde_json::json!({ "lens": slotted }));
    match theme.tera().render(layout.template(), &context) {
        Ok(html) => Some(slots.clean(&html)),
        Err(e) => {
            tracing::warn!(layout = %layout.name(), error = ?e, "lens layout template failed; drawn as the kernel's regions");
            None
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
            _ => template_look(field, theme.tera()),
        },
    };
    if field.html.is_empty() && !field.hide_empty {
        let kind = format!(" field--look-{}", field.look);
        field.html = format!(
            "{}{}</div>",
            super::looks::open(field, &kind),
            super::looks::label(field, &crate::i18n::data_html(&field.label), "")
        );
    }
}

/// The template looks whose values read as text in a line, joined by a
/// comma unless the lens says otherwise; every other look's values follow
/// one another as they are.
const INLINE_LOOKS: &[&str] = &[
    "text_trimmed",
    "text_linked",
    "number",
    "number_compact",
    "percent",
    "currency",
    "boolean_label",
    "date",
    "date_custom",
    "date_relative",
    "date_iso",
    "datetime",
    "date_range",
    "contact_plain",
    "list_key",
    "image_url",
    "reference_id",
    "category_label",
    "category_link",
];

/// A template look: `looks/<name>.html` (as the theme overrides it) drawn
/// once per value, or once for all values, then wrapped. A template that
/// fails draws nothing for that value, with a warning.
pub fn template_look(field: &FieldNode, tera: &tera::Tera) -> String {
    let Some(look) = super::looks::find(&field.look) else {
        return String::new();
    };
    if look.draw() != Draw::Template {
        return String::new();
    }
    let Prepared::Values { values } = &field.values else {
        return String::new();
    };
    if values.is_empty() {
        return String::new();
    }
    // Every setting the look declares is in the template's context: the
    // stored value, else its default, else null, so a template never reads
    // an undefined setting.
    let mut settings: serde_json::Map<String, serde_json::Value> = look
        .schema()
        .settings()
        .iter()
        .map(|s| (s.name.clone(), serde_json::Value::Null))
        .collect();
    settings.extend(look.schema().defaults());
    settings.extend(field.settings.clone());
    let render = |values: &[serde_json::Value]| -> Option<String> {
        let mut context = tera::Context::new();
        context.insert(
            "display",
            &serde_json::json!({
                "values": values,
                "settings": settings,
                "field": field.field,
                "label": field.label,
                "look": field.look,
            }),
        );
        match tera.render(look.template(), &context) {
            // Tera's escaper writes `/` as `&#x2F;`, which HTML reads as
            // `/`; a slash needs no escape, so links print as they read. A
            // stored `&#x2F;` was escaped to `&amp;#x2F;` and is untouched.
            // A plugin's look passes the display policy as well: its
            // template is linted at load, and this is the second wall
            // (`docs/design/display.md`, section 8).
            Ok(html) if look.plugin().is_some() => Some(crate::content::FilterPipeline::sanitize(
                crate::content::Policy::Display,
                html.trim(),
            )),
            Ok(html) => Some(html.trim().replace("&#x2F;", "/")),
            Err(e) => {
                tracing::warn!(look = %field.look, field = %field.field, error = ?e, "look template failed; value left out");
                None
            }
        }
    };
    let items: Vec<String> = match look.values() {
        ValuesMode::Each => values
            .iter()
            .filter_map(|v| render(std::slice::from_ref(v)))
            .filter(|h| !h.is_empty())
            .collect(),
        ValuesMode::All => render(values)
            .into_iter()
            .filter(|h| !h.is_empty())
            .collect(),
    };
    if items.is_empty() {
        return String::new();
    }
    let separator = if INLINE_LOOKS.contains(&field.look.as_str()) {
        ", "
    } else {
        ""
    };
    let label_separator = match field.label_position {
        LabelPosition::Inline | LabelPosition::VisuallyHidden => " ",
        _ => "",
    };
    format!(
        "{}{}{}</div>",
        super::looks::open(field, &format!(" field--look-{}", escape(&field.look))),
        super::looks::label(
            field,
            &crate::i18n::data_html(&field.label),
            label_separator
        ),
        super::looks::join(field, &items, separator)
    )
}

fn looks_draw(field: &FieldNode) -> Option<String> {
    super::looks::draw_pure(field)
}

/// A group: its fields' HTML in its wrapper. A `tabs` or `accordion` group
/// is a headed section that names its behaviour, which is how either reads
/// without script.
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
    // The group label a lightbox image inside it shows above its caption
    // (`static/js/behaviours/lightbox.js`), from the plan, not the page.
    let lightbox_group = if group.label.trim().is_empty() {
        String::new()
    } else {
        format!(" data-lightbox-group=\"{}\"", escape(&group.label))
    };
    match group.kind {
        GroupKind::Details => format!(
            "<details class=\"lens-group lens-group--{kind} lens-group-{name}\"{lightbox_group}{}><summary class=\"lens-group__label\">{label}</summary>{fields}</details>",
            if group.open { " open" } else { "" }
        ),
        _ => {
            let level = group.heading_level.clamp(2, 6);
            // A `tabs` or `accordion` group names its behaviour, which turns
            // the headed section into a tab or a disclosure.
            let behaviour = match group.kind {
                GroupKind::Tabs => " data-behaviour=\"tabs\"",
                GroupKind::Accordion => " data-behaviour=\"accordion\"",
                _ => "",
            };
            format!(
                "<section class=\"lens-group lens-group--{kind} lens-group-{name}\"{lightbox_group}{behaviour}><h{level} class=\"lens-group__label\">{label}</h{level}>{fields}</section>"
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
