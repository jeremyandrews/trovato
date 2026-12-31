#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The upgrade that gives every account a profile item (BG11 part 14): it stops at
//! an item type or a group type of the name `profile`, and the script `UPGRADING.md`
//! names renames it with its items, its copies and its groups. Each test migrates a
//! scratch database of its own.
//!
//! Requires Postgres and Redis.

mod common;
#[path = "common/profiles.rs"]
mod profiles;

use std::sync::Arc;

use common::run_test;
use profiles::{SHIPPED, on, one_profile, profile_type};
use serde_json::{Value, json};
use sqlx::PgPool;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

/// Run the kernel's migrations, those before `limit` alone when given one, as
/// `trovato migrate` does: on a connection of its own.
async fn migrate(db: &PgPool, limit: Option<i64>) -> Result<(), sqlx::migrate::MigrateError> {
    let dir = common::project_root().join("crates/kernel/migrations");
    let mut migrator = sqlx::migrate::Migrator::new(dir.as_path()).await?;
    if let Some(limit) = limit {
        let before = migrator.migrations.iter().filter(|m| m.version < limit);
        migrator.migrations = before.cloned().collect();
    }
    let own = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with((*db.connect_options()).clone())
        .await?;
    let done = migrator.run(&own).await;
    own.close().await;
    done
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
            let scratch = trovato_test_utils::ScratchDb::create(label).await;
            let db = scratch.pool();
            migrate(db, Some(version)).await.expect("the kernel before");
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
                let scratch = trovato_test_utils::ScratchDb::create("bg11p14_ren").await;
                let db = scratch.pool();
                migrate(db, Some(before)).await.expect("the kernel before");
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
        let scratch = trovato_test_utils::ScratchDb::create("bg11p14_left").await;
        let db = scratch.pool();
        migrate(db, Some(version_of("_profile_items_type_and_rules.sql")))
            .await
            .expect("the kernel before");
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
        let scratch = trovato_test_utils::ScratchDb::create("bg11p14_copies").await;
        let db = scratch.pool();
        migrate(db, Some(version_of("_profile_items_type_and_rules.sql")))
            .await
            .expect("the kernel before");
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
