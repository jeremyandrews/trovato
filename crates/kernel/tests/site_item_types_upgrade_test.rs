#![allow(clippy::unwrap_used, clippy::expect_used)]
//! What a start does with the item types of every site (hosted tenancy part S5,
//! `docs/design/hosted-tenancy.md`, "What S5 built"): the first start after the
//! upgrade gives each site what it read before, whatever an earlier release or
//! an older plugin left stored, and a plugin's declaration reaches every copy
//! that is the plugin's.
//!
//! Each test has a server and a database of its own. Requires Postgres and
//! Redis.

mod common;
#[path = "common/install.rs"]
mod install;

use std::path::Path;

use install::Install;
use serde_json::{Value, json};
use sqlx::PgPool;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::models::{CreateItemType, ItemType};
use trovato_kernel::tenant_scope::{self, Scope};
use uuid::Uuid;

/// The migration of this part, by its description.
const MIGRATION: &str = "incompatible_item_types_per_site";

fn scope_of(tenant: Uuid) -> Scope {
    Scope {
        tenant,
        network_host: tenant == DEFAULT_TENANT_ID,
    }
}

fn text_field(name: &str, label: &str) -> Value {
    json!({
        "field_name": name, "field_type": { "Text": { "max_length": null } },
        "label": label, "required": false, "cardinality": 1, "settings": {},
        "personal_data": false,
    })
}

impl Install {
    /// Every type `tenant` reads, by name, whole but for a plugin's record.
    async fn types_of(&self, tenant: Uuid) -> std::collections::BTreeMap<String, Value> {
        tenant_scope::scope(scope_of(tenant), ItemType::list(self.db.pool()))
            .await
            .unwrap()
            .into_iter()
            .map(|mut t| {
                trovato_kernel::content::declared::strip_type_settings(&mut t.settings);
                (t.type_name.clone(), serde_json::to_value(t).unwrap())
            })
            .collect()
    }

    async fn rows(&self, sql: &'static str) -> Vec<Value> {
        sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT to_jsonb(q) FROM ({sql}) q"
        )))
        .fetch_all(self.db.pool())
        .await
        .unwrap()
    }
}

/// A tenant row, a site without the service's roles and domain.
async fn bare_site(pool: &PgPool, name: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO tenant (id, name, machine_name, created) VALUES ($1, $2, $2, 1)")
        .bind(id)
        .bind(name)
        .execute(pool)
        .await
        .expect("a site");
    id
}

async fn bare_item(pool: &PgPool, tenant: Uuid, kind: &str, title: &str, fields: Value) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO item (id, type, title, author_id, status, created, changed, fields, tenant_id, item_group_id, stage_id) \
         VALUES ($1, $2, $3, $4, 1, 1, 1, $5, $6, $1, $7)",
    )
    .bind(id)
    .bind(kind)
    .bind(title)
    .bind(Uuid::nil())
    .bind(fields)
    .bind(tenant)
    .bind(LIVE_STAGE_ID)
    .execute(pool)
    .await
    .unwrap_or_else(|e| panic!("an item of {kind}: {e}"));
    id
}

fn recipe(fields: &[&str]) -> Value {
    json!([{
        "machine_name": "s5_recipe", "label": "Recipe", "description": "Something to cook",
        "fields": fields.iter().map(|f| text_field(f, f)).collect::<Vec<_>>(),
    }])
}

/// A field a plugin declares later reaches a site's changed copy, which keeps
/// the site's changes, and a site that changed nothing; a type a site wrote
/// itself under the plugin's name takes nothing from it.
#[tokio::test(flavor = "multi_thread")]
async fn a_plugins_new_field_reaches_each_sites_copy() {
    let install =
        Install::on(common::migrated_db::migrated_scratch_file_copy("bg57s5_fields").await);
    let pool = install.db.pool().clone();
    let (changed, plain, wrote) = (
        bare_site(&pool, "changed").await,
        bare_site(&pool, "plain").await,
        bare_site(&pool, "wrote").await,
    );
    // Before the plugin comes.
    tenant_scope::scope(
        scope_of(wrote),
        ItemType::import_replace(
            &pool,
            CreateItemType {
                type_name: "s5_recipe".to_string(),
                label: "Prescription".to_string(),
                description: None,
                has_title: Some(true),
                title_label: None,
                plugin: "core".to_string(),
                settings: Some(json!({ "fields": [text_field("dose", "Dose")] })),
                kind: "content".to_string(),
            },
        ),
    )
    .await
    .expect("a site writes a type of the plugin's name");
    install.cookbook(&recipe(&["steps"]));
    let state = install.start().await;
    tenant_scope::scope(scope_of(changed), async {
        state
            .content_types()
            .update("s5_recipe", "Our recipe", None, json!({}))
            .await
            .expect("the site changes the plugin's type");
        state
            .content_types()
            .add_field("s5_recipe", "ours", "Ours", "text")
            .await
            .expect("the site adds a field");
    })
    .await;
    drop(state);

    install.cookbook(&recipe(&["steps", "minutes"]));
    let state = install.start().await;
    for (tenant, label, fields) in [
        (changed, "Our recipe", vec!["steps", "ours", "minutes"]),
        (plain, "Recipe", vec!["steps", "minutes"]),
        (wrote, "Prescription", vec!["dose"]),
    ] {
        let seen = tenant_scope::scope(scope_of(tenant), async {
            state.content_types().get("s5_recipe")
        })
        .await
        .expect("the site has the type");
        assert_eq!(seen.label, label);
        assert_eq!(
            seen.fields
                .iter()
                .map(|f| f.field_name.as_str())
                .collect::<Vec<_>>(),
            fields,
            "{label}"
        );
    }
}

/// Migrate `pool` to just before the migration of this part.
async fn migrate_to_before(pool: &PgPool) {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
    let mut migrator = sqlx::migrate::Migrator::new(dir.as_path()).await.unwrap();
    let first = migrator
        .migrations
        .iter()
        .find(|m| m.description.replace(' ', "_") == MIGRATION)
        .map(|m| m.version)
        .expect(MIGRATION);
    migrator.migrations = migrator
        .migrations
        .iter()
        .filter(|m| m.version < first)
        .cloned()
        .collect();
    migrator.run(pool).await.expect("migrate to before it");
}

/// What each site read before the upgrade it reads after it, and a second
/// start changes nothing: with a shipped type as shipped, one the operator had
/// changed, one the operator wrote, a site's own, and items of each.
#[tokio::test(flavor = "multi_thread")]
async fn the_upgrade_changes_no_sites_types() {
    let install = Install::on(trovato_test_utils::ScratchDb::create("bg57s5_upgrade").await);
    let pool = install.db.pool().clone();
    migrate_to_before(&pool).await;
    let (one, two) = (bare_site(&pool, "one").await, bare_site(&pool, "two").await);
    // The operator changed `page`, and wrote `event`; site one wrote `diary`.
    sqlx::query(
        "UPDATE item_type SET label = 'House page', settings = jsonb_set(settings, '{fields}', \
           COALESCE(settings -> 'fields', '[]') || $1) WHERE type = 'page'",
    )
    .bind(json!([text_field("strapline", "Strapline")]))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO item_type (type, label, plugin, settings) VALUES ('event', 'Event', 'core', $1)")
        .bind(json!({ "fields": [text_field("place", "Place")] }))
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO site_item_type (tenant_id, type, label, plugin, settings) \
         VALUES ($1, 'diary', 'Diary', 'core', $2)",
    )
    .bind(one)
    .bind(json!({ "fields": [text_field("mood", "Mood")] }))
    .execute(&pool)
    .await
    .unwrap();
    for tenant in [DEFAULT_TENANT_ID, one, two] {
        bare_item(
            &pool,
            tenant,
            "page",
            "Front",
            json!({ "strapline": { "value": "hello" } }),
        )
        .await;
        bare_item(
            &pool,
            tenant,
            "event",
            "Fair",
            json!({ "place": { "value": "square" } }),
        )
        .await;
        bare_item(
            &pool,
            tenant,
            "basic",
            "Tile",
            json!({ "machine_name": "t" }),
        )
        .await;
    }
    bare_item(
        &pool,
        one,
        "diary",
        "Monday",
        json!({ "mood": { "value": "cheerful" } }),
    )
    .await;

    // What the previous release answered: the network's types, and a site's own.
    let old = |tenant: Uuid| {
        let pool = pool.clone();
        async move {
            sqlx::query_as::<_, (String, Value)>(
                "SELECT type::text, jsonb_build_object('type', type, 'label', label, \
                        'description', description, 'has_title', has_title, \
                        'title_label', title_label, 'plugin', plugin, \
                        'settings', COALESCE(settings, '{}'), 'kind', kind) \
                 FROM (SELECT type, label, description, has_title, title_label, plugin, settings, kind \
                       FROM item_type UNION ALL \
                       SELECT type, label, description, has_title, title_label, plugin, settings, 'content' \
                       FROM site_item_type WHERE tenant_id = $1) t",
            )
            .bind(tenant)
            .fetch_all(&pool)
            .await
            .unwrap()
            .into_iter()
            .collect::<std::collections::BTreeMap<String, Value>>()
        }
    };
    const ITEMS: &str = "SELECT id, type, kind, title, fields, tenant_id FROM item ORDER BY id";
    let mut before = Vec::new();
    for tenant in [DEFAULT_TENANT_ID, one, two] {
        before.push((tenant, old(tenant).await));
    }
    let items = install.rows(ITEMS).await;

    trovato_kernel::db::run_migrations(&pool)
        .await
        .expect("the upgrade");
    trovato_kernel::models::SiteConfig::mark_installed(&pool)
        .await
        .unwrap();
    drop(install.start().await);
    for (tenant, types) in &before {
        let mut now = install.types_of(*tenant).await;
        // The one type a later migration ships, which no site read before.
        assert!(now.remove("profile").is_some() && !types.contains_key("profile"));
        assert_eq!(&now, types, "site {tenant}");
    }
    assert_eq!(install.rows(ITEMS).await, items);

    // The operator's edit is each site's own now, and the row as shipped.
    let owned = install
        .rows("SELECT m.machine_name AS site, s.type FROM site_item_type s JOIN tenant m ON m.id = s.tenant_id ORDER BY 1, 2")
        .await;
    let has = |site: &str, name: &str| owned.contains(&json!({ "site": site, "type": name }));
    for site in ["default", "one", "two"] {
        assert!(has(site, "page"), "{site} has no copy of page: {owned:?}");
        for shipped in ["basic", "profile"] {
            assert!(
                !has(site, shipped),
                "an unedited type was copied: {shipped}"
            );
        }
    }
    assert!(has("one", "event") && has("two", "event") && !has("default", "event"));
    let label: String = sqlx::query_scalar("SELECT label FROM item_type WHERE type = 'page'")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_ne!(label, "House page", "the shipped row still holds the edit");

    // A second start changes nothing.
    const TYPES: &str = "SELECT 'n' AS k, to_jsonb(t) AS v FROM item_type t \
         UNION ALL SELECT 's', to_jsonb(s) FROM site_item_type s \
         UNION ALL SELECT 'o', to_jsonb(o) FROM template_origin o ORDER BY 1, 2";
    let stored = install.rows(TYPES).await;
    drop(install.start().await);
    assert_eq!(install.rows(TYPES).await, stored);
}

/// The upgrade of `install`: its migration and the first start.
async fn upgrade(install: &Install) -> trovato_kernel::state::AppState {
    trovato_kernel::db::run_migrations(install.db.pool())
        .await
        .expect("the upgrade");
    trovato_kernel::models::SiteConfig::mark_installed(install.db.pool())
        .await
        .unwrap();
    install.start().await
}

/// A type an earlier release stored on the network, of the plugin `plugin`.
async fn stored_type(pool: &PgPool, name: &str, label: &str, plugin: &str, settings: &Value) {
    sqlx::query(
        "INSERT INTO item_type (type, label, description, plugin, settings, title_label) \
         VALUES ($1, $2, 'Something to cook', $3, $4, 'Title')",
    )
    .bind(name)
    .bind(label)
    .bind(plugin)
    .bind(settings)
    .execute(pool)
    .await
    .unwrap();
}

/// The sites with a row of their own for `name`, by machine name.
async fn owners(pool: &PgPool, name: &str) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT m.machine_name FROM site_item_type s JOIN tenant m ON m.id = s.tenant_id \
         WHERE s.type = $1 ORDER BY 1",
    )
    .bind(name)
    .fetch_all(pool)
    .await
    .unwrap()
}

/// The shared row of `name`: whether it is a template, its plugin and its fields.
async fn shared(pool: &PgPool, name: &str) -> (bool, String, Vec<String>) {
    let row = ItemType::find_shared(pool, name)
        .await
        .unwrap()
        .unwrap_or_else(|| panic!("no shared row of {name}"));
    let fields = field_names(&row.item_type.settings);
    (row.template, row.item_type.plugin, fields)
}

fn field_names(settings: &Value) -> Vec<String> {
    settings["fields"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|f| f["field_name"].as_str().unwrap().to_string())
        .collect()
}

/// The settings an earlier start stored of `types`' one type.
fn declared_settings(types: &Value) -> Value {
    let def = serde_json::from_value(types[0].clone()).unwrap();
    trovato_kernel::content::declared::new_type_settings(&def)
}

/// An operator's own `landing_page` is not the page builder's, though the plugin
/// is enabled and declares one: it stays the operator's, on every site, over two
/// starts, and never gets the plugin's required field.
#[tokio::test(flavor = "multi_thread")]
async fn an_operators_landing_page_stays_the_operators() {
    let install = Install::on(trovato_test_utils::ScratchDb::create("bg57s5_landing").await);
    let pool = install.db.pool().clone();
    migrate_to_before(&pool).await;
    bare_site(&pool, "one").await;
    let settings = json!({ "fields": [text_field("slogan", "Slogan")] });
    stored_type(&pool, "landing_page", "Our landing", "core", &settings).await;
    let mut layout = text_field("layout", "Layout");
    layout["required"] = json!(true);
    install.plugin(
        "trovato_page_builder",
        &json!([{
            "machine_name": "landing_page", "label": "Landing page",
            "description": "A page you compose from sections with the page builder.",
            "fields": [layout],
        }]),
    );
    drop(upgrade(&install).await);
    for start in ["first", "second"] {
        assert_eq!(
            shared(&pool, "landing_page").await,
            (true, "core".to_string(), vec!["slogan".to_string()]),
            "after the {start} start"
        );
        let copies: Vec<(String, String, Value)> = sqlx::query_as(
            "SELECT m.machine_name, s.plugin::text, s.settings FROM site_item_type s \
             JOIN tenant m ON m.id = s.tenant_id WHERE s.type = 'landing_page'",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            copies,
            [("one".to_string(), "core".to_string(), settings.clone())],
            "after the {start} start"
        );
        drop(install.start().await);
    }
}

/// The `page` type of a site installed before new sites got the rich text editor
/// is nobody's edit: no site gets a copy, and the type stays as it was.
#[tokio::test(flavor = "multi_thread")]
async fn a_page_type_an_earlier_release_shipped_is_no_edit() {
    let install = Install::on(trovato_test_utils::ScratchDb::create("bg57s5_page").await);
    let pool = install.db.pool().clone();
    migrate_to_before(&pool).await;
    bare_site(&pool, "one").await;
    let stored = install
        .rows("SELECT label, settings FROM item_type WHERE type = 'page'")
        .await;
    assert!(
        !stored[0].to_string().contains("editor"),
        "the migrations give the page type an editor, so this shows nothing"
    );
    drop(upgrade(&install).await);
    let copies: Vec<String> = sqlx::query_scalar("SELECT type::text FROM site_item_type")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert!(copies.is_empty(), "an unedited type was copied: {copies:?}");
    assert_eq!(
        install
            .rows("SELECT label, settings FROM item_type WHERE type = 'page'")
            .await,
        stored
    );
}

/// A plugin's type stored by an older version of it is nobody's edit: neither the
/// order of the fields, nor one the plugin no longer declares, nor a plugin that
/// is disabled and shipped another version makes copies. A changed label does.
#[tokio::test(flavor = "multi_thread")]
async fn a_plugins_type_of_an_older_version_is_no_edit() {
    let install = Install::on(trovato_test_utils::ScratchDb::create("bg57s5_older").await);
    let pool = install.db.pool().clone();
    migrate_to_before(&pool).await;
    bare_site(&pool, "one").await;
    let old = declared_settings(&recipe(&["serves", "steps"]));
    stored_type(&pool, "s5_recipe", "Recipe", "cookbook", &old).await;
    stored_type(&pool, "s5_stew", "Our stew", "cookbook", &old).await;
    // A field somebody added is an edit, whatever the plugin leaves behind.
    let mut added = old.clone();
    added["fields"]
        .as_array_mut()
        .unwrap()
        .push(text_field("ours", "Ours"));
    stored_type(&pool, "s5_soup", "Recipe", "cookbook", &added).await;
    // `trovato_blog` is disabled, and stored its type before it had tags.
    let blog = declared_settings(&json!([{
        "machine_name": "blog", "label": "Blog", "description": "Something to cook",
        "fields": [text_field("field_body", "Body")],
    }]));
    stored_type(&pool, "blog", "Blog", "trovato_blog", &blog).await;
    // And one whose plugin is known and gone.
    sqlx::query(
        "INSERT INTO plugin_status (name, status, version, installed_at, updated_at) \
         VALUES ('bakery', 0, '1.0.0', 1, 1)",
    )
    .execute(&pool)
    .await
    .unwrap();
    stored_type(&pool, "s5_bread", "Our bread", "bakery", &old).await;

    let types = |fields: &[&str]| {
        let recipe = recipe(fields)[0].clone();
        let named = |name: &str| {
            let mut one = recipe.clone();
            one["machine_name"] = json!(name);
            one
        };
        json!([named("s5_recipe"), named("s5_stew"), named("s5_soup")])
    };
    install.cookbook(&types(&["minutes", "steps"]));
    drop(upgrade(&install).await);

    for name in ["s5_recipe", "blog", "s5_bread"] {
        assert_eq!(
            owners(&pool, name).await,
            Vec::<String>::new(),
            "an unedited {name} was copied"
        );
        assert!(!shared(&pool, name).await.0, "{name} is a template");
    }
    assert_eq!(
        shared(&pool, "s5_recipe").await.2,
        ["serves", "steps", "minutes"],
        "the fields a site read are still there"
    );
    for name in ["s5_stew", "s5_soup"] {
        assert_eq!(owners(&pool, name).await, ["default", "one"], "{name}");
        assert_eq!(shared(&pool, name).await.2, ["minutes", "steps"], "{name}");
    }
}

/// The words of a text a site's own type limits to see leave the search of its
/// items within the first start, with no job left to do it.
#[tokio::test(flavor = "multi_thread")]
async fn a_limited_text_is_out_of_the_search_after_the_first_start() {
    let install = Install::on(trovato_test_utils::ScratchDb::create("bg57s5_limited").await);
    let pool = install.db.pool().clone();
    migrate_to_before(&pool).await;
    let one = bare_site(&pool, "one").await;
    let mut hidden = text_field("body", "Body");
    hidden["settings"] = json!({ "access": { "view": true, "edit": true } });
    for (name, body) in [("secrets", hidden), ("notes", text_field("body", "Body"))] {
        sqlx::query(
            "INSERT INTO site_item_type (tenant_id, type, label, plugin, settings) \
             VALUES ($1, $2, $2, 'core', $3)",
        )
        .bind(one)
        .bind(name)
        .bind(json!({ "fields": [body] }))
        .execute(&pool)
        .await
        .unwrap();
        bare_item(
            &pool,
            one,
            name,
            "Marmalade",
            json!({ "body": { "value": "vinegar" } }),
        )
        .await;
    }
    let found = async |words: &str| -> Vec<String> {
        sqlx::query_scalar(
            "SELECT type::text FROM item \
             WHERE search_vector @@ plainto_tsquery('english', $1) ORDER BY 1",
        )
        .bind(words)
        .fetch_all(&pool)
        .await
        .unwrap()
    };
    assert_eq!(
        found("vinegar").await,
        ["notes", "secrets"],
        "the release before kept the limited text in the vector"
    );
    drop(upgrade(&install).await);
    assert_eq!(found("vinegar").await, ["notes"]);
    assert_eq!(found("marmalade").await, ["notes", "secrets"]);
    let queued: Vec<String> = sqlx::query_scalar(
        "SELECT payload->>'type' FROM plugin_queue WHERE plugin_name = $1 ORDER BY 1",
    )
    .bind(trovato_kernel::services::catalogue_split::VECTORS_PLUGIN)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(queued, ["notes"], "the rest is a job");
}

/// Of two servers that start together after the upgrade both read each site's own
/// types, the one that found the work done by the other too.
#[tokio::test(flavor = "multi_thread")]
async fn two_servers_starting_together_both_read_the_divided_types() {
    let install = Install::on(trovato_test_utils::ScratchDb::create("bg57s5_two").await);
    let pool = install.db.pool().clone();
    migrate_to_before(&pool).await;
    let one = bare_site(&pool, "one").await;
    let settings = json!({ "fields": [text_field("place", "Place")] });
    stored_type(&pool, "event", "Event", "core", &settings).await;
    trovato_kernel::db::run_migrations(&pool).await.unwrap();
    trovato_kernel::models::SiteConfig::mark_installed(&pool)
        .await
        .unwrap();

    // Both have loaded the types, and wait for their turn to divide them.
    let mut gate = pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(96, 2)")
        .execute(&mut *gate)
        .await
        .unwrap();
    let release = async {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
        loop {
            let waiting: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND classid = 96 \
                 AND objid = 2 AND NOT granted \
                 AND database = (SELECT oid FROM pg_database WHERE datname = current_database())",
            )
            .fetch_one(&mut *gate)
            .await
            .unwrap();
            if waiting == 2 {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "{waiting} servers wait"
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        gate.rollback().await.unwrap();
    };
    let (first, second, ()) = tokio::join!(install.start(), install.start(), release);
    for (server, state) in [("first", first), ("second", second)] {
        tenant_scope::scope(scope_of(one), async {
            let types = state.content_types();
            assert!(types.get("event").is_some(), "{server}");
            assert!(
                types.is_own("event"),
                "the {server} server reads the types as they were before the division"
            );
        })
        .await;
    }
}

/// What `trovato config import` writes on the main site between the migration and
/// the first start is the main site's: no copy is left over a stale template, no
/// other site reads any of it, and a new site is given the changed type.
#[tokio::test(flavor = "multi_thread")]
async fn an_import_before_the_first_start_is_the_main_sites() {
    let install = Install::on(trovato_test_utils::ScratchDb::create("bg57s5_import").await);
    let pool = install.db.pool().clone();
    migrate_to_before(&pool).await;
    let one = bare_site(&pool, "one").await;
    let settings = json!({ "fields": [text_field("place", "Place")] });
    stored_type(&pool, "event", "Event", "core", &settings).await;
    bare_item(
        &pool,
        DEFAULT_TENANT_ID,
        "event",
        "Fair",
        json!({ "place": { "value": "square" } }),
    )
    .await;
    trovato_kernel::db::run_migrations(&pool).await.unwrap();
    trovato_kernel::models::SiteConfig::mark_installed(&pool)
        .await
        .unwrap();
    let import = async |name: &str, label: &str, fields: Vec<Value>| {
        let input = CreateItemType {
            type_name: name.to_string(),
            label: label.to_string(),
            description: None,
            has_title: Some(true),
            title_label: None,
            plugin: "core".to_string(),
            settings: Some(json!({ "fields": fields })),
            kind: "content".to_string(),
        };
        tenant_scope::scope(
            scope_of(DEFAULT_TENANT_ID),
            ItemType::import_replace(&pool, input),
        )
        .await
        .expect("the import");
    };
    let fields = vec![text_field("place", "Place"), text_field("hour", "Hour")];
    import("event", "Happening", fields).await;
    import("fresh", "Fresh", vec![text_field("word", "Word")]).await;
    drop(install.start().await);

    assert_eq!(owners(&pool, "event").await, ["one"]);
    assert_eq!(owners(&pool, "fresh").await, Vec::<String>::new());
    let (template, _, fields) = shared(&pool, "event").await;
    assert!(template);
    assert_eq!(
        fields,
        ["place", "hour"],
        "a new site is given the old type"
    );
    assert!(shared(&pool, "fresh").await.0);
    let seen = install.types_of(one).await;
    assert_eq!(seen["event"]["label"], "Event");
    assert!(!seen.contains_key("fresh"));
    let seen = install.types_of(DEFAULT_TENANT_ID).await;
    assert_eq!(seen["event"]["label"], "Happening");
    assert_eq!(seen["fresh"]["label"], "Fresh");
}

/// A plugin enabled under the name of a template takes the copies no site
/// changed, as it takes the main site's: its fields reach them. A copy a site
/// changed stays the site's.
#[tokio::test(flavor = "multi_thread")]
async fn a_plugin_takes_the_untouched_copies_of_a_template() {
    let install = Install::on(common::migrated_db::migrated_scratch_file_copy("bg57s5_take").await);
    let pool = install.db.pool().clone();
    trovato_kernel::models::SiteConfig::mark_installed(&pool)
        .await
        .unwrap();
    let (untouched, changed) = (
        bare_site(&pool, "untouched").await,
        bare_site(&pool, "changed").await,
    );
    let state = install.start().await;
    state
        .content_types()
        .create(
            "s5_recipe",
            "Our recipe",
            None,
            json!({ "fields": [text_field("dose", "Dose")] }),
        )
        .await
        .expect("the main site writes a type");
    let given = trovato_kernel::services::site_templates::give_item_types(
        &pool,
        &["s5_recipe".to_string()],
    )
    .await
    .unwrap();
    assert_eq!(given, 2);
    state.content_types().reload_from_db().await.unwrap();
    tenant_scope::scope(scope_of(changed), async {
        state
            .content_types()
            .update("s5_recipe", "Prescription", None, json!({}))
            .await
            .expect("a site changes its copy");
    })
    .await;
    drop(state);

    install.cookbook(&recipe(&["steps"]));
    drop(install.start().await);
    for (site, label, fields) in [
        (DEFAULT_TENANT_ID, "Our recipe", vec!["dose", "steps"]),
        (untouched, "Our recipe", vec!["dose", "steps"]),
        (changed, "Prescription", vec!["dose"]),
    ] {
        let seen = &install.types_of(site).await["s5_recipe"];
        assert_eq!(seen["label"], label);
        assert_eq!(field_names(&seen["settings"]), fields, "{label} of {site}");
    }
}

/// A start that merges a plugin's declaration into each site's copy holds the
/// plugin's type and waits for the copies one by one. A site that puts its copy
/// back meanwhile, deletes it, or is deleted, waits for the start, and neither
/// ends in a deadlock.
#[tokio::test(flavor = "multi_thread")]
async fn a_start_and_a_site_that_drops_its_copy_take_turns() {
    let install =
        Install::on(common::migrated_db::migrated_scratch_file_copy("bg57s5_turns").await);
    let pool = install.db.pool().clone();
    install.cookbook(&recipe(&["steps"]));
    drop(install.start().await);
    // The start asks for the copies in the order of the sites.
    let first = bare_site(&pool, "first").await;
    let copy = async |tenant: Uuid| {
        let mut conn = pool.acquire().await.unwrap();
        assert!(
            ItemType::copy_to_site_in(&mut conn, tenant, "s5_recipe")
                .await
                .unwrap()
        );
    };
    copy(first).await;
    let waiting_for = async |pid: i32| -> Option<i32> {
        sqlx::query_scalar(
            "SELECT pid FROM pg_locks \
             WHERE NOT granted AND $1 = ANY (pg_blocking_pids(pid)) LIMIT 1",
        )
        .bind(pid)
        .fetch_optional(&pool)
        .await
        .unwrap()
    };
    let pause = || tokio::time::sleep(std::time::Duration::from_millis(10));
    for (n, what) in ["restore", "delete", "delete the site"]
        .into_iter()
        .enumerate()
    {
        let second = bare_site(&pool, &format!("second{n}")).await;
        copy(second).await;
        let mut held = pool.begin().await.unwrap();
        let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *held)
            .await
            .unwrap();
        sqlx::query("SELECT 1 FROM site_item_type WHERE tenant_id = $1 FOR UPDATE")
            .bind(first)
            .execute(&mut *held)
            .await
            .unwrap();
        let meanwhile = async {
            let starting = loop {
                if let Some(pid) = waiting_for(holder).await {
                    break pid;
                }
                pause().await;
            };
            let db = pool.clone();
            let dropping = tokio::spawn(tenant_scope::scope(scope_of(second), async move {
                match what {
                    "restore" => ItemType::restore(&db, "s5_recipe")
                        .await
                        .map(|lost| lost.is_some()),
                    "delete" => ItemType::delete(&db, "s5_recipe").await,
                    _ => Ok(sqlx::query("DELETE FROM tenant WHERE id = $1")
                        .bind(second)
                        .execute(&db)
                        .await
                        .map(|done| done.rows_affected() > 0)?),
                }
            }));
            while !dropping.is_finished() && waiting_for(starting).await.is_none() {
                pause().await;
            }
            held.rollback().await.unwrap();
            dropping.await.unwrap()
        };
        let field = format!("field{n}");
        install.cookbook(&recipe(&["steps", &field]));
        let (state, dropped) = tokio::join!(install.start(), meanwhile);
        assert!(
            dropped.unwrap_or_else(|e| panic!("{what}: {e:#}")),
            "{what}"
        );
        let seen = tenant_scope::scope(scope_of(first), async {
            state.content_types().get("s5_recipe")
        })
        .await
        .expect("the first site's copy");
        assert!(
            seen.fields.iter().any(|f| f.field_name == field),
            "{what}: the start lost to the site and left the plugin's new field out"
        );
        let left: Vec<Uuid> =
            sqlx::query_scalar("SELECT tenant_id FROM site_item_type WHERE type = 's5_recipe'")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(left, [first], "{what}");
    }
}
