//! Pietra (`themes/pietra`), the family journal: it loads whole within its
//! font budget, every story names its writer with an avatar, a story's lead
//! photo shows once, and comments and the reply form say whose words they
//! answer.

fn pietra_root() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Pietra as discovery loads it, with no shipped theme refused.
fn pietra_theme(name: &str) -> super::registry::ThemeInfo {
    let (themes, refused) =
        super::registry::discover_with_refusals(&[pietra_root().join("themes")]);
    assert!(refused.is_empty(), "{refused:?}");
    themes
        .into_iter()
        .find(|t| t.machine_name == name)
        .unwrap_or_else(|| panic!("themes/{name}"))
}

/// `template` drawn by the shipped theme `theme`.
fn pietra_render(theme: &str, template: &str, context: serde_json::Value) -> String {
    pietra_render_with(theme, template, context, |_| {})
}

/// [`pietra_render`], with `adjust` first changing a copy of the theme's
/// templates.
fn pietra_render_with(
    theme: &str,
    template: &str,
    context: serde_json::Value,
    adjust: impl FnOnce(&mut tera::Tera),
) -> String {
    let mut tera = pietra_templates(theme);
    adjust(&mut tera);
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

/// The templates `theme` draws with, built once a process: building an
/// engine discovers every theme and checks every palette, which a test
/// rendering several templates would otherwise pay each time.
fn pietra_templates(theme: &str) -> tera::Tera {
    static PIETRA_BUILT: std::sync::LazyLock<
        std::sync::Mutex<std::collections::HashMap<String, tera::Tera>>,
    > = std::sync::LazyLock::new(std::sync::Mutex::default);
    let mut built = PIETRA_BUILT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    built
        .entry(theme.to_string())
        .or_insert_with(|| {
            let stock = pietra_root().join("templates");
            let (themes, _) =
                super::registry::discover_with_refusals(&[pietra_root().join("themes")]);
            let engine =
                super::ThemeEngine::new(std::slice::from_ref(&stock), None, Default::default())
                    .unwrap()
                    .with_themes(themes, std::slice::from_ref(&stock), None);
            engine.set_active(super::ActiveThemes {
                default: theme.into(),
                admin: "stock".into(),
            });
            assert_eq!(engine.active().default, theme, "{theme} is not refused");
            // Outside a request's render scope every render is stock.
            pietra_runtime().block_on(super::scope_request("/", async { engine.tera().clone() }))
        })
        .clone()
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
    pietra_render("pietra", template, context)
}

#[test]
fn pietra_loads_with_its_options_palettes_and_font_budget() {
    let pietra = pietra_theme("pietra");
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
        "pietra",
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
        "pietra",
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
    let form = html.find("<form").unwrap();
    let label = html
        .find("aria-labelledby=\"comment-page-title\"")
        .unwrap_or_else(|| panic!("{html}"));
    assert!(label < form, "{html}");
}
