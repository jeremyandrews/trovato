//! Pietra (`themes/pietra`), the family journal: it loads whole within its
//! font budget, every story names its writer with an avatar, a story's lead
//! photo shows once, and comments and the reply form say whose words they
//! answer.

fn pietra_root() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Pietra as discovery loads it, with no shipped theme refused.
fn pietra_theme() -> super::registry::ThemeInfo {
    let (themes, refused) =
        super::registry::discover_with_refusals(&[pietra_root().join("themes")]);
    assert!(refused.is_empty(), "{refused:?}");
    themes
        .into_iter()
        .find(|t| t.machine_name == "pietra")
        .unwrap_or_else(|| panic!("themes/pietra"))
}

/// The templates Pietra draws with, built once a process: building an
/// engine discovers every theme and checks every palette, which a test
/// rendering several templates would otherwise pay each time.
static PIETRA_TERA: std::sync::LazyLock<tera::Tera> = std::sync::LazyLock::new(|| {
    let stock = pietra_root().join("templates");
    let (themes, _) = super::registry::discover_with_refusals(&[pietra_root().join("themes")]);
    let engine = super::ThemeEngine::new(std::slice::from_ref(&stock), None, Default::default())
        .unwrap()
        .with_themes(themes, std::slice::from_ref(&stock), None);
    engine.set_active(super::ActiveThemes {
        default: "pietra".into(),
        admin: "stock".into(),
    });
    assert_eq!(engine.active().default, "pietra", "pietra is not refused");
    // Outside a request's render scope every render is stock.
    pietra_runtime().block_on(super::scope_request("/", async { engine.tera().clone() }))
});

/// `template` drawn by Pietra.
fn pietra_render(template: &str, context: serde_json::Value) -> String {
    pietra_draw(&PIETRA_TERA, template, context)
}

/// [`pietra_render`], with `adjust` first changing a copy of Pietra's
/// templates.
fn pietra_render_with(
    template: &str,
    context: serde_json::Value,
    adjust: impl FnOnce(&mut tera::Tera),
) -> String {
    let mut tera = PIETRA_TERA.clone();
    adjust(&mut tera);
    pietra_draw(&tera, template, context)
}

fn pietra_draw(tera: &tera::Tera, template: &str, context: serde_json::Value) -> String {
    let context = tera::Context::from_value(context).unwrap();
    pietra_runtime()
        .block_on(super::scope_request("/", async {
            tera.render(template, &context).unwrap()
        }))
        .replace("&#x2F;", "/")
}

fn pietra_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
}

/// The lens templates a story is drawn through: in a `full` list, and on
/// its own page (a blog post's has a template of its own in the kernel).
const PIETRA_STORY_TEMPLATES: [&str; 3] = [
    "lens/full--in-list.html",
    "lens/full.html",
    "lens/full--blog.html",
];

const PIETRA_PHOTO: &str =
    "<figure class=\"look-image\"><img src=\"/files/a.jpg\" alt=\"A farmhouse at dawn\"></figure>";

fn pietra_field(name: &str, look: &str, html: &str) -> serde_json::Value {
    serde_json::json!({ "kind": "field", "field": { "field": name, "look": look, "html": html } })
}

/// A story drawn by `template`, its lens holding `fields` in order in a
/// `stack`.
fn pietra_story(
    template: &str,
    fields: Vec<serde_json::Value>,
    author: serde_json::Value,
) -> String {
    pietra_story_with(
        template,
        "stack",
        fields,
        serde_json::json!({ "author": author }),
    )
}

/// [`pietra_story`] with the lens `layout` and `extra` context.
fn pietra_story_with(
    template: &str,
    layout: &str,
    fields: Vec<serde_json::Value>,
    extra: serde_json::Value,
) -> String {
    let mut context = serde_json::json!({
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
    pietra_render(template, context)
}

#[test]
fn pietra_loads_with_its_options_palettes_and_font_budget() {
    let pietra = pietra_theme();
    let schema = &pietra.schema;
    let palettes: Vec<&str> = schema.palettes.iter().map(|p| p.id.as_str()).collect();
    assert_eq!(palettes, ["travertino", "cotto", "oliveto"]);
    let options = &schema.options;
    assert_eq!(
        options.post_list,
        [
            super::settings::PostList::Full,
            super::settings::PostList::Cards,
            super::settings::PostList::Titles
        ]
    );
    assert_eq!(
        options.header_style,
        [
            super::settings::HeaderStyle::Centered,
            super::settings::HeaderStyle::Photo
        ]
    );
    assert!(options.sidebar.is_empty(), "one column, no sidebar option");
    assert_eq!(
        options.featured_images,
        [
            super::settings::FeaturedImages::On,
            super::settings::FeaturedImages::Off
        ]
    );
    let d = &schema.defaults;
    assert_eq!(d.density, super::settings::Density::Airy);
    let kb = super::settings::font_kb(d.font_heading, d.font_body, schema.font_code);
    assert!(
        kb > 0 && kb <= schema.font_budget_kb,
        "{kb} KB against {}",
        schema.font_budget_kb
    );
}

#[test]
fn the_byline_shows_the_avatar_then_the_writer_and_the_date() {
    let marta = serde_json::json!({ "name": "Marta Bellandi", "url": "/user/1" });
    for template in PIETRA_STORY_TEMPLATES {
        let html = pietra_story(template, vec![], marta.clone());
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
    let html = pietra_story(
        PIETRA_STORY_TEMPLATES[0],
        vec![],
        serde_json::json!({ "name": "Rosa" }),
    );
    assert!(
        html.contains(">R</span><span class=\"byline__name\">Rosa</span>"),
        "{html}"
    );
}

#[test]
fn the_lead_photo_is_field_image_above_the_title_and_never_twice() {
    let body = pietra_field(
        "field_body",
        "text_formatted",
        "<p>There, it is written down.</p>",
    );
    for template in PIETRA_STORY_TEMPLATES {
        let html = pietra_story(
            template,
            vec![
                pietra_field("field_image", "image", PIETRA_PHOTO),
                body.clone(),
            ],
            serde_json::Value::Null,
        );
        assert_eq!(html.matches("<img").count(), 1, "{template}: {html}");
        assert!(
            !html.contains("demo_post"),
            "{template}: no content type in a class: {html}"
        );
        let photo = html
            .find("class=\"story__photo\"")
            .unwrap_or_else(|| panic!("{html}"));
        assert!(
            photo < html.find("We bought a ruin").unwrap(),
            "photo above the title: {html}"
        );

        let in_body = pietra_field(
            "field_body",
            "text_formatted",
            &format!("<p>Words.</p>{PIETRA_PHOTO}"),
        );
        let html = pietra_story(template, vec![in_body], serde_json::Value::Null);
        assert!(
            !html.contains("story__photo"),
            "{template}: no lead photo slot: {html}"
        );
        assert_eq!(html.matches("<img").count(), 1, "{template}: {html}");

        // Another layout keeps the photo in its own region.
        let html = pietra_story_with(
            template,
            "two_column",
            vec![
                pietra_field("field_image", "image", PIETRA_PHOTO),
                body.clone(),
            ],
            serde_json::json!({}),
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
fn a_story_in_a_list_ends_with_a_link_to_its_comments() {
    let body = pietra_field("field_body", "text_formatted", "<p>Words.</p>");
    let html = pietra_story_with(
        PIETRA_STORY_TEMPLATES[0],
        "stack",
        vec![body.clone()],
        serde_json::json!({ "item": { "type": "demo_post", "title": "We bought a ruin", "url": "/item/1", "comment_count": 3 } }),
    );
    let link = html
        .find("<p class=\"story__comments\"><a href=\"/item/1#comments\">Comments (3)</a></p>")
        .unwrap_or_else(|| panic!("{html}"));
    assert!(
        link > html.find("Words.").unwrap(),
        "after the words: {html}"
    );
    for none in [serde_json::json!(0), serde_json::Value::Null] {
        let html = pietra_story_with(
            PIETRA_STORY_TEMPLATES[0],
            "stack",
            vec![body.clone()],
            serde_json::json!({ "item": { "type": "demo_post", "title": "We bought a ruin", "url": "/item/1", "comment_count": none } }),
        );
        assert!(!html.contains("story__comments"), "{html}");
    }
}

#[test]
fn a_story_page_shows_its_read_count() {
    let html = pietra_story_with(
        "lens/full.html",
        "stack",
        vec![],
        serde_json::json!({ "view_count": 3 }),
    );
    assert!(html.contains(">3 reads</p>"), "{html}");
}

#[test]
fn each_comment_carries_its_writers_initials() {
    let html = pietra_render(
        "elements/comments.html",
        serde_json::json!({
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
    let html = pietra_render_with(
        "comment-page.html",
        serde_json::json!({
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
    // The form sits inside the section the heading names, and nothing else
    // is in that section.
    let section = html
        .find("<section class=\"comment-page__form\" aria-labelledby=\"comment-page-title\">")
        .unwrap_or_else(|| panic!("{html}"));
    let inside = &html[section..];
    let inside = &inside[..inside.find("</section>").unwrap()];
    assert!(
        inside.contains("<form class=\"comment-form\"></form>"),
        "{html}"
    );
    assert_eq!(html.matches("<form").count(), 1, "{html}");
}

/// The thread with a reply at each depth from 0 to 4, each answering the
/// one before, by the writers in `names`.
fn pietra_thread(names: [&str; 5]) -> String {
    let comments: Vec<serde_json::Value> = names
        .iter()
        .enumerate()
        .map(|(depth, name)| {
            serde_json::json!({
                "id": format!("c{depth}"), "depth": depth, "author_name": name, "created": 1_764_000_000,
                "body_html": "<p>Brava.</p>", "replies_follow": depth < 4, "lists_closed": if depth == 4 { 4 } else { 0 },
                "in_reply_to": depth.checked_sub(1).map(|parent| names[parent]),
            })
        })
        .collect();
    pietra_render(
        "elements/comments.html",
        serde_json::json!({
            "total": 5, "item_id": "i1", "can_reply": false, "comment_outcome": "", "can_comment": false,
            "comments_open": true, "user_logged_in": true, "comment_page": 1, "comment_pages": 1, "current_path": "/item/i1",
            "comments": comments,
        }),
    )
}

#[test]
fn a_reply_at_depths_one_to_three_says_whom_it_answers_for_a_phone() {
    let html = pietra_thread([
        "Nonna Rosa",
        "Marta Bellandi",
        "Luca Bellandi",
        "Bruno",
        "Elena",
    ]);
    for (depth, parent) in [
        (1, "Nonna Rosa"),
        (2, "Marta Bellandi"),
        (3, "Luca Bellandi"),
    ] {
        let start = html
            .find(&format!("id=\"comment-c{depth}\""))
            .unwrap_or_else(|| panic!("{html}"));
        let article = &html[start..];
        let article = &article[..article.find("</article>").unwrap()];
        let line = article
            .find(&format!(
                "<p class=\"comment__in-reply-to comment__in-reply-to--near\">In reply to {parent}</p>"
            ))
            .unwrap_or_else(|| panic!("depth {depth}: {article}"));
        assert!(
            line < article.find("comment__body").unwrap(),
            "above the body: {article}"
        );
    }
    // Depth 4 has the kernel's own line, on every width; depth 0 answers no one.
    assert_eq!(
        html.matches("comment__in-reply-to--near").count(),
        3,
        "{html}"
    );
    assert!(
        html.contains("<p class=\"comment__in-reply-to\">In reply to Bruno</p>"),
        "{html}"
    );
}

/// The first replies of a later page have no parent card on it, so the line
/// that says so shows at every width: only a line naming a comment on this
/// page is hidden where the reply sits inside that comment's card.
#[test]
fn a_reply_whose_parent_is_on_an_earlier_page_says_so_at_every_width() {
    for depth in 1..=3 {
        let html = pietra_render(
            "elements/comments.html",
            serde_json::json!({
                "total": 60, "item_id": "i1", "can_reply": false, "comment_outcome": "", "can_comment": false,
                "comments_open": true, "user_logged_in": true, "comment_page": 2, "comment_pages": 2, "current_path": "/item/i1",
                "comments": [{ "id": "c1", "depth": depth, "author_name": "Bruno", "created": 1_764_000_000,
                               "body_html": "<p>Brava.</p>", "in_reply_to_earlier_page": true,
                               "replies_follow": false, "lists_closed": 0 }],
            }),
        );
        assert!(
            html.contains(
                "<p class=\"comment__in-reply-to\">In reply to a comment on an earlier page</p>"
            ),
            "depth {depth}: {html}"
        );
        assert!(
            !html.contains("comment__in-reply-to--near"),
            "depth {depth}: {html}"
        );
    }
}
