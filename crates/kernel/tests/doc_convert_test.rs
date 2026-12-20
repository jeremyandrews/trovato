#![allow(clippy::unwrap_used, clippy::expect_used)]
//! B297c: the `markdown` text format, ODT uploads and the document conversion
//! service, on the real app.
//!
//! The format renders through the kernel's one Markdown renderer and is
//! sanitized; `use markdown` gates it and the migration grants it to the roles
//! that hold `use filtered_html`; an ODT is accepted on upload and a renamed
//! ZIP is not; `convert_file` turns a stored DOCX into Markdown and saves its
//! image as a file, and reports a PDF without a text layer as `NeedsOcr`.
//!
//! Every file a test stores is deleted again, and the test counts the rows
//! left under its owner to prove it.
//!
//! Requires Postgres + Redis (the shared `TestApp`); runs in CI.

mod common;
mod doc_fixtures;

use common::{TestApp, defer_cleanup, run_test, shared_app, user_holding};
use doc_fixtures::{DOCX_MIME, ODT_MIME};
use trovato_kernel::content::FilterPipeline;
use trovato_kernel::content::submission::permitted_text_formats;
use trovato_kernel::content::text_format::{self, FilterKind};
use trovato_kernel::file::{FileService, UploadRejected};
use trovato_kernel::services::doc_convert::{
    ConvertOptions, DocConvertError, DocConvertService, DocConvertSettings,
};
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

// =============================================================================
// The format
// =============================================================================

#[test]
fn the_markdown_format_renders_headings_lists_and_tables() {
    run_test(async {
        let _app = shared_app().await;
        let html = FilterPipeline::for_format("markdown")
            .process("# Title\n\n- one\n- two\n\n| a | b |\n|---|---|\n| 1 | 2 |\n");
        assert!(html.contains("<h1>Title</h1>"), "{html}");
        assert!(html.contains("<li>one</li>"), "{html}");
        assert!(html.contains("<table>"), "{html}");
        assert!(html.contains("<td>1</td>"), "{html}");
    });
}

#[test]
fn the_markdown_format_is_sanitized() {
    run_test(async {
        let _app = shared_app().await;
        let source = "Hello\n\n<script>alert(1)</script>\n\n<img src=x onerror=alert(2)>\n\n\
                      [click](javascript:alert(3))\n\n<iframe src=\"https://evil.example\"></iframe>\n";
        let html = FilterPipeline::for_format("markdown").process(source);
        assert!(html.contains("Hello"), "{html}");
        for bad in ["<script", "alert(1)", "onerror", "javascript:", "<iframe"] {
            assert!(!html.contains(bad), "{bad} survived: {html}");
        }
    });
}

#[test]
fn the_markdown_format_is_built_in_and_stored() {
    run_test(async {
        let _app = shared_app().await;
        let format = text_format::get("markdown").expect("the format exists");
        assert_eq!(format.filter, FilterKind::Markdown);
        assert!(format.is_built_in());
        assert_eq!(format.permission().as_deref(), Some("use markdown"));
        // The three formats that were there are as they were.
        assert_eq!(
            text_format::get("filtered_html").unwrap().filter,
            FilterKind::Html
        );
        assert_eq!(
            text_format::get("full_html").unwrap().filter,
            FilterKind::None
        );
        assert_eq!(
            text_format::get("plain_text").unwrap().filter,
            FilterKind::Escape
        );
    });
}

#[test]
fn use_markdown_gates_the_format() {
    run_test(async {
        let _app = shared_app().await;
        let without = UserContext::authenticated(Uuid::now_v7(), vec!["use filtered_html".into()]);
        let with = UserContext::authenticated(Uuid::now_v7(), vec!["use markdown".into()]);
        assert!(!permitted_text_formats(&without).contains(&"markdown".to_string()));
        assert!(permitted_text_formats(&with).contains(&"markdown".to_string()));
        // `plain_text` stays open to everyone.
        assert!(permitted_text_formats(&without).contains(&"plain_text".to_string()));
    });
}

/// The migration grants `use markdown` to a role holding `use filtered_html`
/// and to no other. Run again here on a role of the test's own, since the
/// migration itself ran before any test did.
#[test]
fn the_migration_grants_use_markdown_with_use_filtered_html() {
    run_test(async {
        let app = shared_app().await;
        let editor = common::create_test_role(app, &common::username("b297c-editor")).await;
        let other = common::create_test_role(app, &common::username("b297c-other")).await;
        for (role, permission) in [(editor, "use filtered_html"), (other, "access content")] {
            sqlx::query("INSERT INTO role_permissions (role_id, permission) VALUES ($1, $2)")
                .bind(role)
                .bind(permission)
                .execute(&app.db)
                .await
                .unwrap();
        }
        sqlx::raw_sql(include_str!(
            "../migrations/20261231000900_markdown_text_format.sql"
        ))
        .execute(&app.db)
        .await
        .expect("the migration can run again");
        let has = |role: Uuid| {
            let pool = app.db.clone();
            async move {
                sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS(SELECT 1 FROM role_permissions \
                     WHERE role_id = $1 AND permission = 'use markdown')",
                )
                .bind(role)
                .fetch_one(&pool)
                .await
                .unwrap()
            }
        };
        assert!(has(editor).await, "a filtered_html role gets use markdown");
        assert!(!has(other).await, "a role without it does not");
        let formats: i64 =
            sqlx::query_scalar("SELECT count(*) FROM text_format WHERE format = 'markdown'")
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(formats, 1);
    });
}

// =============================================================================
// ODT uploads
// =============================================================================

#[test]
fn an_odt_passes_the_upload_checks() {
    FileService::validate_file("minutes.odt", ODT_MIME, &doc_fixtures::odt())
        .expect("a well formed ODT is accepted");
    assert!(trovato_kernel::file::ALLOWED_MIME_TYPES.contains(&ODT_MIME));
    assert_eq!(
        trovato_kernel::file::mime_for_filename("Minutes.ODT"),
        Some(ODT_MIME)
    );
    assert_eq!(
        trovato_kernel::file::mime_type_group(ODT_MIME),
        Some("document")
    );
}

#[test]
fn a_renamed_zip_is_not_an_odt() {
    for (label, bytes) in [
        ("a DOCX body renamed", doc_fixtures::renamed_zip()),
        (
            "mimetype not first",
            doc_fixtures::odt_with_mimetype_second(),
        ),
        (
            "another OpenDocument type",
            doc_fixtures::odt_with_wrong_mimetype(),
        ),
        (
            "a type that only starts with the ODT type",
            doc_fixtures::odt_with_template_mimetype(),
        ),
        ("not a ZIP at all", b"just some text".to_vec()),
        ("empty", Vec::new()),
    ] {
        let err = FileService::validate_file("minutes.odt", ODT_MIME, &bytes)
            .expect_err(&format!("{label} must be refused"));
        assert!(
            err.downcast_ref::<UploadRejected>().is_some(),
            "{label}: {err:#}"
        );
    }
    // The name must agree too: a real ODT named `.zip` is not an ODT upload.
    assert!(FileService::validate_file("minutes.zip", ODT_MIME, &doc_fixtures::odt()).is_err());
}

#[test]
fn an_odt_is_stored_and_a_disguised_zip_is_not() {
    run_test(async {
        let app = shared_app().await;
        let owner = owner(app).await;
        let files = app.state.files();
        let stored = files
            .upload(owner, "minutes.odt", ODT_MIME, &doc_fixtures::odt())
            .await
            .expect("an ODT uploads");
        assert_eq!(stored.mime_type, ODT_MIME);
        let refused = files
            .upload(owner, "minutes.odt", ODT_MIME, &doc_fixtures::renamed_zip())
            .await;
        assert!(refused.is_err(), "a renamed ZIP is refused");
        assert_eq!(left_over(app, owner).await, 1, "only the ODT was stored");
        finish(app, owner).await;
    });
}

// =============================================================================
// The conversion service
// =============================================================================

async fn owner(app: &TestApp) -> Uuid {
    let (id, _cookies) = user_holding(app, "b297c-owner", &[]).await;
    let pool = app.db.clone();
    let files = app.state.files().clone();
    defer_cleanup(move || async move { purge(&pool, &files, id).await });
    id
}

async fn purge(pool: &sqlx::PgPool, files: &FileService, owner: Uuid) {
    let ids: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM file_managed WHERE owner_id = $1")
        .bind(owner)
        .fetch_all(pool)
        .await
        .unwrap_or_default();
    for id in ids {
        files.delete(id).await.ok();
    }
}

async fn left_over(app: &TestApp, owner: Uuid) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM file_managed WHERE owner_id = $1")
        .bind(owner)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

/// Delete everything the owner stored and prove nothing is left.
async fn finish(app: &TestApp, owner: Uuid) {
    purge(&app.db, app.state.files(), owner).await;
    assert_eq!(left_over(app, owner).await, 0, "the test left files behind");
}

fn service(app: &TestApp) -> DocConvertService {
    DocConvertService::new(app.db.clone(), app.state.files().clone())
}

#[test]
fn a_stored_docx_converts_and_its_image_becomes_a_file() {
    run_test(async {
        let app = shared_app().await;
        let owner = owner(app).await;
        let files = app.state.files();
        let source = doc_fixtures::docx();
        let stored = files
            .upload(owner, "report.docx", DOCX_MIME, &source)
            .await
            .expect("upload the DOCX");
        let source_id: Uuid = stored.id;

        let converted = service(app)
            .convert_file(source_id, &ConvertOptions::default())
            .await
            .expect("the DOCX converts");

        assert!(
            converted.markdown.contains("# Annual Report"),
            "{}",
            converted.markdown
        );
        assert!(
            converted.markdown.contains("**bold**"),
            "{}",
            converted.markdown
        );
        assert_eq!(converted.images.len(), 1, "one image saved");
        assert!(converted.report.words > 0);

        // The image is a file: permanent, the source's owner's, a PNG, and the
        // Markdown points at its public URL instead of the name in the DOCX.
        let image = files
            .get(converted.images[0])
            .await
            .unwrap()
            .expect("the image row exists");
        assert_eq!(image.owner_id, owner);
        assert_eq!(image.filemime, "image/png");
        assert_eq!(image.status as i16, 1, "permanent");
        let url = files.storage().public_url(&image.uri);
        assert!(
            converted.markdown.contains(&format!("]({url})")),
            "{url} is not in {}",
            converted.markdown
        );
        assert!(!converted.markdown.contains("](image1.png)"));

        // The original is untouched.
        let after = files
            .storage()
            .read(&files.get(source_id).await.unwrap().unwrap().uri)
            .await
            .unwrap();
        assert_eq!(after, source, "the source file is never modified");

        assert_eq!(left_over(app, owner).await, 2, "the DOCX and its image");
        finish(app, owner).await;
    });
}

#[test]
fn save_images_false_drops_the_image_and_saves_nothing() {
    run_test(async {
        let app = shared_app().await;
        let owner = owner(app).await;
        let stored = app
            .state
            .files()
            .upload(owner, "report.docx", DOCX_MIME, &doc_fixtures::docx())
            .await
            .unwrap();
        let options: ConvertOptions = serde_json::from_str(r#"{"save_images": false}"#).unwrap();
        let converted = service(app)
            .convert_file(stored.id, &options)
            .await
            .unwrap();
        assert!(converted.images.is_empty());
        assert!(!converted.markdown.contains("!["), "{}", converted.markdown);
        assert_eq!(left_over(app, owner).await, 1);
        finish(app, owner).await;
    });
}

#[test]
fn an_odt_converts() {
    run_test(async {
        let app = shared_app().await;
        let owner = owner(app).await;
        let stored = app
            .state
            .files()
            .upload(owner, "minutes.odt", ODT_MIME, &doc_fixtures::odt())
            .await
            .unwrap();
        let converted = service(app)
            .convert_file(stored.id, &ConvertOptions::default())
            .await
            .unwrap();
        assert!(
            converted.markdown.contains("# Minutes"),
            "{}",
            converted.markdown
        );
        finish(app, owner).await;
    });
}

#[test]
fn a_pdf_without_a_text_layer_needs_ocr_and_saves_nothing() {
    run_test(async {
        let app = shared_app().await;
        let owner = owner(app).await;
        let stored = app
            .state
            .files()
            .upload(
                owner,
                "scan.pdf",
                "application/pdf",
                &doc_fixtures::pdf_without_text(),
            )
            .await
            .expect("upload the PDF");
        let outcome = service(app)
            .convert_file(stored.id, &ConvertOptions::default())
            .await;
        assert_eq!(outcome.unwrap_err(), DocConvertError::NeedsOcr);
        assert_eq!(
            left_over(app, owner).await,
            1,
            "no image or other file was saved"
        );
        finish(app, owner).await;
    });
}

#[test]
fn the_service_refuses_what_it_cannot_or_may_not_convert() {
    run_test(async {
        let app = shared_app().await;
        let owner = owner(app).await;
        let files = app.state.files();
        let service = service(app);
        let none = ConvertOptions::default();

        // No such file.
        assert_eq!(
            service
                .convert_file(Uuid::now_v7(), &none)
                .await
                .unwrap_err(),
            DocConvertError::NotFound
        );

        // A type the converter does not handle.
        let csv = files
            .upload(owner, "data.csv", "text/csv", b"a,b\n1,2\n")
            .await
            .unwrap();
        assert_eq!(
            service.convert_file(csv.id, &none).await.unwrap_err(),
            DocConvertError::Unsupported
        );

        // Over the site's input limit, and over a tighter limit the caller asks for.
        let docx = files
            .upload(owner, "report.docx", DOCX_MIME, &doc_fixtures::docx())
            .await
            .unwrap();
        let tight = DocConvertSettings {
            max_input_bytes: 16,
            ..DocConvertSettings::default()
        };
        assert_eq!(
            service
                .convert_file_with(docx.id, &none, &tight)
                .await
                .unwrap_err(),
            DocConvertError::TooLarge
        );
        let tighter: ConvertOptions = serde_json::from_str(r#"{"max_input_bytes": 16}"#).unwrap();
        assert_eq!(
            service.convert_file(docx.id, &tighter).await.unwrap_err(),
            DocConvertError::TooLarge
        );
        // A caller cannot loosen the site's limit.
        let looser: ConvertOptions =
            serde_json::from_str(r#"{"max_input_bytes": 99999999}"#).unwrap();
        assert_eq!(
            service
                .convert_file_with(docx.id, &looser, &tight)
                .await
                .unwrap_err(),
            DocConvertError::TooLarge
        );

        finish(app, owner).await;
    });
}

/// The settings come from the site config key `doc_convert`.
#[test]
fn settings_are_read_from_site_config() {
    run_test(async {
        let app = shared_app().await;
        // The key is site wide: one writer at a time, in every process.
        static DOC_CONVERT_KEY: common::SiteLock = common::SiteLock::new("site_config:doc_convert");
        DOC_CONVERT_KEY.hold().await;
        let service = service(app);
        let pool = app.db.clone();
        defer_cleanup(move || async move {
            trovato_kernel::models::SiteConfig::delete(&pool, "doc_convert")
                .await
                .ok();
        });
        trovato_kernel::models::SiteConfig::set(
            &app.db,
            "doc_convert",
            serde_json::json!({"time_limit_secs": 7}),
        )
        .await
        .unwrap();
        let set = service.settings().await;
        assert_eq!(set.time_limit_secs, 7);
        assert_eq!(set.max_pages, 500, "a key left out takes the default");
        trovato_kernel::models::SiteConfig::delete(&app.db, "doc_convert")
            .await
            .unwrap();
        assert_eq!(service.settings().await.time_limit_secs, 60);
    });
}
