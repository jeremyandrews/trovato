//! Pietra (`themes/pietra`), the family journal: it loads whole within its
//! font budget, every story names its writer with an avatar, a story's lead
//! photo shows once, and comments and the reply form say whose words they
//! answer.

use serde_json::{Value, json};

use super::settings::{Density, FeaturedImages, HeaderStyle, PostList, font_kb};
use super::shipped_tests::{render, render_with, shipped};

/// The lens templates a story is drawn through: in a `full` list, and on
/// its own page (a blog post's has a template of its own in the kernel).
const STORY_TEMPLATES: [&str; 3] = [
    "lens/full--in-list.html",
    "lens/full.html",
    "lens/full--blog.html",
];

const PHOTO: &str =
    "<figure class=\"look-image\"><img src=\"/files/a.jpg\" alt=\"A farmhouse at dawn\"></figure>";

fn field(name: &str, look: &str, html: &str) -> Value {
    json!({ "kind": "field", "field": { "field": name, "look": look, "html": html } })
}

/// A story drawn by `template`, its lens holding `fields` in order in a
/// `stack`.
fn story(template: &str, fields: Vec<Value>, author: Value) -> String {
    story_with(template, "stack", fields, json!({ "author": author }))
}

/// [`story`] with the lens `layout` and `extra` context.
fn story_with(template: &str, layout: &str, fields: Vec<Value>, extra: Value) -> String {
    let mut context = json!({
        "item": { "type": "demo_post", "title": "We bought a ruin", "url": "/item/1", "created": 1_676_147_400 },
        "author": null,
        "display": { "page_heading": false, "lens": { "layout": layout, "regions": [
            { "name": "body", "items": fields },
        ] } },
        "plugin_output": "",
    });
    context
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    render("pietra", template, context)
}

#[test]
fn pietra_loads_with_its_options_palettes_and_font_budget() {
    let pietra = shipped("pietra");
    let schema = &pietra.schema;
    let palettes: Vec<&str> = schema.palettes.iter().map(|p| p.id.as_str()).collect();
    assert_eq!(palettes, ["travertino", "cotto", "oliveto"]);
    let options = &schema.options;
    assert_eq!(
        options.post_list,
        [PostList::Full, PostList::Cards, PostList::Titles]
    );
    assert_eq!(
        options.header_style,
        [HeaderStyle::Centered, HeaderStyle::Photo]
    );
    assert!(options.sidebar.is_empty(), "one column, no sidebar option");
    assert_eq!(
        options.featured_images,
        [FeaturedImages::On, FeaturedImages::Off]
    );
    let d = &schema.defaults;
    assert_eq!(d.density, Density::Airy);
    let kb = font_kb(d.font_heading, d.font_body, schema.font_code);
    assert!(
        kb > 0 && kb <= schema.font_budget_kb,
        "{kb} KB against {}",
        schema.font_budget_kb
    );
}

#[test]
fn the_byline_shows_the_avatar_then_the_writer_and_the_date() {
    let marta = json!({ "name": "Marta Bellandi", "url": "/user/1" });
    for template in STORY_TEMPLATES {
        let html = story(template, vec![], marta.clone());
        let mut at = 0;
        for part in [
            "<h",
            "We bought a ruin",
            "class=\"byline\"",
            "<span class=\"avatar\" aria-hidden=\"true\">MB</span>",
            "<a href=\"/user/1\">Marta Bellandi</a>",
            "datetime=\"2023-02-11\"",
        ] {
            at += html[at..]
                .find(part)
                .unwrap_or_else(|| panic!("{template}: {part} after byte {at}: {html}"));
        }
    }
    let html = story(STORY_TEMPLATES[0], vec![], json!({ "name": "Rosa" }));
    assert!(
        html.contains(">R</span><span class=\"byline__name\">Rosa</span>"),
        "{html}"
    );
}

#[test]
fn the_lead_photo_is_field_image_above_the_title_and_never_twice() {
    let body = field(
        "field_body",
        "text_formatted",
        "<p>There, it is written down.</p>",
    );
    for template in STORY_TEMPLATES {
        let html = story(
            template,
            vec![field("field_image", "image", PHOTO), body.clone()],
            Value::Null,
        );
        assert_eq!(html.matches("<img").count(), 1, "{template}: {html}");
        let photo = html
            .find("class=\"story__photo\"")
            .unwrap_or_else(|| panic!("{html}"));
        assert!(
            photo < html.find("We bought a ruin").unwrap(),
            "photo above the title: {html}"
        );

        let in_body = field(
            "field_body",
            "text_formatted",
            &format!("<p>Words.</p>{PHOTO}"),
        );
        let html = story(template, vec![in_body], Value::Null);
        assert!(
            !html.contains("story__photo"),
            "{template}: no lead photo slot: {html}"
        );
        assert_eq!(html.matches("<img").count(), 1, "{template}: {html}");

        // Another layout keeps the photo in its own region.
        let html = story_with(
            template,
            "two_column",
            vec![field("field_image", "image", PHOTO), body.clone()],
            json!({}),
        );
        assert!(!html.contains("story__photo"), "{template}: {html}");
        assert!(
            html.contains("lens-layout--two_column"),
            "{template}: {html}"
        );
        assert_eq!(html.matches("<img").count(), 1, "{template}: {html}");
    }
}

#[test]
fn a_story_page_shows_its_read_count() {
    let html = story_with(
        "lens/full.html",
        "stack",
        vec![],
        json!({ "view_count": 3 }),
    );
    assert!(html.contains(">3 reads</p>"), "{html}");
}

#[test]
fn each_comment_carries_its_writers_initials() {
    let html = render(
        "pietra",
        "elements/comments.html",
        json!({
            "total": 1, "item_id": "i1", "can_reply": false, "comment_outcome": "", "can_comment": false,
            "comments_open": true, "user_logged_in": true, "comment_page": 1, "comment_pages": 1, "current_path": "/item/i1",
            "comments": [{ "id": "c1", "depth": 0, "author_name": "Nonna Rosa", "created": 1_764_000_000,
                           "body_html": "<p>Brava.</p>", "replies_follow": false, "lists_closed": 0 }],
        }),
    );
    let avatar = html
        .find("<span class=\"avatar\" aria-hidden=\"true\">NR</span>")
        .unwrap_or_else(|| panic!("{html}"));
    assert!(
        avatar < html.find("comment__heading").unwrap(),
        "at the inline start: {html}"
    );
}

#[test]
fn the_reply_form_is_labelled_reply_to_the_writer() {
    let html = render_with(
        "pietra",
        "comment-page.html",
        json!({
            "mode": "reply", "page_title": "Reply to comment", "item_title": "The roof is on", "item_path": "/item/1",
            "comment": { "id": "c1", "author_name": "Nonna Rosa", "created": 1_764_000_000, "body_html": "<p>Brava.</p>" },
            "comment_form": "<form class=\"comment-form\"></form>",
        }),
        |tera| {
            tera.add_raw_template("page.html", "{% block page_body %}{% endblock page_body %}")
                .unwrap();
        },
    );
    assert!(
        html.contains("<h1 id=\"comment-page-title\">Reply to Nonna Rosa</h1>"),
        "{html}"
    );
    let form = html.find("<form").unwrap();
    let label = html
        .find("aria-labelledby=\"comment-page-title\"")
        .unwrap_or_else(|| panic!("{html}"));
    assert!(label < form, "{html}");
}
