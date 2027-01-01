#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Field tiers per group (B485b): the field access decision carries the
//! viewer's roles in each group holding the item, so one person can hold a
//! different tier on items of different groups of the same type.
//!
//! The stock reference plugin is enabled with `group_role_rules` over a
//! `trip` group type: `family_note` needs the group role `family` or `crew`,
//! `private_note` and `body` need `crew`, `public_note` is ungoverned. One
//! viewer is `crew` and `trip_editor` on trip A and only `family` on trip B;
//! another is signed in and a member of nothing; a third is anonymous. Every
//! read surface (the item page, `GET /api/v1/item/<id>`, a Gather listing,
//! `/search`, the MCP `item_get` tool) and the write surface must agree.
//!
//! Requires Postgres + Redis and the reference plugin built into
//! `plugins/trovato_field_access_ref/`. Its own file because enabling a
//! plugin needs an `AppState` built after the database says so (see
//! `field_access_write_test.rs`).

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, defer_cleanup, run_test, test_ip_for};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use trovato_kernel::gather::{
    DisplayFormat, FilterOperator, FilterValue, PagerConfig, PagerStyle, QueryContext,
    QueryDefinition, QueryDisplay, QueryFilter,
};
use trovato_kernel::group::{
    GroupContentType, GroupRole, GroupType, GroupVisibility, MemberState, RoleScope,
};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{CreateItem, SiteConfig, User};
use trovato_kernel::tap::UserContext;
use trovato_kernel::tools::{Channel, Mode, Principal};
use uuid::Uuid;

const PLUGIN: &str = "trovato_field_access_ref";
const RULES_KEY: &str = "plugin.trovato_field_access_ref.field_rules";
const ANON: &str = "anonymous";
const PERMS: [&str; 2] = ["access content", "search content"];

/// The rules are one site wide variable: one test at a time holds them, in
/// every process on the database. An interleaved save and restore in two
/// processes left one copy's rules behind for later targets.
static RULES: common::SiteLock = common::SiteLock::new("plugin:trovato_field_access_ref");

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

fn app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(common::plugin_turns::in_plugin_status_turns(
                &[PLUGIN],
                build_app(),
            ))
        })
        .join()
        .expect("group roles fixture app init thread panicked")
    })
}

/// Install and enable the reference plugin, then build an app that loads it.
async fn build_app() -> TestApp {
    trovato_test_utils::env::load_dotenv();
    let database_url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    common::ensure_database_migrated(&database_url).await;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .connect(&database_url)
        .await
        .expect("connect for fixture setup");
    trovato_kernel::plugin::status::install_plugin(&pool, PLUGIN, "1.0.0")
        .await
        .unwrap_or_else(|e| panic!("failed to install '{PLUGIN}': {e:#}"));
    pool.close().await;
    TestApp::with_config(|config| {
        if std::env::var_os("PLUGINS_DIR").is_none() {
            config.plugins_dirs = vec![common::project_root().join("plugins")];
        }
    })
    .await
}

/// Everything one test made, removed when the test ends.
#[derive(Clone)]
struct Fixture {
    db: sqlx::PgPool,
    groups: Arc<trovato_kernel::group::GroupService>,
    marker: String,
    day_type: String,
    trip_type: String,
    users: Arc<Mutex<Vec<Uuid>>>,
    prior_rules: Arc<Mutex<Option<Option<serde_json::Value>>>>,
}

/// The notes of one day, each holding a value only it shows.
struct Day {
    id: Uuid,
    public: String,
    family: String,
    private: String,
    body: String,
}

/// Who is looking.
struct Viewer {
    who: &'static str,
    cookies: String,
    ctx: UserContext,
}

impl Fixture {
    async fn new(app: &'static TestApp) -> Self {
        let sfx = Uuid::now_v7().simple().to_string();
        let sfx = sfx[sfx.len() - 10..].to_string();
        let fixture = Self {
            db: app.db.clone(),
            groups: app.state.groups().clone(),
            marker: format!("B485b{sfx}"),
            day_type: format!("b485bd{sfx}"),
            trip_type: format!("b485bt{sfx}"),
            users: Arc::default(),
            prior_rules: Arc::default(),
        };
        RULES.hold().await;
        let deferred = fixture.clone();
        defer_cleanup(move || async move { deferred.cleanup().await });
        let fields = ["public_note", "family_note", "private_note", "body"]
            .iter()
            .map(|n| {
                trovato_sdk::types::FieldDefinition::new(
                    n,
                    trovato_sdk::types::FieldType::Text { max_length: None },
                )
                .label(n)
            })
            .collect::<Vec<_>>();
        app.state
            .content_types()
            .create(
                &fixture.day_type,
                "B485b day",
                None,
                serde_json::json!({ "fields": serde_json::to_value(&fields).unwrap() }),
            )
            .await
            .expect("create day type");
        fixture.set_rules(app).await;
        fixture
    }

    /// `family_note` needs `trip/family` or `trip/crew`, `private_note` and
    /// `body` need `trip/crew`, `public_note` is ungoverned.
    async fn set_rules(&self, app: &TestApp) {
        let prior = SiteConfig::get(&self.db, RULES_KEY).await.unwrap();
        *self.prior_rules.lock().unwrap() = Some(prior);
        let t = &self.trip_type;
        SiteConfig::set(
            &self.db,
            RULES_KEY,
            serde_json::json!({
                "group_role_rules": {
                    self.day_type.clone(): {
                        "family_note": [format!("{t}/family"), format!("{t}/crew")],
                        "private_note": [format!("{t}/crew")],
                        "body": [format!("{t}/crew")],
                    }
                }
            }),
        )
        .await
        .expect("store the field rules");
        app.state.items().flush_field_access_cache();
    }

    fn role(name: &str, scope: RoleScope, site: &[&str], perms: &[&str]) -> GroupRole {
        GroupRole {
            name: name.into(),
            label: name.into(),
            scope,
            site_roles: site.iter().map(|s| s.to_string()).collect(),
            admin: false,
            permissions: perms.iter().map(|s| s.to_string()).collect(),
        }
    }

    /// A public `trip` type holding the day type. `family` may also edit, so
    /// that what refuses a write on a family trip is the field tier and not
    /// the item.
    async fn save_trip_type(&self) {
        self.save_trip_type_holding(&[]).await;
    }

    /// [`Self::save_trip_type`], the trips holding items of `also` too.
    async fn save_trip_type_holding(&self, also: &[&str]) {
        let mut t = GroupType::new(&self.trip_type, "Trip", GroupVisibility::Public);
        t.content_types = std::iter::once(self.day_type.as_str())
            .chain(also.iter().copied())
            .map(|item_type| GroupContentType {
                item_type: item_type.to_string(),
                cardinality: 1,
            })
            .collect();
        t.roles = vec![
            Self::role(
                "public",
                RoleScope::Outsider,
                &[ANON],
                &["view group", "view content"],
            ),
            Self::role(
                "family",
                RoleScope::Individual,
                &[],
                &["view group", "view content", "update any content"],
            ),
            Self::role(
                "crew",
                RoleScope::Individual,
                &[],
                &["view group", "view content"],
            ),
            Self::role(
                "trip_editor",
                RoleScope::Individual,
                &[],
                &["update any content"],
            ),
        ];
        self.groups.save_type(&t).await.expect("save trip type");
    }

    async fn person(&self, app: &TestApp, prefix: &str, who: &'static str) -> Viewer {
        let (id, cookies) = common::user_holding(app, prefix, &PERMS).await;
        self.users.lock().unwrap().push(id);
        let user = User::find_by_id(&app.db, id).await.unwrap().unwrap();
        let ctx = trovato_kernel::routes::helpers::user_context_for(&app.state, &user).await;
        Viewer { who, cookies, ctx }
    }

    /// Make `u` an active member of `trip` holding `roles`.
    async fn member(&self, trip: Uuid, u: &Viewer, roles: &[&str]) {
        self.groups
            .add_member(trip, u.ctx.id, MemberState::Active)
            .await
            .expect("add member");
        let roles: Vec<String> = roles.iter().map(|r| r.to_string()).collect();
        self.groups
            .set_individual_roles(trip, u.ctx.id, &roles)
            .await
            .expect("set roles");
    }

    /// A trip with one day in it, both with `status` (published or not).
    async fn trip_with_day(&self, app: &TestApp, name: &str, status: i16) -> (Uuid, Day) {
        let admin = UserContext::administrator(Uuid::nil(), vec![]);
        let trip = self
            .groups
            .create_group(
                &self.trip_type,
                &format!("{} trip {name}", self.marker),
                status,
                &admin,
            )
            .await
            .expect("create trip")
            .id;
        let day = Day {
            id: Uuid::nil(),
            public: format!("pubval{name}{}", self.marker),
            family: format!("famval{name}{}", self.marker),
            private: format!("privval{name}{}", self.marker),
            body: format!("bodyval{name}{}", self.marker),
        };
        let id = app
            .state
            .items()
            .create(
                CreateItem {
                    item_type: self.day_type.clone(),
                    title: format!("{} day {name}", self.marker),
                    author_id: Uuid::nil(),
                    // A day of an unpublished trip is a draft too: a published item
                    // stays visible whatever the state of the group holding it, which
                    // is item access and not what this file is about.
                    status: Some(status),
                    promote: Some(0),
                    sticky: Some(0),
                    fields: Some(serde_json::json!({
                        "public_note": day.public,
                        "family_note": day.family,
                        "private_note": day.private,
                        "body": format!("{} lantern", day.body),
                    })),
                    stage_id: Some(LIVE_STAGE_ID),
                    language: Some("en".to_string()),
                    log: Some("B485b test".to_string()),
                },
                &admin,
            )
            .await
            .expect("create day")
            .id;
        self.groups.add_content(trip, id).await.expect("add day");
        (trip, Day { id, ..day })
    }

    async fn cleanup(&self) {
        let like = format!("%{}%", self.marker);
        let ids: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM item WHERE title LIKE $1")
            .bind(&like)
            .fetch_all(&self.db)
            .await
            .unwrap_or_default();
        let users: Vec<Uuid> = self.users.lock().unwrap().clone();
        sqlx::query(
            "DELETE FROM group_relationship WHERE group_id = ANY($1) \
             OR (target_type = 'item' AND target_id = ANY($1)) \
             OR (target_type = 'user' AND target_id = ANY($2))",
        )
        .bind(&ids)
        .bind(&users)
        .execute(&self.db)
        .await
        .ok();
        sqlx::query("DELETE FROM group_stats WHERE group_id = ANY($1)")
            .bind(&ids)
            .execute(&self.db)
            .await
            .ok();
        sqlx::query("DELETE FROM item WHERE id = ANY($1) OR author_id = ANY($2)")
            .bind(&ids)
            .bind(&users)
            .execute(&self.db)
            .await
            .ok();
        let _ = self.groups.delete_type(&self.trip_type).await;
        let _ = common::remove_type(&self.db, &self.trip_type).await;
        let _ = common::remove_type(&self.db, &self.day_type).await;
        sqlx::query("DELETE FROM users WHERE id = ANY($1)")
            .bind(&users)
            .execute(&self.db)
            .await
            .ok();
        let prior = self.prior_rules.lock().unwrap().take();
        if let Some(prior) = prior {
            match prior {
                Some(v) => {
                    let _ = SiteConfig::set(&self.db, RULES_KEY, v).await;
                }
                None => {
                    let _ = SiteConfig::delete(&self.db, RULES_KEY).await;
                }
            }
        }
        common::plugin_turns::switch_plugins_off(&self.db, &[PLUGIN]).await;
    }

    /// Clean up now and count what is still there.
    async fn leftovers(&self) -> i64 {
        self.cleanup().await;
        let users: Vec<Uuid> = self.users.lock().unwrap().clone();
        sqlx::query_scalar(
            "SELECT (SELECT COUNT(*) FROM item WHERE title LIKE $1) \
             + (SELECT COUNT(*) FROM group_relationship \
                WHERE target_type = 'user' AND target_id = ANY($2)) \
             + (SELECT COUNT(*) FROM group_type WHERE machine_name = $3) \
             + (SELECT COUNT(*) FROM item_type WHERE type = $4 OR type = $3) \
             + (SELECT COUNT(*) FROM users WHERE id = ANY($2))",
        )
        .bind(format!("%{}%", self.marker))
        .bind(&users)
        .bind(&self.trip_type)
        .bind(&self.day_type)
        .fetch_one(&self.db)
        .await
        .expect("leftover count")
    }
}

async fn get(app: &TestApp, path: &str, who: &str, cookies: &str) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(
            Request::builder()
                .uri(path)
                .header("x-forwarded-for", test_ip_for(who))
                .body(Body::empty())
                .expect("build request"),
            cookies,
        )
        .await;
    let status = response.status();
    let body = to_bytes(response.into_body(), 64 * 1024 * 1024)
        .await
        .expect("read body");
    (status, String::from_utf8_lossy(&body).into_owned())
}

/// What `viewer` gets from a Gather over this fixture's days, as each row's
/// JSON text by item id.
async fn gather_rows(app: &TestApp, fx: &Fixture, viewer: &UserContext) -> HashMap<Uuid, String> {
    let definition = QueryDefinition {
        base_table: "item".to_string(),
        item_type: Some(fx.day_type.clone()),
        filters: vec![QueryFilter {
            table_alias: None,
            field: "title".to_string(),
            operator: FilterOperator::Contains,
            value: FilterValue::String(fx.marker.clone()),
            exposed: false,
            exposed_label: None,
            widget: Default::default(),
        }],
        stage_aware: true,
        ..Default::default()
    };
    let display = QueryDisplay {
        format: DisplayFormat::Table,
        items_per_page: Some(100),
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
    let ctx = QueryContext {
        current_user_id: viewer.authenticated.then_some(viewer.id),
        viewer: Some(viewer.clone()),
        url_args: HashMap::new(),
        language: None,
        ..Default::default()
    };
    app.state
        .gather()
        .execute_definition(
            &definition,
            &display,
            1,
            HashMap::new(),
            LIVE_STAGE_ID,
            &ctx,
        )
        .await
        .expect("gather executes")
        .items
        .iter()
        .filter_map(|v| {
            let id = Uuid::parse_str(v.get("id")?.as_str()?).ok()?;
            Some((id, v.to_string()))
        })
        .collect()
}

/// Which notes `text` shows: public, family, private.
fn shows(text: &str, d: &Day) -> (bool, bool, bool) {
    (
        text.contains(&d.public),
        text.contains(&d.family),
        text.contains(&d.private),
    )
}

/// Assert `v` sees exactly `expect` of the notes of `d` (public, family,
/// private; the body follows private) on the item page, REST and MCP.
async fn assert_tier(app: &TestApp, v: &Viewer, d: &Day, expect: (bool, bool, bool), at: &str) {
    let who = v.who;
    let (status, page) = get(app, &format!("/item/{}", d.id), who, &v.cookies).await;
    assert_eq!(status, StatusCode::OK, "{who} {at} item page");
    assert_eq!(shows(&page, d), expect, "{who} {at} item page notes");
    assert_eq!(
        page.contains(&d.body),
        expect.2,
        "{who} {at} item page body"
    );

    let (status, json) = get(app, &format!("/api/v1/item/{}", d.id), who, &v.cookies).await;
    assert_eq!(status, StatusCode::OK, "{who} {at} REST: {json}");
    assert_eq!(shows(&json, d), expect, "{who} {at} REST notes: {json}");

    if v.ctx.authenticated {
        let tool = trovato_kernel::tools::invoke(
            &app.state,
            &Principal::session(v.ctx.id),
            Channel::Api,
            "item_get",
            serde_json::json!({ "id": d.id }),
            Mode::Execute,
        )
        .await
        .expect("item_get")
        .into_value()
        .to_string();
        assert_eq!(shows(&tool, d), expect, "{who} {at} MCP item_get notes");
    }
}

#[test]
fn one_viewer_holds_a_different_tier_on_each_group() {
    run_test(async {
        let app = app();
        let fx = Fixture::new(app).await;
        fx.save_trip_type().await;
        let (trip_a, a) = fx.trip_with_day(app, "a", 1).await;
        let (trip_b, b) = fx.trip_with_day(app, "b", 1).await;
        let (_trip_c, c) = fx.trip_with_day(app, "c", 0).await;

        let u = fx.person(app, "b485bu", "U").await;
        let n = fx.person(app, "b485bn", "N").await;
        let anon = Viewer {
            who: "anonymous",
            cookies: String::new(),
            ctx: UserContext::anonymous(),
        };
        fx.member(trip_a, &u, &["crew", "trip_editor"]).await;
        fx.member(trip_b, &u, &["family"]).await;

        // Item page, REST and MCP.
        assert_tier(app, &u, &a, (true, true, true), "on A").await;
        assert_tier(app, &u, &b, (true, true, false), "on B").await;
        for v in [&n, &anon] {
            assert_tier(app, v, &a, (true, false, false), "on A").await;
            assert_tier(app, v, &b, (true, false, false), "on B").await;
        }

        // A Gather listing holding both days: private on A's row only.
        let rows = gather_rows(app, &fx, &u.ctx).await;
        assert_eq!(shows(&rows[&a.id], &a), (true, true, true), "U gather A");
        assert_eq!(shows(&rows[&b.id], &b), (true, true, false), "U gather B");
        for v in [&n, &anon] {
            let rows = gather_rows(app, &fx, &v.ctx).await;
            assert_eq!(shows(&rows[&a.id], &a), (true, false, false), "gather A");
            assert_eq!(shows(&rows[&b.id], &b), (true, false, false), "gather B");
        }

        // Search: the snippet is cut from the body, which needs `crew`. Every
        // viewer must get both days as results before a snippet is judged.
        let q = format!("/search?q={}+lantern&limit=50", fx.marker);
        let (title_a, title_b) = (
            format!("{} day a", fx.marker),
            format!("{} day b", fx.marker),
        );
        let (status, page) = get(app, &q, "U", &u.cookies).await;
        assert_eq!(status, StatusCode::OK, "U /search");
        assert!(
            page.contains(&title_a) && page.contains(&title_b),
            "U gets both days in search: {page}"
        );
        assert!(page.contains(&a.body), "U sees A's body in search: {page}");
        assert!(!page.contains(&b.body), "U does not see B's body in search");
        for v in [&n, &anon] {
            let (status, page) = get(app, &q, v.who, &v.cookies).await;
            assert_eq!(status, StatusCode::OK, "{} /search", v.who);
            assert!(
                page.contains(&title_a) && page.contains(&title_b),
                "{} gets both days in search: {page}",
                v.who
            );
            assert!(
                !page.contains(&a.body) && !page.contains(&b.body),
                "{} sees no body in search",
                v.who
            );
        }

        // The unpublished group's day is gone for all three.
        for v in [&u, &n, &anon] {
            let (status, _) = get(app, &format!("/item/{}", c.id), v.who, &v.cookies).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{} C item page", v.who);
            let (status, _) = get(app, &format!("/api/v1/item/{}", c.id), v.who, &v.cookies).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{} C REST", v.who);
        }

        assert_eq!(fx.leftovers().await, 0, "the fixture leaves nothing behind");
    });
}

#[test]
fn a_write_is_gated_by_the_tier_of_the_items_own_group() {
    run_test(async {
        let app = app();
        let fx = Fixture::new(app).await;
        fx.save_trip_type().await;
        let (trip_a, a) = fx.trip_with_day(app, "a", 1).await;
        let (trip_b, b) = fx.trip_with_day(app, "b", 1).await;
        let u = fx.person(app, "b485bw", "U").await;
        fx.member(trip_a, &u, &["crew", "trip_editor"]).await;
        fx.member(trip_b, &u, &["family"]).await;
        for (day, name, status) in [(&a, "a", StatusCode::OK), (&b, "b", StatusCode::FORBIDDEN)] {
            let path = format!("/item/{}/edit", day.id);
            let (code, html) = get(app, &path, "U", &u.cookies).await;
            assert_eq!(code, StatusCode::OK, "U edit form on {name}");
            let token = common::input_value_in(&html, "_token").expect("csrf token");
            let response = app
                .request_with_cookies(
                    Request::post(&path)
                        .header(header::CONTENT_TYPE, "application/json")
                        .header("X-CSRF-Token", token)
                        .header("x-forwarded-for", test_ip_for("U"))
                        .body(Body::from(
                            serde_json::json!({
                                "title": format!("{} day {name}", fx.marker),
                                "fields": { "private_note": format!("changed{name}") }
                            })
                            .to_string(),
                        ))
                        .unwrap(),
                    &u.cookies,
                )
                .await;
            assert_eq!(response.status(), status, "U saves private_note on {name}");
            let stored: serde_json::Value =
                sqlx::query_scalar("SELECT fields FROM item WHERE id = $1")
                    .bind(day.id)
                    .fetch_one(&app.db)
                    .await
                    .unwrap();
            let changed = stored["private_note"].as_str() == Some(&format!("changed{name}"));
            assert_eq!(changed, status == StatusCode::OK, "stored value on {name}");
        }
        assert_eq!(fx.leftovers().await, 0);
    });
}

/// A tag of a group is written with the tier its editor holds in that group,
/// as its form decides what to show: `private_note` of a tag on a trip where
/// they are `crew` saves, and of one on a trip where they are only `family` is
/// refused.
#[test]
fn a_tag_write_is_gated_by_the_tier_of_the_tags_own_group() {
    use trovato_kernel::content::tag_kind::TagChange;
    run_test(async {
        let app = app();
        let fx = Fixture::new(app).await;
        let tag_type = format!("{}tag", fx.day_type);
        let category = format!("{}cat", fx.day_type);
        {
            let (db, tag_type, category) = (app.db.clone(), tag_type.clone(), category.clone());
            defer_cleanup(move || async move {
                for (sql, key) in [
                    ("DELETE FROM item WHERE category_id = $1", &category),
                    ("DELETE FROM category WHERE id = $1", &category),
                    ("DELETE FROM item_type WHERE type = $1", &tag_type),
                ] {
                    let _ = sqlx::query(sql).bind(key).execute(&db).await;
                }
            });
        }
        let settings = serde_json::json!({
            "has_page": false,
            "fields": [
                {"field_name": "description", "field_type": "TextLong", "label": "Description"},
                {"field_name": "weight", "field_type": "Integer", "label": "Weight"},
                {"field_name": "slug", "field_type": {"Text": {"max_length": 128}}, "label": "Slug"},
                {"field_name": "parent", "field_type": {"RecordReference": tag_type.clone()},
                 "label": "Parents", "cardinality": -1, "settings": {"system": true}},
                {"field_name": "private_note", "field_type": {"Text": {"max_length": null}},
                 "label": "Private note"}
            ]
        });
        sqlx::query(
            "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, \
             settings, kind) VALUES ($1, 'B485b tag', '', TRUE, 'Name', 'core', $2, 'tag')",
        )
        .bind(&tag_type)
        .bind(&settings)
        .execute(&app.db)
        .await
        .expect("a tag type");
        app.state.content_types().reload_from_db().await.unwrap();
        app.state
            .categories()
            .create_category(trovato_kernel::models::CreateCategory {
                id: category.clone(),
                label: "B485b tags".to_string(),
                description: None,
                hierarchy: Some(0),
                weight: None,
            })
            .await
            .expect("a category");
        sqlx::query("UPDATE category SET tag_type = $2 WHERE id = $1")
            .bind(&category)
            .bind(&tag_type)
            .execute(&app.db)
            .await
            .expect("the category's tag type");
        // The tag type's note needs `crew` too.
        let t = &fx.trip_type;
        SiteConfig::set(
            &fx.db,
            RULES_KEY,
            serde_json::json!({
                "group_role_rules": {
                    fx.day_type.clone(): { "private_note": [format!("{t}/crew")] },
                    tag_type.clone(): { "private_note": [format!("{t}/crew")] },
                }
            }),
        )
        .await
        .expect("store the field rules");
        app.state.items().flush_field_access_cache();
        fx.save_trip_type_holding(&[&tag_type]).await;
        let (trip_a, _) = fx.trip_with_day(app, "a", 1).await;
        let (trip_b, _) = fx.trip_with_day(app, "b", 1).await;

        let mut tags = Vec::new();
        for (trip, name) in [(trip_a, "a"), (trip_b, "b")] {
            let tag = app
                .state
                .categories()
                .create_tag(trovato_kernel::models::CreateTag {
                    category_id: category.clone(),
                    label: format!("{} tag {name}", fx.marker),
                    description: None,
                    slug: None,
                    weight: None,
                    parent_ids: None,
                })
                .await
                .expect("a tag")
                .id;
            fx.groups.add_content(trip, tag).await.expect("add the tag");
            tags.push((tag, name));
        }
        let (id, _) =
            common::user_holding(app, "b485bg", &["access content", "administer categories"]).await;
        fx.users.lock().unwrap().push(id);
        let user = User::find_by_id(&app.db, id).await.unwrap().unwrap();
        let ctx = trovato_kernel::routes::helpers::user_context_for(&app.state, &user).await;
        let u = Viewer {
            who: "U",
            cookies: String::new(),
            ctx,
        };
        fx.member(trip_a, &u, &["crew"]).await;
        fx.member(trip_b, &u, &["family"]).await;

        for (tag, name) in tags {
            let change = TagChange {
                fields: Some(serde_json::Map::from_iter([(
                    "private_note".to_string(),
                    serde_json::json!(format!("changed{name}")),
                )])),
                ..Default::default()
            };
            let saved = app.state.items().update_tag(tag, change, &u.ctx).await;
            let stored: serde_json::Value =
                sqlx::query_scalar("SELECT fields FROM item WHERE id = $1")
                    .bind(tag)
                    .fetch_one(&app.db)
                    .await
                    .unwrap();
            let changed = stored["private_note"].as_str() == Some(&format!("changed{name}"));
            match name {
                "a" => {
                    saved.unwrap_or_else(|e| panic!("crew saves the note of tag a: {e:#}"));
                    assert!(changed, "stored on a: {stored}");
                }
                _ => {
                    let refused = saved.expect_err("family may not change the note of tag b");
                    assert!(
                        refused
                            .downcast_ref::<trovato_kernel::content::WriteDenied>()
                            .is_some(),
                        "{refused:#}"
                    );
                    assert!(!changed, "stored on b: {stored}");
                }
            }
        }
        assert_eq!(fx.leftovers().await, 0);
    });
}

#[test]
fn the_cache_never_shares_an_answer_between_two_groups() {
    run_test(async {
        let app = app();
        let fx = Fixture::new(app).await;
        fx.save_trip_type().await;
        let (trip_a, a) = fx.trip_with_day(app, "a", 1).await;
        let (trip_b, b) = fx.trip_with_day(app, "b", 1).await;
        let u = fx.person(app, "b485bc", "U").await;
        fx.member(trip_a, &u, &["crew"]).await;
        fx.member(trip_b, &u, &["family"]).await;
        let items = app.state.items();
        for round in 0..3 {
            for (day, private) in [(&a, true), (&b, false), (&a, true)] {
                let item = items
                    .load_for_view_filtered(day.id, &u.ctx, "view")
                    .await
                    .unwrap()
                    .expect("U may view");
                assert_eq!(
                    shows(&item.fields.to_string(), day),
                    (true, true, private),
                    "round {round} with a warm cache"
                );
            }
        }
        assert_eq!(fx.leftovers().await, 0);
    });
}

/// A tool, not a check (ignored unless asked for): loads the fixture, serves
/// the app on a local port for a browser, and removes everything when
/// `$B485B_DONE` appears. It writes the address, the pages and the viewers'
/// cookies to `$B485B_FIXTURE`, which the screenshot script reads.
///
/// ```text
/// B485B_FIXTURE=/tmp/b485b.json B485B_DONE=/tmp/b485b.done \
///   cargo test -p trovato-kernel --test field_access_group_roles_test \
///   -- --ignored --nocapture serve_the_fixture
/// ```
#[test]
#[ignore = "a screenshot tool, run by hand"]
fn serve_the_fixture() {
    run_test(async {
        let app = app();
        let fx = Fixture::new(app).await;
        fx.save_trip_type().await;
        let (trip_a, a) = fx.trip_with_day(app, "a", 1).await;
        let (trip_b, b) = fx.trip_with_day(app, "b", 1).await;
        let (_trip_c, c) = fx.trip_with_day(app, "c", 0).await;
        let u = fx.person(app, "b485bu", "U").await;
        let n = fx.person(app, "b485bn", "N").await;
        fx.member(trip_a, &u, &["crew", "trip_editor"]).await;
        fx.member(trip_b, &u, &["family"]).await;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let router = axum::Router::new().fallback(move |request: Request<Body>| async move {
            self::app().request(request).await
        });
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        let page = |d: &Day| format!("/item/{}", d.id);
        std::fs::write(
            std::env::var("B485B_FIXTURE").expect("B485B_FIXTURE"),
            serde_json::json!({
                "port": port,
                "a": page(&a), "b": page(&b), "c": page(&c),
                "values": {
                    "public": a.public, "family": a.family, "private": a.private,
                    "b_public": b.public, "b_family": b.family, "b_private": b.private,
                },
                "u": u.cookies, "n": n.cookies,
            })
            .to_string(),
        )
        .unwrap();
        let done = std::env::var("B485B_DONE").expect("B485B_DONE");
        for _ in 0..900 {
            if std::path::Path::new(&done).exists() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        }
        assert_eq!(fx.leftovers().await, 0);
    });
}
