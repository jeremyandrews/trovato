#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Unique fields (BG11 part 4a): a field marked `unique` never holds the same
//! value twice within one type on one site, decided by the database for every
//! writer.
//!
//! The claims live in `item_unique`, one row per (site, type, field, value
//! key), written in each item write's own transaction. These tests write
//! through every path that writes items (`ItemService` creates, updates and
//! stage saves, stage publish and discard, `trovato import`, config import of
//! items, `trovato generate`, a plugin's `save-item`) and read the claims back
//! with SQL, so they compile on a tree that has no claims at all.
//!
//! Every type here is named `bg11u_…`; each test removes its items, types,
//! stages and sites when it ends, and the claims go with the items.

mod common;

use std::sync::Arc;

use common::{TestApp, defer_cleanup, run_test, shared_app};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use trovato_kernel::content::InvalidFieldValues;
use trovato_kernel::models::{CreateItem, Item, UpdateItem};
use trovato_kernel::tap::{RequestServices, RequestState, UserContext};
use trovato_kernel::tenant_scope::{self, Scope};
use uuid::Uuid;

// =============================================================================
// Fixture
// =============================================================================

fn suffix() -> String {
    Uuid::now_v7().simple().to_string()[16..].to_string()
}

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

/// The fields every test type has: an `Email`, a case sensitive `Text`, a
/// case insensitive `Text` and a multi value `Text`, all unique, and a plain
/// `Text` that is not.
fn unique_fields() -> Value {
    json!([
        { "field_name": "field_email", "field_type": "Email", "label": "Email",
          "settings": { "constraints": { "unique": true } } },
        { "field_name": "field_code", "field_type": { "Text": { "max_length": null } },
          "label": "Code", "settings": { "constraints": { "unique": true } } },
        { "field_name": "field_ci", "field_type": { "Text": { "max_length": null } },
          "label": "Handle",
          "settings": { "constraints": { "unique": { "case_insensitive": true } } } },
        { "field_name": "field_many", "field_type": { "Text": { "max_length": null } },
          "label": "Many", "cardinality": -1,
          "settings": { "constraints": { "unique": true } } },
        { "field_name": "field_plain", "field_type": { "Text": { "max_length": null } },
          "label": "Plain" }
    ])
}

/// Remove every item of `item_type` (on every site), with what points at
/// them, when the test ends: registered after the type's own cleanup, so it
/// runs first.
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

/// A content type `bg11u_<label>_<suffix>` with `fields`, removed with its
/// items when the test ends.
async fn content_type(app: &TestApp, label: &str, fields: Value) -> String {
    let name = format!("bg11u_{label}_{}", &suffix()[8..]);
    app.cleanup_content_type_on_exit(&name);
    forget_items_of(app, &name);
    app.state
        .content_types()
        .replace(&name, &name, None, json!({ "fields": fields }))
        .await
        .expect("register the type");
    name
}

fn new_item(item_type: &str, fields: Value) -> CreateItem {
    CreateItem {
        item_type: item_type.to_string(),
        title: format!("bg11u {}", suffix()),
        author_id: Uuid::nil(),
        status: Some(1),
        promote: Some(0),
        sticky: Some(0),
        fields: Some(fields),
        stage_id: None,
        language: None,
        log: None,
    }
}

fn set_fields(fields: Value) -> UpdateItem {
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

/// Create an item of `item_type` through `ItemService`.
async fn create(app: &TestApp, item_type: &str, fields: Value) -> anyhow::Result<Item> {
    app.state
        .items()
        .create(new_item(item_type, fields), &admin())
        .await
}

/// The refusals a write came back with: `(field, code)` of each, or a panic
/// naming the error when it is not a field refusal.
fn refusals(error: &anyhow::Error) -> Vec<(String, &'static str)> {
    let invalid = error
        .downcast_ref::<InvalidFieldValues>()
        .unwrap_or_else(|| panic!("not a field refusal: {error:#}"));
    invalid
        .0
        .iter()
        .map(|e| (e.field.clone(), e.code))
        .collect()
}

fn unique_on(field: &str) -> Vec<(String, &'static str)> {
    vec![(field.to_string(), "unique")]
}

/// The claims of `item_type`: `(field, value_key, item_id, stage_id)`, in
/// key order.
async fn claims(app: &TestApp, item_type: &str) -> Vec<(String, String, Uuid, Option<Uuid>)> {
    sqlx::query_as(
        "SELECT field, value_key, item_id, stage_id FROM item_unique WHERE item_type = $1 \
         ORDER BY field, value_key",
    )
    .bind(item_type)
    .fetch_all(&app.db)
    .await
    .expect("read the claims")
}

/// The keys of `item_type`'s claims on `field`, in order.
async fn keys(app: &TestApp, item_type: &str, field: &str) -> Vec<String> {
    claims(app, item_type)
        .await
        .into_iter()
        .filter(|c| c.0 == field)
        .map(|c| c.1)
        .collect()
}

async fn items_of(app: &TestApp, item_type: &str) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM item WHERE type = $1")
        .bind(item_type)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

/// A site of its own, removed when the test ends (after the items on it,
/// whose cleanup is registered later and so runs first).
async fn site(app: &TestApp, label: &str) -> Uuid {
    let machine = format!("bg11u-{label}-{}", &suffix()[8..]);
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

/// `future` run as a request on `tenant`'s own host.
async fn on_site<F: std::future::Future>(tenant: Uuid, future: F) -> F::Output {
    tenant_scope::scope(
        Scope {
            tenant,
            network_host: false,
        },
        Box::pin(future),
    )
    .await
}

/// A stage, removed with what is on it when the test ends.
async fn stage(app: &TestApp, prefix: &str) -> Uuid {
    let id = common::create_test_stage(app, prefix).await;
    let pool = app.db.clone();
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM stage_item_revision WHERE stage_id = $1",
            "DELETE FROM stage_deletion WHERE stage_id = $1",
            "DELETE FROM url_alias WHERE stage_id = $1",
            "DELETE FROM item WHERE kind = 7 AND stage_id = $1",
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

fn email(tag: &str, marker: &str) -> String {
    format!("{tag}-{marker}@example.com")
}

// =============================================================================
// The guarantee, and its scope
// =============================================================================

/// Two creates of one `email` value racing on one site: the database decides,
/// so exactly one item is stored and the other write is refused with the
/// `unique` error naming the field.
#[test]
fn two_concurrent_creates_of_one_email_give_one_item_and_one_unique_error() {
    run_test(async {
        let app = shared_app().await;
        let t = content_type(app, "race", unique_fields()).await;
        let value = email("race", &suffix());

        let (a, b) = tokio::join!(
            create(app, &t, json!({ "field_email": value })),
            create(app, &t, json!({ "field_email": value })),
        );
        let (saved, refused) = match (a, b) {
            (Ok(item), Err(e)) | (Err(e), Ok(item)) => (item, e),
            (a, b) => panic!(
                "one save and one refusal expected, got {:?} and {:?}",
                a.map(|i| i.id),
                b.map(|i| i.id)
            ),
        };
        assert_eq!(refusals(&refused), unique_on("field_email"));
        assert_eq!(items_of(app, &t).await, 1, "one item is stored");
        assert_eq!(
            claims(app, &t).await,
            vec![(
                "field_email".to_string(),
                format!("v:{value}"),
                saved.id,
                None
            )],
            "one claim, the saved item's, made on Live"
        );
    });
}

/// The scope is one type on one site: the same value saves on a second site
/// and in a second type.
#[test]
fn the_same_value_saves_on_two_sites_and_on_two_types() {
    run_test(async {
        let app = shared_app().await;
        let first = site(app, "one").await;
        let second = site(app, "two").await;
        let t = content_type(app, "sites", unique_fields()).await;
        let other = content_type(app, "other", unique_fields()).await;
        let value = email("shared", &suffix());
        let fields = json!({ "field_email": value });

        on_site(first, create(app, &t, fields.clone()))
            .await
            .expect("the first site saves");
        on_site(second, create(app, &t, fields.clone()))
            .await
            .expect("the second site saves the same value");
        let again = on_site(first, create(app, &t, fields.clone()))
            .await
            .expect_err("the first site refuses it a second time");
        assert_eq!(refusals(&again), unique_on("field_email"));

        on_site(first, create(app, &other, fields.clone()))
            .await
            .expect("another type on the first site saves it");

        let tenants: Vec<Uuid> = sqlx::query_scalar(
            "SELECT tenant_id FROM item_unique WHERE item_type = $1 ORDER BY tenant_id",
        )
        .bind(&t)
        .fetch_all(&app.db)
        .await
        .unwrap();
        let mut expected = vec![first, second];
        expected.sort();
        assert_eq!(tenants, expected, "one claim per site");
    });
}

/// An update to a value another item holds is refused and leaves the item as
/// it was; deleting the holder frees the value, and its claims go with it.
#[test]
fn an_update_to_a_taken_value_is_refused_and_deleting_the_owner_frees_it() {
    run_test(async {
        let app = shared_app().await;
        let t = content_type(app, "update", unique_fields()).await;
        let marker = suffix();
        let (taken, free) = (email("taken", &marker), email("free", &marker));
        let owner = create(app, &t, json!({ "field_email": taken }))
            .await
            .unwrap();
        let other = create(app, &t, json!({ "field_email": free }))
            .await
            .unwrap();

        let refused = app
            .state
            .items()
            .update(
                other.id,
                set_fields(json!({ "field_email": taken })),
                &admin(),
            )
            .await
            .expect_err("a taken value is refused");
        assert_eq!(refusals(&refused), unique_on("field_email"));
        let stored: Value = sqlx::query_scalar("SELECT fields FROM item WHERE id = $1")
            .bind(other.id)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(stored["field_email"], json!(free), "the item is unchanged");

        // An update that moves to a new value releases the old one.
        let moved = email("moved", &marker);
        app.state
            .items()
            .update(
                other.id,
                set_fields(json!({ "field_email": moved })),
                &admin(),
            )
            .await
            .expect("a free value saves")
            .expect("the item");
        assert_eq!(
            keys(app, &t, "field_email").await,
            vec![format!("v:{moved}"), format!("v:{taken}")],
            "the old value is released, the new one claimed"
        );
        create(app, &t, json!({ "field_email": free }))
            .await
            .expect("the released value saves on another item");

        assert!(app.state.items().delete(owner.id, &admin()).await.unwrap());
        let owned: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM item_unique WHERE item_id = $1")
            .bind(owner.id)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(owned, 0, "the deleted item's claims went with it");
        app.state
            .items()
            .update(
                other.id,
                set_fields(json!({ "field_email": taken })),
                &admin(),
            )
            .await
            .expect("the deleted item's value is free")
            .expect("the item");
    });
}

/// Each value of a multi value field is a claim, and a value repeated within
/// one item is one key.
#[test]
fn each_value_of_a_multi_value_field_is_a_claim() {
    run_test(async {
        let app = shared_app().await;
        let t = content_type(app, "many", unique_fields()).await;
        let marker = suffix();
        let (x, y) = (format!("x-{marker}"), format!("y-{marker}"));
        create(app, &t, json!({ "field_many": [x, y, x] }))
            .await
            .expect("a repeated value within one item saves");
        assert_eq!(
            keys(app, &t, "field_many").await,
            vec![format!("v:{x}"), format!("v:{y}")]
        );
        let refused = create(app, &t, json!({ "field_many": [format!("z-{marker}"), y] }))
            .await
            .expect_err("one value of the list is taken");
        assert_eq!(refusals(&refused), unique_on("field_many"));
    });
}

// =============================================================================
// Keys
// =============================================================================

/// A value longer than 256 bytes is keyed by its digest (`h:`), a shorter one
/// by itself (`v:`): a short value that reads exactly like a long value's
/// key, and that long value, are two values and both save.
#[test]
fn a_short_value_that_reads_like_a_hashed_key_and_its_long_value_both_save() {
    run_test(async {
        let app = shared_app().await;
        let t = content_type(app, "hash", unique_fields()).await;
        let long = format!("{}-{}", "l".repeat(300), suffix());
        let digest = hex::encode(Sha256::digest(long.as_bytes()));
        let lookalike = format!("h:{digest}");

        create(app, &t, json!({ "field_code": long }))
            .await
            .expect("the long value saves");
        create(app, &t, json!({ "field_code": lookalike }))
            .await
            .expect("the short value that reads like its key saves");
        assert_eq!(
            keys(app, &t, "field_code").await,
            vec![format!("h:{digest}"), format!("v:h:{digest}")]
        );
        let refused = create(app, &t, json!({ "field_code": long }))
            .await
            .expect_err("the long value a second time");
        assert_eq!(refusals(&refused), unique_on("field_code"));
    });
}

/// `Email` is compared lower cased; `Text` as written unless its `unique`
/// says `case_insensitive`. Every value is compared trimmed.
#[test]
fn email_is_case_insensitive_and_text_is_case_sensitive_unless_asked() {
    run_test(async {
        let app = shared_app().await;
        let t = content_type(app, "case", unique_fields()).await;
        let marker = suffix();

        let lower = email("mixed", &marker);
        create(app, &t, json!({ "field_email": lower }))
            .await
            .unwrap();
        let refused = create(app, &t, json!({ "field_email": lower.to_uppercase() }))
            .await
            .expect_err("an email differing only in case");
        assert_eq!(refusals(&refused), unique_on("field_email"));

        let code = format!("Code-{marker}");
        create(app, &t, json!({ "field_code": code }))
            .await
            .unwrap();
        create(app, &t, json!({ "field_code": code.to_lowercase() }))
            .await
            .expect("a case sensitive text in another case saves");
        let refused = create(app, &t, json!({ "field_code": format!("  {code} ") }))
            .await
            .expect_err("the same text with spaces around it");
        assert_eq!(refusals(&refused), unique_on("field_code"));

        let handle = format!("Handle-{marker}");
        create(app, &t, json!({ "field_ci": handle }))
            .await
            .unwrap();
        let refused = create(app, &t, json!({ "field_ci": handle.to_uppercase() }))
            .await
            .expect_err("a case insensitive text in another case");
        assert_eq!(refusals(&refused), unique_on("field_ci"));
    });
}

// =============================================================================
// Stages
// =============================================================================

/// A stage's revision claims its values; a Live edit of the same item does
/// not drop that claim; the publish moves the claim to Live and releases the
/// value the published revision dropped.
#[test]
fn a_stage_claim_survives_a_live_edit_and_its_publish_releases_the_old_value() {
    run_test(async {
        let app = shared_app().await;
        let t = content_type(app, "stage", unique_fields()).await;
        let s = stage(app, "bg11us").await;
        let marker = suffix();
        let (live, staged) = (email("live", &marker), email("staged", &marker));
        let item = create(app, &t, json!({ "field_email": live }))
            .await
            .unwrap();

        app.state
            .items()
            .update_in_stage(
                item.id,
                set_fields(json!({ "field_email": staged })),
                s,
                &admin(),
            )
            .await
            .expect("the stage save")
            .expect("the item");
        assert_eq!(
            claims(app, &t).await,
            vec![
                (
                    "field_email".to_string(),
                    format!("v:{live}"),
                    item.id,
                    None
                ),
                (
                    "field_email".to_string(),
                    format!("v:{staged}"),
                    item.id,
                    Some(s)
                ),
            ],
            "Live's value and the stage's are both the item's"
        );
        let refused = create(app, &t, json!({ "field_email": staged }))
            .await
            .expect_err("Live cannot take the stage's value");
        assert_eq!(refusals(&refused), unique_on("field_email"));

        // A Live edit of another field keeps both claims.
        app.state
            .items()
            .update(
                item.id,
                set_fields(json!({ "field_email": live, "field_plain": "edited" })),
                &admin(),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            keys(app, &t, "field_email").await,
            vec![format!("v:{live}"), format!("v:{staged}")],
            "a Live edit leaves the stage's claim"
        );

        let result = app.stage().publish(s).await.expect("publish");
        assert!(result.success, "{result:?}");
        assert_eq!(
            claims(app, &t).await,
            vec![(
                "field_email".to_string(),
                format!("v:{staged}"),
                item.id,
                None
            )],
            "the published value is Live's; the old one is released"
        );
        create(app, &t, json!({ "field_email": live }))
            .await
            .expect("the released value saves on another item");
    });
}

/// A discard of a stage whose revision added a value frees it, and leaves the
/// Live value claimed. A new item in a stage claims its values when it is
/// saved, so Live cannot take them meanwhile.
#[test]
fn a_discard_frees_the_value_the_stage_added() {
    run_test(async {
        let app = shared_app().await;
        let t = content_type(app, "discard", unique_fields()).await;
        let s = stage(app, "bg11ud").await;
        let marker = suffix();
        let (live, added) = (email("live", &marker), email("added", &marker));
        let item = create(app, &t, json!({ "field_email": live }))
            .await
            .unwrap();
        app.state
            .items()
            .update_in_stage(
                item.id,
                set_fields(json!({ "field_email": added })),
                s,
                &admin(),
            )
            .await
            .unwrap()
            .unwrap();
        assert!(
            keys(app, &t, "field_email")
                .await
                .contains(&format!("v:{added}"))
        );

        app.stage()
            .discard(s, &admin(), &format!("revision:{}", item.id))
            .await
            .expect("discard");
        assert_eq!(
            claims(app, &t).await,
            vec![(
                "field_email".to_string(),
                format!("v:{live}"),
                item.id,
                None
            )],
            "the stage's value is released, Live's kept"
        );
        create(app, &t, json!({ "field_email": added }))
            .await
            .expect("the discarded value saves on another item");

        // A new item made in the stage.
        let fresh = email("fresh", &marker);
        let mut input = new_item(&t, json!({ "field_email": fresh }));
        input.stage_id = Some(s);
        let in_stage = app
            .state
            .items()
            .create(input, &admin())
            .await
            .expect("a new item in the stage");
        assert_eq!(in_stage.stage_id, s);
        let refused = create(app, &t, json!({ "field_email": fresh }))
            .await
            .expect_err("Live cannot take a value a stage's new item holds");
        assert_eq!(refusals(&refused), unique_on("field_email"));
        let stage_of: Option<Uuid> = sqlx::query_scalar(
            "SELECT stage_id FROM item_unique WHERE item_id = $1 AND field = 'field_email'",
        )
        .bind(in_stage.id)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(
            stage_of,
            Some(s),
            "the claim names the stage it was made in"
        );
    });
}

/// A discard of a pending revision waits for a save of the item in progress
/// (which holds the item's row lock): the release reads what the item's
/// other holders hold only once that save's claims are committed.
#[test]
fn a_discard_waits_for_a_save_of_the_item_in_progress() {
    run_test(async {
        let app = shared_app().await;
        let t = content_type(app, "discard_lock", unique_fields()).await;
        let s = stage(app, "bg11uw").await;
        let marker = suffix();
        let (live, added) = (email("live", &marker), email("added", &marker));
        let item = create(app, &t, json!({ "field_email": live }))
            .await
            .unwrap();
        app.state
            .items()
            .update_in_stage(
                item.id,
                set_fields(json!({ "field_email": added })),
                s,
                &admin(),
            )
            .await
            .unwrap()
            .unwrap();

        let mut save = app.db.begin().await.unwrap();
        sqlx::query("SELECT 1 FROM item WHERE id = $1 FOR UPDATE")
            .bind(item.id)
            .execute(&mut *save)
            .await
            .unwrap();
        let key = format!("revision:{}", item.id);
        let user = admin();
        let stages = app.stage();
        let mut discard = Box::pin(stages.discard(s, &user, &key));
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(400), &mut discard)
                .await
                .is_err(),
            "the discard waits for the save holding the item's row"
        );
        save.commit().await.unwrap();
        discard
            .await
            .expect("the discard runs once the save is done");
        assert_eq!(
            claims(app, &t).await,
            vec![(
                "field_email".to_string(),
                format!("v:{live}"),
                item.id,
                None
            )]
        );
    });
}

// =============================================================================
// The other writers
// =============================================================================

fn import_line(id: Uuid, item_type: &str, fields: Value) -> Value {
    json!({
        "type": "item", "id": id, "item_type": item_type, "title": format!("bg11u {id}"),
        "author_id": Uuid::nil(), "created": 1_388_534_400_i64, "changed": 1_388_534_400_i64,
        "fields": fields
    })
}

async fn import(app: &TestApp, lines: &[Value]) -> anyhow::Result<()> {
    let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
    trovato_kernel::import::import(&app.state, text.as_bytes(), false)
        .await
        .map(|_| ())
}

/// Two rows of one `trovato import` file with one value: refused, and the
/// import writes neither. One row with a value Live holds is refused too.
#[test]
fn two_rows_of_one_import_file_with_one_value_are_refused() {
    run_test(async {
        let app = shared_app().await;
        let t = content_type(app, "import", unique_fields()).await;
        let value = email("import", &suffix());
        let (a, b) = (Uuid::now_v7(), Uuid::now_v7());

        let error = import(
            app,
            &[
                import_line(a, &t, json!({ "field_email": value })),
                import_line(b, &t, json!({ "field_email": value.to_uppercase() })),
            ],
        )
        .await
        .expect_err("the second row is refused");
        let failed = error
            .downcast_ref::<trovato_kernel::import::ImportFailed>()
            .unwrap_or_else(|| panic!("an import failure: {error:#}"));
        assert_eq!(failed.line, 2, "{failed}");
        assert_eq!(items_of(app, &t).await, 0, "the import wrote neither");
        assert!(claims(app, &t).await.is_empty());

        import(app, &[import_line(a, &t, json!({ "field_email": value }))])
            .await
            .expect("one row saves");
        assert_eq!(
            claims(app, &t).await,
            vec![("field_email".to_string(), format!("v:{value}"), a, None)]
        );
        import(app, &[import_line(b, &t, json!({ "field_email": value }))])
            .await
            .expect_err("a value a stored item holds is refused");
    });
}

/// A type change by `trovato import` claims, in the new type, what the item's
/// row and its open stage revisions hold, and the old type's claims go.
#[test]
fn a_type_change_claims_what_the_items_stage_revisions_hold() {
    run_test(async {
        let app = shared_app().await;
        let from = content_type(app, "retype_from", unique_fields()).await;
        let to = content_type(app, "retype_to", unique_fields()).await;
        let s = stage(app, "bg11ur").await;
        let marker = suffix();
        let (live, pending) = (email("live", &marker), email("pending", &marker));
        let id = Uuid::now_v7();
        import(
            app,
            &[import_line(id, &from, json!({ "field_email": live }))],
        )
        .await
        .expect("the item imports");
        app.state
            .items()
            .update_in_stage(
                id,
                set_fields(json!({ "field_email": pending })),
                s,
                &admin(),
            )
            .await
            .unwrap()
            .unwrap();

        import(app, &[import_line(id, &to, json!({ "field_email": live }))])
            .await
            .expect("the type changes");
        assert!(
            claims(app, &from).await.is_empty(),
            "the old type's claims go"
        );
        assert_eq!(
            claims(app, &to).await,
            vec![
                ("field_email".to_string(), format!("v:{live}"), id, None),
                (
                    "field_email".to_string(),
                    format!("v:{pending}"),
                    id,
                    Some(s)
                ),
            ],
            "the row's value and the stage revision's, each where it is held"
        );
        let refused = create(app, &to, json!({ "field_email": pending }))
            .await
            .expect_err("the stage revision's value is held in the new type");
        assert_eq!(refusals(&refused), unique_on("field_email"));
    });
}

/// Two config imports of one item id no row has yet, at once: the item
/// holds the claims of what is stored, not also those of the import it
/// replaced.
#[test]
fn concurrent_config_imports_of_one_new_item_leave_the_claims_of_what_is_stored() {
    run_test(async {
        let app = shared_app().await;
        let t = content_type(app, "config_race", unique_fields()).await;
        let marker = suffix();
        for round in 0..5 {
            let id = Uuid::now_v7();
            let item = |value: String| {
                let item: trovato_kernel::config_storage::ConfigItem =
                    serde_json::from_value(json!({
                        "id": id, "type": t, "title": format!("bg11u {id}"),
                        "fields": { "field_email": value },
                    }))
                    .expect("a config item");
                trovato_kernel::config_storage::ConfigEntity::Item(item)
            };
            let (a, b) = (
                item(email(&format!("a{round}"), &marker)),
                item(email(&format!("b{round}"), &marker)),
            );
            let (saved_a, saved_b) =
                tokio::join!(app.config_storage().save(&a), app.config_storage().save(&b));
            saved_a.expect("the first import saves");
            saved_b.expect("the second import saves");
            let stored: Value = sqlx::query_scalar("SELECT fields FROM item WHERE id = $1")
                .bind(id)
                .fetch_one(&app.db)
                .await
                .unwrap();
            let held: Vec<String> = claims(app, &t)
                .await
                .into_iter()
                .filter(|c| c.2 == id)
                .map(|c| c.1)
                .collect();
            assert_eq!(
                held,
                vec![format!("v:{}", stored["field_email"].as_str().unwrap())],
                "round {round}: the claims are the stored value's"
            );
        }
    });
}

/// Config import of items: two items of one set with one value, the second
/// refused.
#[test]
fn config_import_of_two_items_with_one_value_is_refused() {
    run_test(async {
        let app = shared_app().await;
        let t = content_type(app, "config", unique_fields()).await;
        let value = email("config", &suffix());
        let item = |id: Uuid| {
            let item: trovato_kernel::config_storage::ConfigItem = serde_json::from_value(json!({
                "id": id, "type": t, "title": format!("bg11u {id}"),
                "fields": { "field_email": value },
            }))
            .expect("a config item");
            trovato_kernel::config_storage::ConfigEntity::Item(item)
        };
        let (a, b) = (Uuid::now_v7(), Uuid::now_v7());
        app.config_storage()
            .save(&item(a))
            .await
            .expect("the first item imports");
        app.config_storage()
            .save(&item(b))
            .await
            .expect_err("the second item with the same value is refused");
        assert_eq!(items_of(app, &t).await, 1);
        assert_eq!(
            claims(app, &t).await,
            vec![("field_email".to_string(), format!("v:{value}"), a, None)]
        );
        // Importing the first again changes nothing and is not refused.
        app.config_storage()
            .save(&item(a))
            .await
            .expect("an item's own value is its own");
    });
}

/// `trovato generate` claims what it writes: a generated site whose `blog`
/// type has a unique field holds one claim per post.
#[test]
fn trovato_generate_claims_what_it_writes() {
    run_test(async {
        let db = common::migrated_db::migrated_scratch_db("bg11u_gen").await;
        // The `blog` type the generator writes, with its body marked unique.
        sqlx::query(
            "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
             VALUES ('blog', 'Blog', '', true, 'Title', 'core', $1)",
        )
        .bind(json!({ "fields": [
            { "field_name": "field_body", "field_type": { "Text": { "max_length": null } },
              "label": "Body", "settings": { "constraints": { "unique": true } } }
        ] }))
        .execute(db.pool())
        .await
        .expect("the blog type");
        let options = trovato_kernel::generate::GenerateOptions {
            items: 3,
            comments: 0,
            tags: 2,
            users: 1,
            media: 0,
            tiles: 0,
            menu_links: 0,
            seed: 11,
            batch: 10,
            parallel: 1,
        };
        trovato_kernel::generate::generate(db.pool(), &options, "bg11u-password-0", |_| {})
            .await
            .expect("generate");
        let claimed: Vec<Uuid> = sqlx::query_scalar(
            "SELECT u.item_id FROM item_unique u JOIN item i ON i.id = u.item_id \
             WHERE u.item_type = 'blog' AND u.field = 'field_body' ORDER BY u.item_id",
        )
        .fetch_all(db.pool())
        .await
        .expect("read the claims");
        let mut items: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM item WHERE type = 'blog'")
            .fetch_all(db.pool())
            .await
            .unwrap();
        items.sort();
        assert_eq!(claimed, items, "one claim per generated post");
    });
}

/// An item service whose dispatcher has `test_item_writer` loaded, so a
/// plugin's `save-item` reaches it. Loaded into this service only: the
/// plugin is never enabled in the database.
fn plugin_writer(
    app: &TestApp,
) -> (
    Arc<trovato_kernel::tap::TapDispatcher>,
    RequestServices,
    Arc<trovato_kernel::content::ItemService>,
) {
    use trovato_kernel::plugin::{PluginConfig, PluginRuntime};
    use trovato_kernel::tap::{TapDispatcher, TapRegistry};

    let name = "test_item_writer";
    let mut runtime = PluginRuntime::new(&PluginConfig::default()).expect("create runtime");
    runtime
        .load_plugin(&common::project_root().join("plugins").join(name))
        .unwrap_or_else(|e| panic!("load the {name} fixture (build the plugins first): {e:#}"));
    let runtime = Arc::new(runtime);
    let registry = Arc::new(TapRegistry::from_plugins(&runtime));
    let dispatcher = Arc::new(TapDispatcher::new(Arc::clone(&runtime), registry));
    let services =
        RequestServices::for_background(app.db.clone(), None, None, reqwest::Client::new())
            .with_plugin_runtime(Arc::clone(&runtime));
    let items = Arc::new(trovato_kernel::content::ItemService::new(
        app.db.clone(),
        Arc::clone(&dispatcher),
        services.clone(),
        std::time::Duration::from_secs(60),
        Default::default(),
    ));
    services.set_item_service(&items);
    (dispatcher, services, items)
}

/// A plugin's `save-item` claims, and is refused a taken value with the
/// field values error code.
#[test]
fn a_plugin_save_item_claims_and_is_refused_a_taken_value() {
    run_test(async {
        let app = shared_app().await;
        let t = content_type(app, "plugin", unique_fields()).await;
        let (dispatcher, services, _items) = plugin_writer(app);
        let value = email("plugin", &suffix());
        let save = |payload: Value| {
            let dispatcher = Arc::clone(&dispatcher);
            let state = RequestState::new(admin(), services.clone());
            async move {
                let result = dispatcher
                    .dispatch_to_plugin(
                        "tap_queue_worker",
                        &payload.to_string(),
                        "test_item_writer",
                        state,
                    )
                    .await
                    .expect("the fixture ran");
                serde_json::from_str::<Value>(&result.output).unwrap()
            }
        };

        let out = save(json!({
            "type": t, "title": "bg11u plugin", "fields": { "field_email": value }, "keep": true
        }))
        .await;
        let id: Uuid = out["id"]
            .as_str()
            .unwrap_or_else(|| panic!("the plugin created an item: {out}"))
            .parse()
            .unwrap();
        assert_eq!(
            claims(app, &t).await,
            vec![("field_email".to_string(), format!("v:{value}"), id, None)],
            "the plugin's item claims its value"
        );

        let out = save(json!({
            "type": t, "title": "bg11u plugin again", "fields": { "field_email": value },
            "keep": true
        }))
        .await;
        assert_eq!(
            out["create"],
            json!(trovato_sdk::host_errors::ERR_ITEM_INVALID_FIELDS),
            "a taken value is refused: {out}"
        );
        assert_eq!(items_of(app, &t).await, 1);
    });
}

// =============================================================================
// The setting
// =============================================================================

/// The definition of `item_type`'s `field` with `unique` set to `unique`
/// (`None` removes it), written as config import writes a type.
async fn import_type_with_unique(
    app: &TestApp,
    item_type: &str,
    field: &str,
    unique: Option<Value>,
) -> anyhow::Result<()> {
    let mut row = trovato_kernel::models::ItemType::find_by_type(&app.db, item_type)
        .await
        .unwrap()
        .expect("the type");
    let fields = row.settings["fields"].as_array_mut().expect("fields");
    for f in fields.iter_mut().filter(|f| f["field_name"] == field) {
        f["settings"] = match &unique {
            Some(u) => json!({ "constraints": { "unique": u } }),
            None => json!({}),
        };
    }
    app.config_storage()
        .save(&trovato_kernel::config_storage::ConfigEntity::ItemType(row))
        .await
}

/// The fields of `item_type` being checked, with the state of each check.
async fn checks(app: &TestApp, item_type: &str) -> Vec<(String, String)> {
    sqlx::query_as("SELECT field, state FROM item_unique_check WHERE item_type = $1 ORDER BY 1")
        .bind(item_type)
        .fetch_all(&app.db)
        .await
        .unwrap()
}

/// `unique` turned on for a field that already holds values starts a check, whatever
/// writes the definition, and the field is not unique before it ends (BG11p4b; what the
/// check does is in `unique_backfill_test`). A writer that knows of no check is refused.
/// On a type with no items it saves at once; turning it off deletes the field's claims.
/// Only the six kinds of field take it.
#[test]
fn unique_on_a_field_with_values_starts_a_check_and_turning_it_off_deletes_the_claims() {
    run_test(async {
        let app = shared_app().await;
        let plain = json!([
            { "field_name": "field_email", "field_type": "Email", "label": "Email" },
            { "field_name": "field_body", "field_type": "TextLong", "label": "Body" }
        ]);

        // A type with values: a check starts through config import and through the
        // registry's own setting write, and the field is not unique yet.
        let held = content_type(app, "held", plain.clone()).await;
        create(
            app,
            &held,
            json!({ "field_email": email("held", &suffix()) }),
        )
        .await
        .unwrap();
        // As the previous release writes it.
        let error = sqlx::query(
            "UPDATE item_type SET settings = jsonb_set(settings, '{fields,0,settings}', \
             '{\"constraints\": {\"unique\": true}}') WHERE type = $1",
        )
        .bind(&held)
        .execute(&app.db)
        .await
        .expect_err("a writer that knows of no check is refused");
        assert!(
            error.to_string().contains("already holds values"),
            "{error}"
        );
        assert!(checks(app, &held).await.is_empty());

        import_type_with_unique(app, &held, "field_email", Some(json!(true)))
            .await
            .expect("config import starts a check");
        let started = [("field_email".to_string(), "checking".to_string())];
        assert_eq!(checks(app, &held).await, started);
        app.state
            .content_types()
            .set_field_setting(
                &held,
                "field_email",
                "constraints",
                json!({ "unique": true }),
            )
            .await
            .expect("a settings write leaves the check going");
        assert_eq!(checks(app, &held).await, started);
        let stored = trovato_kernel::models::ItemType::find_by_type(&app.db, &held)
            .await
            .unwrap()
            .unwrap();
        assert!(
            !stored.settings["fields"].to_string().contains("unique"),
            "not unique before it is checked: {}",
            stored.settings
        );

        // Changing the rule of a unique field with values changes their keys: it is
        // checked the same way, and the keys of the old rule go.
        let rule = content_type(app, "rule", unique_fields()).await;
        create(app, &rule, json!({ "field_code": "ABC" }))
            .await
            .unwrap();
        import_type_with_unique(
            app,
            &rule,
            "field_code",
            Some(json!({ "case_insensitive": true })),
        )
        .await
        .expect("a rule change on a field with values starts a check");
        assert_eq!(
            checks(app, &rule).await,
            [("field_code".to_string(), "checking".to_string())]
        );
        for _ in 0..100 {
            if checks(app, &rule).await.is_empty() {
                break;
            }
            app.state.cron().drain_unique_checks().await.unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert_eq!(keys(app, &rule, "field_code").await, vec!["v:abc"]);

        // A type with no items: it saves, and from then on writes claim.
        let empty = content_type(app, "empty", plain.clone()).await;
        import_type_with_unique(app, &empty, "field_email", Some(json!(true)))
            .await
            .expect("unique saves on a type with no items");
        let value = email("empty", &suffix());
        app.state.content_types().invalidate(&empty);
        create(app, &empty, json!({ "field_email": value }))
            .await
            .unwrap();
        assert_eq!(
            keys(app, &empty, "field_email").await,
            vec![format!("v:{value}")]
        );
        // Exported as stored, so an export imports back unchanged.
        let exported = trovato_kernel::models::ItemType::find_by_type(&app.db, &empty)
            .await
            .unwrap()
            .unwrap();
        let email_field = exported.settings["fields"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["field_name"] == "field_email")
            .unwrap()
            .clone();
        assert_eq!(
            email_field["settings"]["constraints"]["unique"],
            json!(true)
        );
        // Saved again as it is, with a value claimed, it is no change: a
        // config import of the same set, or a plugin declaring it on boot.
        app.config_storage()
            .save(&trovato_kernel::config_storage::ConfigEntity::ItemType(
                exported.clone(),
            ))
            .await
            .expect("an unchanged type saves again");
        assert_eq!(
            keys(app, &empty, "field_email").await,
            vec![format!("v:{value}")]
        );

        // Off: the claims go, and the value saves twice.
        import_type_with_unique(app, &empty, "field_email", None)
            .await
            .expect("turning unique off saves");
        assert!(
            claims(app, &empty).await.is_empty(),
            "the claims are deleted"
        );
        app.state.content_types().invalidate(&empty);
        create(app, &empty, json!({ "field_email": value }))
            .await
            .expect("no longer unique");

        // Only the six kinds take it, and `case_insensitive` only on Text.
        import_type_with_unique(app, &empty, "field_body", Some(json!(true)))
            .await
            .expect_err("a TextLong field cannot be unique");
        import_type_with_unique(
            app,
            &empty,
            "field_email",
            Some(json!({ "case_insensitive": true })),
        )
        .await
        .expect_err("case_insensitive is for Text; an Email is always compared lower cased");
    });
}

/// A create that read the type's definitions before `unique` was turned on,
/// and writes while the change is still open, waits for it and claims: the
/// write judges against the definitions as they are once it holds the type's
/// unique lock, not as it read them before its transaction.
#[test]
fn a_create_racing_unique_being_turned_on_claims_its_value() {
    run_test(async {
        let app = shared_app().await;
        let plain = json!([
            { "field_name": "field_email", "field_type": "Email", "label": "Email" }
        ]);
        let t = content_type(app, "turn_on", plain).await;
        let mut settings: Value =
            sqlx::query_scalar("SELECT settings FROM item_type WHERE type = $1")
                .bind(&t)
                .fetch_one(&app.db)
                .await
                .unwrap();
        settings["fields"][0]["settings"] = json!({ "constraints": { "unique": true } });
        let value = email("turn-on", &suffix());

        let mut change = app.db.begin().await.unwrap();
        sqlx::query("UPDATE item_type SET settings = $2 WHERE type = $1")
            .bind(&t)
            .bind(&settings)
            .execute(&mut *change)
            .await
            .expect("unique turns on: the field holds no value yet");
        let mut write = Box::pin(create(app, &t, json!({ "field_email": value })));
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(400), &mut write)
                .await
                .is_err(),
            "the create waits for the open definition change"
        );
        change.commit().await.unwrap();
        let item = write.await.expect("the create saves");
        assert_eq!(
            claims(app, &t).await,
            vec![(
                "field_email".to_string(),
                format!("v:{value}"),
                item.id,
                None
            )],
            "its value is claimed"
        );
        let refused = create(app, &t, json!({ "field_email": value }))
            .await
            .expect_err("the value is held");
        assert_eq!(refusals(&refused), unique_on("field_email"));
    });
}
