#![allow(clippy::unwrap_used, clippy::expect_used)]
// `FieldType::File` is deprecated for new fields; its values work for all of 1.x,
// and these tests are what hold that.
#![allow(deprecated)]
//! A gather row carries its File fields' files (B337 rows 7 and 17).
//!
//! The item page resolves a File field to `{id, url, filename, mime, size, alt}`
//! (`ItemService::servable_files_by_id`); a gather row gets the same under
//! `files.<field>`, so a teaser list prints an `<img>` with its alt text
//! without a per-row query or a hand-built path. The whole page is resolved
//! in one query, and a file is given only for a row whose item references it,
//! the rule `/files/{path}` serves it by.
//!
//! Requires Postgres + Redis (the shared `TestApp`); runs in CI.

mod common;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use common::{TestApp, run_test, shared_app};
use tracing::instrument::WithSubscriber;
use tracing_subscriber::layer::SubscriberExt;
use trovato_kernel::gather::{
    DisplayFormat, FilterOperator, FilterValue, QueryContext, QueryDefinition, QueryDisplay,
    QueryField, QueryFilter,
};
use trovato_kernel::models::CreateItem;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::tap::UserContext;
use trovato_sdk::types::{FieldDefinition, FieldType};
use uuid::Uuid;

/// Advisory-lock key guarding this file's item-type seeding.
const TYPE_SEED_LOCK: i64 = 0x_B337_0000_0003;

const ITEM_TYPE: &str = "gather_row_files_test";

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

/// A signed-in visitor who may read published content and nothing more.
fn reader() -> UserContext {
    UserContext::authenticated(Uuid::now_v7(), vec!["access content".to_string()])
}

fn display() -> QueryDisplay {
    QueryDisplay {
        format: DisplayFormat::List,
        items_per_page: Some(50),
        ..Default::default()
    }
}

fn png_bytes() -> Vec<u8> {
    let img = image::RgbImage::from_fn(4, 4, |x, y| image::Rgb([x as u8 * 60, y as u8 * 60, 0]));
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

async fn ensure_item_type(app: &TestApp) {
    let mut tx = app.db.begin().await.expect("begin type seed");
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(TYPE_SEED_LOCK)
        .execute(&mut *tx)
        .await
        .expect("take type seed lock");
    let fields = vec![FieldDefinition::new("field_photo", FieldType::File).label("Photo")];
    let settings = serde_json::json!({ "fields": serde_json::to_value(&fields).unwrap() });
    sqlx::query(
        "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
         VALUES ($1, 'Gather Row Files Test', 'Fixture type', true, 'Title', 'core', $2) \
         ON CONFLICT (type) DO UPDATE SET settings = EXCLUDED.settings",
    )
    .bind(ITEM_TYPE)
    .bind(&settings)
    .execute(&mut *tx)
    .await
    .expect("seed item type");
    tx.commit().await.expect("commit type seed");
    app.state
        .content_types()
        .replace(
            ITEM_TYPE,
            "Gather Row Files Test",
            Some("Fixture type"),
            settings,
        )
        .await
        .ok();
}

/// Give image `file` its media item, saying `alt`.
async fn describe(app: &TestApp, file: Uuid, alt: &str) {
    let media_type: String = sqlx::query_scalar("SELECT media_type_ensure('image')")
        .fetch_one(&app.db)
        .await
        .expect("the image media type");
    let media = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO item (id, type, title, author_id, status, created, changed, fields, item_group_id) \
         VALUES ($1, $2, 'Photo', $3, 1, 1, 1, $4, $1)",
    )
    .bind(media)
    .bind(&media_type)
    .bind(Uuid::nil())
    .bind(serde_json::json!({ "file": file, "alt": alt }))
    .execute(&app.db)
    .await
    .expect("the photo's media item");
    let pool = app.db.clone();
    common::defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(media)
            .execute(&pool)
            .await;
    });
    sqlx::query("UPDATE file_managed SET media_id = $2, status = 1 WHERE id = $1")
        .bind(file)
        .bind(media)
        .execute(&app.db)
        .await
        .expect("the media item owns its file");
}

/// A photo uploaded as `filename` with `alt` as its alt text.
async fn photo(app: &TestApp, filename: &str, alt: &str) -> Uuid {
    let files = app.state.files();
    let upload = files
        .upload(Uuid::nil(), filename, "image/png", &png_bytes())
        .await
        .expect("upload");
    describe(app, upload.id, alt).await;
    upload.id
}

async fn create_item(app: &TestApp, marker: &str, label: &str, fields: serde_json::Value) -> Uuid {
    ensure_item_type(app).await;
    app.state
        .items()
        .create(
            CreateItem {
                item_type: ITEM_TYPE.to_string(),
                title: format!("{marker} {label}"),
                author_id: Uuid::nil(),
                status: Some(1),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(fields),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: Some("gather row files test".to_string()),
            },
            &admin(),
        )
        .await
        .expect("create item")
        .id
}

async fn gather_rows(app: &TestApp, marker: &str, viewer: UserContext) -> Vec<serde_json::Value> {
    gather_fields(app, marker, Vec::new(), viewer).await
}

async fn gather_fields(
    app: &TestApp,
    marker: &str,
    fields: Vec<QueryField>,
    viewer: UserContext,
) -> Vec<serde_json::Value> {
    let definition = QueryDefinition {
        fields,
        base_table: "item".to_string(),
        item_type: Some(ITEM_TYPE.to_string()),
        filters: vec![QueryFilter {
            table_alias: None,
            field: "title".to_string(),
            operator: FilterOperator::Contains,
            value: FilterValue::String(marker.to_string()),
            exposed: false,
            exposed_label: None,
            widget: Default::default(),
        }],
        ..Default::default()
    };
    let ctx = QueryContext {
        current_user_id: Some(viewer.id),
        viewer: Some(viewer),
        url_args: HashMap::new(),
        current_item_id: None,
        current_item_fields: None,
        language: None,
        page_at: None,
        page_size_cap: None,
    };
    app.state
        .gather()
        .execute_definition(
            &definition,
            &display(),
            1,
            HashMap::new(),
            LIVE_STAGE_ID,
            &ctx,
        )
        .await
        .expect("gather executes")
        .items
}

/// A teaser list's image: the row carries the file's public URL, name, type
/// and alt text next to the bare id it always had.
#[test]
fn a_rows_file_field_carries_its_url_and_alt_text() {
    run_test(async {
        let app = shared_app().await;
        let marker = format!("rowfiles{}", Uuid::now_v7().simple());
        let id = photo(app, "stage.png", "The main stage, before the doors open").await;
        create_item(
            app,
            &marker,
            "illustrated",
            serde_json::json!({ "field_photo": id.to_string() }),
        )
        .await;
        let uri: String = sqlx::query_scalar("SELECT uri FROM file_managed WHERE id = $1")
            .bind(id)
            .fetch_one(&app.db)
            .await
            .expect("file uri");

        let rows = gather_rows(app, &marker, reader()).await;
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!(
            row["fields"]["field_photo"].as_str(),
            Some(id.to_string().as_str()),
            "the bare id is still there: {row}"
        );
        let files = row["files"]["field_photo"]
            .as_array()
            .unwrap_or_else(|| panic!("files.field_photo is a list: {row}"));
        assert_eq!(files.len(), 1, "{row}");
        let file = &files[0];
        assert_eq!(file["id"].as_str(), Some(id.to_string().as_str()));
        assert_eq!(
            file["url"].as_str(),
            Some(app.state.files().storage().public_url(&uri).as_str())
        );
        assert_eq!(file["filename"].as_str(), Some("stage.png"));
        assert_eq!(file["mime"].as_str(), Some("image/png"));
        assert_eq!(
            file["alt"].as_str(),
            Some("The main stage, before the doors open")
        );
    });
}

/// A gather that projects the File field on its own, rather than the whole
/// item, gets the same: the value is read from the row's own key.
#[test]
fn a_projected_file_field_is_resolved_too() {
    run_test(async {
        let app = shared_app().await;
        let marker = format!("rowfilesproj{}", Uuid::now_v7().simple());
        let id = photo(app, "projected.png", "Projected").await;
        create_item(
            app,
            &marker,
            "projected",
            serde_json::json!({ "field_photo": id.to_string() }),
        )
        .await;
        let field = |name: &str| QueryField {
            field_name: name.to_string(),
            table_alias: None,
            label: None,
        };
        let rows = gather_fields(
            app,
            &marker,
            vec![field("id"), field("title"), field("fields.field_photo")],
            reader(),
        )
        .await;
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0]["files"]["field_photo"][0]["alt"].as_str(),
            Some("Projected"),
            "{}",
            rows[0]
        );
    });
}

/// A row whose field names a file its item does not reference (a value
/// written past the item service, so no reference was recorded) gets no
/// entry for it: the row is not a way to reach a file `/files/{path}` would
/// refuse this viewer.
#[test]
fn a_file_the_rows_item_does_not_reference_is_left_out() {
    run_test(async {
        let app = shared_app().await;
        let marker = format!("rowfilesunref{}", Uuid::now_v7().simple());
        let id = photo(app, "private.png", "Not for this row").await;
        let item = create_item(app, &marker, "plain", serde_json::json!({})).await;
        sqlx::query(
            "UPDATE item SET fields = jsonb_set(fields, '{field_photo}', to_jsonb($2::text)) \
             WHERE id = $1",
        )
        .bind(item)
        .bind(id.to_string())
        .execute(&app.db)
        .await
        .expect("name the file without referencing it");

        let rows = gather_rows(app, &marker, reader()).await;
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0]["fields"]["field_photo"].as_str(),
            Some(id.to_string().as_str()),
            "the row names the file: {}",
            rows[0]
        );
        assert!(
            rows[0].get("files").is_none(),
            "an unreferenced file is not resolved: {}",
            rows[0]
        );

        // An administrator may fetch any file, so the row shows it to them.
        let rows = gather_rows(app, &marker, admin()).await;
        assert_eq!(
            rows[0]["files"]["field_photo"][0]["alt"].as_str(),
            Some("Not for this row"),
            "{}",
            rows[0]
        );
    });
}

/// A gather that defines its own `files` keeps it: the enrichment never
/// replaces a key the gather already set.
#[test]
fn a_gathers_own_files_key_is_not_replaced() {
    run_test(async {
        let app = shared_app().await;
        let marker = format!("rowfilesown{}", Uuid::now_v7().simple());
        let id = photo(app, "own.png", "Own").await;
        create_item(
            app,
            &marker,
            "own",
            serde_json::json!({ "field_photo": id.to_string() }),
        )
        .await;
        let field = |name: &str, label: Option<&str>| QueryField {
            field_name: name.to_string(),
            table_alias: None,
            label: label.map(str::to_string),
        };
        let rows = gather_fields(
            app,
            &marker,
            vec![
                field("id", None),
                field("fields.field_photo", None),
                field("fields.field_photo", Some("files")),
            ],
            reader(),
        )
        .await;
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0]["files"].as_str(),
            Some(id.to_string().as_str()),
            "the gather's own `files` column survives: {}",
            rows[0]
        );
    });
}

/// A row with no file gets no `files` key at all, so a template's
/// `{% if row.files %}` is the whole test.
#[test]
fn a_row_naming_no_file_gets_no_files() {
    run_test(async {
        let app = shared_app().await;
        let marker = format!("rowfilesnone{}", Uuid::now_v7().simple());
        create_item(app, &marker, "plain", serde_json::json!({})).await;
        let rows = gather_rows(app, &marker, reader()).await;
        assert_eq!(rows.len(), 1);
        assert!(rows[0].get("files").is_none(), "{}", rows[0]);
    });
}

// -------------------------------------------------------------------------
// Query count: one query for the whole page, never one per row
// -------------------------------------------------------------------------

struct Events(Arc<Mutex<Vec<String>>>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Events {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        self.0
            .lock()
            .unwrap()
            .push(event.metadata().target().to_string());
    }
}

/// `run`'s own result, and the number of `sqlx::query` statements it issued.
async fn statement_count<F: std::future::Future<Output = T>, T>(run: F) -> (T, usize) {
    common::scoped_subscribers_see_every_callsite();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::registry().with(Events(seen.clone()));
    let result = run.with_subscriber(subscriber).await;
    let count = seen
        .lock()
        .unwrap()
        .iter()
        .filter(|t| *t == "sqlx::query")
        .count();
    assert!(
        count > 0,
        "setup: the scoped subscriber saw no sqlx::query statement, so it is not capturing"
    );
    (result, count)
}

/// Twenty rows sharing one photo and twenty rows with twenty photos cost the
/// same statements: the files are read in one query for the page, so only
/// the number of distinct files differs between the two, and it costs nothing.
#[test]
fn twenty_photos_cost_what_one_shared_photo_does() {
    run_test(async {
        let app = shared_app().await;

        let shared = format!("rowfilescount{}", Uuid::now_v7().simple());
        let id = photo(app, "shared.png", "Shared").await;
        for n in 1..=20 {
            create_item(
                app,
                &shared,
                &format!("{n}"),
                serde_json::json!({ "field_photo": id.to_string() }),
            )
            .await;
        }

        let distinct = format!("rowfilescount{}", Uuid::now_v7().simple());
        for n in 1..=20 {
            let id = photo(app, &format!("distinct-{n}.png"), &format!("Photo {n}")).await;
            create_item(
                app,
                &distinct,
                &format!("{n}"),
                serde_json::json!({ "field_photo": id.to_string() }),
            )
            .await;
        }
        // Warm the content type cache, so neither count includes loading it.
        gather_rows(app, &shared, reader()).await;

        let (shared_rows, shared_count) =
            statement_count(gather_rows(app, &shared, reader())).await;
        assert_eq!(shared_rows.len(), 20);
        assert!(shared_rows.iter().all(|r| r.get("files").is_some()));

        let (distinct_rows, distinct_count) =
            statement_count(gather_rows(app, &distinct, reader())).await;
        assert_eq!(distinct_rows.len(), 20);
        assert!(distinct_rows.iter().all(|r| r.get("files").is_some()));

        assert_eq!(
            shared_count, distinct_count,
            "a gather's queries must not grow with its files: {shared_count} for one \
             shared photo, {distinct_count} for twenty"
        );
    });
}

/// Which files a row may show is decided by its own item, whatever the gather
/// calls `id`: a field labelled `id` that names an item the viewer cannot see
/// does not open that item's file (B631).
#[test]
fn a_field_labelled_id_does_not_open_another_items_file() {
    run_test(async {
        let app = shared_app().await;
        let marker = format!("rowfilesid{}", Uuid::now_v7().simple());
        let id = photo(app, "hidden.png", "A hidden item's").await;
        let hidden = create_item(
            app,
            &format!("not{marker}"),
            "hidden",
            serde_json::json!({ "field_photo": id.to_string() }),
        )
        .await;
        let item = create_item(
            app,
            &format!("the {marker}"),
            "plain",
            serde_json::json!({}),
        )
        .await;
        sqlx::query("UPDATE item SET status = 0 WHERE id = $1")
            .bind(hidden)
            .execute(&app.db)
            .await
            .expect("hide the item");
        sqlx::query("UPDATE item SET fields = $2 WHERE id = $1")
            .bind(item)
            .bind(serde_json::json!({ "field_photo": id, "other": hidden }))
            .execute(&app.db)
            .await
            .expect("name the file and the item without referencing them");
        let field = |name: &str, label: Option<&str>| QueryField {
            field_name: name.to_string(),
            table_alias: None,
            label: label.map(str::to_string),
        };
        let rows = gather_fields(
            app,
            &format!("the {marker}"),
            vec![
                field("fields.other", Some("id")),
                field("fields.field_photo", None),
            ],
            reader(),
        )
        .await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["id"], serde_json::json!(hidden), "{}", rows[0]);
        assert!(rows[0].get("files").is_none(), "{}", rows[0]);
    });
}
