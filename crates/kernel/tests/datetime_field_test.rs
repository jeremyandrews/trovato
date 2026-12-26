#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The `DateTime` field through the kernel (B414): the edit form, a Gather
//! sorted and filtered by instant, `trovato import`, and the shared write
//! check.

mod common;

use std::collections::HashMap;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::{TestApp, run_test, shared_app};
use serde_json::json;
use trovato_kernel::gather::{
    DisplayFormat, FilterOperator, FilterValue, PagerConfig, PagerStyle, QueryContext,
    QueryDefinition, QueryDisplay, QueryFilter, QuerySort, SortDirection,
};
use trovato_kernel::import::import;
use trovato_kernel::models::CreateItem;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::tap::UserContext;
use trovato_sdk::types::{FieldDefinition, FieldType};
use uuid::Uuid;

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

/// A type with one `DateTime` field whose default zone is Tokyo.
async fn fresh_type(app: &TestApp) -> String {
    let name = format!("b414_{}", &Uuid::now_v7().simple().to_string()[20..]);
    let mut when = FieldDefinition::new("field_when", FieldType::DateTime).label("When");
    when.settings = json!({ "default_zone": "Asia/Tokyo" });
    let fields = vec![when];
    app.state
        .content_types()
        .create(
            &name,
            "B414 probe",
            Some("date and time fixture"),
            json!({ "fields": serde_json::to_value(&fields).unwrap() }),
        )
        .await
        .expect("create the fixture type");
    let pool = app.db.clone();
    let registry = std::sync::Arc::clone(app.state.content_types());
    let machine_name = name.clone();
    common::defer_cleanup(move || async move {
        let _ = sqlx::query("UPDATE item SET current_revision_id = NULL WHERE type = $1")
            .bind(&machine_name)
            .execute(&pool)
            .await;
        let _ = sqlx::query(
            "DELETE FROM item_revision WHERE item_id IN (SELECT id FROM item WHERE type = $1)",
        )
        .bind(&machine_name)
        .execute(&pool)
        .await;
        let _ = sqlx::query("DELETE FROM item WHERE type = $1")
            .bind(&machine_name)
            .execute(&pool)
            .await;
        let _ = sqlx::query("DELETE FROM item_type WHERE type = $1")
            .bind(&machine_name)
            .execute(&pool)
            .await;
        registry.invalidate(&machine_name);
    });
    name
}

async fn create(
    app: &TestApp,
    item_type: &str,
    title: &str,
    fields: serde_json::Value,
) -> anyhow::Result<trovato_kernel::models::Item> {
    app.state
        .items()
        .create(
            CreateItem {
                item_type: item_type.to_string(),
                title: title.to_string(),
                author_id: Uuid::nil(),
                status: Some(1),
                promote: None,
                sticky: None,
                fields: Some(fields),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: None,
            },
            &admin(),
        )
        .await
}

async fn body_string(response: axum::response::Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).to_string()
}

fn input_value(html: &str, name: &str) -> Option<String> {
    let needle = format!(r#"name="{name}""#);
    let at = html.find(&needle)?;
    let start = html[..at].rfind('<')?;
    let end = at + html[at..].find('>')?;
    let tag = &html[start..end];
    let vat = tag.find(r#"value=""#)? + 7;
    let vend = tag[vat..].find('"')? + vat;
    Some(tag[vat..vend].to_string())
}

#[test]
fn the_form_offers_a_picker_and_a_zone_select_and_round_trips() {
    run_test(async {
        let app = shared_app().await;
        let admin_name = common::username("b414form");
        let cookies = app
            .create_and_login_admin(
                &admin_name,
                "correct-horse-battery-staple",
                &format!("{admin_name}@test.local"),
            )
            .await;
        let admin_id = common::user_id_of(app, &admin_name).await;
        let pool = app.db.clone();
        // Registered before the type's cleanup, so it runs after the items
        // the user wrote are gone.
        common::defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM users WHERE id = $1")
                .bind(admin_id)
                .execute(&pool)
                .await;
        });
        let item_type = fresh_type(app).await;

        let page = app
            .request_with_cookies(
                Request::builder()
                    .uri(format!("/item/add/{item_type}"))
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(page.status(), StatusCode::OK);
        let html = body_string(page).await;
        assert!(html.contains(r#"type="datetime-local""#), "a picker");
        assert!(html.contains(r#"name="field_when_zone""#), "a zone select");
        assert!(
            html.contains(r#"<optgroup label="Europe""#),
            "grouped by region"
        );
        assert!(
            html.contains(r#"<option value="Asia&#x2F;Tokyo" selected"#),
            "the field's default zone is selected"
        );
        assert!(
            html.contains(r#"for="field_when_zone""#),
            "the select is labelled"
        );

        // A form's token is single use: each post is made from its own page.
        let post = |html: &str, when: &str, zone: &str, title: &str| {
            let token = input_value(html, "_token").unwrap();
            let build = input_value(html, "_form_build_id").unwrap();
            format!(
                "_token={}&_form_build_id={}&title={}&field_when={}&field_when_zone={}&status=1",
                urlencoding::encode(&token),
                urlencoding::encode(&build),
                urlencoding::encode(title),
                urlencoding::encode(when),
                urlencoding::encode(zone)
            )
        };
        let send = |form: String| {
            app.request_with_cookies(
                Request::builder()
                    .method("POST")
                    .uri(format!("/item/add/{item_type}"))
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .body(Body::from(form))
                    .unwrap(),
                &cookies,
            )
        };

        let ok = send(post(
            &html,
            "2026-12-01T22:00",
            "America/New_York",
            "B414 posted",
        ))
        .await;
        assert_eq!(ok.status(), StatusCode::SEE_OTHER);
        let fields: serde_json::Value =
            sqlx::query_scalar("SELECT fields FROM item WHERE type = $1 AND title = 'B414 posted'")
                .bind(&item_type)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(
            fields["field_when"],
            json!({"value": "2026-12-01T22:00", "zone": "America/New_York",
                   "utc": "2026-12-02T03:00:00Z"})
        );

        // The saved item's edit form shows its own time and zone, not the
        // field's default, and saving it again keeps the instant.
        let (item_id,): (Uuid,) =
            sqlx::query_as("SELECT id FROM item WHERE type = $1 AND title = 'B414 posted'")
                .bind(&item_type)
                .fetch_one(&app.db)
                .await
                .unwrap();
        let edit = app
            .request_with_cookies(
                Request::builder()
                    .uri(format!("/item/{item_id}/edit"))
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;
        let edit = body_string(edit).await;
        assert_eq!(
            input_value(&edit, "field_when").as_deref(),
            Some("2026-12-01T22:00")
        );
        assert!(
            edit.contains(r#"<option value="America&#x2F;New_York" selected"#),
            "the stored zone is selected"
        );
        let resave = app
            .request_with_cookies(
                Request::builder()
                    .method("POST")
                    .uri(format!("/item/{item_id}/edit"))
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .body(Body::from(post(
                        &edit,
                        "2026-12-01T22:00",
                        "America/New_York",
                        "B414 posted",
                    )))
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(resave.status(), StatusCode::SEE_OTHER);
        let fields: serde_json::Value = sqlx::query_scalar("SELECT fields FROM item WHERE id = $1")
            .bind(item_id)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(fields["field_when"]["utc"], "2026-12-02T03:00:00Z");

        let again = app
            .request_with_cookies(
                Request::builder()
                    .uri(format!("/item/add/{item_type}"))
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;
        let again = body_string(again).await;
        let gap = send(post(
            &again,
            "2026-03-08T02:30",
            "America/New_York",
            "B414 gap",
        ))
        .await;
        let gap_html = body_string(gap).await;
        assert!(
            gap_html.contains("does not exist"),
            "the form shows the refusal"
        );
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM item WHERE type = $1 AND title = 'B414 gap'")
                .bind(&item_type)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(count, 0);
    });
}

fn display() -> QueryDisplay {
    QueryDisplay {
        format: DisplayFormat::Table,
        items_per_page: Some(50),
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
    }
}

fn filter(op: FilterOperator, value: &str) -> QueryFilter {
    QueryFilter {
        table_alias: None,
        field: "fields.field_when".to_string(),
        operator: op,
        value: FilterValue::String(value.to_string()),
        exposed: false,
        exposed_label: None,
        widget: Default::default(),
    }
}

async fn titles(
    app: &TestApp,
    item_type: &str,
    filters: Vec<QueryFilter>,
    dir: SortDirection,
) -> Vec<String> {
    let definition = QueryDefinition {
        base_table: "item".to_string(),
        item_type: Some(item_type.to_string()),
        filters,
        sorts: vec![QuerySort {
            as_listed: false,
            table_alias: None,
            field: "fields.field_when".to_string(),
            direction: dir,
            nulls: None,
        }],
        stage_aware: true,
        ..Default::default()
    };
    let ctx = QueryContext {
        viewer: Some(admin()),
        ..Default::default()
    };
    let result = app
        .state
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
        .expect("gather executes");
    result
        .items
        .iter()
        .filter_map(|v| v.get("title").and_then(|t| t.as_str()))
        .map(str::to_string)
        .collect()
}

async fn three_zones(app: &TestApp, item_type: &str) {
    for (title, when, zone) in [
        ("NewYork", "2026-12-01T22:00", "America/New_York"), // 2026-12-02T03:00Z
        ("London", "2026-12-02T07:00", "Europe/London"),     // 2026-12-02T07:00Z
        ("Tokyo", "2026-12-02T07:00", "Asia/Tokyo"),         // 2026-12-01T22:00Z
    ] {
        create(
            app,
            item_type,
            title,
            json!({"field_when": {"value": when, "zone": zone}}),
        )
        .await
        .expect("create");
    }
}

#[test]
fn gather_sorts_and_filters_by_the_instant_not_the_wall_clock() {
    run_test(async {
        let app = shared_app().await;
        let item_type = fresh_type(app).await;
        three_zones(app, &item_type).await;

        // Wall clock order would be NewYork (1st), then London and Tokyo.
        assert_eq!(
            titles(app, &item_type, vec![], SortDirection::Asc).await,
            ["Tokyo", "NewYork", "London"]
        );
        assert_eq!(
            titles(app, &item_type, vec![], SortDirection::Desc).await,
            ["London", "NewYork", "Tokyo"]
        );

        // From 2026-12-02T03:00Z on, inclusive.
        assert_eq!(
            titles(
                app,
                &item_type,
                vec![filter(
                    FilterOperator::GreaterOrEqual,
                    "2026-12-01T22:00 America/New_York"
                )],
                SortDirection::Asc
            )
            .await,
            ["NewYork", "London"]
        );
        // A range: after Tokyo's instant, before London's.
        assert_eq!(
            titles(
                app,
                &item_type,
                vec![
                    filter(FilterOperator::GreaterThan, "2026-12-02T07:00 Asia/Tokyo"),
                    filter(FilterOperator::LessThan, "2026-12-02T07:00:00Z"),
                ],
                SortDirection::Asc
            )
            .await,
            ["NewYork"]
        );
        assert_eq!(
            titles(
                app,
                &item_type,
                vec![filter(
                    FilterOperator::Equals,
                    "2026-12-02T16:00 Asia/Tokyo"
                )],
                SortDirection::Asc
            )
            .await,
            ["London"]
        );
    });
}

#[test]
fn the_shared_write_check_refuses_a_gap_and_computes_utc() {
    run_test(async {
        let app = shared_app().await;
        let item_type = fresh_type(app).await;
        let item = create(
            app,
            &item_type,
            "ok",
            json!({"field_when": {"value": "2026-12-01T22:00", "zone": "Europe/London", "utc": "bogus"}}),
        )
        .await
        .unwrap();
        assert_eq!(item.fields["field_when"]["utc"], "2026-12-01T22:00:00Z");

        let error = create(
            app,
            &item_type,
            "gap",
            json!({"field_when": {"value": "2026-03-08T02:30", "zone": "America/New_York"}}),
        )
        .await
        .unwrap_err();
        let text = format!("{error:#}");
        assert!(
            text.contains("When") && text.contains("does not exist"),
            "{text}"
        );
    });
}

#[test]
fn an_imported_item_gets_its_utc_and_a_bad_zone_is_refused_with_its_line() {
    run_test(async {
        let app = shared_app().await;
        let name = common::username("b414_import");
        app.create_test_user(&name, "test-password-123", &format!("{name}@example.com"))
            .await;
        let author = common::user_id_of(app, &name).await;
        let pool = app.db.clone();
        common::defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM users WHERE id = $1")
                .bind(author)
                .execute(&pool)
                .await;
        });
        let item_type = fresh_type(app).await;
        let id = Uuid::now_v7();
        let line = |id: Uuid, zone: &str| {
            json!({
                "type": "item", "id": id, "item_type": item_type, "title": "B414 import",
                "author_id": author, "created": 1_767_225_600i64, "changed": 1_767_225_600i64,
                "fields": {"field_when": {"value": "2026-12-01T22:00", "zone": zone}},
            })
        };
        let text = format!("{}\n", line(id, "America/New_York"));
        let report = import(&app.state, text.as_bytes(), false)
            .await
            .expect("imports");
        assert_eq!(report.of("item").created, 1);
        let fields: serde_json::Value = sqlx::query_scalar("SELECT fields FROM item WHERE id = $1")
            .bind(id)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(fields["field_when"]["utc"], "2026-12-02T03:00:00Z");

        let bad = format!("{}\n", line(Uuid::now_v7(), "Nowhere/Land"));
        let error = import(&app.state, bad.as_bytes(), false)
            .await
            .expect_err("refused");
        assert!(format!("{error:#}").contains("Nowhere/Land"));
    });
}

/// A projected column carries the whole value, so a table can draw the
/// time in its own zone; unwrapped to its `value`, it would lose the zone.
#[test]
fn a_gather_row_projects_the_whole_value_with_its_zone_and_instant() {
    run_test(async {
        let app = shared_app().await;
        let item_type = fresh_type(app).await;
        create(
            app,
            &item_type,
            "Projected",
            json!({"field_when": {"value": "2026-12-01T22:00", "zone": "America/New_York"}}),
        )
        .await
        .expect("create");
        let definition = QueryDefinition {
            base_table: "item".to_string(),
            item_type: Some(item_type.clone()),
            fields: vec![trovato_kernel::gather::QueryField {
                field_name: "fields.field_when".to_string(),
                table_alias: None,
                label: Some("When".to_string()),
            }],
            stage_aware: true,
            ..Default::default()
        };
        let ctx = QueryContext {
            viewer: Some(admin()),
            ..Default::default()
        };
        let result = app
            .state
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
            .expect("gather executes");
        assert_eq!(
            result.items[0]["When"],
            json!({"value": "2026-12-01T22:00", "zone": "America/New_York",
                   "utc": "2026-12-02T03:00:00Z"})
        );
    });
}

/// A boundary part way through a second is compared as that, not cut to the
/// whole second: stored instants are whole seconds.
#[test]
fn a_filter_boundary_with_a_fraction_is_not_rounded_down() {
    run_test(async {
        let app = shared_app().await;
        let item_type = fresh_type(app).await;
        three_zones(app, &item_type).await;
        // NewYork is 2026-12-02T03:00:00Z exactly.
        let half = "2026-12-02T03:00:00.500Z";
        let run = |op| titles(app, &item_type, vec![filter(op, half)], SortDirection::Asc);
        assert_eq!(
            run(FilterOperator::LessThan).await,
            ["Tokyo", "NewYork"],
            "the item on the whole second is before the half second"
        );
        assert_eq!(run(FilterOperator::LessOrEqual).await, ["Tokyo", "NewYork"]);
        assert_eq!(run(FilterOperator::Equals).await, Vec::<String>::new());
        assert_eq!(run(FilterOperator::GreaterThan).await, ["London"]);
        assert_eq!(run(FilterOperator::GreaterOrEqual).await, ["London"]);
    });
}
