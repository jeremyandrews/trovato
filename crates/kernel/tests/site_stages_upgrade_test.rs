#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! The upgrade that gives every site its own stages (BG57s9): what each site had in a
//! network stage is in a stage of its own after it, reads as it did, and a publish made
//! before it is undone after it.
//!
//! Each test puts rows into a database as the release before left it, and migrates.
//!
//! Requires Postgres and Redis.

mod common;

use common::migrated_db::scratch_db_migrated_before;
use common::{TestApp, run_test};
use serde_json::{Value, json};
use sqlx::PgPool;
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::stage::review::resolution_from;
use trovato_kernel::tenant_scope::{self, Scope};
use uuid::Uuid;

const BEFORE: &str = "site_stages";
const MAIN: Uuid = Uuid::from_u128(0x0193_a5a0_0001_7000_8000_0000_0000_0001);
const LIVE: Uuid = Uuid::from_u128(0x0193_a5a0_0000_7000_8000_0000_0000_0001);

// ---------------------------------------------------------------------------
// A database as it was
// ---------------------------------------------------------------------------

/// A site of the old database, the main one included.
struct Was {
    tenant: Uuid,
    author: Uuid,
}

async fn site(pool: &PgPool, name: &str) -> Was {
    let tenant = if name == "main" { MAIN } else { Uuid::now_v7() };
    if tenant != MAIN {
        sqlx::query(
            "INSERT INTO tenant (id, name, machine_name, status, created) VALUES ($1, $2, $2, true, 1)",
        )
        .bind(tenant)
        .bind(name)
        .execute(pool)
        .await
        .expect("store a site");
        for role in ["owner", "editor"] {
            sqlx::query(
                "INSERT INTO roles (id, name, tenant_id, local_name, machine_name) \
                 VALUES ($1, $2, $3, $4, $4)",
            )
            .bind(Uuid::now_v7())
            .bind(format!("{role} of {name}"))
            .bind(tenant)
            .bind(role)
            .execute(pool)
            .await
            .expect("store a role");
        }
    }
    let author = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO users (id, name, pass, mail, status, tenant_id) VALUES ($1, $2, 'x', $3, 1, $4)",
    )
    .bind(author)
    .bind(format!("author of {name}"))
    .bind(format!("{name}@upgrade.invalid"))
    .bind(tenant)
    .execute(pool)
    .await
    .expect("store an author");
    Was { tenant, author }
}

async fn stage(pool: &PgPool, name: &str, visibility: &str, weight: i16) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO category_tag (id, category_id, label, description, weight, created, changed) \
         VALUES ($1, 'stages', initcap($2), 'What it is for', $3, 5, 6)",
    )
    .bind(id)
    .bind(name)
    .bind(weight)
    .execute(pool)
    .await
    .expect("store a stage");
    sqlx::query("INSERT INTO stage_config (tag_id, machine_name, visibility) VALUES ($1, $2, $3)")
        .bind(id)
        .bind(name)
        .bind(visibility)
        .execute(pool)
        .await
        .expect("store its settings");
    id
}

async fn version(pool: &PgPool, was: &Was, item: Uuid, stage: Option<Uuid>, title: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, stage_id, \
                                    tenant_id) \
         VALUES ($1, $2, $3, $4, 1, $5, 7, $6, $7)",
    )
    .bind(id)
    .bind(item)
    .bind(was.author)
    .bind(title)
    .bind(json!({ "field_note": title }))
    .bind(stage)
    .bind(was.tenant)
    .execute(pool)
    .await
    .expect("store a version");
    id
}

async fn item(pool: &PgPool, was: &Was, stage: Uuid, title: &str) -> (Uuid, Uuid) {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO item (id, type, title, author_id, status, created, changed, fields, stage_id, \
                           language, item_group_id, tenant_id) \
         VALUES ($1, 'page', $2, $3, 1, 7, 7, $4, $5, 'en', $1, $6)",
    )
    .bind(id)
    .bind(title)
    .bind(was.author)
    .bind(json!({ "field_note": title }))
    .bind(stage)
    .bind(was.tenant)
    .execute(pool)
    .await
    .expect("store an item");
    let first = version(pool, was, id, Some(stage).filter(|s| *s != LIVE), title).await;
    current(pool, id, first, title).await;
    (id, first)
}

async fn current(pool: &PgPool, item: Uuid, version: Uuid, title: &str) {
    sqlx::query("UPDATE item SET current_revision_id = $2, title = $3, fields = $4 WHERE id = $1")
        .bind(item)
        .bind(version)
        .bind(title)
        .bind(json!({ "field_note": title }))
        .execute(pool)
        .await
        .expect("point the item at its version");
}

async fn alias(pool: &PgPool, was: &Was, stage: Uuid, item: Uuid, path: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO url_alias (id, source, alias, language, stage_id, created, tenant_id) \
         VALUES ($1, $2, $3, 'en', $4, 7, $5)",
    )
    .bind(id)
    .bind(format!("/item/{item}"))
    .bind(path)
    .bind(stage)
    .bind(was.tenant)
    .execute(pool)
    .await
    .expect("store an address");
    id
}

/// One of each thing `was` can have in `stage`: a new item with its address and menu
/// link, a changed one and a deleted one.
async fn fill(pool: &PgPool, was: &Was, stage: Uuid, name: &str) -> Uuid {
    let (made, _) = item(pool, was, stage, &format!("{name} new")).await;
    alias(pool, was, stage, made, "/new").await;
    common::menu_links::put(
        pool,
        &[common::menu_links::Link {
            stage_id: stage,
            ..common::menu_links::Link::new(
                was.tenant,
                "main",
                &format!("/item/{made}"),
                &format!("{name} link"),
            )
        }],
    )
    .await;
    let (changed, base) = item(pool, was, LIVE, &format!("{name} on Live")).await;
    let pending = version(pool, was, changed, Some(stage), &format!("{name} pending")).await;
    sqlx::query(
        "INSERT INTO stage_item_revision (stage_id, item_id, revision_id, base_revision_id, \
                                          staged_by, staged_at) VALUES ($1, $2, $3, $4, $5, 8)",
    )
    .bind(stage)
    .bind(changed)
    .bind(pending)
    .bind(base)
    .bind(was.author)
    .execute(pool)
    .await
    .expect("stage a change");
    let (gone, _) = item(pool, was, LIVE, &format!("{name} going")).await;
    sqlx::query(
        "INSERT INTO stage_deletion (stage_id, entity_type, entity_id, deleted_at) \
         VALUES ($1, 'item', $2, 9)",
    )
    .bind(stage)
    .bind(gone.to_string())
    .execute(pool)
    .await
    .expect("record a deletion");
    made
}

/// Every staged row, with its site and the readable name of its stage, and nothing else
/// of the stage: what a site's people read must not change.
async fn held(pool: &PgPool, upgraded: bool) -> Vec<String> {
    let name = if upgraded {
        "COALESCE((SELECT local_name FROM site_stage WHERE tag_id = x.stage), \
                  (SELECT machine_name FROM stage_config WHERE tag_id = x.stage))"
    } else {
        "(SELECT machine_name FROM stage_config WHERE tag_id = x.stage)"
    };
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT {name} || ' ' || x.kind || ' ' || x.site || ' ' || x.row FROM ( \
            SELECT stage_id AS stage, 'item' AS kind, tenant_id::text AS site, \
                   (to_jsonb(i) - 'stage_id' - 'search_vector')::text AS row FROM item i \
            UNION ALL SELECT stage_id, 'alias', tenant_id::text, \
                   (to_jsonb(a) - 'stage_id')::text FROM url_alias a \
            UNION ALL SELECT stage_id, 'version', tenant_id::text, \
                   (to_jsonb(r) - 'stage_id')::text FROM item_revision r WHERE stage_id IS NOT NULL \
            UNION ALL SELECT p.stage_id, 'pending', i.tenant_id::text, \
                   (to_jsonb(p) - 'stage_id')::text \
                   FROM stage_item_revision p JOIN item i ON i.id = p.item_id \
            UNION ALL SELECT d.stage_id, 'deletion', i.tenant_id::text, \
                   (to_jsonb(d) - 'stage_id')::text \
                   FROM stage_deletion d JOIN item i ON i.id::text = d.entity_id) x \
         ORDER BY 1"
    )))
    .fetch_all(pool)
    .await
    .expect("read what the stages hold")
}

/// Rows that name a stage of another site than their own.
async fn strays(pool: &PgPool) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM ( \
            SELECT stage_id, tenant_id FROM item \
            UNION ALL SELECT stage_id, tenant_id FROM url_alias \
            UNION ALL SELECT stage_id, tenant_id FROM item_revision \
            UNION ALL SELECT stage_id, tenant_id FROM item_reference \
            UNION ALL SELECT stage_id, tenant_id FROM item_unique \
            UNION ALL SELECT p.stage_id, i.tenant_id FROM stage_item_revision p \
                JOIN item i ON i.id = p.item_id) x \
         JOIN category_tag t ON t.id = x.stage_id \
         WHERE t.tenant_id <> x.tenant_id AND t.id <> $1",
    )
    .bind(LIVE)
    .fetch_one(pool)
    .await
    .expect("look for strays")
}

async fn upgrade(pool: &PgPool) {
    trovato_kernel::db::run_migrations(pool)
        .await
        .unwrap_or_else(|e| panic!("the upgrade: {e:#}"));
}

/// The stages of a site after the upgrade: name, label, visibility, weight, default.
async fn stages_of(pool: &PgPool, tenant: Uuid) -> Vec<(String, String, String, i16, bool)> {
    sqlx::query_as(
        "SELECT s.local_name, t.label, c.visibility, t.weight, s.is_default FROM site_stage s \
         JOIN category_tag t ON t.id = s.tag_id JOIN stage_config c ON c.tag_id = s.tag_id \
         WHERE s.tenant_id = $1 ORDER BY 1",
    )
    .bind(tenant)
    .fetch_all(pool)
    .await
    .expect("read a site's stages")
}

// ---------------------------------------------------------------------------
// The tests
// ---------------------------------------------------------------------------

#[test]
fn what_each_site_had_in_a_network_stage_is_in_its_own() {
    run_test(async {
        let db = scratch_db_migrated_before("s9_rows", BEFORE).await;
        let pool = db.pool();
        let curated = stage(pool, "curated", "accessible", -3).await;
        let empty = stage(pool, "empty", "internal", 4).await;
        let (main, a, b, c) = (
            site(pool, "main").await,
            site(pool, "a").await,
            site(pool, "b").await,
            site(pool, "c").await,
        );
        for (was, name) in [(&main, "main"), (&a, "a"), (&b, "b")] {
            fill(pool, was, curated, name).await;
        }
        let before = held(pool, false).await;
        upgrade(pool).await;
        assert_eq!(held(pool, true).await, before);
        assert_eq!(strays(pool).await, 0);

        let copy = vec![(
            "curated".to_string(),
            "Curated".to_string(),
            "accessible".to_string(),
            -3i16,
            false,
        )];
        assert_eq!(stages_of(pool, a.tenant).await, copy);
        assert_eq!(stages_of(pool, b.tenant).await, copy);
        assert!(
            stages_of(pool, c.tenant).await.is_empty(),
            "it had nothing in one"
        );
        let mains: Vec<(Uuid, String)> = sqlx::query_as(
            "SELECT t.id, c.machine_name FROM category_tag t JOIN stage_config c ON c.tag_id = t.id \
             WHERE t.tenant_id = $1 AND t.id = ANY ($2) ORDER BY 2",
        )
        .bind(MAIN)
        .bind([curated, empty])
        .fetch_all(pool)
        .await
        .unwrap();
        assert_eq!(
            mains,
            [
                (curated, "curated".to_string()),
                (empty, "empty".to_string())
            ],
            "the originals stay the main site's"
        );
        // A version stays as it is for everything else.
        let refused = sqlx::query("UPDATE item_revision SET title = 'x'")
            .execute(pool)
            .await;
        assert!(refused.is_err());
        let left: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_proc WHERE proname IN \
             ('stages_to_their_sites', 'stage_undo_digest', 'stage_publish_entities')",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(left, 0, "the upgrade's own functions go with it");
        // Again is nothing.
        upgrade(pool).await;
        assert_eq!(held(pool, true).await, before);
    });
}

#[test]
fn the_networks_default_stays_each_sites_default() {
    run_test(async {
        let db = scratch_db_migrated_before("s9_default", BEFORE).await;
        let pool = db.pool();
        let first = stage(pool, "first", "internal", 0).await;
        sqlx::query(
            "UPDATE stage_config SET is_default = (tag_id = $1) WHERE is_default OR tag_id = $1",
        )
        .bind(first)
        .execute(pool)
        .await
        .unwrap_or_else(|_| panic!("move the default"));
        let (a, b) = (site(pool, "a").await, site(pool, "b").await);
        upgrade(pool).await;
        let stage_of = |tenant: Uuid| async move {
            sqlx::query_scalar::<_, Uuid>("SELECT default_stage_of($1)")
                .bind(tenant)
                .fetch_one(pool)
                .await
                .unwrap()
        };
        assert_eq!(stage_of(MAIN).await, first);
        for was in [&a, &b] {
            let stages = stages_of(pool, was.tenant).await;
            assert_eq!(stages.len(), 1);
            assert_eq!((stages[0].0.as_str(), stages[0].4), ("first", true));
            assert_ne!(stage_of(was.tenant).await, first);
        }
        // The release before names the main site's default on every new item.
        let (made, _) = item(pool, &a, LIVE, "premise").await;
        assert_ne!(made, Uuid::nil());
        let landed: Uuid = sqlx::query_scalar(
            "INSERT INTO item (id, type, title, author_id, status, created, changed, fields, stage_id, \
                               language, item_group_id, tenant_id) \
             SELECT $1, 'page', 'Old release', $2, 1, 7, 7, '{}', \
                    (SELECT tag_id FROM stage_config WHERE is_default), 'en', $1, $3 \
             RETURNING stage_id",
        )
        .bind(Uuid::now_v7())
        .bind(a.author)
        .bind(a.tenant)
        .fetch_one(pool)
        .await
        .expect("the release before saves on a site");
        assert_eq!(landed, stage_of(a.tenant).await);
    });
}

#[test]
fn only_a_sites_owner_is_given_the_permissions() {
    run_test(async {
        let db = scratch_db_migrated_before("s9_roles", BEFORE).await;
        let pool = db.pool();
        let a = site(pool, "a").await;
        // A grant that meant nothing until now, and must not start to.
        sqlx::query(
            "INSERT INTO role_permissions (role_id, permission) \
             SELECT id, p FROM roles, unnest(ARRAY['use stages', 'publish stages', 'access content']) p \
             WHERE tenant_id = $1 AND machine_name = 'editor'",
        )
        .bind(a.tenant)
        .execute(pool)
        .await
        .unwrap();
        upgrade(pool).await;
        let held: Vec<String> = sqlx::query_scalar(
            "SELECT r.machine_name || ': ' || p.permission FROM role_permissions p \
             JOIN roles r ON r.id = p.role_id WHERE r.tenant_id = $1 \
               AND (p.permission LIKE '%stages' OR r.machine_name = 'editor') ORDER BY 1",
        )
        .bind(a.tenant)
        .fetch_all(pool)
        .await
        .unwrap();
        assert_eq!(
            held,
            [
                "editor: access content",
                "owner: administer site stages",
                "owner: publish stages",
                "owner: use stages"
            ]
        );
    });
}

/// One publish of a network stage that carried something of two sites and of the main
/// one: each has its part, and undoes it alone.
#[test]
fn a_publish_made_before_is_undone_by_each_site_for_itself() {
    run_test(async {
        let db = scratch_db_migrated_before("s9_undo", BEFORE).await;
        let pool = db.pool().clone();
        let curated = stage(&pool, "curated", "internal", 0).await;
        let sites = [
            ("main", site(&pool, "main").await),
            ("a", site(&pool, "a").await),
            ("b", site(&pool, "b").await),
        ];
        let (mut undo, mut items, mut entries, mut steps) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let mut changed: Vec<Uuid> = Vec::new();
        for (name, was) in &sites {
            let (id, old) = item(&pool, was, LIVE, &format!("{name} before")).await;
            let title = format!("{name} after");
            let new = version(&pool, was, id, Some(curated), &title).await;
            sqlx::query(
                "INSERT INTO stage_published_revision (revision_id, item_id, published_at, publish_order) \
                 VALUES ($1, $2, 10, $1)",
            )
            .bind(new)
            .bind(id)
            .execute(&pool)
            .await
            .expect("mark the version published");
            current(&pool, id, new, &title).await;
            undo.push(json!({ "key": format!("revision:{id}"), "kind": "items", "before": {
                "item": id, "title": title, "change": "changed", "revision": old, "after_revision": new } }));
            items.push(json!({ "item_id": id, "title": title, "change": "changed",
                "live_revision_before": old, "live_revision_after": new }));
            entries.push(json!({ "key": format!("revision:{id}"), "label": title,
                "anchor": format!("entry-revision-{id}"), "change": "changed",
                "compare": { "type": "revisions", "item_id": id, "live": old, "staged": new },
                "outcome": "publishes", "live_url": format!("/item/{id}?stage={LIVE}"),
                "stage_url": format!("/item/{id}?stage={curated}"), "staged_at": 7,
                "staged_by": "admin", "takes_with": [], "conflict_key": format!("item:{id}") }));
            steps.push(json!({ "step": "publish_revision", "item": id, "revision": new }));
            changed.push(id);
        }
        let record = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO stage_publish (id, stage_id, stage_label, started, finished, fingerprint, \
                                        resolution, plan, counts, items, groups, undo) \
             VALUES ($1, $2, 'Curated', 9, 10, 'f', '{\"per_entity\": {}}', $3, $4, $5, $6, $7)",
        )
        .bind(record)
        .bind(curated)
        .bind(json!({ "outcome": "writes", "conflicts": [], "steps": steps }))
        .bind(
            json!({ "items_published": 3, "items_deleted": 0, "dependents_published": 0,
                      "conflicts": 0, "skipped": 0 }),
        )
        .bind(Value::Array(items))
        .bind(json!([{ "kind": "items", "heading": "Items", "entries": entries }]))
        .bind(Value::Array(undo))
        .execute(&pool)
        .await
        .expect("record the publish");

        upgrade(&pool).await;
        let parts: Vec<(Uuid, Uuid, String, Value)> = sqlx::query_as(
            "SELECT tenant_id, id, concat(undo, items, groups, plan), counts FROM stage_publish",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(parts.len(), 3);
        for (n, (name, was)) in sites.iter().enumerate() {
            let (_, id, text, counts) = parts.iter().find(|p| p.0 == was.tenant).expect(name);
            assert_eq!(
                *id == record,
                was.tenant == MAIN,
                "the main site's keeps the id"
            );
            assert_eq!(counts["items_published"], 1);
            for (m, other) in changed.iter().enumerate() {
                assert_eq!(text.contains(&other.to_string()), m == n, "{name}: {text}");
            }
        }

        // Each undoes its own, with the code of this release.
        let url = db.url();
        let app = TestApp::with_config(move |config| {
            config.database_url = url;
            config.database_max_connections = 5;
            config.runtime.tenant_resolution = TenantResolution::Host;
            config.runtime.network_host = Some("network.s9-upgrade.invalid".to_string());
            config.runtime.base_domain = Some("s9-upgrade.invalid".to_string());
        })
        .await;
        let title = |id: Uuid| {
            let pool = pool.clone();
            async move {
                sqlx::query_scalar::<_, String>("SELECT title FROM item WHERE id = $1")
                    .bind(id)
                    .fetch_one(&pool)
                    .await
                    .unwrap()
            }
        };
        for n in [1, 0, 2] {
            let (name, was) = &sites[n];
            let publish = parts.iter().find(|p| p.0 == was.tenant).unwrap().1;
            let scope = Scope {
                tenant: was.tenant,
                network_host: was.tenant == MAIN,
            };
            tenant_scope::scope(scope, async {
                let user = trovato_kernel::tap::UserContext::authenticated(
                    was.author,
                    vec!["publish stages".to_string(), "use stages".to_string()],
                );
                let none = resolution_from(&[], false);
                let (_, review) = app
                    .state
                    .stage()
                    .undo_review(publish, &user, &none)
                    .await
                    .unwrap_or_else(|e| panic!("{name} reviews its undo: {e:#}"));
                app.state
                    .stage()
                    .undo(publish, &user, &none, &review.fingerprint)
                    .await
                    .unwrap_or_else(|e| panic!("{name} undoes: {e:#}"));
            })
            .await;
            assert_eq!(title(changed[n]).await, format!("{name} before"));
        }
        assert_eq!(strays(&pool).await, 0);
    });
}

/// The release before goes on publishing while the upgrade runs, a site's new stage
/// included: each part of its records still names a stage of its own site, or none there is.
#[test]
fn a_publish_made_during_the_upgrade_names_no_other_sites_stage() {
    run_test(async {
        let db = scratch_db_migrated_before("s9_during", "site_stages_publishes").await;
        let pool = db.pool().clone();
        site(&pool, "main").await;
        let a = site(&pool, "a").await;
        let network = stage(&pool, "late", "internal", 0).await;
        let own = Uuid::now_v7();
        for sql in [
            "INSERT INTO category (tenant_id, id, label) SELECT $2, 'stages', 'Stages' \
             WHERE $1::uuid IS NOT NULL ON CONFLICT DO NOTHING",
            "INSERT INTO category_tag (id, category_id, label, weight, created, changed, tenant_id) \
             VALUES ($1, 'stages', 'Curated', 0, 5, 6, $2)",
            "INSERT INTO stage_config (tag_id, machine_name, visibility) \
             SELECT $1, 's_during', 'internal' WHERE $2::uuid IS NOT NULL",
            "INSERT INTO site_stage (tag_id, tenant_id, local_name) VALUES ($1, $2, 'curated')",
        ] {
            sqlx::query(sql)
                .bind(own)
                .bind(a.tenant)
                .execute(&pool)
                .await
                .unwrap_or_else(|e| panic!("{sql}: {e}"));
        }
        let (kept, _) = item(&pool, &a, LIVE, "Of site A").await;
        // Of an item that is gone nothing says whose it was: it is the main site's.
        for (stage, label, items) in [
            (own, "of the site", vec![kept, Uuid::now_v7()]),
            (network, "of the network", vec![kept]),
        ] {
            let items: Vec<Value> = items
                .iter()
                .map(|id| json!({ "item_id": id, "title": "x", "change": "new" }))
                .collect();
            sqlx::query(
                "INSERT INTO stage_publish (id, stage_id, stage_label, started, finished, \
                     fingerprint, resolution, plan, counts, items, groups, undo) \
                 VALUES (gen_random_uuid(), $1, $2, 9, 10, 'f', '{\"per_entity\": {}}', \
                     '{\"steps\": [], \"conflicts\": []}', '{\"skipped\": 0}', $3, '[]', '[]')",
            )
            .bind(stage)
            .bind(label)
            .bind(Value::Array(items))
            .execute(&pool)
            .await
            .expect("record a publish");
        }
        upgrade(&pool).await;
        let parts: Vec<(String, bool, Option<Uuid>)> = sqlx::query_as(
            "SELECT p.stage_label, p.tenant_id = $1, t.tenant_id FROM stage_publish p \
             LEFT JOIN category_tag t ON t.id = p.stage_id ORDER BY 1 DESC, 2",
        )
        .bind(a.tenant)
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            parts,
            [
                ("of the site".to_string(), false, None),
                ("of the site".to_string(), true, Some(a.tenant)),
                ("of the network".to_string(), true, None),
            ]
        );
    });
}

// ---------------------------------------------------------------------------
// Saves of the release before while the upgrade runs
// ---------------------------------------------------------------------------

/// The migrations of this upgrade, up to and with the one named `last`.
async fn upgrade_to(pool: &PgPool, last: &str) {
    let dir = common::project_root().join("crates/kernel/migrations");
    let mut migrator = sqlx::migrate::Migrator::new(dir.as_path())
        .await
        .expect("read the migrations");
    let end = migrator
        .iter()
        .find(|m| m.description.replace(' ', "_") == last)
        .map(|m| m.version)
        .unwrap_or_else(|| panic!("no migration is named {last}"));
    migrator.migrations = migrator
        .migrations
        .iter()
        .filter(|m| m.version <= end)
        .cloned()
        .collect::<Vec<_>>()
        .into();
    migrator
        .run(pool)
        .await
        .unwrap_or_else(|e| panic!("the upgrade to {last}: {e:#}"));
}

async fn run(conn: &mut sqlx::PgConnection, sql: &str, ids: &[Uuid], words: &[&str]) {
    let ids: Vec<Uuid> = ids.to_vec();
    let words: Vec<String> = words.iter().map(|w| (*w).to_string()).collect();
    sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(ids)
        .bind(words)
        .execute(conn)
        .await
        .unwrap_or_else(|e| panic!("the release before: {sql}: {e}"));
}

/// What the release before writes when `item` of `was` is saved as `words`, with a
/// reference to each of `targets` and nothing else, and the address `/words`. `to` is the
/// stage the form named: the one the item was on when it was read.
async fn old_save(pool: &PgPool, was: &Was, item: Uuid, to: Uuid, words: &str, targets: &[Uuid]) {
    let mut tx = pool.begin().await.unwrap();
    let stored: Uuid = sqlx::query_scalar("SELECT stage_id FROM item WHERE id = $1 FOR UPDATE")
        .bind(item)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    let version = Uuid::now_v7();
    if stored != to {
        for sql in [
            "UPDATE url_alias SET stage_id = $1[2] WHERE item_id = $1[1] AND stage_id = $1[3] \
             AND $2 IS NOT NULL",
            "DELETE FROM item_reference r WHERE source_id = $1[1] AND stage_id = $1[2] \
             AND $2 IS NOT NULL AND EXISTS (SELECT 1 FROM item_reference o WHERE \
             o.source_id = r.source_id AND o.target_id = r.target_id AND o.field = r.field \
             AND o.stage_id = $1[3])",
            "UPDATE item_reference SET stage_id = $1[2] WHERE source_id = $1[1] \
             AND stage_id = $1[3] AND $2 IS NOT NULL",
            "UPDATE item_unique SET stage_id = $1[2] WHERE item_id = $1[1] \
             AND stage_id = $1[3] AND $2 IS NOT NULL",
        ] {
            run(&mut tx, sql, &[item, to, stored], &[]).await;
        }
    }
    run(
        &mut tx,
        "INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, \
             stage_id, tenant_id) \
         SELECT $1[1], id, author_id, $2[1], 1, '{}', 20, NULLIF($1[3], $1[4]), tenant_id \
         FROM item WHERE id = $1[2]",
        &[version, item, to, LIVE],
        &[words],
    )
    .await;
    run(
        &mut tx,
        "UPDATE item SET title = $2[1], current_revision_id = $1[1], stage_id = $1[3] \
         WHERE id = $1[2]",
        &[version, item, to],
        &[words],
    )
    .await;
    run(
        &mut tx,
        "UPDATE item SET stage_id = $1[2] WHERE kind = 8 AND host_id = $1[1] \
         AND stage_id <> $1[2] AND $2 IS NOT NULL",
        &[item, to],
        &[],
    )
    .await;
    // What it holds goes to the stage its row says now.
    let on: Uuid = sqlx::query_scalar("SELECT stage_id FROM item WHERE id = $1")
        .bind(item)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    old_holds(&mut tx, was, item, on, version, words, targets).await;
    tx.commit()
        .await
        .unwrap_or_else(|e| panic!("the release before saves {words}: {e}"));
}

/// The address, references and unique value a save of the release before writes on `on`.
async fn old_holds(
    conn: &mut sqlx::PgConnection,
    was: &Was,
    item: Uuid,
    on: Uuid,
    version: Uuid,
    words: &str,
    targets: &[Uuid],
) {
    let address = format!("/{}", words.replace(' ', "-"));
    let current: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM url_alias WHERE item_id = $1 AND language = 'en' AND stage_id = $2 \
         ORDER BY created DESC, id DESC LIMIT 1",
    )
    .bind(item)
    .bind(on)
    .fetch_optional(&mut *conn)
    .await
    .unwrap();
    let sql = if current.is_some() {
        "UPDATE url_alias SET alias = $2[1], revision_id = $1[2], changed = 20 WHERE id = $1[1]"
    } else {
        "INSERT INTO url_alias (id, source, alias, language, stage_id, created, changed, \
             tenant_id, revision_id) \
         SELECT $1[1], '/item/' || id, $2[1], 'en', $1[3], 20, 20, tenant_id, $1[2] \
         FROM item WHERE id = $1[4]"
    };
    let row = current.unwrap_or_else(Uuid::now_v7);
    run(conn, sql, &[row, version, on, item], &[&address]).await;
    sqlx::query("DELETE FROM item_reference WHERE source_id = $1 AND stage_id = $2")
        .bind(item)
        .bind(on)
        .execute(&mut *conn)
        .await
        .unwrap();
    for target in targets {
        run(
            conn,
            "INSERT INTO item_reference (target_id, source_id, field, stage_id, \
                 source_live_published, tenant_id) \
             SELECT $1[1], $1[2], 'field_related', $1[3], FALSE, $1[4] WHERE $2 IS NOT NULL \
             ON CONFLICT (target_id, source_id, field, stage_id) \
             DO UPDATE SET source_live_published = EXCLUDED.source_live_published",
            &[*target, item, on, was.tenant],
            &[],
        )
        .await;
    }
    run(
        conn,
        "DELETE FROM item_unique WHERE item_id = $1[1] AND field = 'field_code' AND $2 IS NOT NULL",
        &[item],
        &[],
    )
    .await;
    run(
        conn,
        "INSERT INTO item_unique (tenant_id, item_type, field, value_key, item_id, stage_id) \
         SELECT $1[1], 'page', 'field_code', $2[1], $1[2], NULLIF($1[3], $1[4]) \
         ON CONFLICT DO NOTHING",
        &[was.tenant, item, on, LIVE],
        &[words],
    )
    .await;
}

/// What the release before writes when a change of `item`, which is on Live, is saved into
/// `stage`: the versions stay, the stage points at the newest.
async fn old_change(
    pool: &PgPool,
    was: &Was,
    item: Uuid,
    stage: Uuid,
    words: &str,
    targets: &[Uuid],
) {
    let mut tx = pool.begin().await.unwrap();
    let base: Uuid =
        sqlx::query_scalar("SELECT current_revision_id FROM item WHERE id = $1 FOR UPDATE")
            .bind(item)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    let version = Uuid::now_v7();
    let address = format!("/{}", words.replace(' ', "-"));
    let current: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM url_alias WHERE item_id = $1 AND stage_id = $2 AND language = 'en'",
    )
    .bind(item)
    .bind(stage)
    .fetch_optional(&mut *tx)
    .await
    .unwrap();
    run(
        &mut tx,
        if current.is_some() {
            "UPDATE url_alias SET alias = $2[1], revision_id = $1[2], changed = 20 WHERE id = $1[1]"
        } else {
            "INSERT INTO url_alias (id, source, alias, language, stage_id, created, changed, \
                 tenant_id, revision_id) \
             SELECT $1[1], '/item/' || id, $2[1], 'en', $1[3], 20, 20, tenant_id, $1[2] \
             FROM item WHERE id = $1[4]"
        },
        &[current.unwrap_or_else(Uuid::now_v7), version, stage, item],
        &[&address],
    )
    .await;
    // Live's own address is hidden in the stage.
    run(
        &mut tx,
        "INSERT INTO stage_deletion (stage_id, entity_type, entity_id, deleted_at) \
         SELECT $1[1], 'url_alias', id::text, 20 FROM url_alias \
         WHERE item_id = $1[2] AND stage_id = $1[3] AND $2 IS NOT NULL ON CONFLICT DO NOTHING",
        &[stage, item, LIVE],
        &[],
    )
    .await;
    run(
        &mut tx,
        "INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, \
             stage_id, tenant_id, alias) \
         SELECT $1[1], id, author_id, $2[1], 1, '{}', 20, $1[3], tenant_id, \
                item_alias_value(id, $1[3]) FROM item WHERE id = $1[2]",
        &[version, item, stage],
        &[words],
    )
    .await;
    let pointed = sqlx::query(
        "INSERT INTO stage_item_revision (stage_id, item_id, revision_id, base_revision_id, \
             staged_at) \
         SELECT $1, r.item_id, r.id, $3, 20 FROM item_revision r \
         WHERE r.id = $2 AND r.stage_id = $1 \
         ON CONFLICT (stage_id, item_id) DO UPDATE SET revision_id = EXCLUDED.revision_id, \
             staged_at = EXCLUDED.staged_at",
    )
    .bind(stage)
    .bind(version)
    .bind(base)
    .execute(&mut *tx)
    .await
    .unwrap_or_else(|e| panic!("the release before points the stage at {words}: {e}"));
    assert_eq!(pointed.rows_affected(), 1, "the stage points at {words}");
    sqlx::query("DELETE FROM item_reference WHERE source_id = $1 AND stage_id = $2")
        .bind(item)
        .bind(stage)
        .execute(&mut *tx)
        .await
        .unwrap();
    for target in targets {
        run(
            &mut tx,
            "INSERT INTO item_reference (target_id, source_id, field, stage_id, \
                 source_live_published, tenant_id) \
             SELECT $1[1], $1[2], 'field_related', $1[3], FALSE, $1[4] WHERE $2 IS NOT NULL \
             ON CONFLICT (target_id, source_id, field, stage_id) \
             DO UPDATE SET source_live_published = EXCLUDED.source_live_published",
            &[*target, item, stage, was.tenant],
            &[],
        )
        .await;
    }
    run(
        &mut tx,
        "INSERT INTO item_unique (tenant_id, item_type, field, value_key, item_id, stage_id) \
         SELECT $1[1], 'page', 'field_code', $2[1], $1[2], $1[3] ON CONFLICT DO NOTHING",
        &[was.tenant, item, stage],
        &[words],
    )
    .await;
    tx.commit()
        .await
        .unwrap_or_else(|e| panic!("the release before saves {words}: {e}"));
}

async fn translation(pool: &PgPool, item: Uuid, stage: Uuid, title: &str) {
    sqlx::query(
        "INSERT INTO item (id, type, title, author_id, status, created, changed, fields, stage_id, \
             language, tenant_id, host_id) \
         SELECT gen_random_uuid(), 'translation', $3, author_id, 1, 20, 20, '{}', $2, 'it', \
                tenant_id, id FROM item WHERE id = $1",
    )
    .bind(item)
    .bind(stage)
    .bind(title)
    .execute(pool)
    .await
    .unwrap_or_else(|e| panic!("the release before saves a translation: {e}"));
}

/// The stage an item is on, and all it holds there: title, addresses, references, unique
/// values, translations, and the pending change with the address that version records.
#[derive(Debug, PartialEq, sqlx::FromRow)]
struct Holds {
    stage: Uuid,
    title: String,
    addresses: Vec<String>,
    references: Vec<Uuid>,
    values: Vec<String>,
    translations: Vec<String>,
}

async fn holds(pool: &PgPool, item: Uuid, on: Uuid) -> Holds {
    sqlx::query_as(
        "SELECT i.stage_id AS stage, \
             COALESCE((SELECT r.title || ' at ' || r.alias FROM stage_item_revision p \
                       JOIN item_revision r ON r.id = p.revision_id AND r.stage_id = p.stage_id \
                       WHERE p.item_id = i.id AND p.stage_id = $2), i.title) AS title, \
             ARRAY(SELECT alias::text FROM url_alias WHERE item_id = i.id AND stage_id = $2 \
                   ORDER BY 1) AS addresses, \
             ARRAY(SELECT target_id FROM item_reference WHERE source_id = i.id AND stage_id = $2 \
                   ORDER BY 1) AS references, \
             ARRAY(SELECT value_key FROM item_unique WHERE item_id = i.id AND stage_id = $2 \
                   AND field = 'field_code' ORDER BY 1) AS values, \
             ARRAY(SELECT title::text FROM item t WHERE kind = 8 AND host_id = i.id \
                   AND stage_id = $2 ORDER BY 1) AS translations \
         FROM item i WHERE i.id = $1",
    )
    .bind(item)
    .bind(on)
    .fetch_one(pool)
    .await
    .expect("read an item")
}

async fn copy_of(pool: &PgPool, site: Uuid, stage: Uuid) -> Uuid {
    sqlx::query_scalar("SELECT tag_id FROM site_stage WHERE tenant_id = $1 AND copied_from = $2")
        .bind(site)
        .bind(stage)
        .fetch_one(pool)
        .await
        .expect("the site's copy")
}

/// The release before goes on saving between every two steps of the upgrade: before what an
/// item holds has moved, and after. No save fails, and the upgrade ends with each save's
/// words, whole, on the site's own stage.
#[test]
fn a_save_of_the_release_before_during_the_upgrade_is_kept() {
    run_test(async {
        for step in ["site_stages", "site_stages_run", "site_stages_publishes"] {
            let db = scratch_db_migrated_before("s9_saves", BEFORE).await;
            let pool = db.pool().clone();
            sqlx::query(
                "INSERT INTO language (id, label, weight, is_default, direction) \
                 VALUES ('it', 'Italian', 1, FALSE, 'ltr') ON CONFLICT DO NOTHING",
            )
            .execute(&pool)
            .await
            .unwrap();
            let curated = stage(&pool, "curated", "internal", 0).await;
            let late = stage(&pool, "late", "internal", 1).await;
            let a = site(&pool, "a").await;
            let b = site(&pool, "b").await;
            let (first, _) = item(&pool, &a, LIVE, "First").await;
            let (second, _) = item(&pool, &a, LIVE, "Second").await;
            let mut refs = vec![first, second];
            refs.sort();

            // On the stage before the upgrade: each with an address, a reference, a value
            // and a translation.
            let (staged, _) = item(&pool, &a, curated, "staged").await;
            let (stale, _) = item(&pool, &a, curated, "stale").await;
            for (id, words) in [(staged, "staged"), (stale, "stale")] {
                old_save(&pool, &a, id, curated, words, &[first]).await;
                translation(&pool, id, curated, &format!("{words} it")).await;
            }
            let (changed, _) = item(&pool, &a, LIVE, "changed").await;
            alias(&pool, &a, LIVE, changed, "/live-address").await;
            old_change(&pool, &a, changed, curated, "pending", &[first]).await;
            let (calm, _) = item(&pool, &a, LIVE, "calm").await;
            alias(&pool, &a, LIVE, calm, "/calm").await;
            let (going, _) = item(&pool, &a, curated, "going").await;
            old_save(&pool, &a, going, curated, "going", &[first]).await;

            upgrade_to(&pool, step).await;

            let on: Uuid = sqlx::query_scalar("SELECT stage_id FROM item WHERE id = $1")
                .bind(staged)
                .fetch_one(&pool)
                .await
                .unwrap();
            old_save(&pool, &a, staged, on, "staged again", &refs).await;
            // From a form, or a server's cached item, that still names the old stage.
            old_save(&pool, &a, stale, curated, "stale again", &refs).await;
            old_change(&pool, &a, changed, curated, "pending again", &refs).await;
            old_change(&pool, &a, calm, curated, "pending now", &[second]).await;
            let (new, _) = item(&pool, &a, curated, "new").await;
            old_save(&pool, &a, new, curated, "new again", &refs).await;
            translation(&pool, new, curated, "new it").await;
            // Into a stage the site has no copy of yet.
            let (other, _) = item(&pool, &b, late, "other").await;
            alias(&pool, &b, late, other, "/other").await;
            for words in ["recorded", "recorded again"] {
                sqlx::query(
                    "INSERT INTO stage_deletion (stage_id, entity_type, entity_id, deleted_at) \
                     VALUES ($1, 'item', $2, $3) ON CONFLICT DO NOTHING",
                )
                .bind(curated)
                .bind(first.to_string())
                .bind(words.len() as i64)
                .execute(&pool)
                .await
                .expect("record a deletion");
            }
            let file = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO file_managed (id, owner_id, filename, uri, filemime, filesize, \
                     status, created, changed, tenant_id, media_stage_id) \
                 VALUES ($1, $2, 'a.png', 'local://' || $1::text, 'image/png', 1, 1, 7, 7, $3, $4)",
            )
            .bind(file)
            .bind(a.author)
            .bind(a.tenant)
            .bind(curated)
            .execute(&pool)
            .await
            .expect("store a media file");
            common::menu_links::put(
                &pool,
                &[common::menu_links::Link {
                    stage_id: curated,
                    ..common::menu_links::Link::new(
                        a.tenant,
                        "main",
                        &format!("/item/{new}"),
                        "late link",
                    )
                }],
            )
            .await;
            // Somebody deletes one.
            sqlx::query("DELETE FROM url_alias WHERE item_id = $1")
                .bind(going)
                .execute(&pool)
                .await
                .unwrap();
            sqlx::query("DELETE FROM item WHERE id = $1")
                .bind(going)
                .execute(&pool)
                .await
                .expect("delete an item");

            upgrade(&pool).await;
            assert_eq!(strays(&pool).await, 0, "after {step}");
            let own = copy_of(&pool, a.tenant, curated).await;
            for (id, words, translated) in [
                (staged, "staged again", vec!["staged it"]),
                (stale, "stale again", vec!["stale it"]),
                (new, "new again", vec!["new it"]),
            ] {
                assert_eq!(
                    holds(&pool, id, own).await,
                    Holds {
                        stage: own,
                        title: words.to_string(),
                        addresses: vec![format!("/{}", words.replace(' ', "-"))],
                        references: refs.clone(),
                        values: vec![words.to_string()],
                        translations: translated.iter().map(|t| (*t).to_string()).collect(),
                    },
                    "after {step}"
                );
            }
            for (id, words, refs, values) in [
                (
                    changed,
                    "pending again",
                    refs.clone(),
                    vec!["pending", "pending again"],
                ),
                (calm, "pending now", vec![second], vec!["pending now"]),
            ] {
                let address = format!("/{}", words.replace(' ', "-"));
                assert_eq!(
                    holds(&pool, id, own).await,
                    Holds {
                        stage: LIVE,
                        title: format!("{words} at {address}"),
                        addresses: vec![address],
                        references: refs,
                        values: values.iter().map(|v| (*v).to_string()).collect(),
                        translations: vec![],
                    },
                    "after {step}"
                );
            }
            let theirs = copy_of(&pool, b.tenant, late).await;
            assert_eq!(holds(&pool, other, theirs).await.addresses, ["/other"]);
            assert_eq!(holds(&pool, other, theirs).await.stage, theirs);
            let of_rows: Vec<(String, Uuid)> = sqlx::query_as(
                "SELECT 'deletion of ' || entity_type, stage_id FROM stage_deletion \
                 UNION ALL SELECT 'file', media_stage_id FROM file_managed WHERE id = $1 \
                 UNION ALL SELECT title, stage_id FROM item WHERE kind = 7 AND tenant_id = $2 \
                     AND title = 'late link' ORDER BY 1",
            )
            .bind(file)
            .bind(a.tenant)
            .fetch_all(&pool)
            .await
            .unwrap();
            assert_eq!(
                of_rows,
                [
                    ("deletion of item".to_string(), own),
                    ("deletion of url_alias".to_string(), own),
                    ("deletion of url_alias".to_string(), own),
                    ("file".to_string(), own),
                    ("late link".to_string(), own),
                ],
                "after {step}"
            );
            // From here on the network's stage is refused.
            let refused = sqlx::query("UPDATE item SET stage_id = $2 WHERE id = $1")
                .bind(staged)
                .bind(curated)
                .execute(&pool)
                .await;
            assert!(refused.is_err(), "the upgrade is over");
        }
    });
}

/// A save that is under way when its item's batch comes: the upgrade waits for it, takes
/// what it wrote with the item, and does not end it.
#[test]
fn the_upgrade_gives_way_to_a_save_under_way() {
    run_test(async {
        let db = scratch_db_migrated_before("s9_way", BEFORE).await;
        let pool = db.pool().clone();
        let curated = stage(&pool, "curated", "internal", 0).await;
        let a = site(&pool, "a").await;
        let (target, _) = item(&pool, &a, LIVE, "Target").await;
        let mut held = vec![];
        for n in 0..3 {
            let words = format!("item {n}");
            let (id, _) = item(&pool, &a, curated, &words).await;
            old_save(&pool, &a, id, curated, &words, &[]).await;
            held.push(id);
        }
        upgrade_to(&pool, "site_stages").await;
        let mut save = pool.begin().await.unwrap();
        sqlx::query("SELECT 1 FROM item WHERE id = $1 FOR UPDATE")
            .bind(held[1])
            .execute(&mut *save)
            .await
            .unwrap();
        let moving = tokio::spawn({
            let pool = pool.clone();
            async move { upgrade(&pool).await }
        });
        // The others have moved, so the upgrade is at the one that is held.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        loop {
            let left: i64 = sqlx::query_scalar("SELECT count(*) FROM item WHERE stage_id = $1")
                .bind(curated)
                .fetch_one(&pool)
                .await
                .unwrap();
            assert!(!moving.is_finished(), "it ended without the item");
            if left == 1 {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the upgrade waits for one item with every other"
            );
            assert!(
                std::time::Instant::now() < deadline,
                "the upgrade waits for one item with every other"
            );
            tokio::task::yield_now().await;
        }
        old_holds(
            &mut save,
            &a,
            held[1],
            curated,
            Uuid::now_v7(),
            "late words",
            &[target],
        )
        .await;
        save.commit().await.expect("the save under way ends well");
        moving.await.expect("the upgrade ends");
        assert_eq!(strays(&pool).await, 0);
        let own = copy_of(&pool, a.tenant, curated).await;
        let after = holds(&pool, held[1], own).await;
        assert_eq!(
            (after.stage, after.addresses, after.references, after.values),
            (
                own,
                vec!["/late-words".to_string()],
                vec![target],
                vec!["late words".to_string()]
            )
        );
    });
}

/// A database that has a row on the network's stage and on the copy both, as an earlier
/// run of the upgrade could leave it: the next run ends, and the newer content stays.
#[test]
fn an_upgrade_that_meets_both_rows_keeps_the_newer() {
    run_test(async {
        for newer_is_the_copy in [false, true] {
            let db = scratch_db_migrated_before("s9_both", BEFORE).await;
            let pool = db.pool().clone();
            let curated = stage(&pool, "curated", "internal", 0).await;
            let a = site(&pool, "a").await;
            let (target, _) = item(&pool, &a, LIVE, "Target").await;
            let (staged, _) = item(&pool, &a, curated, "staged").await;
            let (changed, base) = item(&pool, &a, LIVE, "changed").await;
            let (gone, _) = item(&pool, &a, LIVE, "gone").await;
            upgrade_to(&pool, "site_stages").await;
            let own = copy_of(&pool, a.tenant, curated).await;
            let tables = [
                "item",
                "item_reference",
                "url_alias",
                "item_revision",
                "stage_item_revision",
                "stage_deletion",
            ];
            for table in tables {
                sqlx::query(sqlx::AssertSqlSafe(format!(
                    "ALTER TABLE {table} DISABLE TRIGGER USER"
                )))
                .execute(&pool)
                .await
                .unwrap();
            }
            sqlx::query("UPDATE item SET stage_id = $2 WHERE id = $1")
                .bind(staged)
                .bind(own)
                .execute(&pool)
                .await
                .unwrap();
            for (on, at) in [
                (curated, 30_i64),
                (own, if newer_is_the_copy { 31 } else { 29 }),
            ] {
                let words = if on == own { "copy" } else { "network" };
                for sql in [
                    "INSERT INTO item_reference (target_id, source_id, field, stage_id, \
                         source_live_published, tenant_id) \
                     VALUES ($1, $2, 'field_related', $3, FALSE, $4)",
                ] {
                    sqlx::query(sql)
                        .bind(target)
                        .bind(staged)
                        .bind(on)
                        .bind(a.tenant)
                        .execute(&pool)
                        .await
                        .unwrap();
                }
                sqlx::query(
                    "INSERT INTO url_alias (id, source, alias, language, stage_id, created, \
                         changed, tenant_id, item_id, revision_id) \
                     VALUES (gen_random_uuid(), '/item/' || $1, '/same', 'en', $2, 1, $3, $4, $1, $5)",
                )
                .bind(staged)
                .bind(on)
                .bind(at)
                .bind(a.tenant)
                .bind(Uuid::from_u128(at as u128))
                .execute(&pool)
                .await
                .unwrap();
                let change = Uuid::now_v7();
                sqlx::query(
                    "INSERT INTO item_revision (id, item_id, author_id, title, status, fields, \
                         created, stage_id, tenant_id) VALUES ($1, $2, $3, $4, 1, '{}', $5, $6, $7)",
                )
                .bind(change)
                .bind(changed)
                .bind(a.author)
                .bind(words)
                .bind(at)
                .bind(on)
                .bind(a.tenant)
                .execute(&pool)
                .await
                .unwrap();
                sqlx::query(
                    "INSERT INTO stage_item_revision (stage_id, item_id, revision_id, \
                         base_revision_id, staged_at) VALUES ($1, $2, $3, $4, $5)",
                )
                .bind(on)
                .bind(changed)
                .bind(change)
                .bind(base)
                .bind(at)
                .execute(&pool)
                .await
                .unwrap();
                sqlx::query(
                    "INSERT INTO stage_deletion (stage_id, entity_type, entity_id, deleted_at) \
                     VALUES ($1, 'item', $2, $3)",
                )
                .bind(on)
                .bind(gone.to_string())
                .bind(at)
                .execute(&pool)
                .await
                .unwrap();
            }
            for table in tables {
                sqlx::query(sqlx::AssertSqlSafe(format!(
                    "ALTER TABLE {table} ENABLE TRIGGER USER"
                )))
                .execute(&pool)
                .await
                .unwrap();
            }
            upgrade(&pool).await;
            assert_eq!(strays(&pool).await, 0);
            let (title, at) = if newer_is_the_copy {
                ("copy", 31_i64)
            } else {
                ("network", 30)
            };
            let kept: Vec<(String, i64)> = sqlx::query_as(
                "SELECT 'address', changed FROM url_alias WHERE item_id = $1 AND stage_id = $4 \
                 UNION ALL SELECT r.title, p.staged_at FROM stage_item_revision p \
                     JOIN item_revision r ON r.id = p.revision_id \
                     WHERE p.item_id = $2 AND p.stage_id = $4 \
                 UNION ALL SELECT 'deletion', deleted_at FROM stage_deletion WHERE entity_id = $3 \
                 UNION ALL SELECT 'version ' || title, 0 FROM item_revision \
                     WHERE item_id = $2 AND stage_id = $4 \
                 UNION ALL SELECT 'reference', 0 FROM item_reference \
                     WHERE source_id = $1 AND stage_id = $4 ORDER BY 1",
            )
            .bind(staged)
            .bind(changed)
            .bind(gone.to_string())
            .bind(own)
            .fetch_all(&pool)
            .await
            .unwrap();
            let mut expected = vec![
                ("address".to_string(), at),
                (title.to_string(), at),
                ("deletion".to_string(), at),
                ("reference".to_string(), 0),
                ("version copy".to_string(), 0),
                ("version network".to_string(), 0),
            ];
            expected.sort();
            assert_eq!(kept, expected);
        }
    });
}

/// A site keeps every move of the editorial workflow: it gets a copy of each stage a
/// transition names, whether it has something in it or not.
#[test]
fn a_site_gets_every_stage_the_editorial_workflow_names() {
    run_test(async {
        let db = scratch_db_migrated_before("s9_flow", BEFORE).await;
        let pool = db.pool();
        for name in ["incoming", "curated", "review", "aside"] {
            stage(pool, name, "internal", 0).await;
        }
        let a = site(pool, "a").await;
        sqlx::query(
            "INSERT INTO site_config (key, value, tenant_id) VALUES ('workflow.editorial', $1, $2) \
                     ON CONFLICT (tenant_id, key) DO UPDATE SET value = EXCLUDED.value",
        )
        .bind(json!({ "transitions": [
            { "from": "live", "to": "incoming", "permission": "aside", "label": "aside" },
            { "from": "incoming", "to": "curated", "permission": "x", "label": "Curate" },
            { "from": "review", "to": "live", "permission": "x", "label": "Publish" },
            { "from": "nowhere", "to": "live", "permission": "x", "label": "Lost" },
        ]}))
        .bind(MAIN)
        .execute(pool)
        .await
        .unwrap();
        upgrade(pool).await;
        let names: Vec<String> = stages_of(pool, a.tenant)
            .await
            .into_iter()
            .map(|s| s.0)
            .collect();
        assert_eq!(names, ["curated", "incoming", "review"]);
    });
}
