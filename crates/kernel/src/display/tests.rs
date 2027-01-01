//! The display plan, tested with plain data: no database, no theme.

#![allow(clippy::unwrap_used, clippy::expect_used)]
// `FieldType::File` is deprecated for new fields; its values work for all of 1.x,
// and these tests are what hold that.
#![allow(deprecated)]

use serde_json::json;
use trovato_sdk::types::{FieldDefinition, FieldType};
use uuid::Uuid;

use super::lens::{LensConfig, ResolvedLens};
use super::plan::{Context, ItemData, Support, TraversalPath};
use super::tree::{LensNode, Prepared, Target};
use super::*;

fn item(
    id: Uuid,
    item_type: &str,
    fields: serde_json::Value,
    defs: Vec<FieldDefinition>,
) -> ItemData {
    ItemData {
        id: Some(id),
        item_type: item_type.to_string(),
        title: format!("Item {}", &id.to_string()[..4]),
        fields,
        definitions: defs,
        meta: Default::default(),
    }
}

fn plan(item: &ItemData, lens: &ResolvedLens, support: &Support) -> DisplayTree {
    let visibility = FieldVisibility::of_filtered(&item.fields);
    let context = Context::default();
    plan_display(&DisplayInput {
        item,
        lens,
        visibility: &visibility,
        locale: "en",
        support,
        context: &context,
        path: TraversalPath::starting_at(item.id),
    })
}

fn field_order(node: &LensNode) -> Vec<String> {
    node.fields().map(|f| f.field.clone()).collect()
}

/// **The field order bug.** The stored map is sorted by key (`serde_json`
/// without `preserve_order`); the plan walks the type's field order.
#[test]
fn an_item_plans_in_its_types_field_order_not_its_stored_key_order() {
    let defs = vec![
        FieldDefinition::new("zeta", FieldType::Text { max_length: None }).label("Zeta"),
        FieldDefinition::new("alpha", FieldType::Integer).label("Alpha"),
        FieldDefinition::new("mid", FieldType::TextLong).label("Mid"),
    ];
    let fields =
        json!({ "alpha": 1, "mid": { "value": "m", "format": "plain_text" }, "zeta": "z" });
    // The stored map really is alphabetical.
    let stored: Vec<&String> = fields.as_object().unwrap().keys().collect();
    assert_eq!(stored, ["alpha", "mid", "zeta"]);
    let item = item(Uuid::now_v7(), "t", fields, defs.clone());
    let lens = ResolvedLens::generated(lens::FULL, &defs);
    let tree = plan(&item, &lens, &Support::default());
    assert_eq!(field_order(&tree.lens), ["zeta", "alpha", "mid"]);
}

#[test]
fn a_configured_lens_orders_fields_its_own_way() {
    let defs = vec![
        FieldDefinition::new("a", FieldType::Integer),
        FieldDefinition::new("b", FieldType::Integer),
        FieldDefinition::new("c", FieldType::Integer),
    ];
    let item = item(Uuid::now_v7(), "t", json!({ "a": 1, "b": 2, "c": 3 }), defs);
    let config: LensConfig = serde_json::from_value(json!({
        "fields": [{ "field": "c" }, { "field": "a", "label": "hidden" }]
    }))
    .unwrap();
    let lens = ResolvedLens {
        lens: lens::FULL.into(),
        config,
        generated: false,
        version: 7,
    };
    let tree = plan(&item, &lens, &Support::default());
    assert_eq!(field_order(&tree.lens), ["c", "a"]);
}

#[test]
fn values_no_field_declares_follow_the_declared_ones_in_a_generated_lens() {
    let defs = vec![FieldDefinition::new("b", FieldType::Integer)];
    let item = item(
        Uuid::now_v7(),
        "t",
        json!({ "zz_old": "x", "b": 2, "aa_old": "y" }),
        defs.clone(),
    );
    let tree = plan(
        &item,
        &ResolvedLens::generated(lens::FULL, &defs),
        &Support::default(),
    );
    assert_eq!(field_order(&tree.lens), ["b", "aa_old", "zz_old"]);
}

#[test]
fn a_field_the_viewer_may_not_see_is_not_in_the_tree() {
    let defs = vec![
        FieldDefinition::new("public", FieldType::Text { max_length: None }),
        FieldDefinition::new("secret", FieldType::Text { max_length: None }),
    ];
    let item = item(
        Uuid::now_v7(),
        "t",
        json!({ "public": "p", "secret": "s" }),
        defs.clone(),
    );
    let lens = ResolvedLens::generated(lens::FULL, &defs);
    let visibility = FieldVisibility::allow(["public"]);
    let context = Context::default();
    let tree = plan_display(&DisplayInput {
        item: &item,
        lens: &lens,
        visibility: &visibility,
        locale: "en",
        support: &Support::default(),
        context: &context,
        path: TraversalPath::starting_at(item.id),
    });
    assert_eq!(field_order(&tree.lens), ["public"]);
    let json = serde_json::to_string(&tree).unwrap();
    assert!(!json.contains("\"s\""), "{json}");
}

#[test]
fn a_text_format_key_is_not_a_field() {
    let defs = vec![FieldDefinition::new("body", FieldType::TextLong)];
    let item = item(
        Uuid::now_v7(),
        "t",
        json!({ "body": { "value": "<b>x</b>", "format": "filtered_html" }, "body_format": "filtered_html" }),
        defs.clone(),
    );
    let tree = plan(
        &item,
        &ResolvedLens::generated(lens::FULL, &defs),
        &Support::default(),
    );
    assert_eq!(field_order(&tree.lens), ["body"]);
    let body = tree.lens.fields().next().unwrap();
    assert_eq!(body.look, "text_formatted");
    assert_eq!(
        body.values,
        Prepared::Formatted {
            html: "<b>x</b>".into()
        }
    );
}

#[test]
fn look_settings_reach_the_tree_normalised() {
    let defs = vec![FieldDefinition::new(
        "rel",
        FieldType::RecordReference("t".into()),
    )];
    let item = item(Uuid::now_v7(), "t", json!({ "rel": [] }), defs);
    let config: LensConfig = serde_json::from_value(json!({
        "fields": [{ "field": "rel", "look": "reference_lens", "settings": { "lens": "full", "junk": 1 } }]
    }))
    .unwrap();
    let lens = ResolvedLens {
        lens: lens::FULL.into(),
        config,
        generated: false,
        version: 1,
    };
    let tree = plan(&item, &lens, &Support::default());
    let node = tree.lens.fields().next().unwrap();
    assert_eq!(node.settings.get("lens"), Some(&json!("full")));
    assert!(!node.settings.contains_key("junk"));
}

/// A chain of items each referencing the next through `reference_lens`.
fn chain(ids: &[Uuid]) -> (Vec<FieldDefinition>, LensConfig, Support) {
    let defs = vec![
        FieldDefinition::new("name", FieldType::Text { max_length: None }).label("Name"),
        FieldDefinition::new("next", FieldType::RecordReference("node".into())).label("Next"),
    ];
    let config: LensConfig = serde_json::from_value(json!({
        "fields": [
            { "field": "name" },
            { "field": "next", "look": "reference_lens" }
        ]
    }))
    .unwrap();
    let mut support = Support::default();
    let resolved = ResolvedLens {
        lens: lens::FULL.into(),
        config: config.clone(),
        generated: false,
        version: 1,
    };
    support
        .lenses
        .insert(("node".into(), lens::FULL.into()), resolved);
    for (i, id) in ids.iter().enumerate() {
        let next = ids
            .get(i + 1)
            .map(|n| vec![n.to_string()])
            .unwrap_or_default();
        support.items.insert(
            *id,
            item(
                *id,
                "node",
                json!({ "name": format!("n{i}"), "next": next }),
                defs.clone(),
            ),
        );
    }
    (defs, config, support)
}

/// Content drawn inside a comment is drawn as content is anywhere else: nothing
/// of a list its look draws no list of, and the label of a text of spaces.
#[test]
fn content_nested_in_a_comment_is_drawn_as_content() {
    let defs = vec![
        FieldDefinition::new("marks", FieldType::Integer).label("Marks"),
        FieldDefinition::new("said", FieldType::Text { max_length: None }).label("Said"),
        FieldDefinition::new("name", FieldType::Text { max_length: None }).label("Name"),
    ];
    let page = item(
        Uuid::now_v7(),
        "page",
        json!({ "marks": [4, 2], "said": " ", "name": "Ash" }),
        defs,
    );
    let own = plan(
        &page,
        &ResolvedLens::generated(lens::FULL, &page.definitions),
        &Support::default(),
    );
    let mut support = Support::default();
    let id = page.id.unwrap();
    support.items.insert(id, page);

    let comment = item(
        Uuid::now_v7(),
        "comment",
        json!({ "next": [id.to_string()], "marks": [4, 2] }),
        vec![
            FieldDefinition::new("next", FieldType::RecordReference("page".into())),
            FieldDefinition::new("marks", FieldType::Integer).label("Marks"),
        ],
    );
    let config: LensConfig = serde_json::from_value(json!({
        "fields": [{ "field": "next", "look": "reference_lens" }, { "field": "marks" }]
    }))
    .unwrap();
    let lens = ResolvedLens {
        lens: lens::FULL.into(),
        config,
        generated: false,
        version: 1,
    };
    let visibility = FieldVisibility::of_filtered(&comment.fields);
    let context = Context {
        every_value: true,
        ..Context::default()
    };
    let tree = plan_display(&DisplayInput {
        item: &comment,
        lens: &lens,
        visibility: &visibility,
        locale: "en",
        support: &support,
        context: &context,
        path: TraversalPath::starting_at(comment.id),
    });
    assert_eq!(field_order(&tree.lens), ["next", "marks"]);
    let targets = next_targets(&tree.lens);
    let Target::Lens { node } = &targets[0] else {
        panic!("not drawn through a lens: {targets:?}");
    };
    assert_eq!(field_order(&own.lens), ["said", "name"]);
    assert_eq!(field_order(node), field_order(&own.lens));

    // A comment a field points at is drawn as a comment.
    support.items.get_mut(&id).unwrap().meta.comment = true;
    let tree = plan(&comment, &lens, &support);
    let targets = next_targets(&tree.lens);
    let Target::Lens { node } = &targets[0] else {
        panic!("not drawn through a lens: {targets:?}");
    };
    assert_eq!(field_order(node), ["marks", "name"]);
}

/// The targets of `node`'s `next` field.
fn next_targets(node: &LensNode) -> Vec<Target> {
    node.fields()
        .find(|f| f.field == "next")
        .map(|f| match &f.values {
            Prepared::Targets { targets } => targets.clone(),
            other => panic!("not targets: {other:?}"),
        })
        .unwrap_or_default()
}

#[test]
fn nested_lenses_stop_at_depth_three_with_a_linked_label() {
    let ids: Vec<Uuid> = (0..6).map(|_| Uuid::now_v7()).collect();
    let (_, config, support) = chain(&ids);
    let lens = ResolvedLens {
        lens: lens::FULL.into(),
        config,
        generated: false,
        version: 1,
    };
    let root = support.items[&ids[0]].clone();
    let tree = plan(&root, &lens, &support);

    // Depths 1, 2 and 3 are drawn through the lens; the item at depth 3
    // shows its reference as a linked label.
    let mut node = tree.lens.clone();
    for (depth, id) in ids.iter().enumerate().take(4).skip(1) {
        let targets = next_targets(&node);
        let Target::Lens { node: inner } = &targets[0] else {
            panic!("depth {depth} is not drawn through a lens: {targets:?}");
        };
        assert_eq!(inner.item_id, Some(*id));
        node = (**inner).clone();
    }
    let targets = next_targets(&node);
    assert_eq!(
        targets,
        [Target::Label {
            id: ids[4],
            title: support.items[&ids[4]].title.clone(),
            url: format!("/item/{}", ids[4]),
        }]
    );
}

#[test]
fn a_cycle_renders_the_reference_as_its_linked_label() {
    let a = Uuid::now_v7();
    let b = Uuid::now_v7();
    let (_, config, mut support) = chain(&[a, b]);
    // B references A back.
    support.items.get_mut(&b).unwrap().fields["next"] = json!([a.to_string()]);
    let lens = ResolvedLens {
        lens: lens::FULL.into(),
        config,
        generated: false,
        version: 1,
    };
    let root = support.items[&a].clone();
    let tree = plan(&root, &lens, &support);
    let targets = next_targets(&tree.lens);
    let Target::Lens { node: b_node } = &targets[0] else {
        panic!("B is not drawn through the lens");
    };
    assert_eq!(b_node.item_id, Some(b));
    assert_eq!(
        next_targets(b_node),
        [Target::Label {
            id: a,
            title: support.items[&a].title.clone(),
            url: format!("/item/{a}"),
        }]
    );
}

#[test]
fn a_target_the_viewer_may_not_view_contributes_nothing() {
    let a = Uuid::now_v7();
    let hidden = Uuid::now_v7();
    let (_, config, mut support) = chain(&[a]);
    support.items.get_mut(&a).unwrap().fields["next"] = json!([hidden.to_string()]);
    let lens = ResolvedLens {
        lens: lens::FULL.into(),
        config,
        generated: false,
        version: 1,
    };
    let root = support.items[&a].clone();
    let tree = plan(&root, &lens, &support);
    assert!(next_targets(&tree.lens).is_empty());
    let json = serde_json::to_string(&tree).unwrap();
    assert!(!json.contains(&hidden.to_string()), "{json}");
}

#[test]
fn the_plan_is_deterministic_and_its_key_covers_its_inputs() {
    let defs = vec![FieldDefinition::new("a", FieldType::Integer)];
    let one = item(Uuid::nil(), "t", json!({ "a": 1 }), defs.clone());
    let lens = ResolvedLens::generated(lens::FULL, &defs);
    let first = plan(&one, &lens, &Support::default());
    let second = plan(&one, &lens, &Support::default());
    assert_eq!(first, second);
    let two = item(Uuid::nil(), "t", json!({ "a": 2 }), defs);
    let key = |item: &ItemData| {
        let visibility = FieldVisibility::of_filtered(&item.fields);
        let context = Context::default();
        let support = Support::default();
        plan::cache_key(&DisplayInput {
            item,
            lens: &lens,
            visibility: &visibility,
            locale: "en",
            support: &support,
            context: &context,
            path: TraversalPath::starting_at(item.id),
        })
    };
    assert_eq!(key(&one), key(&one));
    assert_ne!(key(&one), key(&two));
    assert_eq!(first.cache_tags, ["lens:t.full"]);
}

#[test]
fn the_key_covers_the_text_formats_the_plan_filters_through() {
    let defs = vec![FieldDefinition::new("a", FieldType::TextLong)];
    let one = item(
        Uuid::nil(),
        "t",
        json!({ "a": { "value": "x", "format": "filtered_html" } }),
        defs.clone(),
    );
    let lens = ResolvedLens::generated(lens::FULL, &defs);
    let visibility = FieldVisibility::of_filtered(&one.fields);
    let context = Context::default();
    let support = Support::default();
    let material = plan::cache_key_material(&DisplayInput {
        item: &one,
        lens: &lens,
        visibility: &visibility,
        locale: "en",
        support: &support,
        context: &context,
        path: TraversalPath::starting_at(one.id),
    });
    assert_eq!(
        material["text_formats"],
        serde_json::to_value(&*crate::content::text_format::all()).unwrap()
    );
}

#[test]
fn a_nested_lens_adds_its_own_tag() {
    let a = Uuid::now_v7();
    let b = Uuid::now_v7();
    let (_, config, mut support) = chain(&[a, b]);
    // B is of another type, drawn through that type's own `full`.
    let b_item = support.items.get_mut(&b).unwrap();
    b_item.item_type = "other".into();
    let other = support.lenses[&("node".to_string(), lens::FULL.to_string())].clone();
    support
        .lenses
        .insert(("other".into(), lens::FULL.into()), other);
    let lens = ResolvedLens {
        lens: lens::FULL.into(),
        config,
        generated: false,
        version: 1,
    };
    let root = support.items[&a].clone();
    let tree = plan(&root, &lens, &support);
    assert_eq!(tree.cache_tags, ["lens:node.full", "lens:other.full"]);
}

#[test]
fn the_item_page_suggestions_keep_theme_overrides_first_at_each_level() {
    let id = Uuid::nil();
    assert_eq!(
        item_template_suggestions("blog", id),
        [
            format!("elements/item--blog--{id}"),
            format!("lens/full--blog--{id}"),
            "elements/item--blog".to_string(),
            "lens/full--blog".to_string(),
            "elements/item".to_string(),
            "lens/full".to_string(),
        ]
    );
}

/// Plan `fields` of a one-field type and draw that field without a theme.
fn draw_one(definition: FieldDefinition, value: serde_json::Value, support: &Support) -> String {
    let name = definition.field_name.clone();
    let defs = vec![definition];
    let item = item(Uuid::nil(), "t", json!({ name: value }), defs.clone());
    let tree = plan(&item, &ResolvedLens::generated(lens::FULL, &defs), support);
    let node = tree.lens.fields().next().expect("the field is planned");
    looks::draw_pure(node).expect("a pure look")
}

#[test]
fn a_telephone_dials_its_e164_form_when_it_has_one() {
    let html = draw_one(
        FieldDefinition::new("phone", FieldType::Telephone).label("Phone"),
        json!({"value": "+39 0583 123456", "e164": "+390583123456"}),
        &Support::default(),
    );
    assert!(
        html.contains("<a href=\"tel:+390583123456\">+39 0583 123456</a>"),
        "{html}"
    );
}

#[test]
fn a_national_telephone_dials_its_digits_without_a_country_prefix() {
    let html = draw_one(
        FieldDefinition::new("phone", FieldType::Telephone).label("Phone"),
        json!({"value": "0583 123456"}),
        &Support::default(),
    );
    assert!(
        html.contains("<a href=\"tel:0583123456\">0583 123456</a>"),
        "{html}"
    );
}

#[test]
fn any_other_file_is_a_link_named_by_its_filename_with_its_size() {
    let id = Uuid::now_v7();
    let mut support = Support::default();
    support.files.insert(
        id,
        json!({"url": "/files/p.pdf", "filename": "R&D <plan>.pdf", "mime": "application/pdf", "size": 2_621_440}),
    );
    let html = draw_one(
        FieldDefinition::new("doc", FieldType::File).label("Doc"),
        json!(id.to_string()),
        &support,
    );
    assert!(
        html.contains(
            "<a href=\"/files/p.pdf\" type=\"application/pdf\">R&amp;D &lt;plan&gt;.pdf</a> <span class=\"field__file-size\">(2.5 MB)</span>"
        ),
        "{html}"
    );
}

#[test]
fn a_file_named_twice_renders_twice_in_the_fields_order() {
    let a = Uuid::now_v7();
    let b = Uuid::now_v7();
    let missing = Uuid::now_v7();
    let mut support = Support::default();
    for (id, url) in [(a, "/files/a.pdf"), (b, "/files/b.pdf")] {
        support.files.insert(
            id,
            json!({"url": url, "filename": "f.pdf", "mime": "application/pdf", "size": 1}),
        );
    }
    let html = draw_one(
        FieldDefinition::new("docs", FieldType::File).label("Docs"),
        json!([
            a.to_string(),
            b.to_string(),
            missing.to_string(),
            a.to_string()
        ]),
        &support,
    );
    let order: Vec<&str> = html
        .match_indices("href=\"")
        .map(|(i, _)| &html[i + 6..i + 18])
        .collect();
    assert_eq!(
        order,
        ["/files/a.pdf", "/files/b.pdf", "/files/a.pdf"],
        "{html}"
    );
    assert!(!html.contains(&missing.to_string()), "{html}");
}

#[test]
fn an_unsaved_item_is_the_root_of_its_path() {
    let path = TraversalPath::starting_at(None);
    assert_eq!(path.depth(), 0);
    let below = path.enter(super::plan::Step::Item(Uuid::nil()));
    assert_eq!(below.depth(), 1);
}

#[test]
fn a_label_only_target_is_not_expanded() {
    let lens_target = Uuid::now_v7();
    let label_target = Uuid::now_v7();
    let defs = vec![
        FieldDefinition::new("deep", FieldType::RecordReference("node".into())),
        FieldDefinition::new("shallow", FieldType::RecordReference("node".into())),
    ];
    let config: LensConfig = serde_json::from_value(json!({
        "fields": [
            { "field": "deep", "look": "reference_lens" },
            { "field": "shallow", "look": "reference_label" }
        ]
    }))
    .unwrap();
    let resolved = ResolvedLens {
        lens: lens::FULL.into(),
        config,
        generated: false,
        version: 1,
    };
    let fields =
        json!({ "deep": [lens_target.to_string()], "shallow": [label_target.to_string()] });
    let wanted = load::targets_of(&resolved, &fields, &defs);
    assert_eq!(
        wanted,
        [
            load::Wanted {
                id: lens_target,
                lens: "full".into(),
                through_lens: true
            },
            load::Wanted {
                id: label_target,
                lens: "full".into(),
                through_lens: false
            },
        ]
    );
    // The generated default draws references through their template, so
    // it loads nothing.
    let generated = ResolvedLens::generated(lens::FULL, &defs);
    assert!(load::targets_of(&generated, &fields, &defs).is_empty());
}

/// The plan of `item` through `lens` as the page's first spread draws it:
/// asked to mark the page's first image.
fn plan_first(item: &ItemData, lens: &ResolvedLens, support: &Support) -> DisplayTree {
    let visibility = FieldVisibility::of_filtered(&item.fields);
    let context = Context {
        eager_first_image: true,
        ..Context::default()
    };
    plan_display(&DisplayInput {
        item,
        lens,
        visibility: &visibility,
        locale: "en",
        support,
        context: &context,
        path: TraversalPath::starting_at(item.id),
    })
}

fn lens_of(fields: serde_json::Value) -> ResolvedLens {
    ResolvedLens {
        lens: lens::FULL.into(),
        config: serde_json::from_value(json!({ "fields": fields })).unwrap(),
        generated: false,
        version: 1,
    }
}

/// The values of `node`'s field `field`.
fn values_of_field(node: &LensNode, field: &str) -> Vec<serde_json::Value> {
    match &node.fields().find(|f| f.field == field).unwrap().values {
        Prepared::Values { values } => values.clone(),
        Prepared::Empty => Vec::new(),
        other => panic!("not values: {other:?}"),
    }
}

/// **B478h.** The page's first image is the first image the plan draws,
/// wherever it is: a gallery's first thumbnail (its others stay lazy), an
/// image in a lens nested through a reference. An item that draws no image
/// marks none and says so, so a listing asks its next row.
#[test]
fn the_first_image_mark_reaches_galleries_and_nested_lenses() {
    let image = Uuid::now_v7();
    let mut support = Support::default();
    support.files.insert(
        image,
        json!({ "id": image.to_string(), "url": "/files/a.jpg", "path": "a.jpg", "mime": "image/jpeg" }),
    );
    let pics = vec![FieldDefinition::new("pics", FieldType::File).label("Pictures")];

    // A gallery: its first image only.
    let gallery = lens_of(json!([{ "field": "pics", "look": "image_gallery" }]));
    let shown = item(
        Uuid::now_v7(),
        "g",
        json!({ "pics": [image.to_string(), image.to_string()] }),
        pics.clone(),
    );
    let tree = plan_first(&shown, &gallery, &support);
    assert!(tree.eager_image);
    let images = values_of_field(&tree.lens, "pics")[0]["images"].clone();
    assert_eq!(images[0]["eager"], json!(true), "{images}");
    assert_eq!(images[0]["high_priority"], json!(true));
    assert_ne!(images[1]["eager"], json!(true), "{images}");

    // No image to draw: nothing marked, and the tree says so.
    let empty = item(Uuid::now_v7(), "g", json!({ "pics": [] }), pics.clone());
    assert!(!plan_first(&empty, &gallery, &support).eager_image);
    let single = lens_of(json!([{ "field": "pics", "look": "image" }]));
    assert!(!plan_first(&empty, &single, &support).eager_image);

    // An image in the lens a reference draws.
    let inner = Uuid::now_v7();
    support.items.insert(
        inner,
        item(
            inner,
            "node",
            json!({ "pics": [image.to_string()] }),
            pics.clone(),
        ),
    );
    support
        .lenses
        .insert(("node".into(), lens::FULL.into()), single.clone());
    let root = item(
        Uuid::now_v7(),
        "root",
        json!({ "next": [inner.to_string()] }),
        vec![FieldDefinition::new("next", FieldType::RecordReference("node".into())).label("Next")],
    );
    let refs = lens_of(json!([{ "field": "next", "look": "reference_lens" }]));
    let tree = plan_first(&root, &refs, &support);
    assert!(tree.eager_image);
    let Target::Lens { node } = &next_or_targets(&tree.lens, "next")[0] else {
        panic!("the reference is drawn through its lens");
    };
    assert_eq!(values_of_field(node, "pics")[0]["eager"], json!(true));
}

fn next_or_targets(node: &LensNode, field: &str) -> Vec<Target> {
    match &node.fields().find(|f| f.field == field).unwrap().values {
        Prepared::Targets { targets } => targets.clone(),
        other => panic!("not targets: {other:?}"),
    }
}
