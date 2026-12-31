#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Field access rules set on a content type (B531): a field limited to see or
//! to change is denied to anyone without the matching permission, on every
//! path that reads or writes fields, with no plugin involved.
//!
//! Type `trip_day`: `public_note` open, `private_note` limited to see for the
//! role `crew`, `budget` limited to change for the role `crew_lead`. C holds
//! `crew`, L holds `crew` and `crew_lead`, M is signed in with neither, and
//! one viewer is anonymous.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, defer_cleanup, run_test, test_ip_for};
use std::sync::Arc;
use trovato_kernel::content::field_limits::{FieldLimits, permission};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{CreateItem, ItemType, Role};
use trovato_kernel::tap::UserContext;
use trovato_kernel::tools::{Channel, Mode, Principal};
use uuid::Uuid;

const PERMS: [&str; 3] = ["access content", "search content", "edit any content"];

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

fn app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || handle.block_on(TestApp::new()))
            .join()
            .expect("app init thread panicked")
    })
}

struct Viewer {
    who: &'static str,
    cookies: String,
    id: Option<Uuid>,
}

struct Fixture {
    type_name: String,
    marker: String,
    item: Uuid,
    private: String,
    public: String,
    budget: String,
    c: Viewer,
    l: Viewer,
    m: Viewer,
    anon: Viewer,
}

impl Fixture {
    async fn new(app: &'static TestApp) -> Arc<Self> {
        let sfx = Uuid::now_v7().simple().to_string();
        let sfx = sfx[sfx.len() - 10..].to_string();
        let type_name = format!("trip_day_{sfx}");
        let marker = format!("b531{sfx}");
        let db = app.db.clone();
        let (t, mk) = (type_name.clone(), marker.clone());
        defer_cleanup(move || async move {
            sqlx::query("DELETE FROM item WHERE title LIKE $1")
                .bind(format!("%{mk}%"))
                .execute(&db)
                .await
                .ok();
            let _ = common::remove_type(&db, &t).await;
        });

        let fields: Vec<_> = ["public_note", "private_note", "budget"]
            .iter()
            .map(|n| {
                trovato_sdk::types::FieldDefinition::new(
                    n,
                    trovato_sdk::types::FieldType::Text { max_length: None },
                )
                .label(n)
            })
            .collect();
        let types = app.state.content_types();
        types
            .create(
                &type_name,
                "Trip day",
                None,
                serde_json::json!({ "fields": serde_json::to_value(&fields).unwrap() }),
            )
            .await
            .expect("create type");
        types
            .set_field_limits(
                &type_name,
                &[
                    (
                        "private_note".into(),
                        FieldLimits {
                            view: true,
                            edit: false,
                        },
                    ),
                    (
                        "budget".into(),
                        FieldLimits {
                            view: false,
                            edit: true,
                        },
                    ),
                ],
            )
            .await
            .expect("limit fields");

        let crew = Role::create(&app.db, &format!("crew{sfx}")).await.unwrap();
        let lead = Role::create(&app.db, &format!("crew_lead{sfx}"))
            .await
            .unwrap();
        common::track_test_role(&app.db, crew.id);
        common::track_test_role(&app.db, lead.id);
        Role::add_permission(
            &app.db,
            crew.id,
            &permission("view", &type_name, "private_note"),
        )
        .await
        .unwrap();
        Role::add_permission(&app.db, lead.id, &permission("edit", &type_name, "budget"))
            .await
            .unwrap();

        let mut viewers = Vec::new();
        for (who, prefix, roles) in [
            ("C", "b531c", vec![&crew]),
            ("L", "b531l", vec![&crew, &lead]),
            ("M", "b531m", vec![]),
        ] {
            let (id, cookies) = common::user_holding(app, prefix, &PERMS).await;
            for role in roles {
                Role::assign_to_user(&app.db, id, role.id).await.unwrap();
            }
            app.state.permissions().invalidate_user(id);
            let db = app.db.clone();
            defer_cleanup(move || async move {
                sqlx::query("DELETE FROM item WHERE author_id = $1")
                    .bind(id)
                    .execute(&db)
                    .await
                    .ok();
                sqlx::query("DELETE FROM users WHERE id = $1")
                    .bind(id)
                    .execute(&db)
                    .await
                    .ok();
            });
            viewers.push(Viewer {
                who,
                cookies,
                id: Some(id),
            });
        }
        let (private, public, budget) = (
            format!("privval{marker}"),
            format!("pubval{marker}"),
            format!("budval{marker}"),
        );
        let item = app
            .state
            .items()
            .create(
                CreateItem {
                    item_type: type_name.clone(),
                    title: format!("{marker} day"),
                    author_id: Uuid::nil(),
                    status: Some(1),
                    promote: Some(1),
                    sticky: Some(0),
                    fields: Some(serde_json::json!({
                        "public_note": public,
                        "private_note": format!("{private} lanternword"),
                        "budget": budget,
                    })),
                    stage_id: Some(LIVE_STAGE_ID),
                    language: Some("en".to_string()),
                    log: Some("B531 test".to_string()),
                },
                &UserContext::administrator(Uuid::nil(), vec![]),
            )
            .await
            .expect("create item")
            .id;
        let [c, l, m]: [Viewer; 3] = viewers.try_into().ok().expect("three viewers");
        Arc::new(Self {
            type_name,
            marker,
            item,
            private,
            public,
            budget,
            c,
            l,
            m,
            anon: Viewer {
                who: "anonymous",
                cookies: String::new(),
                id: None,
            },
        })
    }

    fn viewers(&self) -> [&Viewer; 4] {
        [&self.c, &self.l, &self.m, &self.anon]
    }

    /// Whether `v` may see `private_note`.
    fn sees_private(v: &Viewer) -> bool {
        matches!(v.who, "C" | "L")
    }
}

async fn get(app: &TestApp, path: &str, v: &Viewer) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(
            Request::builder()
                .uri(path)
                .header("x-forwarded-for", test_ip_for(v.who))
                .body(Body::empty())
                .unwrap(),
            &v.cookies,
        )
        .await;
    let status = response.status();
    let body = to_bytes(response.into_body(), 64 * 1024 * 1024)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&body).into_owned())
}

/// Save `budget` through the edit form's endpoint as `v`.
async fn save_budget(app: &TestApp, fx: &Fixture, v: &Viewer, value: &str) -> StatusCode {
    let path = format!("/item/{}/edit", fx.item);
    let (_, html) = get(app, &path, v).await;
    let token = common::input_value_in(&html, "_token").expect("csrf token");
    app.request_with_cookies(
        Request::post(&path)
            .header(header::CONTENT_TYPE, "application/json")
            .header("X-CSRF-Token", token)
            .header("x-forwarded-for", test_ip_for(v.who))
            .body(Body::from(
                serde_json::json!({
                    "title": format!("{} day", fx.marker),
                    "fields": { "budget": value }
                })
                .to_string(),
            ))
            .unwrap(),
        &v.cookies,
    )
    .await
    .status()
}

#[test]
fn a_limited_field_reaches_only_the_viewers_with_the_grant_on_every_read_path() {
    run_test(async {
        let app = app();
        let fx = Fixture::new(app).await;
        for v in fx.viewers() {
            let sees = Fixture::sees_private(v);
            let who = v.who;

            // The item page, always showing the open field.
            let (status, page) = get(app, &format!("/item/{}", fx.item), v).await;
            assert_eq!(status, StatusCode::OK, "{who} item page");
            assert!(page.contains(&fx.public), "{who} sees the open field");
            assert_eq!(
                page.contains(&fx.private),
                sees,
                "{who} item page private_note"
            );
            // `budget` is limited to change, not to see.
            assert!(page.contains(&fx.budget), "{who} sees budget");

            // The JSON API.
            let (status, json) = get(app, &format!("/api/v1/item/{}", fx.item), v).await;
            assert_eq!(status, StatusCode::OK, "{who} API");
            assert_eq!(json.contains(&fx.private), sees, "{who} API private_note");

            // The MCP item tool, for a signed in viewer.
            if let Some(id) = v.id {
                let tool = trovato_kernel::tools::invoke(
                    &app.state,
                    &Principal::session(id),
                    Channel::Api,
                    "item_get",
                    serde_json::json!({ "id": fx.item }),
                    Mode::Execute,
                )
                .await
                .expect("item_get")
                .into_value()
                .to_string();
                assert_eq!(tool.contains(&fx.private), sees, "{who} MCP private_note");
            }

            // Site search: a word only `private_note` holds finds nothing,
            // while a word in the open `public_note` finds the item, so the
            // empty answer is not an error page.
            let (status, found) = get(app, "/search?q=lanternword", v).await;
            assert_eq!(status, StatusCode::OK, "{who} /search");
            assert!(
                !found.contains(&fx.marker),
                "{who} /search hit on a limited field"
            );
            let (_, control) = get(app, &format!("/search?q={}", fx.public), v).await;
            assert!(
                control.contains(&fx.marker),
                "{who} /search finds the item by an open field"
            );
        }
        assert!(
            ItemType::find_by_type(&app.db, &fx.type_name)
                .await
                .unwrap()
                .is_some()
        );
    });
}

#[test]
fn a_limited_change_is_refused_without_the_grant_and_applied_with_it() {
    run_test(async {
        let app = app();
        let fx = Fixture::new(app).await;
        // C may see everything C may see but not change `budget`.
        assert_eq!(
            save_budget(app, &fx, &fx.c, "changed-by-c").await,
            StatusCode::FORBIDDEN
        );
        // C's edit form took the content lock (when that plugin is on); C is done.
        if let Some(locks) = app.state.content_lock() {
            locks.break_lock("item", &fx.item.to_string()).await.ok();
        }
        assert_eq!(
            save_budget(app, &fx, &fx.l, "changed-by-l").await,
            StatusCode::OK
        );
        let stored: serde_json::Value = sqlx::query_scalar("SELECT fields FROM item WHERE id = $1")
            .bind(fx.item)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(stored["budget"], "changed-by-l");
    });
}

#[test]
fn an_exposed_filter_on_a_limited_field_steers_nothing_without_the_grant() {
    run_test(async {
        use std::collections::HashMap;
        use trovato_kernel::gather::{
            DisplayFormat, FilterOperator, FilterValue, PagerConfig, PagerStyle, QueryContext,
            QueryDefinition, QueryDisplay, QueryFilter,
        };
        let app = app();
        let fx = Fixture::new(app).await;
        let filter = |field: &str, exposed, value: &str| QueryFilter {
            table_alias: None,
            field: field.to_string(),
            operator: FilterOperator::Equals,
            value: FilterValue::String(value.to_string()),
            exposed,
            exposed_label: None,
            widget: Default::default(),
        };
        let definition = QueryDefinition {
            base_table: "item".to_string(),
            item_type: Some(fx.type_name.clone()),
            filters: vec![
                filter("fields.private_note", true, ""),
                filter("title", false, &format!("{} day", fx.marker)),
            ],
            stage_aware: true,
            ..Default::default()
        };
        let display = QueryDisplay {
            format: DisplayFormat::Table,
            items_per_page: Some(10),
            pager: PagerConfig {
                enabled: true,
                style: PagerStyle::Full,
                show_count: true,
                zero_based: false,
            },
            empty_text: None,
            header: None,
            footer: None,
            canonical_url: None,
            routes: Vec::new(),
            feed: None,
            layout: Default::default(),
        };
        let wrong = HashMap::from([(
            "fields.private_note".to_string(),
            FilterValue::String("matches nothing".to_string()),
        )]);
        let mut found = Vec::new();
        for grant in [false, true] {
            let mut perms = vec!["access content".to_string()];
            if grant {
                perms.push(permission("view", &fx.type_name, "private_note"));
            }
            let viewer = UserContext::authenticated(Uuid::now_v7(), perms);
            let ctx = QueryContext {
                current_user_id: Some(viewer.id),
                viewer: Some(viewer),
                ..Default::default()
            };
            let result = app
                .state
                .gather()
                .execute_definition(&definition, &display, 1, wrong.clone(), LIVE_STAGE_ID, &ctx)
                .await
                .expect("gather executes");
            found.push(result.total);
        }
        // Without the grant the filter is ignored (the item is listed whatever
        // was typed); with it the filter applies and matches nothing.
        assert_eq!(found, vec![1, 0]);
    });
}

/// The words of a translation are parts of fields. A listing that names one
/// asks the rule of the field it is part of, in a column, a filter a reader
/// fills in and a sort, as it asks for a path into the field; and one that
/// names them all at once is refused.
#[test]
fn a_limited_fields_translated_words_are_limited_with_it() {
    run_test(async {
        use std::collections::HashMap;
        use trovato_kernel::gather::{FilterValue, QueryContext, QueryDefinition, QueryDisplay};
        let app = app();
        let sfx = Uuid::now_v7().simple().to_string()[22..].to_string();
        let name = format!("trip_link_{sfx}");
        let types = app.state.content_types();
        types
            .create(
                &name,
                "Trip link",
                None,
                serde_json::json!({ "fields": [{ "field_name": "booking", "label": "Booking",
                                                 "field_type": "Link" }] }),
            )
            .await
            .expect("create type");
        let (db, owned) = (app.db.clone(), name.clone());
        defer_cleanup(move || async move {
            sqlx::query("DELETE FROM item WHERE type = $1")
                .bind(&owned)
                .execute(&db)
                .await
                .ok();
            let _ = common::remove_type(&db, &owned).await;
        });
        let limits = FieldLimits {
            view: true,
            edit: false,
        };
        types
            .set_field_limits(&name, &[("booking".into(), limits)])
            .await
            .expect("limit the field");
        let admin = UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()]);
        let input: trovato_kernel::models::CreateItem = serde_json::from_value(serde_json::json!({
            "item_type": name, "title": "Day", "author_id": Uuid::nil(), "status": 1,
            "stage_id": LIVE_STAGE_ID, "language": "en",
            "fields": { "booking": { "uri": "/book", "title": "Book" } }
        }))
        .expect("an item");
        let item = app.state.items().create(input, &admin).await.unwrap().id;
        let words = serde_json::json!({ "booking": { "uri": "/book", "title": "Segreto" } });
        app.state
            .items()
            .translate(item, "it", "Giorno", &words, &admin)
            .await
            .unwrap();

        let display: QueryDisplay = serde_json::from_value(serde_json::json!({})).unwrap();
        let context = |grant: bool| {
            let mut perms = vec!["access content".to_string()];
            if grant {
                perms.push(permission("view", &name, "booking"));
            }
            let viewer = UserContext::authenticated(Uuid::now_v7(), perms);
            QueryContext {
                current_user_id: Some(viewer.id),
                viewer: Some(viewer),
                language: Some("it".to_string()),
                ..Default::default()
            }
        };
        let run = async |more: serde_json::Value, typed: HashMap<String, FilterValue>, grant| {
            let mut definition = serde_json::json!({
                "base_table": "item", "item_type": name, "stage_aware": true
            });
            definition
                .as_object_mut()
                .unwrap()
                .extend(more.as_object().unwrap().clone());
            let definition: QueryDefinition = serde_json::from_value(definition).unwrap();
            app.state
                .gather()
                .execute_definition(
                    &definition,
                    &display,
                    1,
                    typed,
                    LIVE_STAGE_ID,
                    &context(grant),
                )
                .await
        };
        for path in ["fields._words.booking.title", "fields.booking.title"] {
            let columns = serde_json::json!({ "fields": [
                { "field_name": "title" }, { "field_name": path, "label": "shown" }
            ]});
            let filter = serde_json::json!({ "filters": [
                { "field": path, "operator": "equals", "value": "", "exposed": true }
            ]});
            let typed = HashMap::from([(
                path.to_string(),
                FilterValue::String("matches nothing".to_string()),
            )]);
            for grant in [false, true] {
                let rows = run(columns.clone(), HashMap::new(), grant).await.unwrap();
                assert_eq!(rows.items[0]["title"], "Giorno");
                let shown = rows.items[0].get("shown").and_then(|v| v.as_str());
                assert_eq!(shown, grant.then_some("Segreto"), "{path}, {grant}");
                let found = run(filter.clone(), typed.clone(), grant).await.unwrap();
                assert_eq!(found.total, u64::from(!grant), "{path}, {grant}");
            }
        }
        for all in [
            serde_json::json!({ "fields": [{ "field_name": "fields._words" }] }),
            serde_json::json!({ "sorts": [{ "field": "fields._words", "direction": "asc" }] }),
            serde_json::json!({ "filters": [
                { "field": "fields._words", "operator": "is_not_null", "value": "" }
            ]}),
        ] {
            let refused = run(all.clone(), HashMap::new(), true).await;
            let refused = refused.expect_err(&all.to_string());
            assert!(
                format!("{refused:#}").contains("every field"),
                "{refused:#}"
            );
        }
    });
}
