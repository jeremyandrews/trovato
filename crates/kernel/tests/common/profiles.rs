//! What the tests of profiles ask of a database. Included with `#[path]` by
//! `profile_items_test`, `profile_items_upgrade_test` and `item_taps_by_kind_test`.

#![allow(dead_code)]

use serde_json::Value;
use sqlx::PgPool;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use uuid::Uuid;

/// The profiles of account `id`: each with its site.
pub async fn profiles(db: &PgPool, id: Uuid) -> Vec<(Uuid, Uuid)> {
    sqlx::query_as("SELECT id, tenant_id FROM item WHERE author_id = $1 AND kind = 4 ORDER BY id")
        .bind(id)
        .fetch_all(db)
        .await
        .unwrap()
}

/// Account `id` has one profile, on its own site and on Live, with one version
/// that holds what the row does. Its id.
pub async fn one_profile(db: &PgPool, id: Uuid, what: &str) -> Uuid {
    let found = profiles(db, id).await;
    assert_eq!(found.len(), 1, "{what}: one profile, not {found:?}");
    let site: Uuid = sqlx::query_scalar("SELECT tenant_id FROM users WHERE id = $1")
        .bind(id)
        .fetch_one(db)
        .await
        .unwrap();
    assert_eq!(found[0].1, site, "{what}: on the account's site");
    let (item_type, stage, versions, same): (String, Uuid, i64, bool) = sqlx::query_as(
        "SELECT i.type, i.stage_id, \
           (SELECT count(*) FROM item_revision WHERE item_id = i.id), \
           COALESCE(r.title = i.title AND r.fields = i.fields AND r.author_id = i.author_id \
                    AND r.tenant_id = i.tenant_id, FALSE) \
         FROM item i LEFT JOIN item_revision r ON r.id = i.current_revision_id WHERE i.id = $1",
    )
    .bind(found[0].0)
    .fetch_one(db)
    .await
    .unwrap();
    assert_eq!((item_type.as_str(), stage), ("profile", LIVE_STAGE_ID));
    assert_eq!((versions, same), (1, true), "{what}: one version, current");
    found[0].0
}

/// `fut` on the host of site `tenant`.
pub async fn on<F: std::future::Future>(tenant: Uuid, fut: F) -> F::Output {
    trovato_kernel::tenant_scope::scope(
        trovato_kernel::tenant_scope::Scope {
            tenant,
            network_host: false,
        },
        Box::pin(fut),
    )
    .await
}

/// The profile type as the site `tenant` reads it: whether it is the site's own
/// copy, and the names of its fields.
pub async fn profile_type(db: &PgPool, tenant: Uuid) -> (bool, Vec<String>) {
    let (own, kind, settings): (bool, String, Value) =
        sqlx::query_as("SELECT own, kind, settings FROM item_type_of($1, 'profile')")
            .bind(tenant)
            .fetch_one(db)
            .await
            .expect("each site has one profile type");
    assert_eq!(kind, "profile");
    let fields = settings["fields"].as_array().unwrap();
    let name = |f: &Value| f["field_name"].as_str().unwrap().to_string();
    (own, fields.iter().map(name).collect())
}

/// The names of the fields the kernel makes the type with.
pub const SHIPPED: [&str; 6] = [
    "notify_email",
    "notify_site",
    "notify_push",
    "digest_frequency",
    "quiet_hours_start",
    "quiet_hours_end",
];

/// Rows of `tit_log`, which `test_item_taps` writes, that name one of `$1`.
const NAMING: &str =
    "EXISTS (SELECT 1 FROM unnest($1::text[]) mark WHERE strpos(payload, mark) > 0)";

/// Take what `test_item_taps` wrote that names one of `marks`: each tap and its
/// payload, in the order they fired.
///
/// There is one type of profiles, so its name finds the rows of every test, in
/// this process and in others. A test asks by what is its own: the profile's id,
/// the account's (a `user_update` says no type), and the title it saves, as the
/// presave tap is given neither id. [`forget_heard`] first.
pub async fn heard_naming(db: &PgPool, marks: &[String]) -> Vec<(String, Value)> {
    let sql = format!("DELETE FROM tit_log WHERE {NAMING} RETURNING id, tap, payload");
    let mut rows: Vec<(i64, String, String)> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(marks)
        .fetch_all(db)
        .await
        .unwrap();
    rows.sort_by_key(|row| row.0);
    rows.into_iter()
        .map(|(_, tap, payload)| (tap, serde_json::from_str(&payload).unwrap()))
        .collect()
}

/// Remove what is left of [`heard_naming`]'s rows when the test ends, and no
/// other test's.
pub fn forget_heard(db: &PgPool, marks: &[String]) {
    let (db, marks) = (db.clone(), marks.to_vec());
    trovato_kernel_test_common::defer_cleanup(move || async move {
        let sql = format!("DELETE FROM tit_log WHERE {NAMING}");
        let _ = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(marks)
            .execute(&db)
            .await;
    });
}
