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
    when_free(async || import(app, item_type, item_type, Some(json!(true))).await)
        .await
        .expect("unique is taken on a field with values");
}

/// What somebody is told who has to try again.
const BUSY: &str = "Nothing was changed: items of this type are being saved";

/// Do `change`, again while it is answered that the type is busy: every test's jobs run
/// every type's checks, and on a loaded machine one may hold a lock for that long.
async fn when_free<T, E: std::fmt::Display>(
    change: impl AsyncFn() -> Result<T, E>,
) -> Result<T, E> {
    for _ in 0..20 {
        match change().await {
            Err(e) if format!("{e:#}").contains(BUSY) => {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            done => return done,
        }
    }
    change().await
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
        // Held short of the end, so what was walked can be read.
        let held = hold(app, ids[2_099]).await;
        ask(app, &t).await;
        assert!(!is_unique(app, &t).await, "not unique before it is checked");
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
        post_when_free(app, &cookies, &path, "unique_check_again", "").await;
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
        let held = hold(app, ids[1_000]).await;
        ask(app, &t).await;
        walk_to(app, &t, 1_000).await;
        assert_eq!(claims(app, &t).await.len(), 1_000);
        let cookies = signed_in(app, "bg11b-cancel").await;
        let path = format!("/admin/structure/types/{t}/fields/field_code/edit");
        post_when_free(app, &cookies, &path, "unique_check_cancel", "").await;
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
        let held = hold(app, ids[1_059]).await;
        ask(app, &t).await;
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
        let held = hold(app, ids[1_000]).await;
        ask(app, &t).await;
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
        let held = hold(app, ids[1]).await;
        ask(app, &t).await;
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
        let gates = pid_of(&mut gate).await;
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
        // Tried again, as its message says, when the save takes long.
        let mut start = Box::pin(async {
            while let Err(e) = import(app, &t, &t, Some(json!(true))).await {
                assert!(format!("{e:#}").contains("try again"), "{e:#}");
            }
        });
        // The save has the type's lock and waits for the gate; the start waits for it.
        let saves = tokio::select! {
            _ = &mut early => panic!("the save waits for the gate"),
            pid = waits_for(app, gates) => pid,
        };
        tokio::select! {
            () = &mut start => panic!("the check starts only when the save is done"),
            _ = waits_for(app, saves) => {}
        }
        // A save that has not reached the type's lock: it waits for its item.
        let mut row = hold(app, ids[1]).await;
        let rows = pid_of(&mut row).await;
        let mut late = Box::pin(set(app, ids[1], json!({ "field_code": "late" })));
        tokio::select! {
            _ = &mut late => panic!("the save waits for its item"),
            _ = waits_for(app, rows) => {}
        }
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
        let held = hold(app, c).await;
        ask(app, &t).await;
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
        let held = hold(app, ids[1_099]).await;
        ask(app, &t).await;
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
        let cookies = signed_in(app, "bg11b-import").await;
        let path = format!("/admin/structure/types/{t}/fields/field_code/edit");
        let (_, html) = page(app, &cookies, &path).await;
        assert!(html.contains("The check has not begun yet."), "{html}");
        held.rollback().await.unwrap();
        assert!(settle(app, &t).await);
    });
}

/// The tests that start with the one declared type, one after the other.
static DECLARED_TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Wait for the declared type; the next test has it once this one's rows are gone.
async fn declared_turn() {
    let turn = DECLARED_TURN.lock().await;
    defer_cleanup(move || async move { drop(turn) });
}

/// The taps of the plugin that declares the type `DECLARED`.
fn declaring() -> trovato_kernel::tap::TapDispatcher {
    use trovato_kernel::plugin::{PluginConfig, PluginRuntime};
    use trovato_kernel::tap::{TapDispatcher, TapRegistry};
    let mut runtime = PluginRuntime::new(&PluginConfig::default()).expect("create runtime");
    runtime
        .load_plugin(&common::project_root().join("plugins/test_item_writer"))
        .expect("load the fixture: run ./scripts/ci-build-plugins.sh");
    let runtime = Arc::new(runtime);
    let taps = Arc::new(TapRegistry::from_plugins(&runtime));
    TapDispatcher::new(runtime, taps)
}

/// Register what the plugin declares, as the start of a server does.
async fn boot(app: &TestApp, dispatcher: &trovato_kernel::tap::TapDispatcher) {
    let registry = trovato_kernel::content::ContentTypeRegistry::new(
        app.db.clone(),
        Duration::from_secs(60),
        Default::default(),
    );
    registry.sync_from_plugins(dispatcher).await.expect("boot");
}

/// The type as the plugin's last version left it: declared, without `unique`.
async fn as_before(app: &TestApp) {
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
}

/// A plugin that declares `unique` on a field already in use: the rest of its
/// declaration is stored at boot and the check starts, once however often it boots.
#[test]
fn a_plugins_declaration_on_a_used_field_starts_one_check() {
    run_test(async {
        let app = shared_app().await;
        declared_turn().await;
        app.cleanup_content_type_on_exit(DECLARED);
        forget_items_of(app, DECLARED);
        let dispatcher = declaring();
        boot(app, &dispatcher).await;
        as_before(app).await;
        assert!(
            !is_unique(app, DECLARED).await,
            "the fixture is as it was before"
        );
        let ids = seed(app, DECLARED, 2, "'code ' || n").await;
        let held = hold(app, ids[1]).await;

        boot(app, &dispatcher).await;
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
        boot(app, &dispatcher).await;
        let after: Vec<Uuid> =
            sqlx::query_scalar("SELECT id FROM item_unique_check WHERE item_type = $1")
                .bind(DECLARED)
                .fetch_all(&app.db)
                .await
                .unwrap();
        assert_eq!(after, started, "the next boot starts no other");
        held.rollback().await.unwrap();
        assert!(settle(app, DECLARED).await);
        boot(app, &dispatcher).await;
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
            let held = hold(app, ids[1_000]).await;
            ask(app, &t).await;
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

/// [`post_when_free`], for the check of the type other sites read.
async fn post_others(app: &TestApp, cookies: &str, path: &str, form_id: &str) -> String {
    let (_, html) = page(app, cookies, path).await;
    let field = "name=\"other_sites\" value=\"1\"";
    assert!(html.contains(field), "{html}");
    post_when_free(app, cookies, path, form_id, "&other_sites=1").await
}

/// [`post`] with `more`, again while the page then says that the type is busy, as
/// [`when_free`] does; the page as it is afterwards.
async fn post_when_free(
    app: &TestApp,
    cookies: &str,
    path: &str,
    form_id: &str,
    more: &str,
) -> String {
    for _ in 0..20 {
        let (status, html) = post_with(app, cookies, path, form_id, more).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{html}");
        let (_, html) = page(app, cookies, path).await;
        if !html.contains(BUSY) {
            return html;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("{form_id}: busy for too long");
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
        assert!(html.contains("each time cron runs"), "{html}");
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

// =============================================================================
// A site that changes the type while the one it read is being checked
// =============================================================================

/// The main site, whose own row every type of this file is once it is imported.
const MAIN: Option<Uuid> = Some(trovato_kernel::models::tenant::DEFAULT_TENANT_ID);

/// A type of the software's, which every site reads until it changes it.
async fn shipped_type(app: &TestApp, label: &str) -> String {
    let t = content_type(app, label).await;
    sqlx::query("UPDATE item_type SET template = FALSE WHERE type = $1")
        .bind(&t)
        .execute(&app.db)
        .await
        .unwrap();
    let types = app.state.content_types();
    types.invalidate(&t);
    types.get_or_load(&t).await.unwrap();
    t
}

/// Ask for `field_code` of the row every site reads to be unique, as a plugin's
/// declaration does.
async fn declare(app: &TestApp, item_type: &str) {
    let mut tx = app.db.begin().await.unwrap();
    for sql in [
        "SELECT set_config('trovato.unique_check', 'keep', true) WHERE $1 <> ''",
        "UPDATE item_type SET settings = item_unique_set(settings, 'field_code', 'true') \
         WHERE type = $1",
    ] {
        sqlx::query(sql)
            .bind(item_type)
            .execute(&mut *tx)
            .await
            .expect("declare the field unique");
    }
    tx.commit().await.unwrap();
}

/// The states of the checks of `item_type` of `site`'s own type, or of the shared row.
async fn states(app: &TestApp, item_type: &str, site: Option<Uuid>) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT state FROM item_unique_check \
         WHERE item_type = $1 AND tenant_id IS NOT DISTINCT FROM $2",
    )
    .bind(item_type)
    .bind(site)
    .fetch_all(&app.db)
    .await
    .unwrap()
}

/// Run the jobs until the checks of `item_type` of `site` are in `wanted`.
async fn until(app: &TestApp, item_type: &str, site: Option<Uuid>, wanted: &[&str]) {
    for _ in 0..200 {
        if states(app, item_type, site).await == wanted {
            return;
        }
        work(app).await;
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!(
        "{site:?} never came to {wanted:?}: {:?}",
        states(app, item_type, site).await
    );
}

/// A check of the shared row that stopped for a moment at a site, which made the type its
/// own meanwhile, leaves that site alone: its claims are its own type's.
#[test]
fn a_check_of_the_shared_type_leaves_a_site_that_made_it_its_own() {
    run_test(async {
        let app = shared_app().await;
        let tenant = site(app, "own").await;
        let t = content_type(app, "own").await;
        let held = on_site(tenant, create(app, &t, "kept")).await.unwrap().id;
        on_site(tenant, ask(app, &t)).await;
        until(app, &t, Some(tenant), &[]).await;
        assert!(on_site(tenant, is_unique(app, &t)).await);
        let claimed = [("v:kept".to_string(), held)];
        assert_eq!(claims(app, &t).await, claimed);

        // As the check of the shared row stands between two of its transactions: it
        // deletes claims, or it walks.
        for (state, clearing) in [("stopping", true), ("checking", true), ("checking", false)] {
            sqlx::query(
                "INSERT INTO item_unique_check \
                     (id, item_type, field, rule, asked, state, clearing, at_site) \
                 VALUES (gen_random_uuid(), $1, 'field_code', '{}', 'true', $2, $3, $4)",
            )
            .bind(&t)
            .bind(state)
            .bind(clearing)
            .bind(tenant)
            .execute(&app.db)
            .await
            .unwrap();
            until(app, &t, None, &[]).await;
            assert_eq!(
                claims(app, &t).await,
                claimed,
                "{state}, clearing {clearing}"
            );
        }
        assert_taken(
            on_site(tenant, create(app, &t, "kept")).await,
            "the site's field is unique",
        );
        on_site(tenant, create(app, &t, "another")).await.unwrap();
    });
}

/// Clearing the box on a site that read the shared type: with the change saved beside it
/// the site has a type of its own, and that one is not checked either.
#[test]
fn clearing_the_box_with_another_change_stops_the_check_of_the_sites_own_type() {
    run_test(async {
        let app = shared_app().await;
        let t = shipped_type(app, "cleared").await;
        let id = create(app, &t, "one").await.unwrap().id;
        let held = hold(app, id).await;
        declare(app, &t).await;
        assert_eq!(states(app, &t, None).await, ["checking"]);

        let cookies = signed_in(app, "bg11b-cleared").await;
        let path = format!("/admin/structure/types/{t}/fields/field_code/edit");
        let (status, html) = post_with(
            app,
            &cookies,
            &path,
            "field_edit_form",
            "&label=Shelf+mark&cardinality=1&unique_offered=1",
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{html}");
        held.rollback().await.unwrap();
        until(app, &t, MAIN, &[]).await;
        let row = ItemType::find_by_type(&app.db, &t).await.unwrap().unwrap();
        assert!(row.settings.to_string().contains("Shelf mark"));
        assert!(!is_unique(app, &t).await, "the box was cleared");
        create(app, &t, "one").await.expect("held twice");
    });
}

/// The check of the type other sites read, when the main site has changed it: whoever runs
/// the network sees it on the main site's page, and checks again or cancels there.
#[test]
fn the_network_runs_the_check_of_a_type_the_main_site_has_changed() {
    run_test(async {
        let app = shared_app().await;
        let tenant = site(app, "others").await;
        let t = shipped_type(app, "others").await;
        for _ in 0..2 {
            on_site(tenant, create(app, &t, "same")).await.unwrap();
        }
        import(app, &t, "The main site's", None).await.unwrap();
        declare(app, &t).await;
        until(app, &t, None, &["duplicates"]).await;

        let cookies = signed_in(app, "bg11b-others").await;
        let path = format!("/admin/structure/types/{t}/fields/field_code/edit");
        let (_, html) = page(app, &cookies, &path).await;
        assert!(
            html.contains("Some items of other sites have the same value"),
            "{html}"
        );
        let html = post_others(app, &cookies, &path, "unique_check_again_others").await;
        assert!(html.contains("The field is being checked again."), "{html}");
        until(app, &t, None, &["duplicates"]).await;
        post_others(app, &cookies, &path, "unique_check_cancel_others").await;
        until(app, &t, None, &[]).await;
        let (_, html) = page(app, &cookies, &path).await;
        assert!(!html.contains("unique-check-others"), "{html}");
    });
}

// =============================================================================
// Claims nobody holds
// =============================================================================

async fn stray(app: &TestApp, item: Uuid, key: &str) {
    sqlx::query(
        "INSERT INTO item_unique (tenant_id, item_type, field, value_key, item_id) \
         SELECT tenant_id, type, 'field_code', $2, id FROM item WHERE id = $1",
    )
    .bind(item)
    .bind(key)
    .execute(&app.db)
    .await
    .unwrap();
}

/// A claim left behind, by a save under way while the field stopped being unique or by a
/// check that was stopped, refuses nobody's value once the field is unique again; and a
/// check that is stopped deletes the claims of the sites it had passed as well.
#[test]
fn a_claim_left_behind_refuses_no_value() {
    run_test(async {
        let app = shared_app().await;
        let t = content_type(app, "stray").await;
        let mut empty = with_code(&t, "");
        empty.fields = Some(json!({}));
        let id = app.state.items().create(empty, &admin()).await.unwrap().id;
        stray(app, id, "v:ghost").await;
        ask(app, &t).await;
        assert!(is_unique(app, &t).await, "no value is held: unique at once");
        let ghost = create(app, &t, "ghost").await.expect("nobody holds it").id;

        import(app, &t, &t, None).await.unwrap();
        let other = create(app, &t, "other").await.unwrap().id;
        let held = hold(app, other).await;
        ask(app, &t).await;
        stray(app, ghost, "v:walked").await;
        sqlx::query("UPDATE item_unique_check SET at_site = $2 WHERE item_type = $1")
            .bind(&t)
            .bind(Uuid::max())
            .execute(&app.db)
            .await
            .unwrap();
        import(app, &t, &t, None).await.unwrap();
        held.rollback().await.unwrap();
        until(app, &t, MAIN, &[]).await;
        assert!(claims(app, &t).await.is_empty(), "every site is cleared");
    });
}

/// A new rule for a field that is unique already leaves the claims of the old one to the
/// check: the write of the type holds the lock every save waits for.
#[test]
fn a_new_rule_leaves_the_old_claims_to_the_check() {
    run_test(async {
        let app = shared_app().await;
        let t = content_type(app, "rule").await;
        create(app, &t, "Red").await.unwrap();
        create(app, &t, "blue").await.unwrap();
        ask(app, &t).await;
        assert!(settle(app, &t).await);

        let mut tx = app.db.begin().await.unwrap();
        for sql in [
            "SELECT set_config('trovato.unique_check', 'keep', true) WHERE $1 <> ''",
            "UPDATE site_item_type SET settings = \
             item_unique_set(settings, 'field_code', '{\"case_insensitive\": true}') \
             WHERE type = $1",
        ] {
            sqlx::query(sql).bind(&t).execute(&mut *tx).await.unwrap();
        }
        let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM item_unique WHERE item_type = $1")
            .bind(&t)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(left, 2, "deleted in the background, not in the write");
        assert!(settle(app, &t).await);
        let keys: Vec<String> = claims(app, &t).await.into_iter().map(|c| c.0).collect();
        assert!(!keys.contains(&"v:Red".to_string()), "{keys:?}");
        assert_taken(create(app, &t, "RED").await, "case is ignored");
    });
}

// =============================================================================
// Changes of the type beside each other
// =============================================================================

/// A change of the type that waited while a check ended, here on another server, keeps
/// the `unique` that stored.
#[test]
fn a_change_of_the_type_keeps_the_unique_a_check_stored_meanwhile() {
    run_test(async {
        let app = shared_app().await;
        let t = content_type(app, "beside").await;
        import(app, &t, &t, None).await.unwrap();
        let cookies = signed_in(app, "bg11b-beside").await;
        let path = format!("/admin/structure/types/{t}/fields/field_code/edit");
        let types = app.state.content_types();
        let mut lost = Vec::new();
        for change in ["update", "setting", "limits", "add", "form", "constraint"] {
            let mut other = app.db.begin().await.unwrap();
            let pid: i32 = sqlx::query_scalar(
                "SELECT pg_backend_pid() FROM site_item_type WHERE type = $1 FOR UPDATE",
            )
            .bind(&t)
            .fetch_one(&mut *other)
            .await
            .unwrap();
            let changing = async {
                match change {
                    "update" => types.update_field(&t, "field_note", "N", false, 1).await,
                    "setting" => {
                        let on = json!(true);
                        types.set_field_setting(&t, "field_note", "x", on).await
                    }
                    "limits" => {
                        let open = trovato_kernel::content::field_limits::FieldLimits::default();
                        types
                            .set_field_limits(&t, &[("field_note".to_string(), open)])
                            .await
                    }
                    "add" => types
                        .add_field(&t, "field_new", "New", "text")
                        .await
                        .map_err(anyhow::Error::from),
                    _ => {
                        let more = match change {
                            "form" => "&label=Code&cardinality=1",
                            _ => "&label=Code&cardinality=1&min_length=1",
                        };
                        let form = "field_edit_form";
                        let (status, html) = post_with(app, &cookies, &path, form, more).await;
                        anyhow::ensure!(status == StatusCode::SEE_OTHER, "{html}");
                        Ok(())
                    }
                }
            };
            let ending = async {
                let mut waits = false;
                for _ in 0..500 {
                    waits = sqlx::query_scalar(
                        "SELECT EXISTS (SELECT 1 FROM pg_stat_activity \
                                        WHERE $1 = ANY (pg_blocking_pids(pid)))",
                    )
                    .bind(pid)
                    .fetch_one(&app.db)
                    .await
                    .unwrap();
                    if waits {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                assert!(waits, "{change}: the change waits for the type");
                sqlx::query(
                    "UPDATE site_item_type SET settings = \
                     item_unique_set(settings, 'field_code', 'true') WHERE type = $1",
                )
                .bind(&t)
                .execute(&mut *other)
                .await
                .unwrap();
                other.commit().await.unwrap();
            };
            let (changed, ()) = tokio::join!(changing, ending);
            changed.unwrap_or_else(|e| panic!("{change}: {e:#}"));
            if !is_unique(app, &t).await {
                lost.push(change);
            }
            import(app, &t, &t, None).await.unwrap();
        }
        assert!(lost.is_empty(), "no longer unique after: {lost:?}");
    });
}

/// A long import holds the lock every save of the type shares. Starting, running again and
/// cancelling a check give up on it soon, so that the saves behind them go on, and say to
/// try again.
#[test]
fn a_check_waits_for_no_long_import() {
    run_test(async {
        let app = shared_app().await;
        let t = &content_type(app, "busy").await;
        let ids = seed(app, t, 2, "'same'").await;
        let cookies = signed_in(app, "bg11b-busy").await;
        let path = format!("/admin/structure/types/{t}/fields/field_code/edit");
        // The locks of saved items; those of new ones hold the type's row as well.
        let import_of_items = |new: bool| async move {
            let mut tx = app.db.begin().await.unwrap();
            for sql in [
                "SELECT pg_advisory_xact_lock_shared(hashtext('item_unique:' || $1))",
                "SELECT 1 FROM item_type WHERE type = $1 FOR KEY SHARE",
                "SELECT 1 FROM site_item_type WHERE type = $1 FOR KEY SHARE",
            ]
            .into_iter()
            .take(if new { 3 } else { 1 })
            {
                sqlx::query(sql).bind(t).execute(&mut *tx).await.unwrap();
            }
            tx
        };
        async fn soon<F: std::future::Future>(what: &str, future: F) -> F::Output {
            tokio::time::timeout(Duration::from_secs(20), future)
                .await
                .unwrap_or_else(|_| panic!("{what} waits for the import"))
        }

        let long = import_of_items(false).await;
        let refused = soon("an import", import(app, t, t, Some(json!(true)))).await;
        let refused = format!("{:#}", refused.expect_err("the type is busy"));
        assert!(refused.contains("try again"), "{refused}");
        long.rollback().await.unwrap();
        let long = import_of_items(true).await;
        let more = "&label=Code&cardinality=1&unique_offered=1&unique=1";
        let form = "field_edit_form";
        let (_, html) = soon("the form", post_with(app, &cookies, &path, form, more)).await;
        assert!(html.contains("try again"), "{html}");
        assert_eq!(check(app, t).await, None, "nothing was changed");
        long.rollback().await.unwrap();

        ask(app, t).await;
        assert!(!settle(app, t).await);
        let long = import_of_items(true).await;
        for form in ["unique_check_again", "unique_check_cancel"] {
            soon(form, post(app, &cookies, &path, form)).await;
            let (_, html) = page(app, &cookies, &path).await;
            assert!(html.contains("try again"), "{form}: {html}");
            assert_eq!(states(app, t, MAIN).await, ["duplicates"], "{form}");
        }
        long.rollback().await.unwrap();
        set(app, ids[0], json!({ "field_code": "other" }))
            .await
            .unwrap();
        post_when_free(app, &cookies, &path, "unique_check_again", "").await;
        assert!(settle(app, t).await);
    });
}

/// A file that does not ask for `unique` says something while a check runs, though the
/// stored type reads the same: an import that skips what is unchanged stops the check.
#[test]
fn an_import_that_skips_what_is_unchanged_stops_a_check() {
    run_test(async {
        let app = shared_app().await;
        let t = content_type(app, "skipped").await;
        import(app, &t, &t, None).await.unwrap();
        let ids = seed(app, &t, 1, "'only'").await;
        let dir = tempfile::tempdir().unwrap();
        let row = ItemType::find_by_type(&app.db, &t).await.unwrap().unwrap();
        std::fs::write(
            dir.path().join(format!("item_type.{t}.yml")),
            serde_json::to_string(&row).unwrap(),
        )
        .unwrap();
        let held = hold(app, ids[0]).await;
        ask(app, &t).await;
        let skip = || async {
            trovato_kernel::config_storage::yaml::import_changed_config(
                app.config_storage().as_ref(),
                &app.db,
                dir.path(),
                false,
            )
            .await
            .expect("import")
            .unchanged
        };
        assert_eq!(skip().await, 0, "the file stops the check");
        held.rollback().await.unwrap();
        until(app, &t, MAIN, &[]).await;
        assert!(!is_unique(app, &t).await, "the file does not ask for it");
        assert_eq!(skip().await, 1, "nothing is different any more");
    });
}

// =============================================================================
// A site's own type that goes, or that says what the shared one says
// =============================================================================

/// Wait until `done`, or until a statement waits for the transaction of `pid`.
async fn blocked_by(app: &TestApp, pid: i32, done: impl Fn() -> bool) -> bool {
    let done = async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::select! {
        _ = waits_for(app, pid) => true,
        () = done => false,
    }
}

/// The process of a statement that waits for the transaction of `pid`, once one does.
async fn waits_for(app: &TestApp, pid: i32) -> i32 {
    loop {
        let waits: Option<i32> = sqlx::query_scalar(
            "SELECT pid FROM pg_stat_activity WHERE $1 = ANY (pg_blocking_pids(pid)) LIMIT 1",
        )
        .bind(pid)
        .fetch_optional(&app.db)
        .await
        .unwrap();
        if let Some(waits) = waits {
            return waits;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn pid_of(conn: &mut sqlx::PgConnection) -> i32 {
    sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(conn)
        .await
        .unwrap()
}

/// What a save takes once it has its item.
const SAVE_LOCK: &str = "SELECT pg_advisory_xact_lock_shared(hashtext('item_unique:' || $1))";

/// A site's own type is put back as shipped, or deleted, while an item of it is being
/// saved: the one waits for the other, and neither is ended as a deadlock. The type has a
/// check, and its items are found by other words afterwards.
#[test]
fn a_type_put_back_waits_for_a_save_and_holds_none_up() {
    run_test(async {
        let app: &'static TestApp = shared_app().await;
        for restores in [true, false] {
            let t = shipped_type(app, "back").await;
            let id = create(app, &t, "same").await.unwrap().id;
            create(app, &t, "same").await.unwrap();
            let types = app.state.content_types();
            types
                .add_field(&t, "field_more", "More", "text")
                .await
                .unwrap();
            ask(app, &t).await;
            until(app, &t, MAIN, &["duplicates"]).await;

            let mut save = hold(app, id).await;
            let saves = pid_of(&mut save).await;
            let name = t.clone();
            let goes = tokio::spawn(async move {
                if restores {
                    let lost = ItemType::restore(&app.db, &name).await;
                    lost.map(|lost| lost.is_some())
                } else {
                    ItemType::delete(&app.db, &name).await
                }
            });
            assert!(blocked_by(app, saves, || goes.is_finished()).await);
            let saved = sqlx::query(SAVE_LOCK).bind(&t).execute(&mut *save).await;
            saved.expect("the save is not held up");
            save.commit().await.unwrap();
            assert!(goes.await.unwrap().expect("the type goes"), "{restores}");
            assert_eq!(states(app, &t, MAIN).await, [""; 0], "{restores}");
        }
    });
}

/// Deleting a site's type while items of it are saved for long says to try again, as
/// putting it back does.
#[test]
fn a_type_deleted_during_a_long_import_says_to_try_again() {
    run_test(async {
        let app = shared_app().await;
        let t = shipped_type(app, "going").await;
        for _ in 0..2 {
            create(app, &t, "same").await.unwrap();
        }
        ask(app, &t).await;
        until(app, &t, MAIN, &["duplicates"]).await;
        let mut long = app.db.begin().await.unwrap();
        sqlx::query(SAVE_LOCK)
            .bind(&t)
            .execute(&mut *long)
            .await
            .unwrap();
        let refused = ItemType::delete(&app.db, &t).await.unwrap_err();
        assert!(format!("{refused:#}").contains("try again"), "{refused:#}");
        assert_eq!(states(app, &t, MAIN).await, ["duplicates"]);
        long.rollback().await.unwrap();
        assert!(ItemType::delete(&app.db, &t).await.unwrap());
    });
}

/// A site that asks for what the shared type is being checked for has a check of its own:
/// what other sites hold twice keeps its field from nothing.
#[test]
fn a_site_that_asks_while_the_shared_type_is_checked_has_its_own_check() {
    run_test(async {
        let app = shared_app().await;
        let (asks, asks_in_form) = (site(app, "asks").await, site(app, "form").await);
        let t = shipped_type(app, "asks").await;
        let id = create(app, &t, "twice").await.unwrap().id;
        create(app, &t, "twice").await.unwrap();
        for tenant in [asks, asks_in_form] {
            on_site(tenant, create(app, &t, "once")).await.unwrap();
        }
        let held = hold(app, id).await;
        declare(app, &t).await;

        on_site(asks, ask(app, &t)).await;
        let settings = [("constraints", json!({ "unique": true }))];
        let edited = || trovato_kernel::content::FieldEdit {
            label: "Code",
            required: false,
            cardinality: 1,
            category: None,
            allowed_values: None,
            settings: &settings,
            unique: Some(true),
        };
        let types = app.state.content_types();
        on_site(
            asks_in_form,
            when_free(async || types.edit_field(&t, "field_code", edited()).await),
        )
        .await
        .unwrap();
        held.rollback().await.unwrap();
        for tenant in [asks, asks_in_form] {
            until(app, &t, Some(tenant), &[]).await;
            assert!(on_site(tenant, is_unique(app, &t)).await, "{tenant}");
            assert_taken(on_site(tenant, create(app, &t, "once")).await, "unique");
        }
        until(app, &t, None, &["duplicates"]).await;
    });
}

/// The start of a server that makes a declared field unique, and a new item of a site
/// with its own copy of the type, wait for each other in one order.
#[test]
fn a_plugins_declaration_waits_for_a_new_item_and_holds_none_up() {
    run_test(async {
        let app: &'static TestApp = shared_app().await;
        declared_turn().await;
        app.cleanup_content_type_on_exit(DECLARED);
        forget_items_of(app, DECLARED);
        let dispatcher = declaring();
        boot(app, &dispatcher).await;
        let tenant = site(app, "boot").await;
        on_site(tenant, import(app, DECLARED, "Its own", None))
            .await
            .unwrap();
        as_before(app).await;

        // What a new item of that site holds, and then takes.
        let mut save = app.db.begin().await.unwrap();
        let saves = pid_of(&mut save).await;
        sqlx::query(
            "SELECT 1 FROM site_item_type WHERE tenant_id = $1 AND type = $2 FOR KEY SHARE",
        )
        .bind(tenant)
        .bind(DECLARED)
        .execute(&mut *save)
        .await
        .unwrap();
        let boots = tokio::spawn(async move { boot(app, &dispatcher).await });
        assert!(blocked_by(app, saves, || boots.is_finished()).await);
        // The start would be tried again after a deadlock, so what counts is that the save
        // gets its lock at once.
        sqlx::query("SET LOCAL lock_timeout = '500ms'")
            .execute(&mut *save)
            .await
            .unwrap();
        let saved = sqlx::query(SAVE_LOCK)
            .bind(DECLARED)
            .execute(&mut *save)
            .await;
        saved.expect("the save is not held up");
        save.commit().await.unwrap();
        boots.await.unwrap();
        assert!(
            is_unique(app, DECLARED).await,
            "declared, and no value held"
        );
    });
}
