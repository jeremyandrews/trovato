//! What the tests of profiles ask of a database, and what they make in it. Included with `#[path]` by
//! `profile_items_test`, `profile_waits_test`, `profile_items_upgrade_test` and `item_taps_by_kind_test`.

#![allow(dead_code)]

use serde_json::{Value, json};
use sqlx::PgPool;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{CreateUser, UpdateItem};
use trovato_kernel::tap::UserContext;
use trovato_kernel_test_common::{TestApp, defer_cleanup};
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

pub const PASSWORD: &str = "test-password-123";

pub fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

/// The account `id` itself, holding nothing.
pub fn owner(id: Uuid) -> UserContext {
    UserContext::authenticated(id, Vec::new())
}

pub fn input(name: &str) -> CreateUser {
    CreateUser {
        name: name.to_string(),
        password: PASSWORD.to_string(),
        mail: format!("{name}@example.com"),
        display_name: String::new(),
    }
}

/// Remove the account `name`, and what it wrote, when the test ends.
pub fn forget(app: &TestApp, name: &str) {
    let (db, name) = (app.db.clone(), name.to_string());
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM item WHERE author_id IN (SELECT id FROM users WHERE name = $1)",
            "DELETE FROM users WHERE name = $1",
        ] {
            let _ = sqlx::query(sql).bind(&name).execute(&db).await;
        }
    });
}

/// An active account of the test's own, made as an administrator makes one.
pub async fn person(app: &TestApp, prefix: &str) -> Uuid {
    let name = trovato_kernel_test_common::username(prefix);
    forget(app, &name);
    let made = app
        .state
        .users()
        .create(input(&name), &admin(), "admin")
        .await;
    made.expect("make an account").id
}

pub fn remove_site(app: &TestApp, tenant: Uuid) {
    let db = app.db.clone();
    defer_cleanup(move || async move {
        for sql in trovato_kernel_test_common::own_site::SITE_ROWS {
            let _ = sqlx::query(*sql).bind(tenant).execute(&db).await;
        }
    });
}

pub fn change(fields: Value) -> UpdateItem {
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

/// Neither the account nor anything of its profile is in the database.
pub async fn nothing_left(db: &PgPool, id: Uuid, profile: Uuid) {
    let left: Vec<(String, i64)> = sqlx::query_as(
        "SELECT 'users', count(*) FROM users WHERE id = $1 \
         UNION ALL SELECT 'items by the account', count(*) FROM item WHERE author_id = $1 \
         UNION ALL SELECT 'versions by it', count(*) FROM item_revision WHERE author_id = $1 \
         UNION ALL SELECT 'the profile', count(*) FROM item WHERE id = $2 \
         UNION ALL SELECT 'its versions', count(*) FROM item_revision WHERE item_id = $2 \
         UNION ALL SELECT 'its translations', count(*) FROM item WHERE host_id = $2 \
         UNION ALL SELECT 'its references', count(*) FROM item_reference \
           WHERE source_id = $2 OR target_id = $2 \
         UNION ALL SELECT 'its values', count(*) FROM item_unique WHERE item_id = $2 \
         UNION ALL SELECT 'its addresses', count(*) FROM url_alias \
           WHERE source IN ('/item/' || $2::text, '/user/' || $1::text) \
         UNION ALL SELECT 'its counts', count(*) FROM item_aggregate \
           WHERE key IN ($1::text, $2::text) \
         UNION ALL SELECT 'its place in the search queue', count(*) FROM search_index_queue \
           WHERE item_id = $2 \
         UNION ALL SELECT 'forms it has open', count(*) FROM form_state_cache \
           WHERE state->>'user_id' = $1::text",
    )
    .bind(id)
    .bind(profile)
    .fetch_all(db)
    .await
    .unwrap();
    let left: Vec<_> = left.into_iter().filter(|(_, n)| *n > 0).collect();
    assert!(left.is_empty(), "left behind: {left:?}");
}

/// A form the account `id` has open: what the kernel keeps of it, which says what it
/// showed of the profile. Its build id.
pub async fn open_form(app: &trovato_kernel_test_common::TestApp, id: Uuid) -> String {
    let build = format!("bg11p14-{}", Uuid::now_v7());
    let mut state = trovato_kernel::form::FormState::new("user_profile_form", &build);
    state.user_id = Some(id);
    let shown = serde_json::json!({ "notify_email": "digest" });
    state.extra.insert("profile_shown".to_string(), shown);
    app.state.forms().save_state(&build, &state).await.unwrap();
    build
}

/// A database of its own with a second site and, as the previous release writes
/// them, `accounts` accounts with no profile.
pub async fn unhealed(
    prefix: &str,
    accounts: i32,
) -> (trovato_test_utils::ScratchDb, Uuid, Vec<Uuid>) {
    let db = trovato_kernel_test_common::migrated_db::migrated_scratch_db(prefix).await;
    let site = Uuid::now_v7();
    sqlx::query("INSERT INTO tenant (id, name, machine_name) VALUES ($1, 'Second', 'second')")
        .bind(site)
        .execute(db.pool())
        .await
        .unwrap();
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "INSERT INTO users (id, name, pass, mail, status) \
         SELECT ('0193a5a0-2222-7000-8000-' || lpad(n::text, 12, '0'))::uuid, 'late_' || n, \
                '', '', 1 FROM generate_series(1, $1) n RETURNING id",
    )
    .bind(accounts)
    .fetch_all(db.pool())
    .await
    .unwrap();
    (db, site, ids)
}
pub const HEAL: &str = "SELECT create_profiles(ARRAY[$1::uuid])";

/// A menu of the test's own with a link written with each of `paths`.
pub async fn menu_with(app: &TestApp, paths: &[String]) -> String {
    let menu = format!("bg11p14-{}", &Uuid::now_v7().simple().to_string()[16..]);
    trovato_kernel_test_common::defer_menu_cleanup(&app.db, &menu);
    let (db, name) = (app.db.clone(), menu.clone());
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM item WHERE kind = 7 AND menu_name = $1")
            .bind(name)
            .execute(&db)
            .await;
    });
    for path in paths {
        let link = trovato_kernel::models::CreateMenuLink {
            menu_name: Some(menu.clone()),
            path: path.clone(),
            title: "Ada".to_string(),
            parent_id: None,
            weight: None,
            hidden: None,
            plugin: None,
            stage_id: None,
        };
        trovato_kernel::models::MenuLink::create(&app.db, link)
            .await
            .expect("a link");
    }
    menu
}

/// The profile saved with the address `address`, by its owner.
pub async fn save_at(app: &TestApp, id: Uuid, profile: Uuid, address: &str) -> anyhow::Result<()> {
    let alias = trovato_kernel::content::item_alias::AliasWrite::Set(address.to_string());
    let words = change(json!({ "digest_frequency": "daily" }));
    app.state
        .items()
        .update_addressed(profile, words, None, None, alias, &owner(id))
        .await
        .map(|saved| assert!(saved.is_some()))
}
