#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The item page's HTML, pinned as golden snapshots (B478c).
//!
//! The item page moved from `render_item_fields`, which wrote HTML strings
//! field by field, onto the display plan and the `full` lens. This file
//! records what the page drew before that move and requires the same bytes
//! after it, for every item it seeds, as an anonymous visitor and as an
//! administrator. Two changes were intended and are reviewed snapshot by
//! snapshot in the commit that made them: fields in the item type's field
//! order (they were in alphabetical order of their machine names), and a
//! plugin's view output sanitised (no plugin is loaded here, so that change
//! shows in no snapshot of this file).
//!
//! The fixtures:
//!
//! - a field matrix: one type with a field of every kind the item page draws
//!   (text, formatted text, numbers, a boolean, a date, an email, links, a
//!   list, telephones, files, references, a category reference, compound
//!   sections, blocks), declared out of alphabetical order, with items that
//!   fill every field, a few fields, and an unpublished one;
//! - the media items those references point at, an image, a PDF and an
//!   unpublished image;
//! - the kernel's own config set's `workshop` type
//!   (`fixtures/config-set/item_type.workshop.yml`), its four fields;
//! - a post shaped as `trovato generate` writes one (a filtered HTML body of
//!   three paragraphs and two tags);
//! - a page builder page holding the stored page fixture
//!   (`fixtures/page_builder/standard-page-pre-registry.json`);
//! - the kernel `page` type: a page, and the two pages whose ids the stock
//!   `item--page--<id>` templates name.
//!
//! Each item is saved through config import with a fixed id and creation
//! time, so the snapshots name the same things on every run. The snapshot is
//! the item template's `<article>`, the part the item renderer draws, after
//! the page builder stylesheets the page head lists (their order is the
//! renderer's too); the rest of the page (menus, the admin toolbar, the
//! comment form) is not the renderer's and carries per run values.
//!
//! `UPDATE_PARITY_SNAPSHOTS=1` rewrites the snapshots. Without it a changed
//! byte fails the test, naming the snapshot.
//!
//! Requires Postgres and Redis (the shared `TestApp`).

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use common::{TestApp, run_test, shared_app};
use trovato_kernel::config_storage::{ConfigEntity, ConfigFile, ConfigItem};
use trovato_sdk::types::{FieldDefinition, FieldType};
use uuid::Uuid;

/// The creation time every seeded item carries: 2026-03-14 09:26:53 UTC.
const CREATED: i64 = 1_773_480_413;

/// The administrator the admin snapshots are taken as.
const ADMIN: &str = "parity_render_admin";
const ADMIN_PASSWORD: &str = "parity-render-password-1";

/// A fixed id, `01947800-c000-7000-8000-0000000000<n>`.
fn id(n: u8) -> Uuid {
    Uuid::parse_str(&format!("01947800-c000-7000-8000-0000000000{n:02x}")).unwrap()
}

/// The two pages the stock templates draw by id.
const RITROVO_ABOUT: &str = "019ce25f-4f22-7fb2-92ac-2eb2313d6833";
const RITROVO_CONTACT: &str = "019ce25f-da06-7ac1-9c69-7ecd4dfeb304";

fn snapshot_dir() -> std::path::PathBuf {
    common::project_root().join("crates/kernel/tests/fixtures/item_render_parity")
}

/// A small but real PNG: 4x4 pixels.
fn small_png() -> Vec<u8> {
    let img = image::RgbImage::from_fn(4, 4, |x, y| image::Rgb([x as u8 * 60, y as u8 * 60, 90]));
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

/// A minimal PDF the upload's magic byte check accepts.
fn small_pdf() -> Vec<u8> {
    b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n1 0 obj<<>>endobj\ntrailer<<>>\n%%EOF\n".to_vec()
}

/// Create (or replace) the content type `name` with `fields`; it and its
/// items are removed when the test ends.
async fn put_type(app: &TestApp, name: &str, fields: &[FieldDefinition]) {
    app.cleanup_content_type_on_exit(name);
    let pool = app.db.clone();
    let item_type = name.to_string();
    // Registered second so it runs first: the type cannot go while items of
    // it exist.
    common::defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM item WHERE type = $1")
            .bind(&item_type)
            .execute(&pool)
            .await;
    });
    let settings = serde_json::json!({ "fields": serde_json::to_value(fields).unwrap() });
    app.state
        .content_types()
        .replace(name, "Render parity probe", None, settings)
        .await
        .expect("create the content type");
}

/// Save a file with a fixed id through config import, removed when the test
/// ends.
async fn put_file(app: &TestApp, id: Uuid, filename: &str, mime: &str, data: Vec<u8>, alt: &str) {
    let storage = app.state.config_storage().clone();
    common::defer_cleanup(move || async move {
        let _ = storage.delete("file", &id.to_string()).await;
    });
    app.state
        .config_storage()
        .save(&ConfigEntity::File(ConfigFile {
            id,
            filename: filename.to_string(),
            filemime: mime.to_string(),
            alt_text: (!alt.is_empty()).then(|| alt.to_string()),
            path: String::new(),
            data: Some(data),
        }))
        .await
        .expect("save the file");
}

/// Save an item with a fixed id and creation time through config import,
/// removed when the test ends.
async fn put_item(
    app: &TestApp,
    id: Uuid,
    item_type: &str,
    title: &str,
    status: i16,
    fields: serde_json::Value,
) {
    let pool = app.db.clone();
    let items = app.state.items().clone();
    common::defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await;
        items.invalidate(id);
    });
    // A run that stopped before its cleanup left the item behind, perhaps
    // cached: start from nothing.
    let _ = sqlx::query("DELETE FROM item WHERE id = $1")
        .bind(id)
        .execute(&app.db)
        .await;
    app.state.items().invalidate(id);
    app.state
        .config_storage()
        .save(&ConfigEntity::Item(ConfigItem {
            id,
            item_type: item_type.to_string(),
            title: title.to_string(),
            language: "en".to_string(),
            status,
            fields,
            promote: false,
            sticky: false,
            created: CREATED,
            changed: CREATED,
            comment_mode: None,
        }))
        .await
        .expect("save the item");
    app.state.items().invalidate(id);
}

/// The administrator's session cookies.
async fn admin_cookies(app: &TestApp) -> String {
    let pool = app.db.clone();
    common::defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM users WHERE name = $1")
            .bind(ADMIN)
            .execute(&pool)
            .await;
    });
    app.create_test_admin(ADMIN, ADMIN_PASSWORD, "parity-render-admin@example.com")
        .await;
    app.login(ADMIN, ADMIN_PASSWORD).await
}

/// GET `/item/{id}` as `cookies` (empty: anonymous); the status and body.
async fn view(app: &TestApp, id: Uuid, cookies: &str) -> (StatusCode, String) {
    let request = Request::get(format!("/item/{id}"))
        .header("x-forwarded-for", common::test_ip_for("parity-render"))
        .body(Body::empty())
        .unwrap();
    let response = app.request_with_cookies(request, cookies).await;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 16 * 1024 * 1024)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// The item template's `<article>`, from its opening tag to the end tag
/// that closes it, nested articles counted.
fn item_article(html: &str) -> Option<String> {
    let start = html.find("<article class=\"item item--")?;
    let mut depth = 0usize;
    let mut at = start;
    loop {
        let open = html[at..].find("<article").map(|i| i + at);
        let close = html[at..].find("</article>").map(|i| i + at);
        match (open, close) {
            (Some(o), Some(c)) if o < c => {
                depth += 1;
                at = o + "<article".len();
            }
            (_, Some(c)) => {
                depth -= 1;
                at = c + "</article>".len();
                if depth == 0 {
                    return Some(html[start..at].to_string());
                }
            }
            _ => return None,
        }
    }
}

/// What a snapshot holds of a response: the status, and the article when
/// the page drew one. Each file's stored address is replaced by its name in
/// the fixture, since storage paths carry the date the file was stored.
fn snapshot_text(status: StatusCode, html: &str, files: &[(String, String)]) -> String {
    let mut body = if status == StatusCode::OK {
        item_article(html).unwrap_or_else(|| "(no item article)".to_string())
    } else {
        String::new()
    };
    for (url, label) in files {
        // As written in an attribute by Tera, which escapes `/` too.
        let escaped = url.replace('/', "&#x2F;");
        body = body.replace(&escaped, label).replace(url.as_str(), label);
    }
    // The stylesheets the page builder fields declared, in the order the
    // page head lists them: the item renderer decides that order too. The
    // site and theme sheets, which carry the release and a theme hash, are
    // not the renderer's; nor are the sheets a form in the body links, whose
    // number depends on which forms the page carries.
    let head = html.find("</head>").map_or(html, |end| &html[..end]);
    let sheets: Vec<&str> = head
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with("<link rel=\"stylesheet\""))
        .filter(|line| {
            !line.contains("?v=")
                && !line.contains("&#x2F;_theme&#x2F;")
                && !line.contains("\"/_theme/")
        })
        .collect();
    let sheets = if sheets.is_empty() {
        String::new()
    } else {
        format!("stylesheets:\n{}\n", sheets.join("\n"))
    };
    format!("status: {}\n{sheets}{body}\n", status.as_u16())
}

/// Compare `actual` with the golden snapshot `name`, or write it when
/// `UPDATE_PARITY_SNAPSHOTS=1`. Returns the name when it differs.
fn check_snapshot(name: &str, actual: &str) -> Option<String> {
    let path = snapshot_dir().join(format!("{name}.html"));
    if std::env::var("UPDATE_PARITY_SNAPSHOTS").as_deref() == Ok("1") {
        std::fs::create_dir_all(snapshot_dir()).unwrap();
        std::fs::write(&path, actual).unwrap();
        return None;
    }
    let expected = std::fs::read_to_string(&path).unwrap_or_default();
    if expected == actual {
        None
    } else {
        eprintln!(
            "snapshot {name} differs.\n--- expected ({})\n{expected}\n--- actual\n{actual}",
            path.display()
        );
        Some(name.to_string())
    }
}

/// The page fixture the page builder item holds.
fn page_builder_fixture() -> serde_json::Value {
    let text = std::fs::read_to_string(
        common::project_root()
            .join("crates/kernel/tests/fixtures/page_builder/standard-page-pre-registry.json"),
    )
    .unwrap();
    serde_json::from_str(&text).unwrap()
}

/// The workshop type of the kernel's config set, read from its file.
fn workshop_fields() -> Vec<FieldDefinition> {
    let text = std::fs::read_to_string(
        common::project_root()
            .join("crates/kernel/tests/fixtures/config-set/item_type.workshop.yml"),
    )
    .unwrap();
    let yaml: serde_yml::Value = serde_yml::from_str(&text).unwrap();
    let fields = yaml["settings"]["fields"].clone();
    serde_json::from_value(serde_json::to_value(fields).unwrap()).unwrap()
}

/// The matrix type's fields, declared out of alphabetical order so the
/// field order fix shows.
fn matrix_fields() -> Vec<FieldDefinition> {
    let mut kind = FieldDefinition::new("field_kind", FieldType::List).label("Kind");
    kind.settings = serde_json::json!({
        "allowed_values": [
            { "key": "a", "label": "Alpha" },
            { "key": "b", "label": "Beta & <Gamma>" },
        ]
    });
    let mut related = FieldDefinition::new(
        "field_related",
        FieldType::RecordReference("parity_media".to_string()),
    )
    .label("Related");
    related.cardinality = -1;
    let mut site = FieldDefinition::new("field_site", FieldType::Link).label("Website");
    site.cardinality = -1;
    let mut attachment =
        FieldDefinition::new("field_attachment", FieldType::File).label("Attachment");
    attachment.cardinality = -1;
    let mut phone = FieldDefinition::new("field_phone", FieldType::Telephone).label("Phone");
    phone.cardinality = -1;
    vec![
        FieldDefinition::new("field_when", FieldType::Date).label("When"),
        FieldDefinition::new("field_summary", FieldType::Text { max_length: None })
            .label("Summary"),
        FieldDefinition::new("field_body", FieldType::TextLong).label("Body"),
        related,
        site,
        attachment,
        FieldDefinition::new("field_count", FieldType::Integer).label("Count"),
        kind,
        FieldDefinition::new("field_flag", FieldType::Boolean).label("Flag"),
        phone,
        FieldDefinition::new("field_ratio", FieldType::Float).label("Ratio"),
        FieldDefinition::new("field_mail", FieldType::Email).label("Email"),
        FieldDefinition::new(
            "field_sections",
            FieldType::Compound {
                allowed_types: vec!["text".to_string(), "quote".to_string()],
                min_items: None,
                max_items: None,
            },
        )
        .label("Sections"),
        FieldDefinition::new("field_notes", FieldType::Blocks).label("Notes"),
        FieldDefinition::new(
            "field_topics",
            FieldType::CategoryReference("tags".to_string()),
        )
        .label("Topics"),
    ]
}

/// One page, as an anonymous visitor and as the administrator.
struct Probe {
    name: &'static str,
    id: Uuid,
}

/// The rows the snapshots are of, under fixed ids: the same ids in both copies of this
/// target would be one row written twice and removed by the first to finish.
static PARITY_ROWS: common::SiteLock = common::SiteLock::new("item_render_parity_rows");

#[test]
fn every_seeded_item_renders_as_its_snapshot() {
    run_test(async {
        // The snapshots name the seeded rows by fixed id, so one copy at a time.
        PARITY_ROWS.hold().await;
        let app = shared_app().await;
        // Fixed item ids and type names: two processes of this test (the flake
        // gate's two lanes) take turns, or one removes the other's rows.
        common::hold_across_processes(&app.db, "item_render_parity_rows").await;

        // Files and media.
        let image_file = id(0x01);
        let pdf_file = id(0x02);
        let draft_file = id(0x03);
        put_file(
            app,
            image_file,
            "harbor.png",
            "image/png",
            small_png(),
            "The harbor",
        )
        .await;
        put_file(
            app,
            pdf_file,
            "guide & map.pdf",
            "application/pdf",
            small_pdf(),
            "",
        )
        .await;
        put_file(app, draft_file, "draft.png", "image/png", small_png(), "").await;

        put_type(
            app,
            "parity_media",
            &[
                FieldDefinition::new("field_file", FieldType::File).label("File"),
                FieldDefinition::new("field_alt_text", FieldType::Text { max_length: None })
                    .label("Alt text"),
            ],
        )
        .await;
        let media_image = id(0x10);
        let media_pdf = id(0x11);
        let media_draft = id(0x12);
        put_item(
            app,
            media_image,
            "parity_media",
            "Harbor photo",
            1,
            serde_json::json!({
                "field_file": image_file.to_string(),
                "field_alt_text": "Boats at dawn",
            }),
        )
        .await;
        put_item(
            app,
            media_pdf,
            "parity_media",
            "Harbor guide",
            1,
            serde_json::json!({ "field_file": pdf_file.to_string() }),
        )
        .await;
        put_item(
            app,
            media_draft,
            "parity_media",
            "Unpublished photo",
            0,
            serde_json::json!({ "field_file": draft_file.to_string() }),
        )
        .await;

        // The kernel page type.
        let page_about = id(0x20);
        put_item(
            app,
            page_about,
            "page",
            "About the harbor",
            1,
            serde_json::json!({
                "body": {
                    "value": "<h2>Who we are</h2><p>A <strong>small</strong> harbor &amp; its people.</p>",
                    "format": "filtered_html",
                },
            }),
        )
        .await;
        let ritrovo_about = Uuid::parse_str(RITROVO_ABOUT).unwrap();
        let ritrovo_contact = Uuid::parse_str(RITROVO_CONTACT).unwrap();
        put_item(
            app,
            ritrovo_about,
            "page",
            "About",
            1,
            serde_json::json!({ "body": { "value": "Ignored by its template", "format": "plain_text" } }),
        )
        .await;
        put_item(
            app,
            ritrovo_contact,
            "page",
            "Contact",
            1,
            serde_json::json!({}),
        )
        .await;

        // The field matrix.
        put_type(app, "parity_matrix", &matrix_fields()).await;
        let matrix_full = id(0x30);
        let matrix_sparse = id(0x31);
        let matrix_draft = id(0x32);
        put_item(
            app,
            matrix_full,
            "parity_matrix",
            "Every field <filled>",
            1,
            serde_json::json!({
                "field_when": "2026-03-14",
                "field_summary": "Plain <summary> & \"text\"",
                "field_summary_format": "plain_text",
                "field_body": {
                    "value": "<p>Body with <a href=\"https://example.com/\">a link</a>, <em>emphasis</em> and a <script>alert(1)</script> script.</p>",
                    "format": "filtered_html",
                },
                "field_related": [
                    media_image.to_string(),
                    media_draft.to_string(),
                    media_pdf.to_string(),
                ],
                "field_site": [
                    { "uri": "https://example.com/a?b=1&c=2", "title": "Example & co" },
                    { "uri": format!("/item/{page_about}"), "title": "About", "new_tab": true },
                    { "uri": "javascript:alert(1)", "title": "Not a link" },
                ],
                "field_attachment": [image_file.to_string(), pdf_file.to_string()],
                "field_count": 42,
                "field_kind": ["b", "retired"],
                "field_flag": true,
                "field_phone": [
                    { "value": "+39 0583 123456", "e164": "+390583123456" },
                    { "value": "0583 123456" },
                ],
                "field_ratio": 2.5,
                "field_mail": "someone@example.com",
                "field_sections": {
                    "sections": [
                        {
                            "type": "text",
                            "weight": 2,
                            "data": {
                                "body": { "value": "<b>Bold</b> <i>words</i>", "format": "filtered_html" },
                                "count": 3,
                            },
                        },
                        {
                            "type": "quote",
                            "weight": 1,
                            "data": { "text": "A quote <with> markup" },
                        },
                    ],
                },
                "field_notes": [
                    { "type": "heading", "weight": 0, "data": { "text": "Notes", "level": 3 } },
                    { "type": "paragraph", "weight": 1, "data": { "text": "First <b>note</b>." } },
                ],
                "field_topics": [Uuid::nil().to_string()],
            }),
        )
        .await;
        put_item(
            app,
            matrix_sparse,
            "parity_matrix",
            "A few fields",
            1,
            serde_json::json!({
                "field_summary": "Only a summary",
                "field_count": 0,
                "field_flag": false,
                "legacy_note": "A value no field declares any more",
                "field_related": [media_draft.to_string()],
            }),
        )
        .await;
        put_item(
            app,
            matrix_draft,
            "parity_matrix",
            "Not yet published",
            0,
            serde_json::json!({
                "field_summary": "Draft summary",
                "field_ratio": 0.125,
                "field_related": [media_image.to_string()],
            }),
        )
        .await;

        // The config set's workshop type.
        put_type(app, "parity_workshop", &workshop_fields()).await;
        let workshop = id(0x40);
        put_item(
            app,
            workshop,
            "parity_workshop",
            "Rust for harbor masters",
            1,
            serde_json::json!({
                "field_summary": "Two days of hands on work",
                "field_starts_on": "2026-05-04",
                "field_remote": false,
                "field_notes": [
                    { "type": "paragraph", "weight": 0, "data": { "text": "Bring a laptop." } },
                    { "type": "delimiter", "weight": 1, "data": {} },
                    { "type": "quote", "weight": 2, "data": { "text": "Fearless", "caption": "Everyone" } },
                ],
            }),
        )
        .await;

        // A post shaped as `trovato generate` writes one.
        put_type(
            app,
            "parity_post",
            &[
                FieldDefinition::new("field_body", FieldType::TextLong).label("Body"),
                FieldDefinition::new("field_tags", FieldType::CategoryReference("tags".into()))
                    .label("Tags"),
            ],
        )
        .await;
        let post = id(0x50);
        put_item(
            app,
            post,
            "parity_post",
            "Post 7: lantern harbor violet",
            1,
            serde_json::json!({
                "field_body": {
                    "value": "<p>A generated post for performance testing. Every word here was chosen by its number, so the same seed always writes the same site.</p><p>This paragraph exists to give the body some length, so pages, feeds and search results carry text of a realistic size.</p><p>river stone lantern.</p>",
                    "format": "filtered_html",
                },
                "field_tags": [Uuid::nil().to_string(), Uuid::max().to_string()],
            }),
        )
        .await;

        // A page builder page.
        put_type(
            app,
            "parity_landing",
            &[
                FieldDefinition::new("field_layout", FieldType::PageBuilder).label("Layout"),
                FieldDefinition::new("field_intro", FieldType::Text { max_length: None })
                    .label("Intro"),
            ],
        )
        .await;
        let landing = id(0x60);
        put_item(
            app,
            landing,
            "parity_landing",
            "Landing",
            1,
            serde_json::json!({
                "field_intro": "Welcome",
                "field_layout": page_builder_fixture(),
            }),
        )
        .await;

        // Each file's stored address, replaced by its name in the snapshots.
        let mut files = Vec::new();
        for (file, label) in [
            (image_file, "{file:harbor.png}"),
            (pdf_file, "{file:guide.pdf}"),
            (draft_file, "{file:draft.png}"),
        ] {
            let info = app.state.files().get(file).await.unwrap().unwrap();
            let url = app.state.files().storage().public_url(&info.uri);
            files.push((url, label.to_string()));
        }

        let probes = [
            Probe {
                name: "media-image",
                id: media_image,
            },
            Probe {
                name: "media-pdf",
                id: media_pdf,
            },
            Probe {
                name: "media-draft",
                id: media_draft,
            },
            Probe {
                name: "page-about",
                id: page_about,
            },
            Probe {
                name: "page-ritrovo-about",
                id: ritrovo_about,
            },
            Probe {
                name: "page-ritrovo-contact",
                id: ritrovo_contact,
            },
            Probe {
                name: "matrix-full",
                id: matrix_full,
            },
            Probe {
                name: "matrix-sparse",
                id: matrix_sparse,
            },
            Probe {
                name: "matrix-draft",
                id: matrix_draft,
            },
            Probe {
                name: "workshop",
                id: workshop,
            },
            Probe {
                name: "generated-post",
                id: post,
            },
            Probe {
                name: "page-builder-landing",
                id: landing,
            },
        ];

        let admin = admin_cookies(app).await;
        let mut differing = Vec::new();
        let mut pages = 0;
        for probe in &probes {
            for (viewer, cookies) in [("anonymous", ""), ("admin", admin.as_str())] {
                let (status, html) = view(app, probe.id, cookies).await;
                let text = snapshot_text(status, &html, &files);
                pages += 1;
                if let Some(name) = check_snapshot(&format!("{}--{viewer}", probe.name), &text) {
                    differing.push(name);
                }
            }
        }
        assert_eq!(pages, probes.len() * 2);
        assert!(
            differing.is_empty(),
            "{} of {pages} item page snapshots differ: {differing:?} \
             (UPDATE_PARITY_SNAPSHOTS=1 rewrites them; review every change)",
            differing.len()
        );
    });
}

/// The stock `blog` item template, drawn with a fixed context.
///
/// The `blog` type belongs to the `trovato_blog` plugin, which the shared app
/// does not load, and a test may not define a type another binary syncs from
/// that plugin at the same time. So the template a blog post resolves to is
/// drawn here directly, with the context the item page gives it.
#[test]
fn the_blog_item_template_renders_as_its_snapshot() {
    run_test(async {
        // The snapshots name the seeded rows by fixed id, so one copy at a time.
        PARITY_ROWS.hold().await;
        let app = shared_app().await;
        // Fixed item ids and type names: two processes of this test (the flake
        // gate's two lanes) take turns, or one removes the other's rows.
        common::hold_across_processes(&app.db, "item_render_parity_rows").await;
        let theme = app.state.theme();
        let post = Uuid::parse_str("01947800-c000-7000-8000-0000000000b1").unwrap();
        // The item page's suggestions (`display::item_template_suggestions`):
        // since B478c the stock template is `lens/full--blog`, a theme's
        // `elements/item*` override still first at each level.
        let suggestions = [
            format!("elements/item--blog--{post}"),
            format!("lens/full--blog--{post}"),
            "elements/item--blog".to_string(),
            "lens/full--blog".to_string(),
            "elements/item".to_string(),
            "lens/full".to_string(),
        ];
        let refs: Vec<&str> = suggestions.iter().map(String::as_str).collect();
        let template = theme.resolve_template(&refs).expect("a blog template");
        let mut context = tera::Context::new();
        context.insert(
            "item",
            &serde_json::json!({
                "id": post,
                "type": "blog",
                "title": "Post 7: lantern <harbor> violet",
                "created": CREATED,
            }),
        );
        let body = "<div class=\"field field-field_body\"><p>river stone lantern.</p></div>";
        context.insert("children", body);
        // The display tree as the item page hands it over: the `full` lens,
        // stacked, its one region holding the body field's drawn html.
        context.insert(
            "display",
            &serde_json::json!({
                "lens": {
                    "lens": "full",
                    "layout": "stack",
                    "regions": [{
                        "name": "body",
                        "items": [{ "kind": "field", "field": { "field": "field_body", "html": body } }],
                    }],
                },
            }),
        );
        context.insert("plugin_output", "");
        context.insert("view_count", &3);
        context.insert(
            "author",
            &serde_json::json!({ "name": "Ada & co", "url": "/user/ada" }),
        );
        let html = theme.tera().render(&template, &context).unwrap();
        let text = format!("template: blog\n{html}\n");
        assert_eq!(check_snapshot("template-blog", &text), None);
    });
}
