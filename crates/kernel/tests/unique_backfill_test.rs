#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Making a field unique when it already has values (BG11 part 4b).
//!
//! Turning `unique` on for a field in use starts a check: a walk over the items that
//! claims every value, in batches, while writes claim beside it. The setting is stored
//! only when every value was claimed once. These tests turn it on through config import,
//! the admin and a plugin's declaration, and read what the database holds.
//!
//! Every type is named `bg11b_…`; each test removes what it made.

mod common;

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::{TestApp, defer_cleanup, run_test, shared_app, test_ip_for};
use serde_json::{Value, json};
use trovato_kernel::config_storage::ConfigEntity;
use trovato_kernel::content::InvalidFieldValues;
use trovato_kernel::models::{CreateItem, Item, ItemType, UpdateItem};
use trovato_kernel::tap::UserContext;
use trovato_kernel::tenant_scope::{self, Scope};
use uuid::Uuid;

const DECLARED: &str = "bg11p4b_declared";

// =============================================================================
// Fixture
// =============================================================================

fn suffix() -> String {
    Uuid::now_v7().simple().to_string()[20..].to_string()
}

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

/// A `Text` field in use, and one beside it.
fn plain_fields() -> Value {
    json!([
        { "field_name": "field_code", "field_type": { "Text": { "max_length": null } },
          "label": "Code" },
        { "field_name": "field_note", "field_type": { "Text": { "max_length": null } },
          "label": "Note" }
    ])
}

/// A content type removed with its items when the test ends.
async fn content_type(app: &TestApp, label: &str) -> String {
    let name = format!("bg11b_{label}_{}", suffix());
    app.cleanup_content_type_on_exit(&name);
    forget_items_of(app, &name);
    app.state
        .content_types()
        .replace(&name, &name, None, json!({ "fields": plain_fields() }))
        .await
        .expect("register the type");
    name
}

fn forget_items_of(app: &TestApp, item_type: &str) {
    let pool = app.db.clone();
    let item_type = item_type.to_string();
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM url_alias WHERE source IN \
             (SELECT '/item/' || id::text FROM item WHERE type = $1)",
            "DELETE FROM stage_item_revision WHERE item_id IN (SELECT id FROM item WHERE type = $1)",
            "DELETE FROM item WHERE type = $1",
        ] {
            let _ = sqlx::query(sql).bind(&item_type).execute(&pool).await;
        }
    });
}

fn with_code(item_type: &str, code: &str) -> CreateItem {
    CreateItem {
        item_type: item_type.to_string(),
        title: format!("bg11b {code}"),
        author_id: Uuid::nil(),
        status: Some(1),
        promote: Some(0),
        sticky: Some(0),
        fields: Some(json!({ "field_code": code })),
        stage_id: None,
        language: None,
        log: None,
    }
}

async fn create(app: &TestApp, item_type: &str, code: &str) -> anyhow::Result<Item> {
    app.state
        .items()
        .create(with_code(item_type, code), &admin())
        .await
}

fn fields(fields: Value) -> UpdateItem {
    UpdateItem {
        title: None,
        status: None,
        promote: None,
        sticky: None,
        fields: Some(fields),
        log: None,
        stage_id: None,
        author_id: None,
        created: None,
    }
}

async fn set(app: &TestApp, id: Uuid, values: Value) -> anyhow::Result<()> {
    app.state
        .items()
        .update(id, fields(values), &admin())
        .await
        .map(|item| assert!(item.is_some(), "the item is there"))
}

/// Items 1 to `n` of `item_type`, written beside the kernel as they stood before the
/// field was unique, `code` giving the SQL of each one's value. Their ids come before any
/// the kernel makes, so the items other tests have on the site change no batch. Those of this
/// file stay until it ends: together they are fewer than one transaction looks at (10,000).
async fn seed(app: &TestApp, item_type: &str, n: i32, code: &str) -> Vec<Uuid> {
    let first = format!("0000{}", &Uuid::new_v4().simple().to_string()[..16]);
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "INSERT INTO item (id, type, title, author_id, status, created, changed, fields, language) \
         SELECT ($1 || lpad(to_hex(n), 12, '0'))::uuid, $2, 'bg11b seeded ' || n, $3, 1, n, n, \
                jsonb_build_object('field_code', {code}), 'en' \
         FROM generate_series(1, $4) n"
    )))
    .bind(&first)
    .bind(item_type)
    .bind(Uuid::nil())
    .bind(n)
    .execute(&app.db)
    .await
    .expect("seed the items");
    sqlx::query_scalar("SELECT id FROM item WHERE type = $1 ORDER BY id")
        .bind(item_type)
        .fetch_all(&app.db)
        .await
        .unwrap()
}

/// Write the type again as config import does, its `field_code` saying `unique`
/// (`None` removes it) and its label `label`.
async fn import(
    app: &TestApp,
    item_type: &str,
    label: &str,
    unique: Option<Value>,
) -> anyhow::Result<()> {
    let mut row = ItemType::find_by_type(&app.db, item_type)
        .await?
        .expect("the type");
    row.label = label.to_string();
    let listed = row.settings["fields"].as_array_mut().expect("fields");
    for f in listed
        .iter_mut()
        .filter(|f| f["field_name"] == "field_code")
    {
        f["settings"] = match &unique {
            Some(u) => json!({ "constraints": { "unique": u } }),
            None => json!({}),
        };
    }
    app.config_storage()
        .save(&ConfigEntity::ItemType(row))
        .await?;
    let types = app.state.content_types();
    types.invalidate(item_type);
    types.get_or_load(item_type).await?;
    Ok(())
}

/// Ask for `field_code` of `item_type` to be unique.
async fn ask(app: &TestApp, item_type: &str) {
    import(app, item_type, item_type, Some(json!(true)))
        .await
        .expect("unique is taken on a field with values");
}

/// Whether the stored definition the request's site reads says `field_code` is unique.
async fn is_unique(app: &TestApp, item_type: &str) -> bool {
    let row = ItemType::find_by_type(&app.db, item_type)
        .await
        .unwrap()
        .expect("the type");
    row.settings["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["field_name"] == "field_code")
        .is_some_and(|f| {
            f.pointer("/settings/constraints/unique")
                .is_some_and(|u| *u != json!(false))
        })
}

/// The check of `item_type`: its state and how many items it has walked.
async fn check(app: &TestApp, item_type: &str) -> Option<(String, i64)> {
    sqlx::query_as("SELECT state, checked FROM item_unique_check WHERE item_type = $1")
        .bind(item_type)
        .fetch_optional(&app.db)
        .await
        .expect("read the check")
}

async fn claims(app: &TestApp, item_type: &str) -> Vec<(String, Uuid)> {
    sqlx::query_as(
        "SELECT value_key, item_id FROM item_unique WHERE item_type = $1 ORDER BY value_key",
    )
    .bind(item_type)
    .fetch_all(&app.db)
    .await
    .expect("read the claims")
}

/// Run the checks' jobs once.
async fn work(app: &TestApp) {
    app.state
        .cron()
        .drain_unique_checks()
        .await
        .expect("run the checks");
}

/// Run the checks' jobs until the one of `item_type` has ended: `true` when the field
/// is unique then, `false` when duplicates were found.
async fn settle(app: &TestApp, item_type: &str) -> bool {
    for _ in 0..200 {
        match check(app, item_type).await {
            None => return is_unique(app, item_type).await,
            Some((state, _)) if state == "duplicates" => {
                // The claims the check made go after it.
                if claims(app, item_type).await.is_empty() {
                    return false;
                }
            }
            Some(_) => {}
        }
        work(app).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!(
        "the check of {item_type} never ended: {:?}",
        check(app, item_type).await
    );
}

/// The refusal is the `unique` one on `field_code`.
fn assert_taken(result: anyhow::Result<impl Sized>, what: &str) {
    let Err(error) = result else {
        panic!("{what}: saved");
    };
    let invalid = error
        .downcast_ref::<InvalidFieldValues>()
        .unwrap_or_else(|| panic!("{what}: not a field refusal: {error:#}"));
    let codes: Vec<_> = invalid
        .0
        .iter()
        .map(|e| (e.field.as_str(), e.code))
        .collect();
    assert_eq!(codes, [("field_code", "unique")], "{what}");
}

/// The last item of a walk, held by an open transaction so that no walk can end.
async fn hold(app: &TestApp, id: Uuid) -> sqlx::Transaction<'static, sqlx::Postgres> {
    let mut tx = app.db.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM item WHERE id = $1 FOR UPDATE")
        .bind(id)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx
}

/// Run the jobs until the check of `item_type` has walked `n` items.
async fn walk_to(app: &TestApp, item_type: &str, n: i64) {
    for _ in 0..200 {
        if check(app, item_type)
            .await
            .is_some_and(|(_, done)| done >= n)
        {
            return;
        }
        work(app).await;
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!(
        "the walk never reached {n}: {:?}",
        check(app, item_type).await
    );
}

async fn site(app: &TestApp, label: &str) -> Uuid {
    let machine = format!("bg11b-{label}-{}", suffix());
    let tenant = trovato_kernel::models::tenant::Tenant::create(&app.db, &machine, &machine)
        .await
        .expect("create a site")
        .id;
    let pool = app.db.clone();
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM url_alias WHERE tenant_id = $1",
            "DELETE FROM item WHERE tenant_id = $1",
            "DELETE FROM item_revision WHERE tenant_id = $1",
            "DELETE FROM tenant WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(tenant).execute(&pool).await;
        }
    });
    tenant
}

async fn on_site<F: std::future::Future>(tenant: Uuid, future: F) -> F::Output {
    let scope = Scope {
        tenant,
        network_host: false,
    };
    tenant_scope::scope(scope, Box::pin(future)).await
}

async fn stage(app: &TestApp) -> Uuid {
    let id = common::create_test_stage(app, "bg11b").await;
    let pool = app.db.clone();
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM stage_item_revision WHERE stage_id = $1",
            "DELETE FROM url_alias WHERE stage_id = $1",
            "DELETE FROM item WHERE stage_id = $1",
            "DELETE FROM stage_publish WHERE stage_id = $1",
            "DELETE FROM stage_config WHERE tag_id = $1",
            "DELETE FROM category_tag WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(id).execute(&pool).await;
        }
    });
    id
}

async fn set_in_stage(app: &TestApp, id: Uuid, stage: Uuid, code: &str) -> anyhow::Result<()> {
    app.state
        .items()
        .update_in_stage(id, fields(json!({ "field_code": code })), stage, &admin())
        .await
        .map(|item| assert!(item.is_some()))
}

// =============================================================================
// The walk and its end
// =============================================================================

/// 2,500 different values become unique, in batches of at most 1,000, and a value taken
/// is refused from then on. Two workers run beside each other the whole time: no item is
/// walked twice.
#[test]
fn a_used_field_becomes_unique_in_batches_with_two_workers() {
    run_test(async {
        let app = shared_app().await;
        let t = content_type(app, "walk").await;
        let ids = seed(app, &t, 2_100, "'code ' || n").await;
        ask(app, &t).await;
        assert!(!is_unique(app, &t).await, "not unique before it is checked");

        // Held short of the end, so what was walked can be read.
        let held = hold(app, ids[2_099]).await;
        for _ in 0..200 {
            tokio::join!(work(app), work(app));
            if check(app, &t).await.is_some_and(|(_, n)| n >= 2_000) {
                break;
            }
        }
        assert_eq!(check(app, &t).await, Some(("checking".to_string(), 2_000)));
        assert!(!is_unique(app, &t).await);
        held.rollback().await.unwrap();
        assert!(settle(app, &t).await, "the field is unique");

        let batches: Vec<i64> = sqlx::query_scalar(
            "SELECT COUNT(*) FROM item_unique WHERE item_type = $1 GROUP BY xmin ORDER BY 1",
        )
        .bind(&t)
        .fetch_all(&app.db)
        .await
        .unwrap();
        assert_eq!(batches, [100, 1_000, 1_000], "one transaction a batch");
        assert_taken(create(app, &t, "code 1700").await, "a taken value");
        create(app, &t, "code 2101").await.expect("a new value");
    });
}

/// Values held twice: the field stays as it was, no claim is left, and the check says
/// which items. One fixed, "Check again" makes the field unique.
#[test]
fn duplicates_are_listed_and_a_second_check_succeeds_once_they_are_fixed() {
    run_test(async {
        let app = shared_app().await;
        let t = content_type(app, "twice").await;
        let ids = seed(
            app,
            &t,
            6,
            "CASE WHEN n > 4 THEN 'same' ELSE 'own ' || n END",
        )
        .await;
        ask(app, &t).await;
        assert!(!settle(app, &t).await, "two items hold one value");
        assert!(!is_unique(app, &t).await);
        assert!(claims(app, &t).await.is_empty(), "no claim is left");
        create(app, &t, "own 1")
            .await
            .expect("not unique: a value saves twice");

        let cookies = signed_in(app, "bg11b-again").await;
        let path = format!("/admin/structure/types/{t}/fields/field_code/edit");
        let html = page(app, &cookies, &path).await.1.replace("&#x2F;", "/");
        for id in &ids[4..6] {
            assert!(html.contains(&format!("/item/{id}")), "links {id}: {html}");
        }
        assert!(
            !html.contains(&format!("/item/{}", ids[0])),
            "only duplicates"
        );

        // Both pairs are fixed: the one listed and the one made since.
        set(app, ids[5], json!({ "field_code": "other" }))
            .await
            .unwrap();
        set(app, ids[0], json!({ "field_code": "first" }))
            .await
            .unwrap();
        post(app, &cookies, &path, "unique_check_again").await;
        assert!(settle(app, &t).await, "nothing is held twice any more");
        assert_taken(create(app, &t, "same").await, "the value is taken now");
    });
}

/// "Cancel" forgets the check and its list.
#[test]
fn cancel_removes_the_check_and_its_claims() {
    run_test(async {
        let app = shared_app().await;
        let t = content_type(app, "cancel").await;
        let ids = seed(app, &t, 1_001, "'code ' || n").await;
        ask(app, &t).await;
        let held = hold(app, ids[1_000]).await;
        walk_to(app, &t, 1_000).await;
        assert_eq!(claims(app, &t).await.len(), 1_000);
        let cookies = signed_in(app, "bg11b-cancel").await;
        let path = format!("/admin/structure/types/{t}/fields/field_code/edit");
        post(app, &cookies, &path, "unique_check_cancel").await;
        held.rollback().await.unwrap();
        assert!(!settle(app, &t).await, "the field is not unique");
        assert_eq!(check(app, &t).await, None);
        assert!(claims(app, &t).await.is_empty());
    });
}

// =============================================================================
// Saves beside the walk
// =============================================================================

/// While a check runs a save claims what it changes and is refused a value another item
/// claimed; an item left as it was saves, also when its value is held twice.
#[test]
fn a_save_during_the_check_claims_and_is_refused_a_claimed_value() {
    run_test(async {
        let app = shared_app().await;
        let t = content_type(app, "save").await;
        let ids = seed(
            app,
            &t,
            1_060,
            "CASE WHEN n IN (1, 2, 1050) THEN 'twice' ELSE 'code ' || n END",
        )
        .await;
        ask(app, &t).await;
        let held = hold(app, ids[1_059]).await;
        walk_to(app, &t, 1_000).await;

        let made = create(app, &t, "made").await.expect("a new value saves");
        assert!(
            claims(app, &t)
                .await
                .contains(&("v:made".to_string(), made.id)),
            "and is claimed"
        );
        assert_taken(
            create(app, &t, "code 500").await,
            "a value the walk claimed",
        );
        assert_taken(
            set(app, ids[9], json!({ "field_code": "made" })).await,
            "a value a save claimed",
        );
        // Walked or not yet walked, an item keeping its duplicate saves.
        for n in [1, 1_049] {
            set(
                app,
                ids[n],
                json!({ "field_code": "twice", "field_note": "edited" }),
            )
            .await
            .expect("the value was left as it was");
        }
        held.rollback().await.unwrap();
        assert!(
            !settle(app, &t).await,
            "the value held three times is found"
        );
    });
}

/// Asked for again while the claims of a stopped check are still there: no old claim
/// refuses a save, none hides a duplicate, and a value saved meanwhile is found.
#[test]
fn claims_an_earlier_check_left_count_for_nothing() {
    run_test(async {
        let app = shared_app().await;
        let t = content_type(app, "left").await;
        let ids = seed(app, &t, 1_001, "'code ' || n").await;
        ask(app, &t).await;
        let held = hold(app, ids[1_000]).await;
        walk_to(app, &t, 1_000).await;
        import(app, &t, &t, None).await.expect("turned off");
        // Another test's pass of the jobs may have deleted them already.
        set(app, ids[2], json!({ "field_code": "moved" }))
            .await
            .unwrap();
        ask(app, &t).await;
        create(app, &t, "moved").await.ok();
        create(app, &t, "code 3").await.expect("held by nobody now");
        held.rollback().await.unwrap();
        let twice: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) - COUNT(DISTINCT fields ->> 'field_code') FROM item WHERE type = $1",
        )
        .bind(&t)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(settle(app, &t).await, twice == 0, "{twice} held twice");
    });
}

/// Two saves of one new value during the check: the database lets one through.
#[test]
fn two_saves_of_one_value_during_the_check_give_one_success() {
    run_test(async {
        let app = shared_app().await;
        let t = content_type(app, "two").await;
        let ids = seed(app, &t, 2, "'code ' || n").await;
        ask(app, &t).await;
        let held = hold(app, ids[1]).await;
        let (a, b) = tokio::join!(create(app, &t, "new"), create(app, &t, "new"));
        match (a, b) {
            (Ok(_), Err(e)) | (Err(e), Ok(_)) => {
                assert_taken(Err::<(), _>(e), "the second save");
            }
            (a, b) => panic!("one success expected: {:?} {:?}", a.is_ok(), b.is_ok()),
        }
        held.rollback().await.unwrap();
        assert!(settle(app, &t).await, "the one saved is no duplicate");
    });
}

/// A save in progress when the check starts is never missed. One that read the type
/// before the check began is waited for and walked; one still waiting for its item then
/// reads the check, and claims.
#[test]
fn a_save_held_while_the_check_starts_is_walked_or_claimed() {
    run_test(async {
        let app = shared_app().await;
        let t = content_type(app, "held").await;
        // A field already unique, whose claim a test can hold to stop a save between
        // its read of the definitions and its commit.
        let mut with_gate = plain_fields();
        with_gate[1]["settings"] = json!({ "constraints": { "unique": true } });
        app.state
            .content_types()
            .replace(&t, &t, None, json!({ "fields": with_gate }))
            .await
            .unwrap();
        let ids = seed(app, &t, 2, "'code ' || n").await;

        let mut gate = app.db.begin().await.unwrap();
        sqlx::query(
            "INSERT INTO item_unique (tenant_id, item_type, field, value_key, item_id) \
             SELECT tenant_id, type, 'field_note', 'v:gate', id FROM item WHERE id = $1",
        )
        .bind(ids[0])
        .execute(&mut *gate)
        .await
        .unwrap();
        let mut input = with_code(&t, "raced");
        input.fields = Some(json!({ "field_code": "raced", "field_note": "gate" }));
        let (items, user) = (app.state.items(), admin());
        let mut early = Box::pin(items.create(input, &user));
        let mut start = Box::pin(ask(app, &t));
        // The save has the type's lock and waits for the gate; the start waits for it.
        assert!(
            tokio::time::timeout(Duration::from_millis(300), &mut early)
                .await
                .is_err()
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(300), &mut start)
                .await
                .is_err(),
            "the check starts only when the save is done"
        );
        // A save that has not reached the type's lock: it waits for its item.
        let row = hold(app, ids[1]).await;
        let mut late = Box::pin(set(app, ids[1], json!({ "field_code": "late" })));
        assert!(
            tokio::time::timeout(Duration::from_millis(100), &mut late)
                .await
                .is_err()
        );
        gate.rollback().await.unwrap();
        let (early, ()) = tokio::join!(early, start);
        let early = early.expect("the early save").id;
        row.rollback().await.unwrap();
        late.await.expect("the late save");

        assert!(settle(app, &t).await, "three different values");
        let held: Vec<_> = claims(app, &t)
            .await
            .into_iter()
            .filter(|(key, _)| key != "v:gate")
            .collect();
        assert_eq!(
            held,
            [
                ("v:code 1".to_string(), ids[0]),
                ("v:late".to_string(), ids[1]),
                ("v:raced".to_string(), early),
            ],
            "every save was walked or claimed"
        );
    });
}

/// What an open revision in a stage holds counts, and a publish or a discard during the
/// check leaves the claims as the items hold them.
#[test]
fn stage_revisions_count_and_a_publish_or_discard_leaves_the_claims_right() {
    run_test(async {
        let app = shared_app().await;
        let t = content_type(app, "stage").await;
        let (publishes, discards) = (stage(app).await, stage(app).await);
        let a = create(app, &t, "a").await.unwrap().id;
        let b = create(app, &t, "b").await.unwrap().id;
        let c = create(app, &t, "c").await.unwrap().id;
        set_in_stage(app, a, publishes, "a staged").await.unwrap();
        set_in_stage(app, b, discards, "b staged").await.unwrap();
        ask(app, &t).await;
        let held = hold(app, c).await;
        // Before the walk reaches them, and with a save of each kind beside it.
        let result = app.stage().publish(publishes).await.expect("publish");
        assert!(result.success, "{result:?}");
        set_in_stage(app, b, discards, "b again").await.unwrap();
        app.stage()
            .discard(discards, &admin(), &format!("revision:{b}"))
            .await
            .expect("discard");
        held.rollback().await.unwrap();
        assert!(settle(app, &t).await);
        assert_eq!(
            claims(app, &t).await,
            [
                ("v:a staged".to_string(), a),
                ("v:b".to_string(), b),
                ("v:c".to_string(), c),
            ]
        );

        // A value only an open revision holds is a duplicate of Live's.
        import(app, &t, &t, None).await.unwrap();
        set_in_stage(app, c, publishes, "b").await.unwrap();
        ask(app, &t).await;
        assert!(!settle(app, &t).await, "the revision's value counts");
    });
}

// =============================================================================
// Jobs that die
// =============================================================================

/// A job that died between two batches: the next pass of cron sets the walk going again,
/// where it stopped.
#[test]
fn a_check_whose_job_died_goes_on_where_it_stopped() {
    run_test(async {
        let app = shared_app().await;
        let t = content_type(app, "died").await;
        let ids = seed(app, &t, 1_100, "'code ' || n").await;
        ask(app, &t).await;
        let held = hold(app, ids[1_099]).await;
        walk_to(app, &t, 1_000).await;
        let gone = sqlx::query(
            "DELETE FROM plugin_queue WHERE payload->>'check' = \
             (SELECT id::text FROM item_unique_check WHERE item_type = $1)",
        )
        .bind(&t)
        .execute(&app.db)
        .await
        .unwrap();
        assert!(gone.rows_affected() > 0, "the job is gone");
        held.rollback().await.unwrap();
        for _ in 0..100 {
            if check(app, &t).await.is_none() {
                break;
            }
            work(app).await;
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(settle(app, &t).await);
        let batches: Vec<i64> = sqlx::query_scalar(
            "SELECT COUNT(*) FROM item_unique WHERE item_type = $1 GROUP BY xmin ORDER BY 1",
        )
        .bind(&t)
        .fetch_all(&app.db)
        .await
        .unwrap();
        assert_eq!(
            batches,
            [100, 1_000],
            "the first thousand were not walked again"
        );
    });
}

// =============================================================================
// Sites
// =============================================================================

/// One value on two sites is no duplicate; a site's own type is checked for that site.
#[test]
fn each_site_is_checked_apart_and_a_sites_own_type_for_itself() {
    run_test(async {
        let app = shared_app().await;
        let (first, second) = (site(app, "one").await, site(app, "two").await);
        let t = content_type(app, "sites").await;
        for tenant in [first, second] {
            on_site(tenant, create(app, &t, "shared")).await.unwrap();
        }
        // The second site has its own type and one value twice.
        on_site(second, create(app, &t, "shared")).await.unwrap();
        on_site(second, import(app, &t, "Its own", None))
            .await
            .unwrap();

        // The type every other site reads: the second site's items are none of it.
        let mut shared = plain_fields();
        shared[0]["settings"] = json!({ "constraints": { "unique": true } });
        app.state
            .content_types()
            .replace(&t, &t, None, json!({ "fields": shared }))
            .await
            .expect("unique is taken on a field with values");
        assert!(settle(app, &t).await, "one value on each site");
        assert!(!on_site(second, is_unique(app, &t)).await);

        on_site(second, ask(app, &t)).await;
        let of: Option<Uuid> =
            sqlx::query_scalar("SELECT tenant_id FROM item_unique_check WHERE item_type = $1")
                .bind(&t)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(of, Some(second), "the check is the site's");
        for _ in 0..100 {
            if check(app, &t).await.is_some_and(|(s, _)| s == "duplicates") {
                break;
            }
            work(app).await;
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(check(app, &t).await, Some(("duplicates".to_string(), 2)));
        assert!(is_unique(app, &t).await, "the shared type is as it was");
        assert!(!on_site(second, is_unique(app, &t)).await);
    });
}

// =============================================================================
// Every way in
// =============================================================================

/// Values that differ in case alone are found when the field is to ignore case.
#[test]
fn ignoring_case_finds_red_and_red_in_capitals() {
    run_test(async {
        let app = shared_app().await;
        let t = content_type(app, "case").await;
        seed(app, &t, 3, "(ARRAY['Red', 'red', 'blue'])[n]").await;
        ask(app, &t).await;
        assert!(settle(app, &t).await, "as written they differ");
        // The rule of a field already unique changes the same way.
        let ignoring = json!({ "case_insensitive": true });
        import(app, &t, &t, Some(ignoring))
            .await
            .expect("the rule is taken");
        assert!(!settle(app, &t).await, "ignoring case they are one value");
        let cookies = signed_in(app, "bg11b-case").await;
        let path = format!("/admin/structure/types/{t}/fields/field_code/edit");
        let (_, html) = page(app, &cookies, &path).await;
        assert!(html.contains("Red") && html.contains("red"), "{html}");
        assert!(!html.contains("blue"), "only what is held twice");
    });
}

/// A config import stores all the rest and starts the check, and the same import again
/// starts no second one.
#[test]
fn a_config_import_stores_the_rest_and_starts_one_check() {
    run_test(async {
        let app = shared_app().await;
        let t = content_type(app, "import").await;
        let ids = seed(app, &t, 1, "'only'").await;
        let held = hold(app, ids[0]).await;
        import(app, &t, "Renamed", Some(json!(true)))
            .await
            .expect("imported");
        let row = ItemType::find_by_type(&app.db, &t).await.unwrap().unwrap();
        assert_eq!(row.label, "Renamed", "the rest is stored at once");
        assert!(!is_unique(app, &t).await);
        let id = |app: &'static TestApp, t: String| async move {
            sqlx::query_scalar::<_, Uuid>("SELECT id FROM item_unique_check WHERE item_type = $1")
                .bind(t)
                .fetch_all(&app.db)
                .await
                .unwrap()
        };
        let started = id(app, t.clone()).await;
        assert_eq!(started.len(), 1);
        import(app, &t, "Renamed again", Some(json!(true)))
            .await
            .expect("imported");
        assert_eq!(id(app, t.clone()).await, started, "the same check goes on");

        // The command says what is being checked.
        let dir = tempfile::tempdir().unwrap();
        let mut row = ItemType::find_by_type(&app.db, &t).await.unwrap().unwrap();
        row.settings["fields"][0]["settings"] = json!({ "constraints": { "unique": true } });
        std::fs::write(
            dir.path().join(format!("item_type.{t}.yml")),
            serde_json::to_string(&row).unwrap(),
        )
        .unwrap();
        let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_trovato"))
            .args(["config", "import"])
            .arg(dir.path())
            .output()
            .await
            .expect("run trovato config import");
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(
            said.contains(&format!("{t}.field_code: /admin/")),
            "{said}{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(id(app, t.clone()).await, started, "the same check goes on");
        held.rollback().await.unwrap();
        assert!(settle(app, &t).await);
    });
}

/// A plugin that declares `unique` on a field already in use: the rest of its
/// declaration is stored at boot and the check starts, once however often it boots.
#[test]
fn a_plugins_declaration_on_a_used_field_starts_one_check() {
    use trovato_kernel::content::ContentTypeRegistry;
    use trovato_kernel::plugin::{PluginConfig, PluginRuntime};
    use trovato_kernel::tap::{TapDispatcher, TapRegistry};
    run_test(async {
        let app = shared_app().await;
        app.cleanup_content_type_on_exit(DECLARED);
        forget_items_of(app, DECLARED);
        let mut runtime = PluginRuntime::new(&PluginConfig::default()).expect("create runtime");
        runtime
            .load_plugin(&common::project_root().join("plugins/test_item_writer"))
            .expect("load the fixture: run ./scripts/ci-build-plugins.sh");
        let runtime = Arc::new(runtime);
        let taps = Arc::new(TapRegistry::from_plugins(&runtime));
        let dispatcher = TapDispatcher::new(runtime, taps);
        let boot = || async {
            let registry = ContentTypeRegistry::new(
                app.db.clone(),
                Duration::from_secs(60),
                Default::default(),
            );
            registry.sync_from_plugins(&dispatcher).await.expect("boot");
        };
        boot().await;
        // As the plugin's last version left it: declared, without `unique`.
        sqlx::query(
            "UPDATE item_type SET label = 'As before', settings = regexp_replace(\
             replace(settings::text, 'Declared unique', 'As before'), \
             '\"constraints\": \\{\"unique\": true\\}', '\"constraints\": {}', 'g')::jsonb \
             WHERE type = $1",
        )
        .bind(DECLARED)
        .execute(&app.db)
        .await
        .unwrap();
        assert!(
            !is_unique(app, DECLARED).await,
            "the fixture is as it was before"
        );
        let ids = seed(app, DECLARED, 2, "'code ' || n").await;
        let held = hold(app, ids[1]).await;

        boot().await;
        let row = ItemType::find_by_type(&app.db, DECLARED)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.label, "Declared unique", "the rest is stored");
        assert!(!is_unique(app, DECLARED).await);
        let started: Vec<Uuid> =
            sqlx::query_scalar("SELECT id FROM item_unique_check WHERE item_type = $1")
                .bind(DECLARED)
                .fetch_all(&app.db)
                .await
                .unwrap();
        assert_eq!(started.len(), 1, "the check started");
        boot().await;
        let after: Vec<Uuid> =
            sqlx::query_scalar("SELECT id FROM item_unique_check WHERE item_type = $1")
                .bind(DECLARED)
                .fetch_all(&app.db)
                .await
                .unwrap();
        assert_eq!(after, started, "the next boot starts no other");
        held.rollback().await.unwrap();
        assert!(settle(app, DECLARED).await);
        boot().await;
        assert!(is_unique(app, DECLARED).await, "and stays unique");
        assert_eq!(check(app, DECLARED).await, None);
    });
}

/// Turning `unique` off, and deleting the field, during the check leave neither check
/// nor claims.
#[test]
fn turning_it_off_or_deleting_the_field_during_the_check_removes_it() {
    run_test(async {
        let app = shared_app().await;
        for delete in [false, true] {
            let t = content_type(app, if delete { "gone" } else { "off" }).await;
            let ids = seed(app, &t, 1_001, "'code ' || n").await;
            ask(app, &t).await;
            let held = hold(app, ids[1_000]).await;
            walk_to(app, &t, 1_000).await;
            held.rollback().await.unwrap();
            if delete {
                app.state
                    .content_types()
                    .delete_field(&t, "field_code")
                    .await
                    .expect("the field is deleted");
            } else {
                import(app, &t, &t, None).await.expect("turned off");
            }
            for _ in 0..100 {
                if check(app, &t).await.is_none() {
                    break;
                }
                work(app).await;
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert_eq!(check(app, &t).await, None, "deleted: {delete}");
            assert!(claims(app, &t).await.is_empty(), "deleted: {delete}");
            create(app, &t, "code 7").await.expect("nothing refuses it");
        }
    });
}

// =============================================================================
// The admin
// =============================================================================

async fn signed_in(app: &TestApp, prefix: &str) -> String {
    common::owned_login(app, prefix, true).await.1
}

async fn answer(app: &TestApp, cookies: &str, request: Request<Body>) -> (StatusCode, String) {
    let response = app.request_with_cookies(request, cookies).await;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).to_string())
}

async fn page(app: &TestApp, cookies: &str, path: &str) -> (StatusCode, String) {
    let request = Request::get(path)
        .header("x-forwarded-for", test_ip_for(path))
        .body(Body::empty())
        .unwrap();
    answer(app, cookies, request).await
}

/// Post the form `form_id` of the page at `path` as it stands, with `more`.
async fn post_with(
    app: &TestApp,
    cookies: &str,
    path: &str,
    form_id: &str,
    more: &str,
) -> (StatusCode, String) {
    let (_, html) = page(app, cookies, path).await;
    let action = html
        .split(&format!("<form id=\"{form_id}\" action=\""))
        .nth(1)
        .and_then(|form| form.split('"').next())
        .unwrap_or_else(|| panic!("no form {form_id}: {html}"))
        .replace("&#x2F;", "/");
    let body = format!("{}{more}", common::form_fields(&html, form_id));
    let request = Request::post(action)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .header("x-forwarded-for", test_ip_for(path))
        .body(Body::from(body))
        .unwrap();
    answer(app, cookies, request).await
}

async fn post(app: &TestApp, cookies: &str, path: &str, form_id: &str) {
    let (status, html) = post_with(app, cookies, path, form_id, "").await;
    assert_eq!(status, StatusCode::SEE_OTHER, "{html}");
}

/// The checkbox on a field in use: the label saved with it is stored, and the field's
/// page says how far the check is, then that the field is unique.
#[test]
fn the_field_form_turns_it_on_and_shows_the_progress() {
    run_test(async {
        let app = shared_app().await;
        let t = content_type(app, "form").await;
        let ids = seed(app, &t, 1_010, "'code ' || n").await;
        let cookies = signed_in(app, "bg11b-form").await;
        let path = format!("/admin/structure/types/{t}/fields/field_code/edit");
        let held = hold(app, ids[1_009]).await;
        let (status, html) = post_with(
            app,
            &cookies,
            &path,
            "field_edit_form",
            "&label=Article+number&cardinality=1&unique_offered=1&unique=1",
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{html}");
        let row = ItemType::find_by_type(&app.db, &t).await.unwrap().unwrap();
        assert!(row.settings.to_string().contains("Article number"));
        walk_to(app, &t, 1_000).await;
        let (_, html) = page(app, &cookies, &path).await;
        assert!(html.contains("This field is being checked"), "{html}");
        assert!(html.contains("1,000") || html.contains("1000"), "{html}");
        held.rollback().await.unwrap();
        assert!(settle(app, &t).await);
        let (_, html) = page(app, &cookies, &path).await;
        assert!(!html.contains("This field is being checked"), "{html}");
        assert!(
            html.contains("No two items may have the same value"),
            "{html}"
        );
    });
}

/// A value its viewer may not see through field access is counted, never shown, and the
/// check's tables hold no value at all.
#[test]
fn a_value_the_viewer_may_not_see_is_only_counted() {
    run_test(async {
        let app = shared_app().await;
        let t = content_type(app, "secret").await;
        let ids = seed(app, &t, 2, "'hidden-value'").await;
        ask(app, &t).await;
        app.state
            .content_types()
            .set_field_limits(
                &t,
                &[(
                    "field_code".to_string(),
                    trovato_kernel::content::field_limits::FieldLimits {
                        view: true,
                        ..Default::default()
                    },
                )],
            )
            .await
            .unwrap();
        assert!(!settle(app, &t).await);

        let may = ["administer site"];
        let (_, cookies) = common::user_holding(app, "bg11b-limited", &may).await;
        let path = format!("/admin/structure/types/{t}/fields/field_code/edit");
        let (status, html) = page(app, &cookies, &path).await;
        assert_eq!(status, StatusCode::OK, "{html}");
        assert!(!html.contains("hidden-value"), "{html}");
        assert!(!html.contains(&ids[0].to_string()), "{html}");
        assert!(
            html.contains("1 value is held by more than one item"),
            "{html}"
        );

        let stored: String = sqlx::query_scalar(
            "SELECT (SELECT json_agg(c)::text FROM item_unique_check c WHERE item_type = $1) || \
             (SELECT json_agg(d)::text FROM item_unique_duplicate d \
              WHERE item_id = ANY($2))",
        )
        .bind(&t)
        .bind(&ids)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert!(!stored.contains("hidden-value"), "{stored}");
    });
}
