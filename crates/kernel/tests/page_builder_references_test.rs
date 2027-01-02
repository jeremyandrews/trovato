#![allow(clippy::unwrap_used, clippy::expect_used)]
// `FieldType::File` is deprecated for new fields; its values work for all of 1.x,
// and the card lens draws the image a File field names on the stored posts.
#![allow(deprecated)]
//! B540: page builder references drawn through lenses, gather references
//! with arguments, and the "as listed" order.
//!
//! Each test makes its own types (a post type with an image, a summary and a
//! topic; a page type with a page builder field and a topic of its own), its
//! own items and gathers, and removes them when it ends. The page builder
//! component is the standard Card Grid: its cards may each name an item,
//! drawn through the lens the grid's `lens` field picks (`card` by default),
//! and its `listing` may name a gather with arguments.
//!
//! Requires Postgres and Redis.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{TestApp, defer_cleanup, run_test};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use trovato_kernel::content::PageBuilderInvalid;
use trovato_kernel::content::field_limits::{FieldLimits, permission};
use trovato_kernel::gather::{GatherQuery, GatherService, QueryContext, QueryDefinition};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{CreateItem, ItemType};
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

fn app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || handle.block_on(TestApp::new()))
            .join()
            .expect("app init thread panicked")
    })
}

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

/// An 8 by 8 PNG.
fn small_png() -> Vec<u8> {
    let img = image::RgbImage::from_fn(8, 8, |x, y| image::Rgb([x as u8 * 30, y as u8 * 30, 90]));
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

/// One test's types, named for it alone, removed when it ends.
struct Site {
    marker: String,
    post_type: String,
    page_type: String,
}

impl Site {
    /// A post type (`field_image`, `field_summary` limited to see,
    /// `field_topic`) and a page type (`field_layout`, `field_topic`,
    /// `field_secret_topic` limited to see).
    async fn new() -> Self {
        let app = app();
        let sfx = Uuid::now_v7().simple().to_string();
        let sfx = sfx[sfx.len() - 10..].to_string();
        let marker = format!("b540{sfx}");
        let post_type = format!("pbr_post_{sfx}");
        let page_type = format!("pbr_page_{sfx}");
        {
            let db = app.db.clone();
            let (post, page) = (post_type.clone(), page_type.clone());
            let state = app.state.clone();
            defer_cleanup(move || async move {
                for t in [&page, &post] {
                    let ids: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM item WHERE type = $1")
                        .bind(t)
                        .fetch_all(&db)
                        .await
                        .unwrap_or_default();
                    for id in ids {
                        let _ = sqlx::query("DELETE FROM url_alias WHERE source = $1")
                            .bind(format!("/item/{id}"))
                            .execute(&db)
                            .await;
                    }
                    let _ = sqlx::query("DELETE FROM item WHERE type = $1")
                        .bind(t)
                        .execute(&db)
                        .await;
                    let _ = ItemType::delete(&db, t).await;
                    state.content_types().invalidate(t);
                }
            });
        }
        let text = |name: &str| {
            trovato_sdk::types::FieldDefinition::new(
                name,
                trovato_sdk::types::FieldType::Text { max_length: None },
            )
            .label(name)
        };
        let post_fields = vec![
            trovato_sdk::types::FieldDefinition::new(
                "field_image",
                trovato_sdk::types::FieldType::File,
            )
            .label("Image"),
            text("field_summary"),
            text("field_topic"),
        ];
        let page_fields = vec![
            trovato_sdk::types::FieldDefinition::new(
                "field_layout",
                trovato_sdk::types::FieldType::PageBuilder,
            )
            .label("Layout"),
            text("field_topic"),
            text("field_secret_topic"),
            {
                let mut topics = text("field_topics");
                topics.cardinality = -1;
                topics
            },
        ];
        let types = app.state.content_types();
        for (name, fields) in [(&post_type, post_fields), (&page_type, page_fields)] {
            types
                .create(
                    name,
                    "B540 type",
                    None,
                    json!({ "fields": serde_json::to_value(&fields).unwrap() }),
                )
                .await
                .expect("create type");
        }
        types
            .set_field_limits(
                &post_type,
                &[(
                    "field_summary".into(),
                    FieldLimits {
                        view: true,
                        edit: false,
                    },
                )],
            )
            .await
            .expect("limit the summary");
        types
            .set_field_limits(
                &page_type,
                &[(
                    "field_secret_topic".into(),
                    FieldLimits {
                        view: true,
                        edit: false,
                    },
                )],
            )
            .await
            .expect("limit the secret topic");
        Self {
            marker,
            post_type,
            page_type,
        }
    }

    /// A published post titled `<marker> <name>`.
    async fn post(&self, name: &str, fields: Value) -> Uuid {
        create(&self.post_type, &format!("{} {name}", self.marker), fields)
            .await
            .expect("a post saves")
    }

    /// A published page holding `layout`, with `fields` besides.
    async fn page(&self, layout: Value, mut fields: Value) -> anyhow::Result<Uuid> {
        fields["field_layout"] = layout;
        create(&self.page_type, &format!("{} page", self.marker), fields).await
    }

    /// A gather of this site's posts, `filters` and `sorts` as given, drawn
    /// as a list of titles, registered and removed when the test ends.
    async fn gather(&self, name: &str, filters: Value, sorts: Value) -> String {
        let query_id = format!("pbr_{name}_{}", &self.marker[4..]);
        let query: GatherQuery = serde_json::from_value(json!({
            "query_id": query_id,
            "label": format!("B540 {name}"),
            "definition": {
                "base_table": "item",
                "item_type": self.post_type,
                "filters": filters,
                "sorts": sorts,
                "stage_aware": true,
            },
            "display": { "format": "list", "items_per_page": 20,
                         "empty_text": format!("Nothing {}", self.marker) },
            "plugin": "core"
        }))
        .expect("the gather deserializes");
        app()
            .state
            .gather()
            .register_query(query)
            .await
            .expect("the gather registers");
        let state = app().state.clone();
        let id = query_id.clone();
        defer_cleanup(move || async move {
            let _ = state.gather().delete_query(&id).await;
        });
        query_id
    }
}

async fn create(item_type: &str, title: &str, fields: Value) -> anyhow::Result<Uuid> {
    create_with_status(item_type, title, fields, 1).await
}

async fn create_with_status(
    item_type: &str,
    title: &str,
    fields: Value,
    status: i16,
) -> anyhow::Result<Uuid> {
    let item = app()
        .state
        .items()
        .create(
            CreateItem {
                item_type: item_type.to_string(),
                title: title.to_string(),
                author_id: Uuid::nil(),
                status: Some(status),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(fields),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: None,
            },
            &admin(),
        )
        .await?;
    Ok(item.id)
}

/// An image file, removed when the test ends.
async fn image_file(name: &str) -> Uuid {
    let up = app()
        .state
        .files()
        .upload(Uuid::nil(), name, "image/png", &small_png())
        .await
        .expect("the image uploads");
    let id = up.id;
    let store = app().state.files().clone();
    defer_cleanup(move || async move {
        let _ = store.delete(id).await;
    });
    id
}

/// A Card Grid whose cards name `items`, with `extra` props besides.
fn card_grid(items: &[Uuid], extra: Value) -> Value {
    let mut props = json!({
        "id": format!("CardGrid-{}", Uuid::now_v7().simple()),
        "cards": items.iter().map(|id| json!({ "item": id.to_string() })).collect::<Vec<_>>(),
    });
    if let Some(extra) = extra.as_object() {
        for (k, v) in extra {
            props[k] = v.clone();
        }
    }
    json!({ "type": "CardGrid", "props": props })
}

fn layout(components: Vec<Value>) -> Value {
    json!({ "root": { "title": "B540" }, "content": components })
}

/// The page at `/item/<id>` as the viewer with `cookies` (empty: anonymous).
async fn view(id: Uuid, cookies: &str) -> String {
    let response = app()
        .request_with_cookies(
            Request::get(format!("/item/{id}"))
                .body(Body::empty())
                .unwrap(),
            cookies,
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// The messages of a refused page builder save.
fn refusal(result: anyhow::Result<Uuid>) -> String {
    let error = result.expect_err("the save is refused");
    let invalid = error
        .downcast_ref::<PageBuilderInvalid>()
        .unwrap_or_else(|| panic!("not a page builder refusal: {error:#}"));
    invalid.to_string()
}

/// The errors of a refused page builder save.
fn refusal_errors(
    result: anyhow::Result<Uuid>,
) -> Vec<trovato_kernel::content::page_builder_components::FieldError> {
    let error = result.expect_err("the save is refused");
    let invalid = error
        .downcast_ref::<PageBuilderInvalid>()
        .unwrap_or_else(|| panic!("not a page builder refusal: {error:#}"));
    invalid.0.iter().map(|(_, e)| e.clone()).collect()
}

// =============================================================================
// Item references through a lens
// =============================================================================

#[test]
fn an_item_reference_draws_the_card_lens_with_field_access() {
    run_test(async {
        let site = Site::new().await;
        let file = image_file("b540-card.png").await;
        let summary = format!("Summary {}", site.marker);
        let post = site
            .post(
                "card",
                json!({ "field_image": file.to_string(), "field_summary": summary }),
            )
            .await;
        let page = site
            .page(
                layout(vec![card_grid(&[post], json!({ "lens": "card" }))]),
                json!({}),
            )
            .await
            .expect("the page saves");

        // A viewer who may see the summary sees the card with both.
        let (_, cookies) = common::user_holding(
            app(),
            "b540see",
            &[
                "access content",
                &permission("view", &site.post_type, "field_summary"),
            ],
        )
        .await;
        let seen = view(page, &cookies).await;
        assert!(seen.contains(&summary), "the summary is drawn: {seen}");
        assert!(
            seen.contains(&format!("{} card", site.marker)),
            "the title is drawn"
        );
        assert!(seen.contains("<img"), "the card draws its image: {seen}");
        assert!(seen.contains("lens--card"), "drawn through the card lens");

        // An anonymous viewer sees the card without the limited summary.
        let anonymous = view(page, "").await;
        assert!(
            anonymous.contains(&format!("{} card", site.marker)),
            "the title is drawn for anyone: {anonymous}"
        );
        assert!(anonymous.contains("<img"), "the image is drawn for anyone");
        assert!(
            !anonymous.contains(&summary),
            "a field denied to the viewer is absent: {anonymous}"
        );
    });
}

/// Item references through different lenses on one page are drawn in one
/// batch, each through its own lens, and the page carries the modules the
/// lenses' looks need.
#[test]
fn item_references_through_different_lenses_draw_each_lens_and_its_modules() {
    run_test(async {
        let site = Site::new().await;
        let (one, two) = (
            image_file("b540-lens-a.png").await,
            image_file("b540-lens-b.png").await,
        );
        // The post type's `embed` lens draws its images as a carousel.
        let definitions = app()
            .state
            .content_types()
            .get(&site.post_type)
            .expect("the post type")
            .fields;
        let mut carousel = trovato_kernel::display::lens::LensConfig::default();
        carousel
            .fields
            .push(trovato_kernel::display::lens::LensField::new(
                "field_image",
                Some("image_carousel"),
                serde_json::Map::new(),
                trovato_kernel::display::lens::LabelPosition::Hidden,
            ));
        trovato_kernel::display::store::save(
            &app().db,
            &site.post_type,
            "embed",
            &carousel,
            &definitions,
        )
        .await
        .expect("the lens saves")
        .expect("the lens is valid");
        {
            let (db, item_type) = (app().db.clone(), site.post_type.clone());
            defer_cleanup(move || async move {
                let _ = trovato_kernel::display::store::delete(&db, &item_type, "embed").await;
            });
        }
        let card = site
            .post("as card", json!({ "field_image": one.to_string() }))
            .await;
        let slides = site
            .post("as carousel", json!({ "field_image": two.to_string() }))
            .await;
        let page = site
            .page(
                layout(vec![
                    card_grid(&[card], json!({ "lens": "card" })),
                    card_grid(&[slides], json!({ "lens": "embed" })),
                ]),
                json!({}),
            )
            .await
            .expect("the page saves");

        let html = view(page, "").await;
        assert!(
            html.contains("lens--card"),
            "the card lens is drawn: {html}"
        );
        assert!(
            html.contains("class=\"look-carousel\""),
            "the embed lens draws its carousel: {html}"
        );
        assert!(
            html.contains("behaviours&#x2F;carousel.js?v="),
            "the page carries the carousel's module: {html}"
        );
    });
}

#[test]
fn an_item_the_viewer_may_not_view_is_left_out() {
    run_test(async {
        let site = Site::new().await;
        let open = site.post("open", json!({})).await;
        let hidden = create_with_status(
            &site.post_type,
            &format!("{} unpublished", site.marker),
            json!({}),
            0,
        )
        .await
        .unwrap();
        let page = site
            .page(
                layout(vec![card_grid(&[open, hidden], json!({}))]),
                json!({}),
            )
            .await
            .unwrap();
        let anonymous = view(page, "").await;
        assert!(anonymous.contains(&format!("{} open", site.marker)));
        assert!(
            !anonymous.contains(&format!("{} unpublished", site.marker)),
            "an unpublished item is left out for anonymous"
        );
    });
}

/// A translation is shown with its original, never as an item of its own:
/// a reference naming one is left out, as it was before the batch.
#[test]
fn a_reference_to_a_translation_item_is_left_out() {
    run_test(async {
        let site = Site::new().await;
        let original = site.post("original", json!({})).await;
        let pool = app().db.clone();
        defer_cleanup(move || async move {
            common::remove_translations(&pool, original).await;
        });
        app()
            .state
            .items()
            .save_translation(
                original,
                "it",
                &format!("{} tradotto", site.marker),
                &json!({}),
                &admin(),
            )
            .await
            .expect("the translation saves");
        let translation: Uuid =
            sqlx::query_scalar("SELECT id FROM item WHERE host_id = $1 AND kind = $2 LIMIT 1")
                .bind(original)
                .bind(trovato_kernel::content::kind::TRANSLATION_CODE)
                .fetch_one(&app().db)
                .await
                .expect("the translation is an item");
        let page = site
            .page(
                layout(vec![card_grid(&[original, translation], json!({}))]),
                json!({}),
            )
            .await
            .unwrap();
        let html = view(page, "").await;
        assert!(
            html.contains(&format!("{} original", site.marker)),
            "{html}"
        );
        assert!(
            !html.contains(&format!("/item/{translation}")),
            "a translation item is no card of its own: {html}"
        );
    });
}

/// A profile is shown at its account's page, to those who may see it there, never as
/// a card: an editor may type its id, and the viewer here may see every profile.
#[test]
fn a_reference_to_a_profile_is_left_out() {
    run_test(async {
        let site = Site::new().await;
        let original = site.post("original", json!({})).await;
        let account = app()
            .state
            .users()
            .create(
                trovato_kernel::models::CreateUser {
                    name: format!("{}_ada", site.marker),
                    password: "test-password-123".to_string(),
                    mail: format!("{}@example.com", site.marker),
                    display_name: String::new(),
                },
                &admin(),
                "admin",
            )
            .await
            .expect("an account")
            .id;
        let db = app().db.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM users WHERE id = $1")
                .bind(account)
                .execute(&db)
                .await;
        });
        let profile: Uuid =
            sqlx::query_scalar("SELECT id FROM item WHERE author_id = $1 AND kind = 4")
                .bind(account)
                .fetch_one(&app().db)
                .await
                .expect("its profile");
        let page = site
            .page(
                layout(vec![card_grid(&[original, profile], json!({}))]),
                json!({}),
            )
            .await
            .unwrap();
        let (_, cookies) = common::user_holding(
            app(),
            "pbr_sees",
            &["access content", "access user profiles", "administer users"],
        )
        .await;
        let html = view(page, &cookies).await;
        assert!(
            html.contains(&format!("{} original", site.marker)),
            "{html}"
        );
        assert!(!html.contains(&format!("/item/{profile}")), "{html}");
        assert!(!html.contains(&format!("{}_ada", site.marker)), "{html}");
    });
}

#[test]
fn a_page_with_thirty_item_references_draws_all_thirty() {
    run_test(async {
        let site = Site::new().await;
        let mut posts = Vec::new();
        for n in 1..=30 {
            posts.push(site.post(&format!("n{n:02}x"), json!({})).await);
        }
        let page = site
            .page(layout(vec![card_grid(&posts, json!({}))]), json!({}))
            .await
            .expect("thirty references save");
        let html = view(page, "").await;
        for n in 1..=30 {
            assert!(
                html.contains(&format!("{} n{n:02}x", site.marker)),
                "reference {n} is drawn"
            );
        }
    });
}

#[test]
fn a_save_past_the_reference_limits_is_refused_naming_the_limit() {
    run_test(async {
        let site = Site::new().await;
        // 201 item references: the ids need not exist to be counted.
        let ids: Vec<Uuid> = (0..201).map(|_| Uuid::now_v7()).collect();
        let message = refusal(
            site.page(layout(vec![card_grid(&ids, json!({}))]), json!({}))
                .await,
        );
        assert!(
            message.contains("a page may refer to at most 200 items"),
            "the item limit is named: {message}"
        );

        // 21 listings of one gather, each with its own declared argument,
        // so nothing but the limit refuses them; 20 save.
        let gather = topic_gather(&site).await;
        let grids = |count: usize| -> Vec<Value> {
            (0..count)
                .map(|n| {
                    card_grid(
                        &[],
                        json!({ "listing": { "id": gather, "args": { "topic": format!("t{n}") } } }),
                    )
                })
                .collect()
        };
        let message = refusal(site.page(layout(grids(21)), json!({})).await);
        assert!(
            message.contains("a page may hold at most 20 gather listings"),
            "the gather limit is named: {message}"
        );
        site.page(layout(grids(20)), json!({}))
            .await
            .expect("20 gather references save");

        // At the limits, the page saves.
        let ids: Vec<Uuid> = (0..200).map(|_| Uuid::now_v7()).collect();
        site.page(layout(vec![card_grid(&ids, json!({}))]), json!({}))
            .await
            .expect("200 item references save");
    });
}

// =============================================================================
// Gather references with arguments
// =============================================================================

/// A gather of the site's posts whose `field_topic` equals the argument
/// `topic`, by title.
async fn topic_gather(site: &Site) -> String {
    site.gather(
        "topic",
        json!([{ "field": "fields.field_topic", "operator": "equals",
                  "value": { "url_arg": "topic" }, "exposed": false }]),
        json!([{ "field": "title", "direction": "asc", "nulls": null }]),
    )
    .await
}

#[test]
fn a_gather_reference_filters_by_a_fixed_argument_and_by_a_page_field() {
    run_test(async {
        let site = Site::new().await;
        site.post("alpha", json!({ "field_topic": "rust" })).await;
        site.post("beta", json!({ "field_topic": "tera" })).await;
        let gather = topic_gather(&site).await;

        let fixed = site
            .page(
                layout(vec![card_grid(
                    &[],
                    json!({ "listing": { "id": gather, "args": { "topic": "rust" } } }),
                )]),
                json!({}),
            )
            .await
            .expect("a fixed argument saves");
        let html = view(fixed, "").await;
        assert!(html.contains(&format!("{} alpha", site.marker)), "{html}");
        assert!(!html.contains(&format!("{} beta", site.marker)), "{html}");

        let from_field = site
            .page(
                layout(vec![card_grid(
                    &[],
                    json!({ "listing": { "id": gather,
                                          "args": { "topic": { "from": "item.field_topic" } } } }),
                )]),
                json!({ "field_topic": "tera" }),
            )
            .await
            .expect("an argument from the page's field saves");
        let html = view(from_field, "").await;
        assert!(html.contains(&format!("{} beta", site.marker)), "{html}");
        assert!(!html.contains(&format!("{} alpha", site.marker)), "{html}");
    });
}

#[test]
fn an_empty_or_hidden_from_field_lists_nothing() {
    run_test(async {
        let site = Site::new().await;
        site.post("alpha", json!({ "field_topic": "rust" })).await;
        site.post("beta", json!({ "field_topic": "tera" })).await;
        let gather = topic_gather(&site).await;
        let listing = |field: &str| {
            layout(vec![card_grid(
                &[],
                json!({ "listing": { "id": gather,
                                      "args": { "topic": { "from": format!("item.{field}") } } } }),
            )])
        };

        let empty = site
            .page(listing("field_topic"), json!({}))
            .await
            .expect("saves");
        let html = view(empty, "").await;
        for name in ["alpha", "beta"] {
            assert!(
                !html.contains(&format!("{} {name}", site.marker)),
                "an empty field lists nothing, not every row: {html}"
            );
        }
        assert!(
            html.contains(&format!("Nothing {}", site.marker)),
            "the empty text: {html}"
        );

        // The page holds the topic in a field the anonymous viewer may not see.
        let hidden = site
            .page(
                listing("field_secret_topic"),
                json!({ "field_secret_topic": "rust" }),
            )
            .await
            .expect("saves");
        let html = view(hidden, "").await;
        for name in ["alpha", "beta"] {
            assert!(
                !html.contains(&format!("{} {name}", site.marker)),
                "a hidden field lists nothing: {html}"
            );
        }
        // One who may see the field sees the listing it names.
        let (_, cookies) = common::user_holding(
            app(),
            "b540sec",
            &[
                "access content",
                &permission("view", &site.page_type, "field_secret_topic"),
            ],
        )
        .await;
        let html = view(hidden, &cookies).await;
        assert!(html.contains(&format!("{} alpha", site.marker)), "{html}");
    });
}

#[test]
fn an_undeclared_argument_or_missing_from_field_is_refused_at_save() {
    run_test(async {
        let site = Site::new().await;
        let gather = topic_gather(&site).await;
        let first = card_grid(&[], json!({}));
        let refused = refusal_errors(
            site.page(
                layout(vec![
                    first.clone(),
                    card_grid(
                        &[],
                        json!({ "listing": { "id": gather, "args": { "colour": "red" } } }),
                    ),
                ]),
                json!({}),
            )
            .await,
        );
        assert_eq!(refused.len(), 1, "{refused:?}");
        let error = &refused[0];
        assert!(error.message.contains("colour"), "{error:?}");
        assert_eq!(
            (
                error.location.as_str(),
                error.component.as_str(),
                error.field.as_str()
            ),
            ("content[1]", "CardGrid", "listing.args.colour"),
            "the refusal names the component and the argument"
        );

        let message = refusal(
            site.page(
                layout(vec![card_grid(
                    &[],
                    json!({ "listing": { "id": gather,
                                          "args": { "topic": { "from": "item.field_nope" } } } }),
                )]),
                json!({}),
            )
            .await,
        );
        assert!(message.contains("field_nope"), "{message}");

        // An empty fixed value would constrain nothing and list every row.
        let message = refusal(
            site.page(
                layout(vec![card_grid(
                    &[],
                    json!({ "listing": { "id": gather, "args": { "topic": "" } } }),
                )]),
                json!({}),
            )
            .await,
        );
        assert!(
            message.contains("topic") && message.contains("no value"),
            "{message}"
        );

        // A gather the writer may not run is checked as one that does not
        // exist: the save tells nothing of it, not even its arguments.
        let mut secret = app().state.gather().get_query(&gather).unwrap();
        secret.definition.access =
            serde_json::from_value(json!({ "permission": format!("{} secret", site.marker) }))
                .unwrap();
        app().state.gather().register_query(secret).await.unwrap();
        let writer = UserContext::authenticated(
            Uuid::nil(),
            vec![
                "use page builder".to_string(),
                "access content".to_string(),
                "publish content".to_string(),
            ],
        );
        let layout = layout(vec![card_grid(
            &[],
            json!({ "listing": { "id": gather, "args": { "colour": "red" } } }),
        )]);
        let saved = app()
            .state
            .items()
            .create(
                CreateItem {
                    item_type: site.page_type.clone(),
                    title: format!("{} secret page", site.marker),
                    author_id: Uuid::nil(),
                    status: Some(1),
                    promote: Some(0),
                    sticky: Some(0),
                    fields: Some(json!({ "field_layout": layout })),
                    stage_id: Some(LIVE_STAGE_ID),
                    language: Some("en".to_string()),
                    log: None,
                },
                &writer,
            )
            .await;
        // Removed with the site's page type.
        saved.unwrap_or_else(|e| panic!("the save is accepted, as for no such gather: {e:#}"));
    });
}

#[test]
fn a_gather_reference_without_arguments_renders_as_before() {
    run_test(async {
        let site = Site::new().await;
        site.post("alpha", json!({ "field_topic": "rust" })).await;
        let gather = site
            .gather(
                "plain",
                json!([]),
                json!([{ "field": "title", "direction": "asc", "nulls": null }]),
            )
            .await;
        let page = site
            .page(
                layout(vec![card_grid(&[], json!({ "listing": gather }))]),
                json!({}),
            )
            .await
            .expect("a plain gather reference saves");
        let html = view(page, "").await;
        assert!(html.contains(&format!("{} alpha", site.marker)), "{html}");
    });
}

// =============================================================================
// "As listed" order
// =============================================================================

#[test]
fn an_as_listed_sort_returns_the_ids_in_the_listed_order() {
    run_test(async {
        let site = Site::new().await;
        let a = site.post("a", json!({})).await;
        let b = site.post("b", json!({})).await;
        let c = site.post("c", json!({})).await;
        let listed = json!({ "field": "id", "operator": "in", "exposed": false,
                             "value": [c.to_string(), a.to_string(), b.to_string()] });
        // A `url` filter before the id list, naming the same items in the
        // order created, narrows the rows and leaves the listed order alone.
        let paths = [a, b, c].map(|id| format!("/item/{id}"));
        let by_url = json!({ "field": "url", "operator": "in", "exposed": false,
                             "value": paths });
        for (name, filters) in [
            ("listed", json!([listed])),
            ("listed_url", json!([by_url, listed])),
        ] {
            let gather = site
                .gather(
                    name,
                    filters,
                    json!([{ "field": "id", "direction": "asc", "nulls": null, "as_listed": true }]),
                )
                .await;
            let result = app()
                .state
                .gather()
                .execute(
                    &gather,
                    1,
                    std::collections::HashMap::new(),
                    LIVE_STAGE_ID,
                    &QueryContext {
                        viewer: Some(admin()),
                        ..Default::default()
                    },
                )
                .await
                .expect("the gather runs");
            let ids: Vec<String> = result
                .items
                .iter()
                .map(|row| row["id"].as_str().unwrap().to_string())
                .collect();
            assert_eq!(
                ids,
                vec![c.to_string(), a.to_string(), b.to_string()],
                "{name}: the order listed, not the order created"
            );
        }
    });
}

#[test]
fn an_as_listed_sort_without_an_id_filter_is_refused() {
    let definition: QueryDefinition = serde_json::from_value(json!({
        "base_table": "item",
        "item_type": "page",
        "filters": [],
        "sorts": [{ "field": "id", "direction": "asc", "nulls": null, "as_listed": true }],
    }))
    .unwrap();
    let errors = GatherService::validate_definition(&definition);
    assert!(
        errors.iter().any(|e| e.contains("listed")),
        "refused with a message: {errors:?}"
    );
}

#[test]
fn a_stored_gather_without_as_listed_round_trips_byte_for_byte() {
    // A gather as it is stored (every key the definition writes), with a
    // sort from before the "as listed" order existed.
    let stored = STORED_GATHER;
    let definition: QueryDefinition = serde_json::from_str(stored).unwrap();
    assert!(definition.sorts.iter().all(|s| !s.as_listed));
    assert_eq!(
        serde_json::to_string(&definition).unwrap(),
        stored,
        "the stored gather serializes to its own bytes"
    );
}

/// A stored gather definition, byte for byte as the definition writes it.
const STORED_GATHER: &str = r#"{"base_table":"item","item_type":"page","fields":[],"filters":[],"sorts":[{"field":"created","direction":"desc","nulls":null}],"relationships":[],"includes":{},"stage_aware":true}"#;

#[test]
fn a_stored_page_past_the_gather_limit_shows_editors_a_note_where_each_extra_listing_would_be() {
    run_test(async {
        let site = Site::new().await;
        // The last grid draws a card besides its extra listing.
        let alpha = site.post("alpha", json!({ "field_topic": "rust" })).await;
        let gather = topic_gather(&site).await;
        let grid = |n: usize| {
            card_grid(
                if n == 21 {
                    std::slice::from_ref(&alpha)
                } else {
                    &[]
                },
                json!({ "listing": { "id": gather, "args": { "topic": format!("t{n}") } } }),
            )
        };
        let page = site
            .page(layout((0..20).map(grid).collect()), json!({}))
            .await
            .expect("twenty listings save");
        // Stored before the limit was checked on save: two more listings.
        let stored = layout((0..22).map(grid).collect());
        sqlx::query(
            "UPDATE item SET fields = jsonb_set(fields, '{field_layout}', $1) WHERE id = $2",
        )
        .bind(&stored)
        .bind(page)
        .execute(&app().db)
        .await
        .unwrap();
        app().state.items().invalidate(page);

        let note = "a page may hold at most 20 gather listings";
        let anonymous = view(page, "").await;
        assert!(!anonymous.contains(note), "a visitor sees no note");
        assert_eq!(
            anonymous
                .matches(&format!("Nothing {}", site.marker))
                .count(),
            20,
            "the first twenty listings are drawn"
        );
        let (_, cookies) =
            common::user_holding(app(), "b540ed", &["access content", "use page builder"]).await;
        let editor = view(page, &cookies).await;
        assert_eq!(
            editor.matches(note).count(),
            2,
            "a note where each extra listing would be: {editor}"
        );
        let card = format!("{} alpha", site.marker);
        assert!(
            editor.contains(&card),
            "the component with an extra listing still draws its card: {editor}"
        );
    });
}

#[test]
fn a_from_field_holding_several_values_lists_nothing_for_a_single_value_filter() {
    run_test(async {
        let site = Site::new().await;
        site.post("alpha", json!({ "field_topic": "rust" })).await;
        site.post("beta", json!({ "field_topic": "tera" })).await;
        let gather = topic_gather(&site).await;
        let listing = layout(vec![card_grid(
            &[],
            json!({ "listing": { "id": gather,
                                  "args": { "topic": { "from": "item.field_topics" } } } }),
        )]);

        // One value: the listing filters by it.
        let one = site
            .page(listing.clone(), json!({ "field_topics": ["rust"] }))
            .await
            .expect("saves");
        let html = view(one, "").await;
        assert!(html.contains(&format!("{} alpha", site.marker)), "{html}");
        assert!(!html.contains(&format!("{} beta", site.marker)), "{html}");

        // Two values, and the filter compares with one: nothing, never
        // every row.
        let two = site
            .page(listing, json!({ "field_topics": ["rust", "tera"] }))
            .await
            .expect("saves");
        let html = view(two, "").await;
        for name in ["alpha", "beta"] {
            assert!(
                !html.contains(&format!("{} {name}", site.marker)),
                "several values list nothing: {html}"
            );
        }
        assert!(html.contains(&format!("Nothing {}", site.marker)), "{html}");
    });
}

#[test]
fn an_editor_sees_a_note_where_an_item_reference_past_the_limit_would_be() {
    run_test(async {
        let site = Site::new().await;
        let post = site.post("only", json!({})).await;
        let page = site
            .page(layout(vec![card_grid(&[post], json!({}))]), json!({}))
            .await
            .expect("saves");
        // Stored before the limit was checked on save: 200 other references
        // first, so this grid's is the 201st.
        let filler: Vec<Uuid> = (0..200).map(|_| Uuid::now_v7()).collect();
        let stored = layout(vec![
            card_grid(&filler, json!({})),
            card_grid(&[post], json!({})),
        ]);
        sqlx::query(
            "UPDATE item SET fields = jsonb_set(fields, '{field_layout}', $1) WHERE id = $2",
        )
        .bind(&stored)
        .bind(page)
        .execute(&app().db)
        .await
        .unwrap();
        app().state.items().invalidate(page);

        let note = "a page may refer to at most 200 items";
        let anonymous = view(page, "").await;
        assert!(!anonymous.contains(note), "a visitor sees no note");
        let (_, cookies) =
            common::user_holding(app(), "b540it", &["access content", "use page builder"]).await;
        let editor = view(page, &cookies).await;
        assert_eq!(editor.matches(note).count(), 1, "{editor}");
    });
}

/// A gather read on its own lists its arguments, as the listing does: the
/// editor reads a gather the listed window did not hold this way.
#[test]
fn a_gather_read_alone_lists_its_arguments() {
    run_test(async {
        let site = Site::new().await;
        let gather = topic_gather(&site).await;
        let response = app()
            .request(
                Request::get(format!("/api/v1/query/{gather}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["arguments"], json!(["topic"]), "{body}");
    });
}
