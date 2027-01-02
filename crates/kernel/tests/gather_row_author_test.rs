#![allow(clippy::unwrap_used, clippy::expect_used)]
//! A gather row carries its author's display name (B166).
//!
//! The item page resolves `author.name` (and `author.url`, viewer-permitted)
//! through `UserService::author_views`; a gather listing row gets the same,
//! so a theme built on a gather prints "by {{ row.author.name }}" without a
//! per-row query. `SELECT item.*` rows (the common case: a gather with no
//! explicit field list) always carry `author_id`, exactly as they always
//! carried `id` for `resolve_row_urls` (`gather_row_url_test.rs`) — the whole
//! result set is resolved in one query, never one per row, through the same
//! cached lookup the item page and `/api/v1/item` use.
//!
//! Requires Postgres + Redis (the shared `TestApp`); runs in CI.

mod common;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use common::own_site::host_app;
use common::{TestApp, run_test, shared_app};
use tracing::instrument::WithSubscriber;
use tracing_subscriber::layer::SubscriberExt;
use trovato_kernel::gather::{
    DisplayFormat, FilterOperator, FilterValue, IncludeDefinition, PagerConfig, PagerStyle,
    QueryContext, QueryDefinition, QueryDisplay, QueryField, QueryFilter,
};
use trovato_kernel::models::CreateItem;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

/// Advisory-lock key guarding this file's item-type seeding.
const TYPE_SEED_LOCK: i64 = 0x_1B66_0000_0002;

const ITEM_TYPE: &str = "gather_row_author_test";

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

/// A signed-in viewer holding no permissions beyond `access content` (the
/// authenticated-user default every real account gets, but a hand-built
/// `UserContext` does not): sees the item, and the author's name, never a
/// link.
fn plain_viewer() -> UserContext {
    UserContext::authenticated(Uuid::now_v7(), vec!["access content".to_string()])
}

/// A signed-in viewer who may also see a profile.
fn profile_viewer() -> UserContext {
    UserContext::authenticated(
        Uuid::now_v7(),
        vec![
            "access content".to_string(),
            "access user profiles".to_string(),
        ],
    )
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
        layout: Default::default(),
    }
}

async fn ensure_item_type(app: &TestApp) {
    let mut tx = app.db.begin().await.expect("begin type seed");
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(TYPE_SEED_LOCK)
        .execute(&mut *tx)
        .await
        .expect("take type seed lock");

    let settings = serde_json::json!({ "fields": [] });
    sqlx::query(
        "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
         VALUES ($1, 'Gather Row Author Test', 'Fixture type', true, 'Title', 'core', $2) \
         ON CONFLICT (type) DO NOTHING",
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
            "Gather Row Author Test",
            Some("Fixture type"),
            settings,
        )
        .await
        .ok();
}

async fn create_item(app: &TestApp, marker: &str, label: &str, author_id: Uuid) -> Uuid {
    ensure_item_type(app).await;
    app.state
        .items()
        .create(
            CreateItem {
                item_type: ITEM_TYPE.to_string(),
                title: format!("{marker} {label}"),
                author_id,
                status: Some(1),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(serde_json::json!({})),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: Some("gather row author test".to_string()),
            },
            &admin(),
        )
        .await
        .expect("create item")
        .id
}

/// Run a gather over this test's items only, `fields` empty by default
/// (`SELECT item.*`, carrying `author_id`). The marker filter is what
/// isolates one test from every other item in the shared database.
async fn gather_rows(
    app: &TestApp,
    marker: &str,
    fields: Vec<QueryField>,
    viewer: UserContext,
) -> Vec<serde_json::Value> {
    let definition = QueryDefinition {
        base_table: "item".to_string(),
        item_type: Some(ITEM_TYPE.to_string()),
        fields,
        filters: vec![QueryFilter {
            table_alias: None,
            field: "title".to_string(),
            operator: FilterOperator::Contains,
            value: FilterValue::String(marker.to_string()),
            exposed: false,
            exposed_label: None,
            widget: Default::default(),
        }],
        stage_aware: true,
        ..Default::default()
    };

    let ctx = QueryContext {
        current_user_id: None,
        viewer: Some(viewer),
        url_args: HashMap::new(),
        language: None,
        ..Default::default()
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

fn author_name(row: &serde_json::Value) -> Option<&str> {
    row.get("author")?.get("name")?.as_str()
}

fn author_url(row: &serde_json::Value) -> Option<&str> {
    row.get("author")?.get("url")?.as_str()
}

/// The defect: a listing row had no author at all, so a theme had to
/// hardcode a name or print nothing.
#[test]
fn a_row_carries_its_authors_name() {
    run_test(async {
        let app = shared_app().await;
        let marker = format!("rowauthor{}", Uuid::now_v7().simple());
        let name = format!("b166gatherauthor-{}", Uuid::now_v7().simple());
        app.create_test_user(&name, "test-password-123", &format!("{name}@example.com"))
            .await;
        let author_id: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE name = $1")
            .bind(&name)
            .fetch_one(&app.db)
            .await
            .expect("author id");

        create_item(app, &marker, "one", author_id).await;

        let rows = gather_rows(app, &marker, Vec::new(), plain_viewer()).await;
        assert_eq!(rows.len(), 1);
        assert_eq!(author_name(&rows[0]), Some(name.as_str()), "got {rows:?}");
        assert_eq!(
            author_url(&rows[0]),
            None,
            "no permission, no link: {rows:?}"
        );
    });
}

/// `access user profiles`: the row's author gets a link too.
#[test]
fn a_row_links_the_author_when_the_viewer_may_see_profiles() {
    run_test(async {
        let app = shared_app().await;
        let marker = format!("rowauthor{}", Uuid::now_v7().simple());
        let name = format!("b166gatherlinked-{}", Uuid::now_v7().simple());
        app.create_test_user(&name, "test-password-123", &format!("{name}@example.com"))
            .await;
        let author_id: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE name = $1")
            .bind(&name)
            .fetch_one(&app.db)
            .await
            .expect("author id");

        create_item(app, &marker, "linked", author_id).await;

        let rows = gather_rows(app, &marker, Vec::new(), profile_viewer()).await;
        assert_eq!(rows.len(), 1);
        assert_eq!(
            author_url(&rows[0]),
            Some(format!("/user/{author_id}").as_str()),
            "got {rows:?}"
        );
        // The whole object, not just the keys a template happens to print:
        // no mail, no other account field, ever.
        let mut keys: Vec<&str> = rows[0]["author"]
            .as_object()
            .expect("author is an object")
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(keys, ["name", "url"], "got {rows:?}");
    });
}

/// A deleted author's row: the `deleted user` account's name, never a link.
#[test]
fn a_row_with_a_deleted_author_shows_the_deleted_user_name() {
    run_test(async {
        let app = shared_app().await;
        let marker = format!("rowauthor{}", Uuid::now_v7().simple());
        create_item(
            app,
            &marker,
            "deleted",
            common::deleted_user_id(&app.db).await,
        )
        .await;

        let rows = gather_rows(app, &marker, Vec::new(), profile_viewer()).await;
        assert_eq!(rows.len(), 1);
        assert_eq!(author_name(&rows[0]), Some("deleted user"), "got {rows:?}");
        assert_eq!(
            author_url(&rows[0]),
            None,
            "the sentinel account is never linked: {rows:?}"
        );
    });
}

/// A gather projecting an explicit field list that omits `author_id` has
/// nothing to resolve, and gets no `author` rather than a wrong one — the
/// same rule `resolve_row_urls` applies to a row with no `id`.
#[test]
fn a_row_without_an_author_id_gets_no_author() {
    run_test(async {
        let app = shared_app().await;
        let marker = format!("rowauthor{}", Uuid::now_v7().simple());
        create_item(
            app,
            &marker,
            "titleonly",
            common::deleted_user_id(&app.db).await,
        )
        .await;

        let rows = gather_rows(
            app,
            &marker,
            vec![QueryField {
                field_name: "title".to_string(),
                table_alias: None,
                label: None,
            }],
            profile_viewer(),
        )
        .await;

        assert_eq!(rows.len(), 1);
        assert!(
            rows[0].get("author_id").is_none(),
            "fixture assumption: this projection omits author_id"
        );
        assert!(rows[0].get("author").is_none(), "got {:?}", rows[0]);
    });
}

/// A mixed page is resolved as a set: every row in a mixed page gets its own
/// right answer from the one lookup, same guarantee `resolve_row_urls` makes
/// for `url`.
#[test]
fn a_mixed_result_set_resolves_every_row() {
    run_test(async {
        let app = shared_app().await;
        let marker = format!("rowauthor{}", Uuid::now_v7().simple());
        let name = format!("b166gathermixed-{}", Uuid::now_v7().simple());
        app.create_test_user(&name, "test-password-123", &format!("{name}@example.com"))
            .await;
        let real_author: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE name = $1")
            .bind(&name)
            .fetch_one(&app.db)
            .await
            .expect("author id");

        create_item(app, &marker, "real", real_author).await;
        create_item(
            app,
            &marker,
            "deleted",
            common::deleted_user_id(&app.db).await,
        )
        .await;

        let rows = gather_rows(app, &marker, Vec::new(), plain_viewer()).await;
        assert_eq!(rows.len(), 2);

        let names: Vec<&str> = rows.iter().filter_map(author_name).collect();
        assert_eq!(names.len(), 2, "every row carries an author: {rows:?}");
        assert!(names.contains(&name.as_str()), "got {names:?}");
        assert!(names.contains(&"deleted user"), "got {names:?}");
    });
}

/// A gather that defines its own include named `author` keeps what that
/// include returned: the byline does not replace a key the gather's author
/// configured, and its templates and API consumers see the shape they asked
/// for.
#[test]
fn a_gathers_own_author_include_is_not_replaced() {
    run_test(async {
        let app = shared_app().await;
        let marker = format!("rowauthor{}", Uuid::now_v7().simple());
        let name = format!("b166gatherinclude-{}", Uuid::now_v7().simple());
        app.create_test_user(&name, "test-password-123", &format!("{name}@example.com"))
            .await;
        let author_id: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE name = $1")
            .bind(&name)
            .fetch_one(&app.db)
            .await
            .expect("author id");
        let item_id = create_item(app, &marker, "included", author_id).await;

        // Each row includes itself, as a list, under `author`.
        let child = QueryDefinition {
            base_table: "item".to_string(),
            item_type: Some(ITEM_TYPE.to_string()),
            stage_aware: true,
            ..Default::default()
        };
        let mut includes = HashMap::new();
        includes.insert(
            "author".to_string(),
            IncludeDefinition {
                definition: child,
                parent_field: "id".to_string(),
                child_field: "id".to_string(),
                singular: false,
                display: None,
            },
        );
        let definition = QueryDefinition {
            base_table: "item".to_string(),
            item_type: Some(ITEM_TYPE.to_string()),
            filters: vec![QueryFilter {
                table_alias: None,
                field: "title".to_string(),
                operator: FilterOperator::Contains,
                value: FilterValue::String(marker.clone()),
                exposed: false,
                exposed_label: None,
                widget: Default::default(),
            }],
            includes,
            stage_aware: true,
            ..Default::default()
        };
        let ctx = QueryContext {
            current_user_id: None,
            viewer: Some(profile_viewer()),
            url_args: HashMap::new(),
            language: None,
            ..Default::default()
        };
        let rows = app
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
            .expect("gather executes")
            .items;

        assert_eq!(rows.len(), 1);
        let included = rows[0]["author"]
            .as_array()
            .unwrap_or_else(|| panic!("the include's list survives: {rows:?}"));
        assert_eq!(included.len(), 1, "got {rows:?}");
        assert_eq!(
            included[0]["id"].as_str(),
            Some(item_id.to_string().as_str()),
            "got {rows:?}"
        );
    });
}

/// Includes nest as deep as a gather allows, three, and the fourth is left out: each
/// level is read while the one above it waits.
#[test]
fn includes_nest_three_deep() {
    run_test(async {
        let app = shared_app().await;
        let marker = format!("rownested{}", Uuid::now_v7().simple());
        let author_id: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE id <> $1 LIMIT 1")
            .bind(Uuid::nil())
            .fetch_one(&app.db)
            .await
            .expect("an author");
        let item_id = create_item(app, &marker, "nested", author_id).await;
        // Each level includes the item itself.
        let mut definition = QueryDefinition {
            base_table: "item".to_string(),
            item_type: Some(ITEM_TYPE.to_string()),
            stage_aware: true,
            ..Default::default()
        };
        for _ in 0..4 {
            let child = IncludeDefinition {
                definition: definition.clone(),
                parent_field: "id".to_string(),
                child_field: "id".to_string(),
                singular: true,
                display: None,
            };
            definition.includes = HashMap::from([("below".to_string(), child)]);
        }
        definition.filters = vec![QueryFilter {
            table_alias: None,
            field: "title".to_string(),
            operator: FilterOperator::Contains,
            value: FilterValue::String(marker.clone()),
            exposed: false,
            exposed_label: None,
            widget: Default::default(),
        }];
        let ctx = QueryContext {
            viewer: Some(profile_viewer()),
            ..Default::default()
        };
        let gather = app.state.gather();
        let (shown, first) = (display(), HashMap::new());
        let rows = gather
            .execute_definition(&definition, &shown, 1, first, LIVE_STAGE_ID, &ctx)
            .await
            .expect("gather executes")
            .items;
        assert_eq!(rows.len(), 1);
        let mut row = &rows[0];
        for level in 1..=3 {
            row = &row["below"];
            let found = row["id"].as_str().map(str::to_string);
            assert_eq!(found, Some(item_id.to_string()), "level {level}: {rows:?}");
        }
        assert!(row["below"].is_null(), "a fourth level: {row:?}");
    });
}

// -------------------------------------------------------------------------
// Query count: one query for the whole page, never one per row
// -------------------------------------------------------------------------

struct Statements(Arc<Mutex<Vec<String>>>);

/// The text of an `sqlx::query` event: sqlx leaves `db.statement` empty when
/// the whole statement fits in `summary`.
#[derive(Default)]
struct StatementText {
    summary: String,
    full: String,
}

impl tracing::field::Visit for StatementText {
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        let text = value.split_whitespace().collect::<Vec<_>>().join(" ");
        match field.name() {
            "summary" => self.summary = text,
            "db.statement" => self.full = text,
            _ => {}
        }
    }
    fn record_debug(&mut self, _: &tracing::field::Field, _: &dyn std::fmt::Debug) {}
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Statements {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        if event.metadata().target() != "sqlx::query" {
            return;
        }
        let mut text = StatementText::default();
        event.record(&mut text);
        let statement = if text.full.is_empty() {
            text.summary
        } else {
            text.full
        };
        self.0.lock().unwrap().push(statement);
    }
}

/// The rows of `marker`'s gather on `app`, and the `sqlx::query` statements
/// the gather issued. Every cache of `app` is cleared first, or read again
/// where a clear reloads it (the content types), so each call starts alike.
async fn cold_gather(app: &TestApp, marker: &str) -> (Vec<serde_json::Value>, Vec<String>) {
    common::scoped_subscribers_see_every_callsite();
    app.state.clear_local_caches().await;
    let seen = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::registry().with(Statements(seen.clone()));
    let rows = gather_rows(app, marker, Vec::new(), profile_viewer())
        .with_subscriber(subscriber)
        .await;
    let statements = std::mem::take(&mut *seen.lock().unwrap());
    (rows, statements)
}

/// The defect this guards against: a per-row author lookup grows with the
/// row count. A 20-row gather costs the same statements whether one author
/// wrote every row or each row has its own.
///
/// Counted on `host_app`, which no other test of this file uses, and not on
/// the shared app: an author a neighbour's gather has put in the user cache
/// costs no lookup, and `includes_nest_three_deep` takes any account there is
/// for its author, which can be this test's.
#[test]
fn a_gather_costs_the_same_queries_for_one_author_as_for_twenty() {
    run_test(async {
        let app = host_app();

        let one_marker = format!("rowauthorcount{}", Uuid::now_v7().simple());
        let one_author = format!("b166gathercount-one-{}", Uuid::now_v7().simple());
        app.create_test_user(
            &one_author,
            "test-password-123",
            &format!("{one_author}@example.com"),
        )
        .await;
        let one_author_id: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE name = $1")
            .bind(&one_author)
            .fetch_one(&app.db)
            .await
            .expect("author id");
        for n in 1..=20 {
            create_item(app, &one_marker, &format!("{n}"), one_author_id).await;
        }

        let (one_rows, one) = cold_gather(app, &one_marker).await;

        let many_marker = format!("rowauthorcount{}", Uuid::now_v7().simple());
        for n in 1..=20 {
            let name = format!("b166gathercount-many-{n}-{}", Uuid::now_v7().simple());
            app.create_test_user(&name, "test-password-123", &format!("{name}@example.com"))
                .await;
            let id: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE name = $1")
                .bind(&name)
                .fetch_one(&app.db)
                .await
                .expect("author id");
            create_item(app, &many_marker, &format!("{n}"), id).await;
        }

        let (many_rows, many) = cold_gather(app, &many_marker).await;
        // Checked after both gathers, so that any failure shows both.
        let both = format!(
            "one author:\n{}\ntwenty distinct authors:\n{}",
            one.join("\n"),
            many.join("\n"),
        );
        // Every gather reads the database, so no statement means the capture
        // missed them, not that there were none.
        assert!(
            !one.is_empty() && !many.is_empty(),
            "setup: the scoped subscriber saw no sqlx::query statement for a gather that \
             reads the database, so it is not capturing\n{both}"
        );
        assert_eq!((one_rows.len(), many_rows.len()), (20, 20), "{both}");
        assert_eq!(
            one.len(),
            many.len(),
            "a gather's queries must not grow with its authors\n{both}"
        );
    });
}

// -------------------------------------------------------------------------
// The shipped templates
// -------------------------------------------------------------------------

fn render_shipped(relative: &str, context: tera::Context) -> String {
    let path = common::project_root().join(relative);
    let source =
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));

    let mut tera = tera::Tera::default();
    // `t`, which every real engine has and the shipped templates use.
    tera.register_function("t", trovato_kernel::i18n::TranslateFunction::new(None));
    tera.register_filter(
        "format_date",
        |value: &tera::Value, _: &HashMap<String, tera::Value>| Ok(value.clone()),
    );
    tera.register_filter(
        "plain_text",
        |value: &tera::Value, _: &HashMap<String, tera::Value>| Ok(value.clone()),
    );
    tera.add_raw_template("shipped", &source)
        .expect("the shipped template parses");
    tera.render("shipped", &context)
        .expect("the shipped template renders")
}

#[test]
fn the_shipped_row_template_prints_the_author_as_a_link() {
    let mut context = tera::Context::new();
    context.insert(
        "row",
        &serde_json::json!({
            "id": "0193a5a0-0001-7000-8000-000000000042",
            "title": "Hello",
            "url": "/blog/hello",
            "author": { "name": "Jeremy", "url": "/user/0193a5a0-0001-7000-8000-000000000099" },
        }),
    );

    let html = render_shipped("templates/gather/row.html", context);
    assert!(
        html.contains("<a href=\"/user/0193a5a0-0001-7000-8000-000000000099\">Jeremy</a>"),
        "got {html}"
    );
}

#[test]
fn the_shipped_row_template_prints_an_unlinked_author_without_a_link() {
    let mut context = tera::Context::new();
    context.insert(
        "row",
        &serde_json::json!({
            "id": "0193a5a0-0001-7000-8000-000000000042",
            "title": "Hello",
            "url": "/blog/hello",
            "author": { "name": "Jeremy" },
        }),
    );

    let html = render_shipped("templates/gather/row.html", context);
    // The exact substring proves no link wraps the name: a linked author
    // would read `by <a href="...">Jeremy</a>`, breaking this match.
    assert!(
        html.contains("gather-row__author\">by Jeremy<"),
        "got {html}"
    );
}

#[test]
fn the_shipped_row_template_renders_without_an_author() {
    let mut context = tera::Context::new();
    context.insert(
        "row",
        &serde_json::json!({
            "id": "0193a5a0-0001-7000-8000-000000000042",
            "title": "Hello",
        }),
    );

    let html = render_shipped("templates/gather/row.html", context);
    assert!(!html.contains("gather-row__author"), "got {html}");
}
