#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The upgrade that gives every account a profile item (BG11 part 14): it stops at
//! an item type or a group type of the name `profile`, and the script `UPGRADING.md`
//! names renames it with its items, its copies and its groups. Each test
//! upgrades a database of its own, a copy of one the release before left.
//!
//! Requires Postgres and Redis.

mod common;
#[path = "common/profiles.rs"]
mod profiles;
mod upgrade_notes;

use std::collections::BTreeMap;
use std::sync::Arc;

use common::run_test;
use profiles::{SHIPPED, on, one_profile, profile_type};
use serde_json::{Value, json};
use sqlx::PgPool;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::tap::UserContext;
use trovato_test_utils::ScratchDb;
use uuid::Uuid;

/// Run the kernel's migrations, those before `limit` alone when given one, as
/// `trovato migrate` does: on a connection of its own.
async fn migrate(db: &PgPool, limit: Option<i64>) -> Result<(), sqlx::migrate::MigrateError> {
    // Read once: there are hundreds of files.
    static ALL: tokio::sync::OnceCell<Vec<sqlx::migrate::Migration>> =
        tokio::sync::OnceCell::const_new();
    let all = ALL
        .get_or_try_init(|| async {
            let dir = common::project_root().join("crates/kernel/migrations");
            let read = sqlx::migrate::Migrator::new(dir.as_path()).await?;
            Ok::<_, sqlx::migrate::MigrateError>(read.migrations.to_vec())
        })
        .await?;
    let wanted = all.iter().filter(|m| limit.is_none_or(|l| m.version < l));
    let migrator = sqlx::migrate::Migrator {
        migrations: wanted.cloned().collect(),
        ..sqlx::migrate::Migrator::DEFAULT
    };
    let own = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with((*db.connect_options()).clone())
        .await?;
    let done = migrator.run(&own).await;
    own.close().await;
    done
}

/// A scratch database with the kernel's migrations before the version `limit`, as the
/// release before left it. Each `limit` there is migrated once in a process and copied
/// for every test, which runs the upgrade itself on its copy.
async fn the_kernel_before(label: &str, limit: i64) -> ScratchDb {
    static RUN: tokio::sync::OnceCell<trovato_test_utils::ScratchRun> =
        tokio::sync::OnceCell::const_new();
    static BEFORE: tokio::sync::Mutex<BTreeMap<i64, String>> =
        tokio::sync::Mutex::const_new(BTreeMap::new());
    let run = RUN
        .get_or_init(trovato_test_utils::ScratchRun::begin_scratch_run)
        .await;
    let template = {
        let mut made = BEFORE.lock().await;
        // The earliest first, whichever is asked for first: each goes on from the last.
        let earlier = [
            "_item_kinds.sql",
            TRANSLATIONS,
            PROFILES,
            "_tool_proposal_profile.sql",
        ];
        for at in earlier.map(version_of) {
            if at > limit || made.contains_key(&at) {
                continue;
            }
            let name = run.scratch_label("before");
            let db = match made.last_key_value() {
                Some((_, from)) => ScratchDb::create_from_template(&name, from).await,
                None => ScratchDb::create(&name).await,
            };
            migrate(db.pool(), Some(at))
                .await
                .expect("the kernel before");
            made.insert(at, db.keep_until_exit().await);
        }
        made[&limit].clone()
    };
    ScratchDb::create_from_template(&run.scratch_label(label), &template).await
}

/// The upgrade itself: it stops at a type of the name `profile`, the network's
/// or a site's, and says so; the script `UPGRADING.md` names renames it, with its
/// items; and then the upgrade goes on and makes a profile for the accounts there
/// are.
fn the_name_is_freed(label: &'static str, taken: &'static str) {
    run_test(async move {
        let version: i64 =
            std::fs::read_dir(common::project_root().join("crates/kernel/migrations"))
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .find(|name| name.ends_with("_profile_items_type_and_rules.sql"))
                .and_then(|name| name.split_once('_')?.0.parse().ok())
                .expect("the migration");
        {
            let scratch = the_kernel_before(label, version).await;
            let db = scratch.pool();
            let (account, item) = (Uuid::now_v7(), Uuid::now_v7());
            sqlx::query(
                "INSERT INTO users (id, name, pass, mail, status) \
                 VALUES ($1, 'before', '', 'before@example.com', 1)",
            )
            .bind(account)
            .execute(db)
            .await
            .unwrap();
            sqlx::query(sqlx::AssertSqlSafe(taken))
                .execute(db)
                .await
                .unwrap();
            sqlx::query(
                "INSERT INTO item (id, type, title, status, author_id, created, changed, \
                 stage_id, fields) VALUES ($1, 'profile', 'Kept', 1, $2, 1, 1, $3, '{}')",
            )
            .bind(item)
            .bind(account)
            .bind(LIVE_STAGE_ID)
            .execute(db)
            .await
            .unwrap();
            let e = migrate(db, None).await.expect_err("the upgrade stops");
            let told = format!("{:#}", anyhow::Error::from(e));
            assert!(told.contains("UPGRADING.md"), "{label}: {told}");
            assert!(told.contains("`profile`"), "{label}: {told}");
            let granted = async || -> Vec<(String, String)> {
                sqlx::query_as(
                    "SELECT r.machine_name, p.permission FROM role_permissions p \
                     JOIN roles r ON r.id = p.role_id \
                     WHERE p.permission LIKE 'create %' AND (p.permission LIKE '%profile content' \
                       OR p.permission LIKE '%people content') \
                     ORDER BY 1, 2",
                )
                .fetch_all(db)
                .await
                .unwrap()
            };
            sqlx::query(
                "INSERT INTO role_permissions (role_id, permission) \
                 SELECT id, 'create profile content' FROM roles WHERE machine_name = 'authenticated' \
                 ON CONFLICT DO NOTHING",
            )
            .execute(db)
            .await
            .unwrap();
            // A network type's; a site's is no `create` of the network's roles.
            let network = label == "bg11p14_net";
            let held: Vec<_> = granted()
                .await
                .into_iter()
                .map(|(role, _)| (role, "create people content".to_string()))
                .collect();
            assert!(!held.is_empty(), "{label}");
            assert_eq!(
                held.iter().any(|(role, _)| role == "system"),
                network,
                "{label}: {held:?}"
            );

            let script = "scripts/upgrade/rename-translation-type.sql";
            let mut cure = std::fs::read_to_string(common::project_root().join(script)).unwrap();
            let site: String = sqlx::query_scalar("SELECT machine_name FROM tenant LIMIT 1")
                .fetch_one(db)
                .await
                .unwrap();
            let of = if label == "bg11p14_site" { &*site } else { "" };
            for (line, now) in [
                ("rename.old = 'translation';", "rename.old = 'profile';"),
                (
                    "rename.new = 'article_translation';",
                    "rename.new = 'people';",
                ),
                ("rename.site = '';", &format!("rename.site = '{of}';")),
            ] {
                assert!(cure.contains(line), "{line}");
                cure = cure.replace(line, now);
            }
            sqlx::raw_sql(sqlx::AssertSqlSafe(cure))
                .execute(db)
                .await
                .expect("rename the type");
            migrate(db, None).await.expect("the upgrade goes on");
            let kept: (String, i16) = sqlx::query_as("SELECT type, kind FROM item WHERE id = $1")
                .bind(item)
                .fetch_one(db)
                .await
                .unwrap();
            assert_eq!(kept, ("people".to_string(), 0), "{label}: its items");
            if network {
                assert_eq!(granted().await, held, "{label}: who may make them");
            }
            one_profile(db, account, label).await;
        }
    });
}

#[test]
fn the_upgrade_goes_on_once_the_main_sites_type_is_renamed() {
    the_name_is_freed(
        "bg11p14_net",
        "INSERT INTO item_type (type, label, plugin, settings, kind) \
                 VALUES ('profile', 'Our people', 'core', '{\"fields\": []}', 'content')",
    );
}

#[test]
fn the_upgrade_goes_on_once_a_sites_type_is_renamed() {
    the_name_is_freed(
        "bg11p14_site",
        "INSERT INTO site_item_type (tenant_id, type, label, settings) \
                 SELECT id, 'profile', 'Our people', '{\"fields\": []}' FROM tenant LIMIT 1",
    );
}

/// The version of the kernel migration whose name ends in `suffix`.
fn version_of(suffix: &str) -> i64 {
    std::fs::read_dir(common::project_root().join("crates/kernel/migrations"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .find(|name| name.ends_with(suffix))
        .and_then(|name| name.split_once('_')?.0.parse().ok())
        .expect("the migration")
}

/// The rename script of the upgrade notes, for the type `old` of `site`.
fn rename(old: &str, new: &str, site: &str) -> String {
    let script = "scripts/upgrade/rename-translation-type.sql";
    let mut sql = std::fs::read_to_string(common::project_root().join(script)).unwrap();
    for (line, now) in [
        (
            "rename.old = 'translation';",
            format!("rename.old = '{old}';"),
        ),
        (
            "rename.new = 'article_translation';",
            format!("rename.new = '{new}';"),
        ),
        ("rename.site = '';", format!("rename.site = '{site}';")),
    ] {
        assert!(sql.contains(line), "{line}");
        sql = sql.replace(line, &now);
    }
    sql
}

/// The script of the upgrade notes that gives the type `new` what the network's group
/// types had for `translation`.
fn copy_for(new: &str) -> String {
    let script = "scripts/upgrade/copy-group-type.sql";
    let notes = upgrade_notes::all();
    assert!(notes.contains(script), "the notes name the script");
    let sql = std::fs::read_to_string(common::project_root().join(script)).unwrap();
    let line = "copy.new = 'article_translation';";
    assert_eq!(sql.matches(line).count(), 1, "{line}");
    sql.replace(line, &format!("copy.new = '{new}';"))
}

/// Who opens the item `id` of the database `db`, asked of the kernel as an
/// outsider holding `access content`.
async fn outsider_opens(db: &PgPool, id: Uuid) -> bool {
    use trovato_kernel::plugin::{PluginConfig, PluginRuntime};
    use trovato_kernel::tap::{RequestServices, TapDispatcher, TapRegistry};
    let runtime = Arc::new(PluginRuntime::new(&PluginConfig::default()).unwrap());
    let registry = Arc::new(TapRegistry::from_plugins(&runtime));
    let dispatcher = Arc::new(TapDispatcher::new(runtime, registry));
    let services = RequestServices::for_background(db.clone(), None, None, reqwest::Client::new());
    let items = trovato_kernel::content::ItemService::new(
        db.clone(),
        dispatcher,
        services,
        std::time::Duration::from_secs(60),
        Default::default(),
    );
    let item = items.load(id).await.unwrap().expect("the item");
    let outsider = UserContext::authenticated(Uuid::now_v7(), vec!["access content".to_string()]);
    items.check_access(&item, "view", &outsider).await.unwrap()
}

/// A group type is named by the type of its groups. When the script renames the
/// type it renames the group type too, so a private group and what it holds stay
/// closed; and where it cannot, it says so and changes nothing.
fn renamed_groups_stay_private(old: &'static str, before: &'static str, own: bool) {
    run_test(async move {
        {
            {
                let before = version_of(before);
                let what = format!("{old}, a site's own: {own}");
                let scratch = the_kernel_before("bg11p14_ren", before).await;
                let db = scratch.pool();
                let (site, other) = ("rooms-site", Uuid::now_v7());
                let tenant = if own {
                    Uuid::now_v7()
                } else {
                    DEFAULT_TENANT_ID
                };
                for (id, name) in [(tenant, site), (other, "other-site")] {
                    sqlx::query(
                        "INSERT INTO tenant (id, name, machine_name) VALUES ($1, $2, $2) \
                         ON CONFLICT (id) DO NOTHING",
                    )
                    .bind(id)
                    .bind(name)
                    .execute(db)
                    .await
                    .unwrap();
                }
                let owner = own.then_some(tenant);
                let run = async |sql: &str| {
                    sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_string()))
                        .execute(db)
                        .await
                };
                // On a connection of its own, which a refusal leaves in a failed
                // transaction.
                let attempt = async |sql: String| {
                    use sqlx::Connection;
                    let mut own = sqlx::PgConnection::connect_with(&db.connect_options())
                        .await
                        .unwrap();
                    let done = sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
                        .execute(&mut own)
                        .await;
                    let _ = own.close().await;
                    done
                };
                let types = |name: &str| {
                    if own {
                        format!(
                            "INSERT INTO site_item_type (tenant_id, type, label, settings) \
                             VALUES ('{tenant}', '{name}', 'Rooms', '{{\"fields\": []}}')"
                        )
                    } else {
                        format!(
                            "INSERT INTO item_type (type, label, plugin, settings, kind) \
                             VALUES ('{name}', 'Rooms', 'core', '{{\"fields\": []}}', 'content')"
                        )
                    }
                };
                run(&types(old)).await.unwrap();
                let private = json!({ "visibility": "private", "governs": ["view", "update", "delete"],
                    "content_types": [{ "item_type": "page", "cardinality": 1 }] });
                let rules = private.to_string();
                // One of the name, and one that holds items of the type.
                for (name, config, owner) in [
                    (old, private.clone(), owner),
                    (
                        "club",
                        json!({ "visibility": "private", "governs": ["view"],
                        "content_types": [{ "item_type": old, "cardinality": 1 }] }),
                        None,
                    ),
                ] {
                    sqlx::query(
                        "INSERT INTO group_type (machine_name, label, config, created, changed, tenant_id) \
                         VALUES ($1, 'Rooms', $2, 1, 1, $3)",
                    )
                    .bind(name)
                    .bind(config)
                    .bind(owner)
                    .execute(db)
                    .await
                    .unwrap();
                }
                run(
                    "INSERT INTO item_type (type, label, plugin, settings, kind) \
                     VALUES ('club', 'Club', 'core', '{\"fields\": []}', 'content')",
                )
                .await
                .unwrap();
                let mut items = Vec::new();
                for item_type in [old, "page", "club", old, "page"] {
                    let id = Uuid::now_v7();
                    sqlx::query(
                        "INSERT INTO item (id, type, title, status, author_id, created, changed, \
                         stage_id, fields, tenant_id) VALUES ($1, $2, 'Kept', 1, $3, 1, 1, $4, '{}', $5)",
                    )
                    .bind(id)
                    .bind(item_type)
                    .bind(Uuid::nil())
                    .bind(LIVE_STAGE_ID)
                    .bind(tenant)
                    .execute(db)
                    .await
                    .unwrap();
                    items.push(id);
                }
                let [group, page, club, held, free] = items[..] else {
                    unreachable!()
                };
                for (of, target) in [(group, page), (club, held)] {
                    sqlx::query(
                        "INSERT INTO group_relationship (id, group_id, kind, target_type, target_id, \
                         created, tenant_id) VALUES ($1, $2, 'content', 'item', $3, 1, $4)",
                    )
                    .bind(Uuid::now_v7())
                    .bind(of)
                    .bind(target)
                    .bind(tenant)
                    .execute(db)
                    .await
                    .unwrap();
                }
                let of = if own { site } else { "" };
                let named = async || -> Vec<(String, String)> {
                    sqlx::query_as(
                        "SELECT machine_name, config ->> 'visibility' FROM group_type ORDER BY 1",
                    )
                    .fetch_all(db)
                    .await
                    .unwrap()
                };

                // A group type of the new name is in the way.
                run(
                    "INSERT INTO group_type (machine_name, label, config, created, changed) \
                     VALUES ('rooms', 'Taken', '{}', 1, 1)",
                )
                .await
                .unwrap();
                let error = attempt(rename(old, "rooms", of))
                    .await
                    .expect_err("the name is taken");
                assert!(error.to_string().contains("group type"), "{what}: {error}");
                run("DELETE FROM group_type WHERE machine_name = 'rooms'")
                    .await
                    .unwrap();
                if own {
                    // The network's group type governs every site's groups of the
                    // name, so it cannot be renamed for one of them.
                    let owned_by = async |tenant: &str| {
                        run(&format!(
                            "DELETE FROM group_type WHERE machine_name = '{old}'; \
                             INSERT INTO group_type (machine_name, label, config, created, \
                                                     changed, tenant_id) \
                             VALUES ('{old}', 'Rooms', '{rules}', 1, 1, {tenant})"
                        ))
                        .await
                        .unwrap();
                    };
                    owned_by("NULL").await;
                    run(&format!(
                        "INSERT INTO site_item_type (tenant_id, type, label, settings) \
                         VALUES ('{other}', '{old}', 'Rooms', '{{\"fields\": []}}')"
                    ))
                    .await
                    .unwrap();
                    let error = attempt(rename(old, "rooms", of))
                        .await
                        .expect_err("the group type is every site's");
                    assert!(error.to_string().contains("group type"), "{what}: {error}");
                    owned_by(&format!("'{tenant}'")).await;
                }

                attempt(rename(old, "rooms", of))
                    .await
                    .expect("rename the type");
                let private = |name: &str| (name.to_string(), "private".to_string());
                assert_eq!(named().await, [private("club"), private("rooms")], "{what}");
                let lists: Value = sqlx::query_scalar(
                    "SELECT config -> 'content_types' FROM group_type WHERE machine_name = 'club'",
                )
                .fetch_one(db)
                .await
                .unwrap();
                // The network's group type still holds the other site's type.
                let mut held_types = vec![json!({ "item_type": "rooms", "cardinality": 1 })];
                if own {
                    held_types.insert(0, json!({ "item_type": old, "cardinality": 1 }));
                }
                assert_eq!(lists, json!(held_types), "{what}");
                sqlx::query("DELETE FROM site_item_type WHERE tenant_id = $1")
                    .bind(other)
                    .execute(db)
                    .await
                    .unwrap();
                migrate(db, None).await.expect("the upgrade goes on");
                for (id, of, opens) in [
                    (group, "the group", false),
                    (page, "its page", false),
                    (held, "one held", false),
                    (free, "a page in no group", true),
                ] {
                    let opened = on(tenant, outsider_opens(db, id)).await;
                    assert_eq!(opened, opens, "{what}: {of}");
                }
            }
        }
    });
}

#[test]
fn renaming_the_main_sites_profile_type_keeps_its_groups_private() {
    renamed_groups_stay_private("profile", "_profile_items_type_and_rules.sql", false);
}

#[test]
fn renaming_a_sites_profile_type_keeps_its_groups_private() {
    renamed_groups_stay_private("profile", "_profile_items_type_and_rules.sql", true);
}

#[test]
fn renaming_the_main_sites_translation_type_keeps_its_groups_private() {
    renamed_groups_stay_private("translation", "_translation_items.sql", false);
}

#[test]
fn renaming_a_sites_translation_type_keeps_its_groups_private() {
    renamed_groups_stay_private("translation", "_translation_items.sql", true);
}

/// A group type whose type was renamed before the script knew of group types
/// stops the upgrade to profiles, and the script run again renames it alone.
#[test]
fn a_group_type_left_behind_is_renamed_after_its_type() {
    run_test(async {
        let scratch = the_kernel_before(
            "bg11p14_left",
            version_of("_profile_items_type_and_rules.sql"),
        )
        .await;
        let db = scratch.pool();
        sqlx::raw_sql(
            "INSERT INTO item_type (type, label, plugin, settings, kind) \
             VALUES ('rooms', 'Rooms', 'core', '{\"fields\": []}', 'content'); \
             INSERT INTO group_type (machine_name, label, config, created, changed) \
             VALUES ('profile', 'Rooms', '{\"visibility\": \"private\"}', 1, 1)",
        )
        .execute(db)
        .await
        .unwrap();
        let e = migrate(db, None).await.expect_err("the upgrade stops");
        let told = format!("{:#}", anyhow::Error::from(e));
        assert!(
            told.contains("group type") && told.contains("UPGRADING.md"),
            "{told}"
        );
        sqlx::raw_sql(sqlx::AssertSqlSafe(rename("profile", "rooms", "")))
            .execute(db)
            .await
            .expect("rename the group type");
        migrate(db, None).await.expect("the upgrade goes on");
        let names: Vec<String> = sqlx::query_scalar("SELECT machine_name FROM group_type")
            .fetch_all(db)
            .await
            .unwrap();
        assert_eq!(names, ["rooms"]);
    });
}

/// A type `profile` that the main site wrote, on an install whose sites have their
/// types of their own: the script renames it with every copy, each site keeps its
/// items, and every site there was gets a profile type.
#[test]
fn a_main_sites_type_is_renamed_with_every_copy() {
    run_test(async {
        let scratch = the_kernel_before(
            "bg11p14_copies",
            version_of("_profile_items_type_and_rules.sql"),
        )
        .await;
        let db = scratch.pool();
        let (site, account) = (Uuid::now_v7(), Uuid::now_v7());
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "INSERT INTO tenant (id, name, machine_name) VALUES ('{site}', 'One', 'one'); \
             INSERT INTO users (id, name, pass, mail, status, tenant_id) \
             VALUES ('{account}', 'anna', '', '', 1, '{site}'); \
             INSERT INTO item_type (type, label, plugin, settings, kind, template) \
             VALUES ('profile', 'People', 'core', '{{\"fields\": []}}', 'content', TRUE); \
             INSERT INTO site_item_type (tenant_id, type, label, settings) \
             VALUES ('{site}', 'profile', 'People here', '{{\"fields\": []}}'); \
             INSERT INTO template_origin (tenant_id, kind, template_id, template_sha256, copied) \
             VALUES ('{site}', 'item_type', 'profile', repeat('0', 64), 1); \
             INSERT INTO search_field_config (id, bundle, field_name, weight) \
             VALUES (gen_random_uuid(), 'profile', 'field_about', 'A')"
        )))
        .execute(db)
        .await
        .unwrap();
        for tenant in [DEFAULT_TENANT_ID, site] {
            sqlx::query(
                "INSERT INTO item (id, type, title, author_id, created, changed, tenant_id) \
                 VALUES ($1, 'profile', 'Kept', $2, 1, 1, $3)",
            )
            .bind(Uuid::now_v7())
            .bind(Uuid::nil())
            .bind(tenant)
            .execute(db)
            .await
            .unwrap();
        }
        sqlx::raw_sql(sqlx::AssertSqlSafe(rename("profile", "people", "")))
            .execute(db)
            .await
            .expect("rename the type and its copy");
        migrate(db, None).await.expect("the upgrade goes on");
        for (tenant, label) in [(DEFAULT_TENANT_ID, "People"), (site, "People here")] {
            let read: String = sqlx::query_scalar(
                "SELECT label FROM item_type_of($1, 'people') WHERE kind = 'content'",
            )
            .bind(tenant)
            .fetch_one(db)
            .await
            .unwrap();
            assert_eq!(read, label);
            let kept: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM item WHERE type = 'people' AND kind = 0 AND tenant_id = $1",
            )
            .bind(tenant)
            .fetch_one(db)
            .await
            .unwrap();
            assert_eq!(kept, 1, "{label}");
            let shipped = SHIPPED.map(String::from).to_vec();
            assert_eq!(profile_type(db, tenant).await, (false, shipped));
        }
        one_profile(db, account, "an account of the site").await;
        let (origin, weight): (String, String) = sqlx::query_as(
            "SELECT (SELECT template_id FROM template_origin WHERE kind = 'item_type'), \
                    (SELECT bundle FROM search_field_config WHERE field_name = 'field_about')",
        )
        .fetch_one(db)
        .await
        .unwrap();
        assert_eq!((origin.as_str(), weight.as_str()), ("people", "people"));
    });
}

/// Run `sql` on a connection of its own, which a refusal leaves in a failed
/// transaction.
async fn attempt(db: &PgPool, sql: &str) -> Result<(), String> {
    use sqlx::Connection;
    let mut own = sqlx::PgConnection::connect_with(&db.connect_options())
        .await
        .unwrap();
    let done = sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_string()))
        .execute(&mut own)
        .await;
    let _ = own.close().await;
    done.map(|_| ()).map_err(|e| e.to_string())
}

async fn run(db: &PgPool, sql: &str) {
    attempt(db, sql)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
}

/// The rows of `sql`, one text column, in order.
async fn texts(db: &PgPool, sql: &str) -> Vec<String> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_string()))
        .fetch_all(db)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
}

/// Everything the script may write, as text: what a refusal leaves as it was.
async fn all_of_it(db: &PgPool) -> Vec<String> {
    let mut all = Vec::new();
    for table in [
        "item_type",
        "site_item_type",
        "item",
        "group_type",
        "search_field_config",
        "lens_config",
    ] {
        all.extend(
            texts(
                db,
                &format!("SELECT '{table} ' || to_jsonb(t)::text FROM {table} t ORDER BY 1"),
            )
            .await,
        );
    }
    all
}

/// The query `UPGRADING.md` gives to find what has the name `old` before the
/// upgrade: the first one under its heading.
fn check_query(old: &str) -> String {
    let heading = match old {
        "profile" => "## Every account has a profile item",
        _ => "## Translations get an item type named",
    };
    let notes = upgrade_notes::all();
    let (_, section) = notes.split_once(heading).expect("the heading");
    let (_, sql) = section.split_once("```sql\n").expect("the query");
    let sql = sql.split("```").next().unwrap().trim();
    let sql = sql.trim_end_matches(';');
    assert!(sql.contains(&format!("'{old}'")), "{sql}");
    format!("SELECT x::text FROM ({sql}) x ORDER BY 1")
}

/// A scratch database with the kernel before the migration `before`, and two
/// sites, `one` and `two`.
async fn two_sites(before: &str) -> (ScratchDb, Uuid, Uuid) {
    let scratch = the_kernel_before("bg11p14_two", version_of(before)).await;
    let db = scratch.pool();
    let (one, two) = (Uuid::now_v7(), Uuid::now_v7());
    run(
        db,
        &format!(
            "INSERT INTO tenant (id, name, machine_name) \
             VALUES ('{one}', 'One', 'one'), ('{two}', 'Two', 'two')"
        ),
    )
    .await;
    (scratch, one, two)
}

/// A type `name` of the site `tenant`, or of the main site.
fn a_type(tenant: Option<Uuid>, name: &str) -> String {
    match tenant {
        Some(tenant) => format!(
            "INSERT INTO site_item_type (tenant_id, type, label, settings) \
             VALUES ('{tenant}', '{name}', 'Rooms', '{{\"fields\": []}}')"
        ),
        None => format!(
            "INSERT INTO item_type (type, label, plugin, settings, kind) \
             VALUES ('{name}', 'Rooms', 'core', '{{\"fields\": []}}', 'content')"
        ),
    }
}

/// A private group type `name` that holds items of the type `holds`.
fn a_group_type(tenant: Option<Uuid>, name: &str, holds: &str) -> String {
    let tenant = tenant.map_or("NULL".to_string(), |t| format!("'{t}'"));
    let config = json!({ "visibility": "private", "governs": ["view", "update", "delete"],
        "content_types": [{ "item_type": holds, "cardinality": 1 }] });
    format!(
        "INSERT INTO group_type (machine_name, label, config, created, changed, tenant_id) \
         VALUES ('{name}', 'Rooms', '{config}', 1, 1, {tenant})"
    )
}

const PROFILES: &str = "_profile_items_type_and_rules.sql";
const TRANSLATIONS: &str = "_translation_items.sql";

/// Two sites that each have a type of the name, renamed to one new name by one
/// run for each, as `UPGRADING.md` says. What is kept once for the whole install
/// (search weights, lenses, ingest mappings) is what the first run wrote, and a
/// run again for a site that is done stops and changes nothing.
fn two_sites_rename_to_one_name(old: &'static str, before: &'static str) {
    run_test(async move {
        let (scratch, one, two) = two_sites(before).await;
        let db = scratch.pool();
        let ingest = common::project_root()
            .join("plugins/trovato_doc_ingest/migrations/001_create_doc_ingest.sql");
        run(db, &std::fs::read_to_string(ingest).unwrap()).await;
        for site in [one, two] {
            run(db, &a_type(Some(site), old)).await;
            run(db, &a_group_type(Some(site), old, "page")).await;
            run(
                db,
                &format!(
                    "INSERT INTO item (id, type, title, author_id, created, changed, tenant_id) \
                     VALUES (gen_random_uuid(), '{old}', 'Kept', '{}', 1, 1, '{site}')",
                    Uuid::nil()
                ),
            )
            .await;
        }
        // One of the network that holds items of the type, on both sites.
        run(db, &a_group_type(None, "club", old)).await;
        // Before each site had types of its own, only a network type had weights.
        let weighted = old == "profile";
        if weighted {
            run(
                db,
                &format!(
                    "INSERT INTO search_field_config (id, bundle, field_name, weight) \
                     VALUES (gen_random_uuid(), '{old}', 'field_about', 'A'), \
                            (gen_random_uuid(), '{old}', 'field_work', 'B')"
                ),
            )
            .await;
        }
        run(
            db,
            &format!(
                "INSERT INTO lens_config (item_type, lens, config, changed) \
                 VALUES ('{old}', 'card', '{{\"of\": \"both\"}}', 1); \
                 INSERT INTO doc_ingest_mapping (item_type, source_field, target_field) \
                 VALUES ('{old}', 'field_file', 'field_body')"
            ),
        )
        .await;

        run(db, &rename(old, "people", "one")).await;
        // Changed since, on the site that has the new name.
        run(
            db,
            "UPDATE search_field_config SET weight = 'D' \
                WHERE bundle = 'people' AND field_name = 'field_about'; \
             UPDATE lens_config SET config = '{\"of\": \"one\"}' WHERE item_type = 'people'; \
             UPDATE doc_ingest_mapping SET target_field = 'field_one' WHERE item_type = 'people'",
        )
        .await;
        attempt(db, &rename(old, "people", "two"))
            .await
            .unwrap_or_else(|e| panic!("{old}: the second site: {e}"));

        let mut kept = vec![
            "lens card {\"of\": \"one\"} people",
            "mapping field_one people",
            "weight field_about D people",
            "weight field_work B people",
        ];
        kept.retain(|line| weighted || !line.starts_with("weight"));
        let found = texts(
            db,
            &format!(
                "SELECT 'lens ' || lens || ' ' || config::text || ' ' || item_type FROM lens_config \
                 WHERE item_type IN ('{old}', 'people') \
                 UNION ALL SELECT 'mapping ' || target_field || ' ' || item_type \
                 FROM doc_ingest_mapping \
                 UNION ALL SELECT 'weight ' || field_name || ' ' || weight || ' ' || bundle \
                 FROM search_field_config WHERE bundle IN ('{old}', 'people') ORDER BY 1"
            ),
        )
        .await;
        assert_eq!(found, kept, "{old}: as the first run left them");
        for sql in [
            "SELECT type FROM site_item_type ORDER BY 1",
            "SELECT type FROM item WHERE title = 'Kept' ORDER BY 1",
            "SELECT machine_name FROM group_type WHERE tenant_id IS NOT NULL ORDER BY 1",
        ] {
            assert_eq!(texts(db, sql).await, ["people", "people"], "{old}: {sql}");
        }
        let lists = texts(
            db,
            "SELECT v ->> 'item_type' FROM group_type, \
             jsonb_array_elements(config -> 'content_types') v WHERE machine_name = 'club'",
        )
        .await;
        assert_eq!(lists, ["people"], "{old}: held once");
        assert!(texts(db, &check_query(old)).await.is_empty(), "{old}");

        let done = all_of_it(db).await;
        for site in ["one", "two"] {
            let told = attempt(db, &rename(old, "people", site))
                .await
                .expect_err("there is nothing left to rename");
            assert!(
                told.contains(&format!("no type \"{old}\"")),
                "{old}, {site}: {told}"
            );
        }
        assert_eq!(all_of_it(db).await, done, "{old}: nothing was changed");
        migrate(db, None).await.expect("the upgrade goes on");
    });
}

#[test]
fn two_sites_rename_their_profile_types_to_one_name() {
    two_sites_rename_to_one_name("profile", PROFILES);
}

#[test]
fn two_sites_rename_their_translation_types_to_one_name() {
    two_sites_rename_to_one_name("translation", TRANSLATIONS);
}

/// A group type of the network governs every site's groups of its name. Renamed
/// for one site, it would come over the type another site, or the main one, has
/// under the new name, so the script stops and says so.
#[test]
fn a_network_group_type_is_not_renamed_over_another_sites_type() {
    run_test(async {
        let (scratch, one, two) = two_sites(PROFILES).await;
        let db = scratch.pool();
        run(db, &a_group_type(None, "profile", "page")).await;
        for own in ["profile", "people"] {
            // Whether site one's type has the old name still, or an earlier copy
            // of the script renamed it without its group type.
            run(db, &a_type(Some(one), own)).await;
            for (theirs, whose, gone) in [
                (Some(two), "two", "site_item_type WHERE tenant_id <>"),
                (
                    None,
                    "main site",
                    "item_type WHERE type = 'people' AND ''<>",
                ),
            ] {
                run(db, &a_type(theirs, "people")).await;
                let before = all_of_it(db).await;
                let told = attempt(db, &rename("profile", "people", "one"))
                    .await
                    .expect_err("the type of another site");
                for word in ["group type", "\"people\"", whose] {
                    assert!(told.contains(word), "{own}, {whose}: {told}");
                }
                assert_eq!(all_of_it(db).await, before, "{own}, {whose}");
                run(db, &format!("DELETE FROM {gone} '{one}'")).await;
            }
            if own == "profile" {
                run(db, "DELETE FROM site_item_type").await;
            }
        }
        run(db, &rename("profile", "people", "one")).await;
        let names = texts(db, "SELECT machine_name FROM group_type").await;
        assert_eq!(names, ["people"], "with no such type in the way");
    });
}

/// A type an earlier copy of the script renamed, whose name a private group type
/// still lists: the items it holds are in no group's rules and open to everybody.
/// The query of `UPGRADING.md` finds it, and the script with the same names puts
/// it right, with a group type of the old name to rename (`named`) or without,
/// before the upgrade and after it, when the kernel has the name.
fn a_list_left_behind_is_put_right(own: bool, named: bool, upgraded: bool) {
    run_test(async move {
        let what = format!("a site's own: {own}, named: {named}, upgraded: {upgraded}");
        let (scratch, one, two) = two_sites(PROFILES).await;
        let db = scratch.pool();
        let site = own.then_some(one);
        let tenant = site.unwrap_or(DEFAULT_TENANT_ID);
        run(db, &a_type(site, "people")).await;
        run(db, &a_type(None, "club")).await;
        // The network's, which lists the type for every site.
        run(db, &a_group_type(None, "club", "profile")).await;
        // One of the new name, put right by hand or by the type's own rename.
        let of_the_type = if named { "profile" } else { "people" };
        run(db, &a_group_type(site, of_the_type, "page")).await;
        let (club, held) = (Uuid::now_v7(), Uuid::now_v7());
        for (id, item_type) in [(club, "club"), (held, "people")] {
            run(
                db,
                &format!(
                    "INSERT INTO item (id, type, title, status, author_id, created, changed, \
                     stage_id, fields, tenant_id) VALUES ('{id}', '{item_type}', 'Kept', 1, '{}', \
                     1, 1, '{LIVE_STAGE_ID}', '{{}}', '{tenant}')",
                    Uuid::nil()
                ),
            )
            .await;
        }
        run(
            db,
            &format!(
                "INSERT INTO group_relationship (id, group_id, kind, target_type, target_id, \
                 created, tenant_id) VALUES (gen_random_uuid(), '{club}', 'content', 'item', \
                 '{held}', 1, '{tenant}')"
            ),
        )
        .await;
        let found = texts(db, &check_query("profile")).await;
        // The item that is open is named beside what is to be put right.
        assert_eq!(found.len(), 2 + usize::from(named), "{what}: {found:?}");
        let open = |row: &String| row.contains("does not list") && row.contains("people");
        assert!(found.iter().any(open), "{found:?}");
        assert!(found.iter().any(|row| row.contains("club")), "{found:?}");
        if upgraded {
            migrate(db, None).await.expect("the upgrade goes on");
            // The site's own copy of the kernel's type is not one to rename.
            run(
                db,
                &format!(
                    "INSERT INTO site_item_type SELECT (jsonb_populate_record(NULL::site_item_type, \
                       to_jsonb(t) || jsonb_build_object('tenant_id', '{two}'::uuid))).* \
                     FROM item_type t WHERE type = 'profile' ON CONFLICT DO NOTHING"
                ),
            )
            .await;
        }
        let of = if own { "one" } else { "" };
        attempt(db, &rename("profile", "people", of))
            .await
            .unwrap_or_else(|e| panic!("{what}: {e}"));
        // After the upgrade each site has group types of its own; the ones looked at
        // are those the groups here follow.
        let of_site = if upgraded && own {
            format!("WHERE tenant_id = '{one}'")
        } else {
            "WHERE tenant_id IS NULL OR machine_name = 'people'".to_string()
        };
        let lists = texts(
            db,
            &format!(
                "SELECT DISTINCT machine_name || ' ' || (config #>> '{{content_types,0,item_type}}') \
                 || ' ' || jsonb_array_length(config -> 'content_types') FROM group_type {of_site} \
                 ORDER BY 1"
            ),
        )
        .await;
        assert_eq!(lists, ["club people 1", "people page 1"], "{what}");
        let done = all_of_it(db).await;
        let told = attempt(db, &rename("profile", "people", of))
            .await
            .expect_err("nothing is left to put right");
        assert!(told.contains("no type \"profile\""), "{what}: {told}");
        assert_eq!(all_of_it(db).await, done, "{what}: a second run");
        if !upgraded {
            assert!(texts(db, &check_query("profile")).await.is_empty());
            migrate(db, None).await.expect("the upgrade goes on");
        }
        let opened = on(tenant, outsider_opens(db, held)).await;
        assert!(!opened, "{what}: what the private group holds");
    });
}

#[test]
fn a_main_sites_list_left_behind_is_put_right_with_its_group_type() {
    a_list_left_behind_is_put_right(false, true, false);
}

#[test]
fn a_sites_list_left_behind_is_put_right_with_its_group_type() {
    a_list_left_behind_is_put_right(true, true, false);
}

#[test]
fn a_main_sites_list_left_behind_alone_is_put_right() {
    a_list_left_behind_is_put_right(false, false, false);
}

#[test]
fn a_sites_list_left_behind_alone_is_put_right() {
    a_list_left_behind_is_put_right(true, false, false);
}

#[test]
fn a_main_sites_list_is_put_right_after_the_upgrade() {
    a_list_left_behind_is_put_right(false, false, true);
}

#[test]
fn a_sites_list_is_put_right_after_the_upgrade() {
    a_list_left_behind_is_put_right(true, false, true);
}

/// A group of the type `kind` on `site` that holds one item of the type `holds`.
fn a_group(site: Uuid, kind: &str, holds: &str) -> String {
    let (group, item) = (Uuid::now_v7(), Uuid::now_v7());
    let nobody = Uuid::nil();
    format!(
        "INSERT INTO item (id, type, title, author_id, created, changed, tenant_id) \
         VALUES ('{group}', '{kind}', 'Group', '{nobody}', 1, 1, '{site}'), \
                ('{item}', '{holds}', 'Held', '{nobody}', 1, 1, '{site}'); \
         INSERT INTO group_relationship \
             (id, group_id, kind, target_type, target_id, created, tenant_id) \
         VALUES (gen_random_uuid(), '{group}', 'content', 'item', '{item}', 1, '{site}')"
    )
}

/// What a group type of the network lists, in order.
const LISTED: &str = "SELECT v ->> 'item_type' FROM group_type, \
     jsonb_array_elements(config -> 'content_types') v WHERE machine_name = 'club' ORDER BY 1";

/// What the group type `club` of `site` lists, in order, after each site has its own.
async fn listed_on(db: &PgPool, site: Uuid) -> Vec<String> {
    let of_site = format!("WHERE tenant_id = '{site}' AND");
    texts(db, &LISTED.replace("WHERE", &of_site)).await
}

/// An older copy of the script gave the types of two sites two names, and left
/// the old one in what a group type of the network holds. Each run puts its own
/// name beside what is there; the old name, and the line of the query that finds
/// what is open, stay until the last.
fn two_new_names_are_both_listed(upgraded: bool) {
    run_test(async move {
        let (scratch, one, two) = two_sites(PROFILES).await;
        let db = scratch.pool();
        run(db, &a_group_type(None, "club", "profile")).await;
        run(db, &a_type(None, "club")).await;
        for (site, name) in [(one, "people"), (two, "members")] {
            run(db, &a_type(Some(site), name)).await;
            run(db, &a_group(site, "club", name)).await;
        }
        if upgraded {
            migrate(db, None).await.expect("the upgrade");
        }
        let open = texts(db, &check_query("profile")).await.join("\n");
        for name in ["club", "people", "members"] {
            assert!(open.contains(name), "{name}: {open}");
        }
        run(db, &rename("profile", "people", "one")).await;
        if upgraded {
            assert_eq!(listed_on(db, one).await, ["people"]);
            assert_eq!(listed_on(db, two).await, ["profile"]);
        } else {
            assert_eq!(texts(db, LISTED).await, ["people", "profile"]);
        }
        let open = texts(db, &check_query("profile")).await.join("\n");
        assert!(
            open.contains("members") && !open.contains("people"),
            "{open}"
        );
        run(db, &rename("profile", "members", "two")).await;
        if upgraded {
            assert_eq!(listed_on(db, one).await, ["people"]);
            assert_eq!(listed_on(db, two).await, ["members"]);
        } else {
            assert_eq!(texts(db, LISTED).await, ["members", "people"]);
        }
        assert!(texts(db, &check_query("profile")).await.is_empty());
    });
}

#[test]
fn two_new_names_are_both_listed_before_the_upgrade() {
    two_new_names_are_both_listed(false);
}

#[test]
fn two_new_names_are_both_listed_after_the_upgrade() {
    two_new_names_are_both_listed(true);
}

/// A group type of the network that was for the groups of two types, which an
/// older copy of the script gave two names, can have one of them only: the script
/// stops, names both and changes nothing. For the name `profile`, which no older
/// copy knew, it says that the rename of `translation` comes first.
#[test]
fn a_group_type_of_types_with_two_new_names_is_not_given_to_one() {
    run_test(async {
        for (old, before, says) in [
            (
                "translation",
                TRANSLATIONS,
                "Types renamed to several names",
            ),
            ("profile", PROFILES, "Put that right first"),
        ] {
            let (scratch, one, two) = two_sites(before).await;
            let db = scratch.pool();
            run(db, &a_group_type(None, old, "page")).await;
            for (site, name) in [(one, "people"), (two, "members")] {
                run(db, &a_type(Some(site), name)).await;
                run(db, &a_group(site, name, "page")).await;
            }
            let open = texts(db, &check_query(old)).await.join("\n");
            for name in [old, "people", "members"] {
                assert!(open.contains(name), "{name}: {open}");
            }
            let was = all_of_it(db).await;
            for (new, site) in [("people", "one"), ("members", "two"), ("people", "")] {
                let (told, hint) = refusal(db, &rename(old, new, site)).await;
                for name in [
                    "\"people\" of the site \"one\"",
                    "\"members\" of the site \"two\"",
                ] {
                    assert!(told.contains(name), "{told}");
                }
                assert!(hint.contains(says), "{hint}");
                assert_eq!(all_of_it(db).await, was, "nothing is changed");
            }
        }
    });
}

/// The message and the hint with which the database `db` refuses `sql`.
async fn refusal(db: &PgPool, sql: &str) -> (String, String) {
    use sqlx::Connection;
    let mut own = sqlx::PgConnection::connect_with(&db.connect_options())
        .await
        .unwrap();
    let error = sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_string()))
        .execute(&mut own)
        .await
        .expect_err("a refusal");
    let _ = own.close().await;
    let error = error.into_database_error().expect("the database's");
    let error = error.downcast_ref::<sqlx::postgres::PgDatabaseError>();
    (
        error.message().to_string(),
        error.hint().unwrap_or_default().to_string(),
    )
}

/// Three sites whose types an older copy of the script gave three names, done as
/// the notes say: the script that copies for every name but one, and the rename for
/// the last. Each name has the group type and its place on both lists that had the
/// old one, whichever groups hold something, if any do, and whichever name is last.
/// After the upgrade each site has group types of its own: the rename does it for each
/// site, and the script that copies says so.
#[test]
fn types_with_several_new_names_each_have_what_the_old_one_had() {
    const EACH: [&str; 3] = ["members", "people", "staff"];
    run_test(async {
        for (filled, last, upgraded) in [
            (&EACH[..], 0, false),
            (&EACH[..1], 1, false),
            (&EACH[..1], 0, true),
            (&[], 2, false),
        ] {
            let what = format!("filled: {filled:?}, last: {last}, upgraded: {upgraded}");
            let (scratch, one, two) = two_sites(TRANSLATIONS).await;
            let db = scratch.pool();
            let three = Uuid::now_v7();
            run(
                db,
                &format!(
                    "INSERT INTO tenant (id, name, machine_name) \
                     VALUES ('{three}', 'Three', 'three')"
                ),
            )
            .await;
            // What the older copy left: the types renamed, no group type with them.
            for list in ["club", "team"] {
                run(db, &a_type(None, list)).await;
                run(db, &a_group_type(None, list, "translation")).await;
            }
            run(db, &a_group_type(None, "translation", "page")).await;
            let sites = [("one", one), ("two", two), ("three", three)];
            for (name, (_, site)) in EACH.into_iter().zip(sites) {
                run(db, &a_type(Some(site), name)).await;
                if filled.contains(&name) {
                    run(db, &a_group(site, name, "page")).await;
                    run(db, &a_group(site, "club", name)).await;
                }
            }

            if upgraded {
                migrate(db, None).await.expect("the upgrade");
                let told = attempt(db, &copy_for("people")).await.expect_err("no copy");
                assert!(told.contains("rename-translation-type.sql"), "{told}");
                for (name, (site, id)) in EACH.into_iter().zip(sites) {
                    run(db, &rename("translation", name, site)).await;
                    let own = format!(
                        "SELECT machine_name FROM group_type WHERE tenant_id = '{id}' ORDER BY 1"
                    );
                    let mut expected = ["club", "team", name];
                    expected.sort_unstable();
                    assert_eq!(texts(db, &own).await, expected, "{what}");
                    assert_eq!(listed_on(db, id).await, [name], "{what}");
                }
                let open = texts(db, &check_query("translation")).await;
                assert!(open.is_empty(), "{what}: {open:?}");
                continue;
            }
            for (at, name) in EACH.into_iter().enumerate() {
                if at != last {
                    run(db, &copy_for(name)).await;
                }
            }
            run(db, &rename("translation", EACH[last], sites[last].0)).await;

            assert!(
                texts(db, &check_query("translation")).await.is_empty(),
                "{what}"
            );
            let group_types = "SELECT machine_name FROM group_type \
                               WHERE machine_name NOT IN ('club', 'team') ORDER BY 1";
            assert_eq!(texts(db, group_types).await, EACH, "{what}");
            for list in ["club", "team"] {
                let on = texts(db, &LISTED.replace("club", list)).await;
                assert_eq!(on, EACH, "{list}, {what}");
            }
        }
    });
}

/// One site was renamed by the earlier script and its groups are empty, the other
/// still has its type `translation`: the notes have the first copied before the
/// second is renamed, or nothing would give the first its group type any more. A
/// name that was forgotten is given it from the name the rename gave last.
#[test]
fn a_site_renamed_before_the_others_keeps_its_group_type() {
    run_test(async {
        let (scratch, one, two) = two_sites(TRANSLATIONS).await;
        let db = scratch.pool();
        run(db, &a_group_type(None, "translation", "page")).await;
        run(db, &a_group_type(None, "club", "translation")).await;
        for (site, name) in [(one, "people"), (one, "staff"), (two, "translation")] {
            run(db, &a_type(Some(site), name)).await;
        }
        run(db, &a_group(two, "translation", "page")).await;
        run(db, &copy_for("people")).await;
        run(db, &rename("translation", "members", "two")).await;
        let group_types = "SELECT machine_name FROM group_type ORDER BY 1";
        assert_eq!(texts(db, group_types).await, ["club", "members", "people"]);
        assert_eq!(texts(db, LISTED).await, ["members", "people"]);
        assert!(texts(db, &check_query("translation")).await.is_empty());

        let later = copy_for("staff").replace("copy.old = 'translation'", "copy.old = 'members'");
        run(db, &later).await;
        assert_eq!(
            texts(db, group_types).await,
            ["club", "members", "people", "staff"]
        );
        assert_eq!(texts(db, LISTED).await, ["members", "people", "staff"]);
    });
}

/// Two sites still have a type `translation` beside one renamed before: neither can
/// have the group type of the network alone, and the script says what can be done,
/// which gives both one name.
#[test]
fn types_left_on_several_sites_are_renamed_at_once() {
    run_test(async {
        let (scratch, one, two) = two_sites(TRANSLATIONS).await;
        let db = scratch.pool();
        run(db, &a_group_type(None, "translation", "page")).await;
        for site in [one, two] {
            run(db, &a_type(Some(site), "translation")).await;
            run(db, &a_group(site, "translation", "page")).await;
        }
        run(db, &a_type(Some(one), "people")).await;
        run(db, &copy_for("people")).await;
        let (_, hint) = refusal(db, &rename("translation", "members", "two")).await;
        assert!(hint.contains("nothing between the quotes"), "{hint}");
        run(db, &rename("translation", "members", "")).await;
        let types = "SELECT type FROM site_item_type ORDER BY tenant_id, type";
        assert_eq!(texts(db, types).await, ["members", "people", "members"]);
        let groups = "SELECT DISTINCT type FROM item WHERE type <> 'page'";
        assert_eq!(texts(db, groups).await, ["members"]);
        let group_types = "SELECT machine_name FROM group_type ORDER BY 1";
        assert_eq!(texts(db, group_types).await, ["members", "people"]);
        assert!(texts(db, &check_query("translation")).await.is_empty());
    });
}

/// A site whose type got another name than the rest keeps its own group type, and
/// its own list, for that name when the rest are done at once: the query goes on
/// printing it until the script is run for the site.
#[test]
fn a_sites_own_group_type_does_not_go_with_the_types_of_others() {
    for filled in [false, true] {
        run_test(async move {
            let (scratch, one, two) = two_sites(TRANSLATIONS).await;
            let db = scratch.pool();
            run(db, &a_group_type(None, "club", "translation")).await;
            run(db, &a_group_type(Some(one), "translation", "page")).await;
            run(db, &a_group_type(Some(one), "team", "translation")).await;
            run(db, &a_type(Some(one), "people")).await;
            run(db, &a_type(Some(two), "members")).await;
            if filled {
                run(db, &a_group(one, "people", "page")).await;
            }
            run(db, &copy_for("people")).await;
            run(db, &rename("translation", "members", "")).await;
            let open = texts(db, &check_query("translation")).await.join("\n");
            assert!(open.contains("translation"), "{open}");
            run(db, &rename("translation", "people", "one")).await;
            let group_types = "SELECT machine_name FROM group_type ORDER BY 1";
            assert_eq!(texts(db, group_types).await, ["club", "people", "team"]);
            assert_eq!(texts(db, LISTED).await, ["members", "people"]);
            let team = texts(db, &LISTED.replace("club", "team")).await;
            assert_eq!(team, ["people"]);
            assert!(texts(db, &check_query("translation")).await.is_empty());
        });
    }
}

/// Where a site has a group type of the new name for itself, the network can have
/// none: the other sites with the type each get a copy, and that site keeps its own.
#[test]
fn a_copy_leaves_a_sites_own_group_type_of_the_name() {
    run_test(async {
        let (scratch, one, two) = two_sites(TRANSLATIONS).await;
        let db = scratch.pool();
        run(db, &a_group_type(None, "translation", "page")).await;
        run(db, &a_group_type(None, "club", "translation")).await;
        run(db, &a_group_type(Some(two), "people", "tile_like")).await;
        for site in [one, two] {
            run(db, &a_type(Some(site), "people")).await;
            run(db, &a_group(site, "people", "page")).await;
        }
        run(db, &a_type(Some(one), "members")).await;
        run(db, &copy_for("people")).await;
        let (told, _) = refusal(db, &copy_for("people")).await;
        assert!(told.contains("for itself has one"), "{told}");
        run(db, &rename("translation", "members", "one")).await;
        let held = "SELECT t.machine_name || ' ' || (g.config #>> '{content_types,0,item_type}') \
                    FROM group_type g JOIN tenant t ON t.id = g.tenant_id \
                    WHERE g.machine_name = 'people' ORDER BY 1";
        assert_eq!(texts(db, held).await, ["one page", "two tile_like"]);
        assert_eq!(texts(db, LISTED).await, ["members", "people"]);

        // Copied from a name that is gone, it does not say that every site has one.
        run(
            db,
            "DELETE FROM group_type WHERE machine_name = 'people' \
                 AND tenant_id = (SELECT id FROM tenant WHERE machine_name = 'one')",
        )
        .await;
        let (told, _) = refusal(db, &copy_for("people")).await;
        assert!(told.contains("no group type of the network has"), "{told}");
    });
}

/// Only a group type of the network governs the main site. Where a site has the name
/// for itself, the other sites get a copy and the main site gets none, which the
/// kernel would not read. Where the main site has groups of the type, the script
/// stops before it copies, and what it says to do gives every group its rules.
#[test]
fn the_main_site_is_given_no_group_type_of_a_sites_own() {
    for filled in [false, true] {
        run_test(async move {
            let (scratch, one, two) = two_sites(TRANSLATIONS).await;
            let db = scratch.pool();
            run(db, &a_group_type(None, "translation", "page")).await;
            run(db, &a_group_type(Some(two), "people", "page")).await;
            run(db, &a_type(None, "people")).await;
            run(db, &a_type(Some(one), "members")).await;
            for site in [one, two] {
                run(db, &a_group(site, "people", "page")).await;
            }
            let held = "SELECT COALESCE(t.machine_name, 'network') FROM group_type g \
                        LEFT JOIN tenant t ON t.id = g.tenant_id \
                        WHERE g.machine_name = 'people' ORDER BY 1";
            if filled {
                run(db, &a_group(DEFAULT_TENANT_ID, "people", "page")).await;
                let was = all_of_it(db).await;
                let (told, hint) = refusal(db, &copy_for("people")).await;
                assert!(told.contains("the main site can have none"), "{told}");
                assert!(hint.contains("delete those rows"), "{hint}");
                assert_eq!(all_of_it(db).await, was, "nothing is changed");
                run(db, "DELETE FROM group_type WHERE machine_name = 'people'").await;
                run(db, &copy_for("people")).await;
                assert_eq!(texts(db, held).await, ["network"]);
            } else {
                run(db, &copy_for("people")).await;
                assert_eq!(texts(db, held).await, ["one", "two"]);
            }
            run(db, &rename("translation", "members", "one")).await;
            assert!(texts(db, &check_query("translation")).await.is_empty());
        });
    }
}

/// A site's own group type `profile` beside no type of the name goes with a rename
/// for every site, or the upgrade would stop at it.
#[test]
fn a_group_type_with_no_type_goes_with_a_rename_for_every_site() {
    run_test(async {
        let (scratch, one, two) = two_sites(PROFILES).await;
        let db = scratch.pool();
        run(db, &a_type(Some(one), "profile")).await;
        run(db, &a_group_type(Some(two), "profile", "page")).await;
        run(db, &rename("profile", "members", "")).await;
        let group_types = "SELECT machine_name FROM group_type ORDER BY 1";
        assert_eq!(texts(db, group_types).await, ["members"]);
        assert!(texts(db, &check_query("profile")).await.is_empty());
        migrate(db, None).await.expect("the upgrade");
    });
}

/// The script that copies takes no name that would leave groups without rules
/// unnoticed: one no type has, and the kernel's own. Nor does it do a thing twice,
/// or where nothing has the old name.
#[test]
fn a_group_type_is_copied_for_a_type_there_is_and_once() {
    run_test(async {
        let (scratch, one, _) = two_sites(TRANSLATIONS).await;
        let db = scratch.pool();
        run(db, &a_type(Some(one), "members")).await;
        let none = "no group type of the network";
        let refused = async |name: &str, says: &str| {
            let was = all_of_it(db).await;
            let told = attempt(db, &copy_for(name)).await.expect_err("no copy");
            assert!(told.contains(says), "{name}: {told}");
            assert_eq!(all_of_it(db).await, was, "{name}: nothing is changed");
        };
        refused("members", none).await;
        run(db, &a_group_type(None, "translation", "page")).await;
        for name in ["memebers", "comment", "Members"] {
            refused(name, "no site has a type of its own").await;
        }
        for name in ["translation", "profile"] {
            refused(name, "the kernel's own").await;
        }
        run(db, &copy_for("members")).await;
        refused("members", none).await;
    });
}

/// The three lines are edited by hand, or by replacing them: nothing else in the
/// script has their text.
#[test]
fn the_scripts_own_words_hold_no_line_to_edit() {
    let path = common::project_root().join("scripts/upgrade/rename-translation-type.sql");
    let script = std::fs::read_to_string(path).unwrap();
    for line in ["rename.old =", "rename.new =", "rename.site ="] {
        assert_eq!(script.matches(line).count(), 1, "{line}");
    }
}

/// On 0.107.0, the first release the notes give the script for, whose types have
/// no kind yet: the query and the script both run.
#[test]
fn the_script_works_on_the_first_release_it_is_for() {
    run_test(async {
        let (scratch, one, _) = two_sites("_item_kinds.sql").await;
        let db = scratch.pool();
        for (site, new, of) in [(Some(one), "people", "one"), (None, "rooms", "")] {
            for old in ["profile", "translation"] {
                let no_kind = a_type(site, old)
                    .replace(", kind)", ")")
                    .replace(", 'content')", ")");
                run(db, &no_kind).await;
                run(db, &a_group_type(site, old, "page")).await;
                assert!(!texts(db, &check_query(old)).await.is_empty(), "{old}");
                run(db, &rename(old, &format!("{new}_{old}"), of)).await;
                assert!(texts(db, &check_query(old)).await.is_empty(), "{old}");
            }
        }
    });
}

/// While the upgrade runs, a server of the build before it stores proposals too. One
/// about a profile is marked as such whether it came before the column or after, and
/// goes with the profile; one about a post is neither.
#[test]
fn a_proposal_the_build_before_stored_is_marked() {
    run_test(async {
        let before = version_of("_tool_proposal_profile.sql");
        let scratch = the_kernel_before("bg11p14_pro", before).await;
        let db = scratch.pool();
        let person = Uuid::now_v7();
        sqlx::query("INSERT INTO users (id, name, pass, mail) VALUES ($1, 'ada', 'x', 'a@b.test')")
            .bind(person)
            .execute(db)
            .await
            .unwrap();
        sqlx::query("SELECT create_profiles(ARRAY[$1]::uuid[])")
            .bind(person)
            .execute(db)
            .await
            .unwrap();
        let profile: Uuid =
            sqlx::query_scalar("SELECT id FROM item WHERE author_id = $1 AND kind = 4")
                .bind(person)
                .fetch_one(db)
                .await
                .unwrap();
        // Its translation, as the kernel writes one.
        sqlx::query("INSERT INTO language (id, label) VALUES ('it', 'Italiano')")
            .execute(db)
            .await
            .unwrap();
        let translation = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, status, created, changed, stage_id, \
                 language, tenant_id, host_id) \
             SELECT $1, 'translation', 'Ada', author_id, 1, 1, 1, stage_id, 'it', tenant_id, id \
             FROM item WHERE id = $2",
        )
        .bind(translation)
        .bind(profile)
        .execute(db)
        .await
        .unwrap();
        let store = |id: String| async move {
            // As a restore of the table alone does: no table is found by its bare name.
            let mut tx = db.begin().await.unwrap();
            sqlx::query("SELECT set_config('search_path', '', true)")
                .execute(&mut *tx)
                .await
                .unwrap();
            sqlx::query(
                "INSERT INTO public.tool_proposal (id, tool, input, user_id, credential_kind, \
                     channel, summary, effect, created, expires) \
                 VALUES (gen_random_uuid(), 'item_update', jsonb_build_object('id', $1::text), \
                         $2, 'session', 'api', 'x', 'write', 1, 9999999999)",
            )
            .bind(id)
            .bind(person)
            .execute(&mut *tx)
            .await
            .expect("the build before stores it");
            tx.commit().await.unwrap();
        };
        let all = || async {
            store(profile.to_string()).await;
            store(profile.to_string().to_uppercase()).await;
            store(translation.to_string()).await;
            store(Uuid::now_v7().to_string()).await;
            store("no id".to_owned()).await;
        };
        let marked = || async {
            sqlx::query_as::<_, (i64, i64)>(
                "SELECT count(*) FILTER (WHERE profile_id = $1), count(*) FROM tool_proposal",
            )
            .bind(profile)
            .fetch_one(db)
            .await
            .unwrap()
        };
        all().await;
        migrate(db, None).await.expect("the upgrade goes on");
        assert_eq!(marked().await, (3, 5));
        all().await;
        assert_eq!(marked().await, (6, 10));
        sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(profile)
            .execute(db)
            .await
            .unwrap();
        assert_eq!(marked().await, (0, 4));
    });
}
