#![allow(clippy::unwrap_used, clippy::expect_used)]
//! B337: Gather against the ordinary listings a content site needs.
//!
//! Proof, against a real database, for the rows of the checklist in
//! `docs/design/gather-capability-audit.md` that no existing test already
//! answers. Each test's doc comment names the row(s) it settles and the verdict
//! the audit document records. A row the existing suite already answers is not
//! repeated here; the audit cites that file directly instead:
//! `gather_row_url_test.rs` (pretty URL), `gather_row_author_test.rs` (author
//! display name, referenced item via include), `gather_translation_overlay_test.rs`
//! (language with fallback), `gather_access_test.rs` (published/stage aware),
//! `gather_sort_test.rs` (sort by a field), `gather_current_item_test.rs`
//! (related items, the current item's own tags), `category_reference_test.rs`
//! (a category/tag and its descendants), `listing_settings_test.rs` (a tag page
//! at a pretty route), `feed_test.rs` (an RSS/Atom feed), and
//! `gather_language_test.rs` (`summaries_are_refused_on_content`: a count is
//! refused on content, the reason the "counts" row is `missing`).
//!
//! Requires Postgres + Redis (the shared `TestApp`); runs in CI.

mod common;

use std::collections::HashMap;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{TestApp, run_test, shared_app};
use tower::ServiceExt;
use trovato_kernel::gather::types::{GatherQuery, QuerySort};
use trovato_kernel::gather::{
    ContextualValue, DisplayFormat, FilterOperator, FilterValue, IncludeDefinition, PagerConfig,
    PagerStyle, QueryContext, QueryDefinition, QueryDisplay, QueryFilter, QueryRelationship,
    SortDirection,
};
use trovato_kernel::middleware::language::ResolvedLanguage;
use trovato_kernel::models::CreateItem;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::tap::UserContext;
use trovato_sdk::types::{FieldDefinition, FieldType};
use uuid::Uuid;

/// Advisory-lock key guarding this file's item-type seeding.
const TYPE_SEED_LOCK: i64 = 0x_B337_0000_0001;

const ITEM_TYPE: &str = "gather_capability_audit_test";

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

fn display() -> QueryDisplay {
    QueryDisplay {
        format: DisplayFormat::List,
        items_per_page: Some(50),
        pager: PagerConfig {
            enabled: false,
            style: PagerStyle::Full,
            show_count: false,
            zero_based: false,
        },
        empty_text: None,
        header: None,
        footer: None,
        canonical_url: None,
        routes: Vec::new(),
        feed: None,
    }
}

async fn ensure_item_type(app: &TestApp) {
    let mut tx = app.db.begin().await.expect("begin type seed");
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(TYPE_SEED_LOCK)
        .execute(&mut *tx)
        .await
        .expect("take type seed lock");

    let fields = vec![
        FieldDefinition::new("field_photo", FieldType::File).label("Photo"),
        FieldDefinition::new("field_book_id", FieldType::Text { max_length: None })
            .label("Book id"),
        FieldDefinition::new("field_weight", FieldType::Integer).label("Weight"),
    ];
    let settings = serde_json::json!({ "fields": serde_json::to_value(&fields).unwrap() });
    sqlx::query(
        "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
         VALUES ($1, 'Gather Capability Audit Test', 'Fixture type', true, 'Title', 'core', $2) \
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
            "Gather Capability Audit Test",
            Some("Fixture type"),
            settings,
        )
        .await
        .ok();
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
                log: Some("gather capability audit test".to_string()),
            },
            &admin(),
        )
        .await
        .expect("create item")
        .id
}

fn marker_filter(marker: &str) -> QueryFilter {
    QueryFilter {
        field: "title".to_string(),
        operator: FilterOperator::Contains,
        value: FilterValue::String(marker.to_string()),
        exposed: false,
        exposed_label: None,
        widget: Default::default(),
    }
}

async fn run(
    app: &TestApp,
    definition: QueryDefinition,
    display: &QueryDisplay,
    page: u32,
) -> trovato_kernel::gather::GatherResult {
    let ctx = QueryContext {
        current_user_id: None,
        viewer: Some(admin()),
        url_args: HashMap::new(),
        language: None,
        current_item_id: None,
        current_item_fields: None,
    };
    app.state
        .gather()
        .execute_definition(
            &definition,
            display,
            page,
            HashMap::new(),
            LIVE_STAGE_ID,
            &ctx,
        )
        .await
        .expect("gather executes")
}

fn png_bytes() -> Vec<u8> {
    let img = image::RgbImage::from_fn(4, 4, |x, y| image::Rgb([x as u8 * 60, y as u8 * 60, 0]));
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

fn titles(rows: &[serde_json::Value]) -> Vec<String> {
    rows.iter()
        .filter_map(|r| r.get("title").and_then(|t| t.as_str()).map(String::from))
        .collect()
}

// ---------------------------------------------------------------------------
// Row 8: pagination with a total.
// ---------------------------------------------------------------------------

/// Row 8 (pagination with a total): **works**. `GatherResult` carries the true
/// total across every page, not just the page in hand, and the first/last page
/// report `has_prev`/`has_next` correctly.
#[test]
fn pagination_reports_the_true_total_across_every_page() {
    run_test(async {
        let app = shared_app().await;
        let marker = format!("pagetotal{}", Uuid::now_v7().simple());
        for n in 0..5 {
            create_item(app, &marker, &format!("P{n}"), serde_json::json!({})).await;
        }

        let definition = QueryDefinition {
            base_table: "item".to_string(),
            item_type: Some(ITEM_TYPE.to_string()),
            filters: vec![marker_filter(&marker)],
            sorts: vec![QuerySort {
                field: "title".to_string(),
                direction: SortDirection::Asc,
                nulls: None,
            }],
            stage_aware: true,
            ..Default::default()
        };
        let display = QueryDisplay {
            items_per_page: Some(2),
            ..display()
        };

        let page1 = run(app, definition.clone(), &display, 1).await;
        assert_eq!(
            page1.total, 5,
            "the total counts every matching row, not the page"
        );
        assert_eq!(page1.total_pages, 3);
        assert!(!page1.has_prev);
        assert!(page1.has_next);
        assert_eq!(page1.items.len(), 2);

        let page3 = run(app, definition, &display, 3).await;
        assert_eq!(page3.items.len(), 1, "the last page is a partial page");
        assert!(page3.has_prev);
        assert!(!page3.has_next, "the last page has no next page");
    });
}

// ---------------------------------------------------------------------------
// Row 3: an author's posts, including the pretty-URL account route.
// ---------------------------------------------------------------------------

/// Row 3 (an author's posts): **works but undocumented**. Filtering
/// `author_id equals` a known id lists one author's posts directly, and
/// `GatherRouteParam { user: true }` resolves an account name in a pretty path
/// (`/blog/author/{user}`) to that id before the filter ever runs — no shipped
/// migration demonstrates either.
#[test]
fn author_route_param_resolves_an_account_name_to_their_posts() {
    run_test(async {
        let app = shared_app().await;
        let marker = format!("authorrte{}", Uuid::now_v7().simple());
        let name = format!("b337author-{}", Uuid::now_v7().simple());
        app.create_test_user(&name, "test-password-123", &format!("{name}@example.com"))
            .await;
        let author_id: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE name = $1")
            .bind(&name)
            .fetch_one(&app.db)
            .await
            .expect("author id");

        ensure_item_type(app).await;
        app.state
            .items()
            .create(
                CreateItem {
                    item_type: ITEM_TYPE.to_string(),
                    title: format!("{marker} by-author"),
                    author_id,
                    status: Some(1),
                    promote: Some(0),
                    sticky: Some(0),
                    fields: Some(serde_json::json!({})),
                    stage_id: Some(LIVE_STAGE_ID),
                    language: Some("en".to_string()),
                    log: None,
                },
                &admin(),
            )
            .await
            .expect("create item as the named author");
        create_item(app, &marker, "by-someone-else", serde_json::json!({})).await;

        let route_path = format!("/b337-authors-{marker}/{{user}}");
        let query: GatherQuery = serde_json::from_value(serde_json::json!({
            "query_id": format!("b337_author_{marker}"),
            "label": "By author",
            "definition": {
                "base_table": "item",
                "item_type": ITEM_TYPE,
                "filters": [
                    { "field": "title", "operator": "contains", "value": marker },
                    { "field": "author_id", "operator": "equals", "value": { "url_arg": "author" } }
                ]
            },
            "display": {
                "format": "list",
                "items_per_page": 10,
                "routes": [{
                    "path": route_path,
                    "params": [{ "segment": "user", "param": "author", "user": true }]
                }]
            },
            "plugin": "core"
        }))
        .expect("gather deserializes");
        app.state
            .gather()
            .register_query(query.clone())
            .await
            .expect("register gather");

        let session_layer = trovato_kernel::session::create_session_layer(
            &trovato_test_utils::env::redis_url(),
            tower_sessions::cookie::SameSite::Strict,
            trovato_kernel::session::CookieSecure::Always,
        )
        .await
        .expect("create session layer");
        let router = trovato_kernel::routes::gather_routes::build_gather_route_router(
            std::slice::from_ref(&query),
        )
        .with_state(app.state.clone())
        .layer(axum::Extension(ResolvedLanguage("en".to_string())))
        .layer(session_layer);

        let response = router
            .oneshot(
                Request::get(format!("/b337-authors-{marker}/{name}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("serve");
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let html = String::from_utf8_lossy(&bytes);
        assert!(
            html.contains(&format!("{marker} by-author")),
            "the author's own post is listed: {html}"
        );
        assert!(
            !html.contains(&format!("{marker} by-someone-else")),
            "a post by a different author is not: {html}"
        );

        sqlx::query("DELETE FROM gather_query WHERE query_id = $1")
            .bind(&query.query_id)
            .execute(&app.db)
            .await
            .ok();
    });
}

// ---------------------------------------------------------------------------
// Row 6 and 18: a table of contents (a plural include, ordered by weight) and
// a referenced item's title and URL.
// ---------------------------------------------------------------------------

/// Rows 6 (a table of contents) and 18 (a referenced item's title and URL):
/// **works but undocumented**. A plural `include` matched on a parent/child
/// field, with its own `sorts`, nests a book's chapters under it in weight
/// order; each chapter row, resolved by the same pipeline as a top-level
/// gather, carries its own `title` and `url` with no extra query (the include
/// is batched, not one gather per parent row).
#[test]
fn a_plural_include_lists_a_table_of_contents_in_weight_order() {
    run_test(async {
        let app = shared_app().await;
        let marker = format!("toc{}", Uuid::now_v7().simple());
        let book_id = create_item(app, &marker, "book", serde_json::json!({})).await;
        create_item(
            app,
            &marker,
            "chapter-2",
            serde_json::json!({ "field_book_id": book_id.to_string(), "field_weight": 2 }),
        )
        .await;
        create_item(
            app,
            &marker,
            "chapter-1",
            serde_json::json!({ "field_book_id": book_id.to_string(), "field_weight": 1 }),
        )
        .await;
        create_item(
            app,
            &format!("{marker}-other-book"),
            "unrelated-chapter",
            serde_json::json!({ "field_book_id": Uuid::now_v7().to_string(), "field_weight": 1 }),
        )
        .await;

        let mut includes = HashMap::new();
        includes.insert(
            "chapters".to_string(),
            IncludeDefinition {
                definition: QueryDefinition {
                    base_table: "item".to_string(),
                    item_type: Some(ITEM_TYPE.to_string()),
                    sorts: vec![QuerySort {
                        field: "fields.field_weight".to_string(),
                        direction: SortDirection::Asc,
                        nulls: None,
                    }],
                    stage_aware: true,
                    ..Default::default()
                },
                parent_field: "id".to_string(),
                child_field: "fields.field_book_id".to_string(),
                singular: false,
                display: None,
            },
        );
        let definition = QueryDefinition {
            base_table: "item".to_string(),
            item_type: Some(ITEM_TYPE.to_string()),
            filters: vec![QueryFilter {
                field: "title".to_string(),
                operator: FilterOperator::Equals,
                value: FilterValue::String(format!("{marker} book")),
                exposed: false,
                exposed_label: None,
                widget: Default::default(),
            }],
            includes,
            stage_aware: true,
            ..Default::default()
        };

        let result = run(app, definition, &display(), 1).await;
        assert_eq!(result.items.len(), 1, "one book: {:?}", result.items);
        let chapters = result.items[0]["chapters"]
            .as_array()
            .unwrap_or_else(|| panic!("the include is a list: {:?}", result.items[0]));
        assert_eq!(
            titles(chapters),
            vec![format!("{marker} chapter-1"), format!("{marker} chapter-2")],
            "the table of contents is in weight order, not creation order"
        );
        for chapter in chapters {
            assert!(
                chapter.get("url").and_then(|u| u.as_str()).is_some(),
                "a referenced item's row carries its own url: {chapter:?}"
            );
            assert!(
                chapter.get("title").and_then(|t| t.as_str()).is_some(),
                "a referenced item's row carries its own title: {chapter:?}"
            );
        }
    });
}

// ---------------------------------------------------------------------------
// Rows 7 and 17: a teaser list with images; an image field's file URL and alt
// text.
// ---------------------------------------------------------------------------

/// Rows 7 (a teaser list with images) and 17 (an image field's file URL and
/// alt text): **missing**. The item page resolves a File field into
/// `{id, url, filename, mime, alt}` (`ItemService::referenced_files`,
/// `item_service.rs`), but Gather's row pipeline has no equivalent: a gather's
/// row still carries only the bare `file_managed` id it was stored with, for
/// every row in the page, so a teaser list cannot render an `<img>` without a
/// hand-rolled relationship and a URL the template has no filter to build from
/// `file_managed.uri` (`local://...`, not a servable path).
#[test]
fn a_gather_row_carries_only_the_bare_file_id_no_url_or_alt() {
    run_test(async {
        let app = shared_app().await;
        let marker = format!("imggap{}", Uuid::now_v7().simple());

        let files = app.state.files();
        let photo = files
            .upload(Uuid::nil(), "stage.png", "image/png", &png_bytes())
            .await
            .expect("upload");
        files
            .set_alt_text(photo.id, Some("A worked example, so it isn't missed"))
            .await
            .expect("set alt text");

        create_item(
            app,
            &marker,
            "illustrated",
            serde_json::json!({ "field_photo": photo.id.to_string() }),
        )
        .await;

        let definition = QueryDefinition {
            base_table: "item".to_string(),
            item_type: Some(ITEM_TYPE.to_string()),
            filters: vec![marker_filter(&marker)],
            stage_aware: true,
            ..Default::default()
        };
        let result = run(app, definition, &display(), 1).await;
        assert_eq!(result.items.len(), 1);
        let row = &result.items[0];
        let photo_value = &row["fields"]["field_photo"];
        assert_eq!(
            photo_value.as_str(),
            Some(photo.id.to_string().as_str()),
            "the row carries the bare file id, got {photo_value:?}"
        );
        assert!(
            row.get("field_photo_url").is_none()
                && !format!("{row}").contains("stage.png")
                && !format!("{row}").contains("A worked example"),
            "no automatic enrichment resolves the id to a URL or alt text: {row:?}"
        );
    });
}

/// Row 7/17 continued: a hand-written `relationship` cannot reach
/// `file_managed` at all when the local side is a File field, because
/// `QueryRelationship.local_field` joins on a literal base-table *column*
/// (`add_joins`, `query_builder.rs`) — the same `field_expr`/JSONB-extraction
/// step that lets a `filters`/`fields` entry read `"fields.field_photo"` is
/// never applied to a join condition. So even a site builder willing to write
/// raw relationship JSON by hand cannot join on a File field's value; the SQL
/// fails outright (`column item.fields.field_photo does not exist`), not as a
/// type mismatch. This is a real, additional gap over the two this file
/// already demonstrates, not just a convenience it would be nice to automate.
#[test]
fn a_manual_relationship_cannot_join_on_a_jsonb_field_value() {
    run_test(async {
        let app = shared_app().await;
        let marker = format!("imgjoin{}", Uuid::now_v7().simple());

        let files = app.state.files();
        let photo = files
            .upload(Uuid::nil(), "join.png", "image/png", &png_bytes())
            .await
            .expect("upload");
        files
            .set_alt_text(photo.id, Some("Joined alt text"))
            .await
            .expect("set alt text");

        create_item(
            app,
            &marker,
            "joined",
            serde_json::json!({ "field_photo": photo.id.to_string() }),
        )
        .await;

        let definition = QueryDefinition {
            base_table: "item".to_string(),
            item_type: Some(ITEM_TYPE.to_string()),
            filters: vec![marker_filter(&marker)],
            relationships: vec![QueryRelationship {
                name: "photo".to_string(),
                target_table: "file_managed".to_string(),
                join_type: Default::default(),
                local_field: "fields.field_photo".to_string(),
                foreign_field: "id".to_string(),
            }],
            fields: vec![
                trovato_kernel::gather::QueryField {
                    field_name: "title".to_string(),
                    table_alias: None,
                    label: None,
                },
                trovato_kernel::gather::QueryField {
                    field_name: "uri".to_string(),
                    table_alias: Some("photo".to_string()),
                    label: Some("photo_uri".to_string()),
                },
                trovato_kernel::gather::QueryField {
                    field_name: "alt_text".to_string(),
                    table_alias: Some("photo".to_string()),
                    label: Some("photo_alt".to_string()),
                },
            ],
            stage_aware: true,
            ..Default::default()
        };

        let outcome = app
            .state
            .gather()
            .execute_definition(
                &definition,
                &display(),
                1,
                HashMap::new(),
                LIVE_STAGE_ID,
                &QueryContext {
                    current_user_id: None,
                    viewer: Some(admin()),
                    url_args: HashMap::new(),
                    current_item_id: None,
                    current_item_fields: None,
                    language: None,
                },
            )
            .await;

        let error = outcome.expect_err(
            "a relationship joined on a `fields.*` path fails outright, it does not \
             quietly give the wrong rows",
        );
        let message = format!("{error:#}").to_lowercase();
        assert!(
            message.contains("fields.field_photo") && message.contains("does not exist"),
            "the join condition treats \"fields.field_photo\" as a literal column \
             name, not a JSONB extraction, so Postgres refuses it outright: {error:#}"
        );
    });
}

// ---------------------------------------------------------------------------
// Row 4 and 20: a year archive; a date group.
// ---------------------------------------------------------------------------

/// Rows 4 (a year archive) and 20 (a date group): **missing** as a
/// visitor-facing, config-only capability. A literal, pre-computed epoch range
/// filters `created` correctly (a numeric `UrlArg` string even parses and
/// compares numerically, via `FilterValue::as_i64`, not as text) — so a year
/// archive can be built if something converts "2026" to epoch bounds before
/// the gather runs. But nothing in the definition grammar performs that
/// conversion: there is no "year" or "date-bucket" operator, so a config-only
/// `/archive/{year}` route has no way to turn the single segment "2026" into
/// the pair of epoch bounds `created` actually needs. Passing the bare
/// calendar year through as if it were itself a bound filters nothing useful.
#[test]
fn a_literal_epoch_range_filters_created_but_a_bare_year_does_not() {
    run_test(async {
        let app = shared_app().await;
        let marker = format!("yeararch{}", Uuid::now_v7().simple());

        let year_2020_start = 1_577_836_800_i64; // 2020-01-01T00:00:00Z
        let year_2021_start = 1_609_459_200_i64; // 2021-01-01T00:00:00Z

        let in_2020 = create_item(app, &marker, "in-2020", serde_json::json!({})).await;
        sqlx::query("UPDATE item SET created = $1 WHERE id = $2")
            .bind(year_2020_start + 86_400)
            .bind(in_2020)
            .execute(&app.db)
            .await
            .expect("backdate item into 2020");
        let in_2021 = create_item(app, &marker, "in-2021", serde_json::json!({})).await;
        sqlx::query("UPDATE item SET created = $1 WHERE id = $2")
            .bind(year_2021_start + 86_400)
            .bind(in_2021)
            .execute(&app.db)
            .await
            .expect("backdate item into 2021");

        // A literal, pre-computed epoch range: this half works.
        let literal_range = QueryDefinition {
            base_table: "item".to_string(),
            item_type: Some(ITEM_TYPE.to_string()),
            filters: vec![
                marker_filter(&marker),
                QueryFilter {
                    field: "created".to_string(),
                    operator: FilterOperator::GreaterOrEqual,
                    value: FilterValue::Integer(year_2020_start),
                    exposed: false,
                    exposed_label: None,
                    widget: Default::default(),
                },
                QueryFilter {
                    field: "created".to_string(),
                    operator: FilterOperator::LessThan,
                    value: FilterValue::Integer(year_2021_start),
                    exposed: false,
                    exposed_label: None,
                    widget: Default::default(),
                },
            ],
            stage_aware: true,
            ..Default::default()
        };
        let result = run(app, literal_range, &display(), 1).await;
        assert_eq!(
            titles(&result.items),
            vec![format!("{marker} in-2020")],
            "a literal epoch range correctly selects one year"
        );

        // The same shape, but the bound is the bare calendar year a
        // config-only `/archive/{year}` route would actually have to hand it —
        // there is no definition-level operator to turn "2020" into
        // `year_2020_start`, so the filter has to use the year number as if it
        // were itself the epoch bound, which selects nothing useful.
        let mut ctx = HashMap::new();
        ctx.insert("year".to_string(), "2020".to_string());
        let bare_year_range = QueryDefinition {
            base_table: "item".to_string(),
            item_type: Some(ITEM_TYPE.to_string()),
            filters: vec![
                marker_filter(&marker),
                QueryFilter {
                    field: "created".to_string(),
                    operator: FilterOperator::GreaterOrEqual,
                    value: FilterValue::Contextual(ContextualValue::UrlArg("year".to_string())),
                    exposed: false,
                    exposed_label: None,
                    widget: Default::default(),
                },
            ],
            // The assertion below compares two rows in order; without a sort
            // the order is the plan's, and CI has seen it swap.
            sorts: vec![QuerySort {
                field: "created".to_string(),
                direction: SortDirection::Asc,
                nulls: None,
            }],
            stage_aware: true,
            ..Default::default()
        };
        let query_ctx = QueryContext {
            current_user_id: None,
            viewer: Some(admin()),
            url_args: ctx,
            current_item_id: None,
            current_item_fields: None,
            language: None,
        };
        let result = app
            .state
            .gather()
            .execute_definition(
                &bare_year_range,
                &display(),
                1,
                HashMap::new(),
                LIVE_STAGE_ID,
                &query_ctx,
            )
            .await
            .expect("the filter executes; it is simply useless, not an error");
        // The definition carries no sort, so the two rows can come back in
        // either order; it is the set that matters here, not which one is
        // first (unlike the tests above that name their own row order).
        let mut got = titles(&result.items);
        got.sort();
        assert_eq!(
            got,
            vec![format!("{marker} in-2020"), format!("{marker} in-2021")],
            "`created >= 2020` (the year number, not an epoch second) matches \
             both fixture years — the definition grammar has no way to turn a \
             bare year into the epoch bounds a year archive needs"
        );
    });
}

// ---------------------------------------------------------------------------
// Row 21: random or featured first.
// ---------------------------------------------------------------------------

/// Row 21 (random or featured first): **partly works, partly missing**.
/// Sorting on `sticky` before `created` puts a featured item first regardless
/// of recency (an ordinary multi-column sort, no new capability needed). A
/// *random* order has no `SortDirection` variant at all: the JSON a migration
/// would write for it fails to deserialize outright, rather than silently
/// falling back to something else.
#[test]
fn featured_first_works_via_sticky_then_created_random_order_has_no_variant() {
    run_test(async {
        let app = shared_app().await;
        let marker = format!("featfirst{}", Uuid::now_v7().simple());
        create_item(app, &marker, "plain-newer", serde_json::json!({})).await;
        let featured = create_item(app, &marker, "featured-older", serde_json::json!({})).await;
        sqlx::query("UPDATE item SET sticky = 1, created = created - 1000 WHERE id = $1")
            .bind(featured)
            .execute(&app.db)
            .await
            .expect("mark featured and backdate it");

        let definition = QueryDefinition {
            base_table: "item".to_string(),
            item_type: Some(ITEM_TYPE.to_string()),
            filters: vec![marker_filter(&marker)],
            sorts: vec![
                QuerySort {
                    field: "sticky".to_string(),
                    direction: SortDirection::Desc,
                    nulls: None,
                },
                QuerySort {
                    field: "created".to_string(),
                    direction: SortDirection::Desc,
                    nulls: None,
                },
            ],
            stage_aware: true,
            ..Default::default()
        };
        let result = run(app, definition, &display(), 1).await;
        assert_eq!(
            titles(&result.items),
            vec![
                format!("{marker} featured-older"),
                format!("{marker} plain-newer")
            ],
            "the featured (sticky) row sorts first despite being older"
        );

        let random_sort_json = r#"{"field": "created", "direction": "random", "nulls": null}"#;
        let parsed: Result<QuerySort, _> = serde_json::from_str(random_sort_json);
        assert!(
            parsed.is_err(),
            "a migration asking for random order fails to deserialize, \
             rather than falling back to asc/desc: {parsed:?}"
        );
    });
}

// ---------------------------------------------------------------------------
// Row 22: an exposed filter or sort a visitor can change.
// ---------------------------------------------------------------------------

/// Row 22 (an exposed filter or sort a visitor can change): a *filter*
/// **works** (`resolve_exposed_filters`, exercised throughout this suite and
/// in `listing_settings_test.rs`'s tag pages). An exposed *sort* is
/// **missing**: `QuerySort` carries no `exposed`/`exposed_label`, so writing
/// them in a definition's JSON is silently dropped on the next round trip,
/// not an error and not a visitor-facing control.
#[test]
fn an_exposed_sort_has_nowhere_to_live_on_quersort() {
    let with_exposed_keys = serde_json::json!({
        "field": "created",
        "direction": "desc",
        "nulls": null,
        "exposed": true,
        "exposed_label": "Sort by"
    });
    let sort: QuerySort =
        serde_json::from_value(with_exposed_keys).expect("unknown keys are not a parse error");
    let round_tripped = serde_json::to_value(&sort).expect("serializes");
    assert!(
        round_tripped.get("exposed").is_none() && round_tripped.get("exposed_label").is_none(),
        "QuerySort has nothing to hold these keys, so they never survive a round trip: {round_tripped}"
    );
}

// ---------------------------------------------------------------------------
// Row 24: an empty state.
// ---------------------------------------------------------------------------

/// Row 24 (an empty state): **works**. The shipped `gather_query` tile
/// template prints the gather's configured `empty_text` when a gather's rows
/// are empty, never a blank list.
#[test]
fn the_shipped_tile_template_prints_the_configured_empty_text() {
    let path = common::project_root().join("templates/elements/tile--gather_query.html");
    let source = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {path:?}: {e}"));
    let mut tera = tera::Tera::default();
    tera.register_function("t", trovato_kernel::i18n::TranslateFunction::new(None));
    tera.add_raw_template("shipped", &source)
        .expect("the shipped template parses");
    let mut context = tera::Context::new();
    context.insert("rows", &Vec::<serde_json::Value>::new());
    context.insert("empty_text", "Nothing here yet.");
    context.insert("more_url", &Option::<String>::None);
    let html = tera.render("shipped", &context).expect("renders");
    assert!(
        html.contains("Nothing here yet."),
        "the configured empty text is shown: {html}"
    );
    assert!(
        !html.contains("tile-gather__item"),
        "no row markup is printed for an empty result: {html}"
    );
}

// ---------------------------------------------------------------------------
// B331 (broken): an admin entity listing over a non-item kernel table.
// ---------------------------------------------------------------------------

/// B331: `/gather/core.url_aliases` and `/gather/comment_admin_list` answer
/// 500 ("base table is not a content table"). `check_base_table`
/// (`gather_service.rs`) accepts only `base_table == "item"` or a resolved
/// `record_type` — every other base, however safe (`comment`, `url_alias`,
/// `category` are kernel tables with no secret column, already trusted as
/// join targets or `GATHER_JOIN_TABLES` members), is refused outright. This
/// reproduces the defect directly against `comment`, a plain kernel table
/// with no plugin involved, so the fix does not depend on a plugin fixture.
#[test]
fn b331_a_non_item_base_table_is_refused_even_when_safe() {
    run_test(async {
        let app = shared_app().await;
        let definition = QueryDefinition {
            base_table: "comment".to_string(),
            stage_aware: false,
            ..Default::default()
        };
        let error = run_raw(app, &definition)
            .await
            .expect_err("a non-item, non-record base table is refused");
        assert!(
            format!("{error:#}").contains("is not a content table"),
            "got: {error:#}"
        );
    });
}

/// B331 continued: `check_base_table` is not the only thing standing between
/// `comment_admin_list`/`category_admin_list` and a working listing. Neither
/// migration sets `stage_aware: false` (it defaults to `true`), and `comment`
/// and `category` have no `stage_id` column at all. This builds the SQL
/// `GatherQueryBuilder` would actually emit for `category_admin_list`'s own
/// definition shape — bypassing `check_base_table` the way the builder itself
/// does, to isolate this second, independent defect — and runs it against the
/// real database: a fix that only widens `check_base_table` and leaves
/// `stage_aware` untouched trades one 500 for another.
#[test]
fn b331_the_stage_aware_default_would_break_these_tables_too() {
    run_test(async {
        let app = shared_app().await;
        let definition: QueryDefinition = serde_json::from_value(serde_json::json!({
            "base_table": "category",
            "sorts": [{"field": "weight", "direction": "asc", "nulls": null}]
        }))
        .expect("definition parses");
        assert!(
            definition.stage_aware,
            "the plugin migration's JSON never sets stage_aware, so it defaults to true"
        );

        let sql = trovato_kernel::gather::GatherQueryBuilder::new(definition, LIVE_STAGE_ID)
            .with_viewer(Some(admin()))
            .build(1, 10);
        assert!(
            sql.contains("stage_id"),
            "the emitted SQL filters by stage_id even though `category` has no such column: {sql}"
        );

        let error = sqlx::query(sqlx::AssertSqlSafe(sql))
            .fetch_all(&app.db)
            .await
            .expect_err("category has no stage_id column");
        assert!(
            format!("{error}").to_lowercase().contains("stage_id"),
            "got: {error}"
        );
    });
}

/// Runs `definition` exactly as a registered site gather would (not a
/// plugin's own table), to reproduce what `/gather/{query_id}` actually does.
async fn run_raw(
    app: &TestApp,
    definition: &QueryDefinition,
) -> anyhow::Result<trovato_kernel::gather::GatherResult> {
    let ctx = QueryContext {
        current_user_id: None,
        viewer: Some(admin()),
        url_args: HashMap::new(),
        current_item_id: None,
        current_item_fields: None,
        language: None,
    };
    app.state
        .gather()
        .execute_definition(
            definition,
            &display(),
            1,
            HashMap::new(),
            LIVE_STAGE_ID,
            &ctx,
        )
        .await
}
