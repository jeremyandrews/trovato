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
            UNION ALL SELECT r.stage_id, i.tenant_id FROM item_revision r \
                JOIN item i ON i.id = r.item_id \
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

// ---------------------------------------------------------------------------
// What earlier releases left behind
// ---------------------------------------------------------------------------

/// `sql` on `table` as an earlier release, or a statement by hand, could run it: without
/// the triggers that came since.
async fn as_before(pool: &PgPool, table: &str, sql: &str, ids: &[Uuid], words: &[&str]) {
    let mut tx = pool.begin().await.unwrap();
    let triggers = |on: &str| format!("ALTER TABLE {table} {on} TRIGGER USER");
    run(&mut tx, &(triggers("DISABLE")), &[], &[]).await;
    run(&mut tx, sql, ids, words).await;
    run(&mut tx, &(triggers("ENABLE")), &[], &[]).await;
    tx.commit().await.unwrap();
}

/// Each row that names a stage, with the network's stage it is in, or was, and the whole
/// row: the same before and after the upgrade. And the claims, and what hangs under what.
async fn every_row(pool: &PgPool, upgraded: bool) -> Vec<String> {
    let of = |stage: &str| {
        if upgraded {
            format!(
                "COALESCE((SELECT copied_from FROM site_stage WHERE tag_id = {stage}), {stage})::text"
            )
        } else {
            format!("{stage}::text")
        }
    };
    let mut rows = vec![];
    for (table, stage, minus) in [
        ("item", "stage_id", "search_vector"),
        ("item_revision", "stage_id", ""),
        ("item_reference", "stage_id", ""),
        ("item_unique", "stage_id", ""),
        ("url_alias", "stage_id", ""),
        ("stage_item_revision", "stage_id", ""),
        ("stage_deletion", "stage_id", ""),
        ("config_stage_association", "stage_id", ""),
        ("stage_retired_copy_translation", "stage_id", ""),
        ("file_managed", "media_stage_id", ""),
    ] {
        let found: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT '{table} ' || COALESCE({}, 'none') || ' ' || \
                 (to_jsonb(x) - '{stage}' - '{minus}')::text FROM {table} x",
            of(&format!("x.{stage}"))
        )))
        .fetch_all(pool)
        .await
        .unwrap_or_else(|e| panic!("read {table}: {e}"));
        rows.extend(found);
    }
    rows.sort();
    rows
}

/// Rows of a hosted site that are in a stage of the network still. A deletion record of a
/// kind nothing knows is no site's.
async fn left_behind(pool: &PgPool) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT x.what FROM ( \
            SELECT 'item ' || id AS what, stage_id, tenant_id FROM item \
            UNION ALL SELECT 'address ' || id, stage_id, tenant_id FROM url_alias \
            UNION ALL SELECT 'version ' || r.id, r.stage_id, i.tenant_id FROM item_revision r \
                JOIN item i ON i.id = r.item_id \
            UNION ALL SELECT 'reference ' || source_id, stage_id, tenant_id FROM item_reference \
            UNION ALL SELECT 'value ' || value_key, stage_id, tenant_id FROM item_unique \
            UNION ALL SELECT 'file ' || id, media_stage_id, tenant_id FROM file_managed \
            UNION ALL SELECT 'change ' || p.item_id, p.stage_id, i.tenant_id \
                FROM stage_item_revision p JOIN item i ON i.id = p.item_id \
            UNION ALL SELECT 'deletion ' || d.entity_id, d.stage_id, i.tenant_id \
                FROM stage_deletion d JOIN item i ON replace(i.id::text, '-', '') = \
                    lower(replace(d.entity_id, '-', '')) AND d.entity_type = 'item' \
            UNION ALL SELECT 'configuration ' || a.entity_id, a.stage_id, r.tenant_id \
                FROM config_stage_association a JOIN config_revision r ON r.id = a.target_revision_id \
            UNION ALL SELECT 'copy ' || c.copy_id, c.stage_id, i.tenant_id \
                FROM stage_retired_copy_translation c JOIN item i ON i.id = c.original_id) x \
         JOIN category_tag t ON t.id = x.stage_id \
         WHERE t.tenant_id <> x.tenant_id AND t.id <> $1 ORDER BY 1",
    )
    .bind(LIVE)
    .fetch_all(pool)
    .await
    .expect("look for what was left behind")
}

/// A link under one of another stage, the one it hangs under, and a staged page whose
/// address Live gives to another.
struct Old {
    hanging: Uuid,
    above: Uuid,
    unclaimed: Uuid,
}

/// One row of each kind an earlier release could leave, on `was`, in `curated`, `incoming`
/// and the stage whose settings are `lost`. `other` is another site.
async fn old_rows(
    pool: &PgPool,
    was: &Was,
    other: &Was,
    [curated, incoming, lost]: [Uuid; 3],
    name: &str,
) -> Old {
    fill(pool, was, curated, name).await;
    let (live, _) = item(pool, was, LIVE, &format!("{name} welcome")).await;
    alias(pool, was, LIVE, live, "/welcome").await;
    let mut staged = vec![];
    for (stage, path) in [
        // Two pages at one address, one on Live, one staged, and two in two stages
        // (20270102015808 keeps both and gives one the claim).
        (curated, "/welcome"),
        (curated, "/twice"),
        (incoming, "/twice"),
        // An address nobody claims: a save of the release before the claims took it away.
        (curated, "/unclaimed"),
        // What a stage without its settings holds (UPGRADING.md, "whose stage row is missing").
        (lost, "/lost"),
    ] {
        let (id, _) = item(pool, was, stage, &format!("{name} {path}")).await;
        as_before(
            pool,
            "url_alias",
            "INSERT INTO url_alias (id, source, alias, language, stage_id, created, tenant_id, item_id) \
             VALUES (gen_random_uuid(), '/item/' || $1[1], $2[1], 'en', $1[2], 7, $1[3], $1[1])",
            &[id, stage, was.tenant],
            &[path],
        )
        .await;
        sqlx::query(
            "INSERT INTO item_reference (target_id, source_id, field, stage_id, \
                 source_live_published, tenant_id) VALUES ($1, $2, 'field_related', $3, FALSE, $4)",
        )
        .bind(live)
        .bind(id)
        .bind(stage)
        .bind(was.tenant)
        .execute(pool)
        .await
        .unwrap();
        staged.push(id);
    }
    sqlx::query(
        "INSERT INTO item_unique (tenant_id, item_type, field, value_key, item_id, stage_id) \
         SELECT tenant_id, '*', 'alias:en', 'v:' || alias, item_id, stage_id FROM url_alias \
         WHERE alias = '/twice' AND tenant_id = $1 AND stage_id = $2",
    )
    .bind(was.tenant)
    .bind(incoming)
    .execute(pool)
    .await
    .unwrap();

    // Versions from before a version named its site: the column said the main site's. One
    // is the item's current one, one is pending, one is history.
    for of in &staged[..2] {
        as_before(
            pool,
            "item_revision",
            "UPDATE item_revision SET tenant_id = $1[2] WHERE item_id = $1[1] AND $2 IS NOT NULL",
            &[*of, MAIN],
            &[],
        )
        .await;
    }
    let (changed, base) = item(pool, was, LIVE, &format!("{name} long pending")).await;
    let pending = version(pool, was, changed, Some(incoming), "pending").await;
    let long_ago = version(pool, was, changed, Some(curated), "published long ago").await;
    // A version whose stage is gone, and one of a stage that says no stage.
    version(
        pool,
        was,
        changed,
        Some(Uuid::now_v7()),
        "of a stage that is gone",
    )
    .await;
    let of_none = version(pool, was, changed, None, "says Live").await;
    as_before(
        pool,
        "item_revision",
        "UPDATE item_revision SET tenant_id = $1[1] WHERE id = ANY ($1) AND $2 IS NOT NULL",
        &[MAIN, pending, long_ago],
        &[],
    )
    .await;
    for (stage, revision) in [(incoming, pending), (curated, of_none)] {
        sqlx::query(
            "INSERT INTO stage_item_revision (stage_id, item_id, revision_id, base_revision_id, \
                 staged_at) VALUES ($1, $2, $3, $4, 8)",
        )
        .bind(stage)
        .bind(changed)
        .bind(revision)
        .bind(base)
        .execute(pool)
        .await
        .unwrap();
    }

    // Rows that name another site than their item, as one that changed site leaves them.
    if was.tenant != MAIN && other.tenant != MAIN {
        as_before(
            pool,
            "url_alias",
            "INSERT INTO url_alias (id, source, alias, language, stage_id, created, tenant_id, item_id) \
             VALUES (gen_random_uuid(), '/item/' || $1[1], $2[1], 'en', $1[2], 7, $1[3], $1[1])",
            &[staged[0], curated, other.tenant],
            &[&format!("/moved-{name}")],
        )
        .await;
        sqlx::query(
            "INSERT INTO item_reference (target_id, source_id, field, stage_id, \
                 source_live_published, tenant_id) VALUES ($1, $2, 'field_moved', $3, FALSE, $4)",
        )
        .bind(live)
        .bind(staged[0])
        .bind(curated)
        .bind(other.tenant)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO item_unique (tenant_id, item_type, field, value_key, item_id, stage_id) \
             VALUES ($1, 'page', 'field_code', $2, $3, $4)",
        )
        .bind(other.tenant)
        .bind(format!("v:moved {name}"))
        .bind(staged[0])
        .bind(curated)
        .execute(pool)
        .await
        .unwrap();
    }

    // Menu links under one of another stage (UPGRADING.md, "A menu link's parent is checked
    // wherever a link is written"): of two stages, and of Live under a staged one.
    let links: Vec<Uuid> = {
        use common::menu_links::{Link, put};
        let under = |stage, parent: Option<Uuid>, words: &str| Link {
            stage_id: stage,
            parent_id: parent,
            ..Link::new(was.tenant, "main", "/somewhere", &format!("{name} {words}"))
        };
        let above = under(incoming, None, "above");
        let hanging = under(curated, None, "hanging");
        let on_live = under(LIVE, None, "on Live");
        let beside = under(curated, Some(hanging.id), "beside");
        let ids = vec![above.id, hanging.id, on_live.id];
        put(pool, &[above, hanging, on_live, beside]).await;
        ids
    };
    as_before(
        pool,
        "item",
        "UPDATE item SET fields = fields || jsonb_build_object('parent', $1[1]) \
         WHERE id IN ($1[2], $1[3]) AND $2 IS NOT NULL",
        &[links[0], links[1], links[2]],
        &[],
    )
    .await;

    // A translation of a staged page, and a comment on it.
    translation(pool, staged[1], curated, &format!("{name} in Italian")).await;
    sqlx::query(
        "INSERT INTO item (id, type, title, author_id, status, created, changed, fields, stage_id, \
             language, tenant_id, host_id, thread) \
         VALUES ($1, 'comment', 'A comment', $2, 1, 7, 7, '{}', $3, 'en', $4, $5, '01')",
    )
    .bind(Uuid::now_v7())
    .bind(was.author)
    .bind(curated)
    .bind(was.tenant)
    .bind(staged[1])
    .execute(pool)
    .await
    .expect("store a comment");
    // Deletions: of a thing that is gone, of an id written without its dashes, of a kind
    // nothing knows.
    let (going, _) = item(pool, was, LIVE, &format!("{name} going")).await;
    for (kind, id) in [
        ("item", Uuid::now_v7().to_string()),
        ("item", going.simple().to_string().to_uppercase()),
        ("tile", format!("no id of {name}")),
        ("widget", going.to_string()),
    ] {
        sqlx::query(
            "INSERT INTO stage_deletion (stage_id, entity_type, entity_id, deleted_at) \
             VALUES ($1, $2, $3, 9)",
        )
        .bind(curated)
        .bind(kind)
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
    }
    // Files, one of a stage that is gone; staged configuration; a retired copy's words.
    for stage in [curated, Uuid::now_v7()] {
        sqlx::query(
            "INSERT INTO file_managed (id, owner_id, filename, uri, filemime, filesize, status, \
                 created, changed, tenant_id, media_stage_id) \
             VALUES ($1, $2, 'a.png', 'local://' || $1::text, 'image/png', 1, 1, 7, 7, $3, $4)",
        )
        .bind(Uuid::now_v7())
        .bind(was.author)
        .bind(was.tenant)
        .bind(stage)
        .execute(pool)
        .await
        .unwrap();
    }
    let config = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO config_revision (id, entity_type, entity_id, data, created, tenant_id) \
         VALUES ($1, 'variable', $2, '{}', 7, $3)",
    )
    .bind(config)
    .bind(name)
    .bind(was.tenant)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO config_stage_association (stage_id, entity_type, entity_id, target_revision_id) \
         VALUES ($1, 'variable', $2, $3)",
    )
    .bind(curated)
    .bind(name)
    .bind(config)
    .execute(pool)
    .await
    .unwrap();
    for original in [live, Uuid::now_v7()] {
        sqlx::query(
            "INSERT INTO stage_retired_copy_translation (copy_id, original_id, stage_id, language, \
                 title, fields) VALUES ($1, $2, $3, 'it', 'words', '{}')",
        )
        .bind(Uuid::now_v7())
        .bind(original)
        .bind(curated)
        .execute(pool)
        .await
        .unwrap();
    }
    Old {
        hanging: links[1],
        above: links[0],
        unclaimed: staged[0],
    }
}

/// How the upgrade of [`what_earlier_releases_left_gets_through`] goes.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Way {
    AtOnce,
    StoppedBetweenFiles,
    StoppedBetweenBatches,
}

/// A database with a row of every kind an earlier release, or a statement by hand, could
/// leave that a rule of today would refuse.
struct Filled {
    sites: [Was; 3],
    old: Vec<Old>,
    curated: Uuid,
    before: Vec<String>,
}

async fn filled(pool: &PgPool) -> Filled {
    sqlx::query(
        "INSERT INTO language (id, label, weight, is_default, direction) \
         VALUES ('it', 'Italian', 1, FALSE, 'ltr') ON CONFLICT DO NOTHING",
    )
    .execute(pool)
    .await
    .unwrap();
    let curated = stage(pool, "curated", "internal", 0).await;
    let incoming = stage(pool, "incoming", "internal", 1).await;
    let lost = stage(pool, "lost", "internal", 2).await;
    let (main, a, b) = (
        site(pool, "main").await,
        site(pool, "a").await,
        site(pool, "b").await,
    );
    let mut old = vec![];
    for (was, other, name) in [(&main, &a, "main"), (&a, &b, "a"), (&b, &a, "b")] {
        old.push(old_rows(pool, was, other, [curated, incoming, lost], name).await);
    }
    // The stages themselves: one renamed from `live`, whose name another took, with
    // the name its copy would have; one public in Live's place; one whose settings are
    // gone; one a site made as a tag; one whose slug a tag of a site has.
    for (id, sql) in [
        (
            LIVE,
            "UPDATE stage_config SET machine_name = 'the_site', visibility = 'internal' WHERE tag_id = $1",
        ),
        (
            curated,
            "UPDATE stage_config SET machine_name = 'live', visibility = 'public' WHERE tag_id = $1",
        ),
        (
            incoming,
            "UPDATE stage_config SET machine_name = 'live_stage' WHERE tag_id = $1",
        ),
        (lost, "DELETE FROM stage_config WHERE tag_id = $1"),
        (
            curated,
            "UPDATE category_tag SET slug = 'same' WHERE id = $1",
        ),
        (
            incoming,
            "UPDATE category_tag SET slug = 'other' WHERE id = $1",
        ),
    ] {
        sqlx::query(sql).bind(id).execute(pool).await.unwrap();
    }
    for (tenant, slug) in [(a.tenant, "same"), (b.tenant, "other")] {
        sqlx::query(
            "INSERT INTO category (tenant_id, id, label) VALUES ($1, 'stages', 'Stages') \
             ON CONFLICT DO NOTHING",
        )
        .bind(tenant)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO category_tag (id, category_id, label, created, changed, slug, tenant_id) \
             VALUES ($1, 'stages', 'A tag', 1, 1, $2, $3)",
        )
        .bind(Uuid::now_v7())
        .bind(slug)
        .bind(tenant)
        .execute(pool)
        .await
        .unwrap();
    }
    for (tenant, slug, name) in [
        (b.tenant, "same", "of_a"),
        // And two with one slug nothing on the main site has.
        (a.tenant, "by-hand", "by_hand_a"),
        (b.tenant, "by-hand", "by_hand_b"),
    ] {
        sqlx::query(
            "WITH made AS (INSERT INTO category_tag (id, category_id, label, created, changed, slug, \
                 tenant_id) VALUES ($1, 'stages', 'Of a', 1, 1, $3, $2) RETURNING id) \
             INSERT INTO stage_config (tag_id, machine_name) SELECT id, $4 FROM made",
        )
        .bind(Uuid::now_v7())
        .bind(tenant)
        .bind(slug)
        .bind(name)
        .execute(pool)
        .await
        .unwrap();
    }
    // Publish records whose parts are no lists, and one that is.
    for odd in [
        json!(null),
        json!({}),
        json!("x"),
        json!([null, 1, "x", {}]),
    ] {
        sqlx::query(
            "INSERT INTO stage_publish (id, stage_id, stage_label, started, finished, \
                 fingerprint, resolution, plan, counts, items, groups, undo) \
             VALUES (gen_random_uuid(), $1, 'Curated', 1, 1, 'f', $2, $2, $2, $2, $2, $2)",
        )
        .bind(curated)
        .bind(&odd)
        .execute(pool)
        .await
        .unwrap();
    }
    Filled {
        before: every_row(pool, false).await,
        sites: [main, a, b],
        old,
        curated,
    }
}

/// The upgrade gets through, changes nothing of the rows of [`filled`] but the stage's name,
/// and the rules hold for the next write.
#[test]
fn what_earlier_releases_left_gets_through() {
    run_test(async {
        // Filled once, and copied for each way.
        let first = scratch_db_migrated_before("s9_old_rows", BEFORE).await;
        let rows = filled(first.pool()).await;
        first.pool().close().await;
        let run = trovato_test_utils::ScratchRun::begin_scratch_run().await;
        let rows = std::sync::Arc::new(rows);
        let goes = |way: Way| {
            let (label, rows) = (run.scratch_label("s9_old_rows"), rows.clone());
            let first = first.name().to_string();
            async move {
                let db = trovato_test_utils::ScratchDb::create_from_template(&label, &first).await;
                gets_through(db.pool(), &rows, way).await;
            }
        };
        side_by_side([
            tokio::spawn(goes(Way::AtOnce)),
            tokio::spawn(goes(Way::StoppedBetweenFiles)),
            tokio::spawn(goes(Way::StoppedBetweenBatches)),
        ])
        .await;
    });
}

/// Waits for all of `tasks`, then for none of them to have failed.
///
/// Tasks, not futures of one: a scratch database is dropped with its thread held, and the
/// server drops none while a neighbour's statement is half sent.
async fn side_by_side<const N: usize>(tasks: [tokio::task::JoinHandle<()>; N]) {
    let mut ended = vec![];
    for task in tasks {
        ended.push(task.await);
    }
    for end in ended {
        if let Err(e) = end {
            // Said again here: what a worker thread prints is shown with another test.
            let why = e.into_panic();
            let words = why.downcast_ref::<String>().cloned();
            panic!(
                "{}",
                words.unwrap_or_else(|| why
                    .downcast_ref::<&str>()
                    .map_or("no message", |w| w)
                    .to_string())
            );
        }
    }
}

async fn gets_through(pool: &PgPool, rows: &Filled, way: Way) {
    let Filled {
        sites: [main, a, b],
        old,
        curated,
        before,
    } = rows;
    let curated = *curated;
    match way {
        Way::AtOnce => {}
        Way::StoppedBetweenFiles => {
            for file in ["site_stages", "site_stages_run", "site_stages_publishes"] {
                upgrade_to(pool, file).await;
                // A save of the release before from a form that names the old stage
                // turns the address it found to that stage again. It claimed nothing
                // before, and is not refused for it now.
                sqlx::query(
                    "UPDATE url_alias SET stage_id = $1 WHERE alias = '/welcome' \
                     AND stage_id <> $2 AND tenant_id = $3",
                )
                .bind(curated)
                .bind(LIVE)
                .bind(a.tenant)
                .execute(pool)
                .await
                .unwrap_or_else(|e| panic!("a save after {file}: {e}"));
            }
        }
        Way::StoppedBetweenBatches => {
            upgrade_to(pool, "site_stages").await;
            // Somebody holds one item of the site whose turn is last, and the process
            // that moves one item at a time dies waiting for it.
            let last = a.tenant.max(b.tenant);
            let mut hold = pool.begin().await.unwrap();
            let held: Uuid = sqlx::query_scalar(
                "SELECT id FROM item WHERE tenant_id = $1 AND stage_id = $2 AND kind = 0 \
                 ORDER BY id DESC LIMIT 1 FOR UPDATE",
            )
            .bind(last)
            .bind(curated)
            .fetch_one(&mut *hold)
            .await
            .unwrap();
            let mut mover = pool.acquire().await.unwrap().detach();
            let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
                .fetch_one(&mut mover)
                .await
                .unwrap();
            let moving = tokio::spawn(async move {
                sqlx::query("CALL stages_to_their_sites(1)")
                    .execute(&mut mover)
                    .await
            });
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
            loop {
                let others: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM item WHERE stage_id = $1 AND tenant_id = $2 \
                     AND kind = 0 AND id <> $3",
                )
                .bind(curated)
                .bind(last)
                .bind(held)
                .fetch_one(pool)
                .await
                .unwrap();
                if others == 0 {
                    break;
                }
                assert!(!moving.is_finished(), "it ended: {:?}", moving.await);
                assert!(std::time::Instant::now() < deadline, "it moves the others");
                tokio::task::yield_now().await;
            }
            // By the role that signed in, which the sessions are of.
            let mut killer = pool.acquire().await.unwrap().detach();
            for sql in [
                "SET ROLE NONE".to_string(),
                format!("SELECT pg_terminate_backend({pid})"),
            ] {
                sqlx::query(sqlx::AssertSqlSafe(sql))
                    .execute(&mut killer)
                    .await
                    .unwrap();
            }
            assert!(moving.await.unwrap().is_err(), "the mover died");
            hold.rollback().await.unwrap();
            assert!(!left_behind(pool).await.is_empty(), "it was not through");
        }
    }
    upgrade(pool).await;

    let after = every_row(pool, true).await;
    let lost_rows: Vec<&String> = before.iter().filter(|r| !after.contains(r)).collect();
    let new_rows: Vec<&String> = after.iter().filter(|r| !before.contains(r)).collect();
    assert!(
        lost_rows.is_empty() && new_rows.is_empty(),
        "{way:?}: gone {lost_rows:#?}, new {new_rows:#?}"
    );
    assert_eq!(left_behind(pool).await, Vec::<String>::new(), "{way:?}");

    let by_hand: Vec<(String, Option<String>)> = sqlx::query_as(
        "SELECT c.machine_name, t.slug FROM stage_config c JOIN category_tag t ON t.id = c.tag_id \
         WHERE c.machine_name IN ('of_a', 'by_hand_a', 'by_hand_b') AND t.tenant_id = $1 ORDER BY 1",
    )
    .bind(MAIN)
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(
        by_hand,
        [
            ("by_hand_a".to_string(), Some("by-hand".to_string())),
            ("by_hand_b".to_string(), None),
            ("of_a".to_string(), None),
        ],
        "{way:?}: the first of one slug keeps it"
    );

    // The rules are in force for what is written from now on.
    let to_another_site = sqlx::query(
        "UPDATE item SET tenant_id = s.tenant_id, stage_id = s.tag_id FROM site_stage s \
         WHERE item.id = $1 AND s.tenant_id = $2 AND s.copied_from = item.stage_id",
    )
    .bind(old[0].hanging)
    .bind(a.tenant)
    .execute(pool)
    .await
    .expect_err("a link that changes its site keeps no parent there");
    assert_eq!(
        to_another_site
            .as_database_error()
            .and_then(|e| e.constraint()),
        Some("menu_link_parent_stage"),
        "{way:?}: {to_another_site}"
    );
    for (was, old) in [main, a, b].into_iter().zip(old) {
        let again = sqlx::query(
            "INSERT INTO url_alias (id, source, alias, language, stage_id, created, tenant_id) \
             SELECT gen_random_uuid(), '/item/' || $1, '/welcome-not', 'en', stage_id, 7, \
                    tenant_id FROM item WHERE id = $1",
        )
        .bind(old.unclaimed)
        .execute(pool)
        .await;
        again.expect("an address nobody has is free");
        let taken = sqlx::query(
            "UPDATE url_alias SET alias = '/welcome' WHERE alias = '/welcome-not' AND tenant_id = $1",
        )
        .bind(was.tenant)
        .execute(pool)
        .await;
        assert!(
            taken.is_err(),
            "{way:?}: an address somebody has is refused"
        );
        let moved: Result<_, sqlx::Error> = async {
            let mut tx = pool.begin().await?;
            sqlx::query(
                "UPDATE item SET fields = (fields - 'parent') || jsonb_build_object('_under', $2::uuid) \
                 WHERE id = (SELECT id FROM item WHERE kind = 7 AND title LIKE '%beside' \
                             AND tenant_id = $1)",
            )
            .bind(was.tenant)
            .bind(old.above)
            .execute(&mut *tx)
            .await?;
            tx.commit().await
        }
        .await;
        assert!(
            moved.is_err(),
            "{way:?}: a link is not hung under one of another stage"
        );
        sqlx::query("UPDATE item SET title = title || ' ' WHERE id = $1")
            .bind(old.hanging)
            .execute(pool)
            .await
            .expect("what hangs so can still be edited");
    }
}

/// A `workflow.editorial` the kernel cannot read is no workflow, and stops no upgrade.
#[test]
fn a_workflow_the_kernel_cannot_read_stops_no_upgrade() {
    run_test(async {
        // What the upgrade reads, asked after its first file, which makes the function.
        let db = scratch_db_migrated_before("s9_flow_odd", BEFORE).await;
        for name in ["incoming", "curated", "review"] {
            stage(db.pool(), name, "internal", 0).await;
        }
        upgrade_to(db.pool(), "site_stages").await;
        let good = json!({ "from": "incoming", "to": "curated", "permission": "p" });
        let spoilt = json!({ "transitions": [good, 7] });
        let by_place = json!({ "transitions": [["review", "curated", "p"]] });
        for (value, expected) in [
            (json!({ "transitions": ["curated"] }), vec![]),
            (json!({ "transitions": [null] }), vec![]),
            (json!({ "transitions": null }), vec![]),
            (json!({ "transitions": "curated" }), vec![]),
            (json!({ "transitions": { "from": "curated" } }), vec![]),
            (json!([]), vec![]),
            (json!("curated"), vec![]),
            (json!(null), vec![]),
            // One that cannot be read spoils the others.
            (spoilt.clone(), vec![]),
            (
                json!({ "transitions": [good, { "from": "review", "to": ["live"], "permission": "p" }] }),
                vec![],
            ),
            (
                json!({ "transitions": [good, { "from": "review", "to": "live" }] }),
                vec![],
            ),
            // One that says nothing does not.
            (
                json!({ "transitions": [good, { "from": "review", "to": "review", "permission": "p" },
                                        { "from": "review", "to": "live", "permission": " " },
                                        { "from": "review", "to": "nowhere", "permission": "p" }] }),
                vec!["curated", "incoming"],
            ),
            // As the kernel's reader takes it, by place.
            (by_place.clone(), vec!["curated", "review"]),
        ] {
            let stages: Vec<trovato_kernel::models::Stage> =
                ["live", "incoming", "curated", "review"]
                    .iter()
                    .map(|name| trovato_kernel::models::Stage {
                        id: Uuid::now_v7(),
                        label: (*name).to_string(),
                        description: None,
                        machine_name: (*name).to_string(),
                        visibility: trovato_kernel::models::stage::StageVisibility::Internal,
                        is_default: false,
                        copied: false,
                        weight: 0,
                        created: 0,
                        changed: 0,
                    })
                    .collect();
            let mut read: Vec<&str> =
                trovato_kernel::models::workflow::Workflow::resolve(Some(&value), &stages)
                    .transitions()
                    .iter()
                    .flat_map(|t| [t.from, t.to])
                    .filter_map(|id| stages.iter().find(|s| s.id == id))
                    .map(|s| s.machine_name.as_str())
                    .filter(|name| *name != "live")
                    .collect();
            read.sort_unstable();
            read.dedup();
            assert_eq!(read, expected, "the kernel reads {value}");

            editorial(db.pool(), &value).await;
            let names: Vec<String> = sqlx::query_scalar(
                "SELECT c.machine_name FROM editorial_stages() s (id) \
                 JOIN stage_config c ON c.tag_id = s.id ORDER BY 1",
            )
            .fetch_all(db.pool())
            .await
            .unwrap();
            assert_eq!(names, expected, "the upgrade reads {value}");
        }

        // And the whole upgrade copies what it read.
        let copies = |value: Value, expected: &'static [&'static str]| async move {
            let db = scratch_db_migrated_before("s9_flow_whole", BEFORE).await;
            let pool = db.pool();
            for name in ["incoming", "curated", "review"] {
                stage(pool, name, "internal", 0).await;
            }
            let a = site(pool, "a").await;
            editorial(pool, &value).await;
            upgrade(pool).await;
            let names: Vec<String> = stages_of(pool, a.tenant)
                .await
                .into_iter()
                .map(|s| s.0)
                .collect();
            assert_eq!(names, expected, "the upgrade copies what {value} names");
        };
        side_by_side([
            tokio::spawn(copies(spoilt, &[])),
            tokio::spawn(copies(by_place, &["curated", "review"])),
        ])
        .await;
    });
}

/// Sets the main site's `workflow.editorial`.
async fn editorial(pool: &PgPool, value: &Value) {
    sqlx::query(
        "INSERT INTO site_config (key, value, tenant_id) VALUES ('workflow.editorial', $1, $2) \
         ON CONFLICT (tenant_id, key) DO UPDATE SET value = EXCLUDED.value",
    )
    .bind(value)
    .bind(MAIN)
    .execute(pool)
    .await
    .unwrap();
}

/// A site the release before makes while the upgrade runs ends with what the others have:
/// its owner's permissions, the workflow's stages, and the network's default as its own,
/// also when an operator changed that default meanwhile.
#[test]
fn a_site_made_during_the_upgrade_has_what_the_others_have() {
    run_test(async {
        let db = scratch_db_migrated_before("s9_late_site", BEFORE).await;
        let pool = db.pool();
        let curated = stage(pool, "curated", "internal", 0).await;
        let incoming = stage(pool, "incoming", "internal", 1).await;
        stage(pool, "review", "internal", 2).await;
        sqlx::query("UPDATE stage_config SET is_default = (tag_id = $1)")
            .bind(Uuid::nil())
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("UPDATE stage_config SET is_default = TRUE WHERE tag_id = $1")
            .bind(curated)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO site_config (key, value, tenant_id) VALUES ('workflow.editorial', $1, $2) \
             ON CONFLICT (tenant_id, key) DO UPDATE SET value = EXCLUDED.value",
        )
        .bind(json!({ "transitions": [{ "from": "review", "to": "live", "permission": "x" }] }))
        .bind(MAIN)
        .execute(pool)
        .await
        .unwrap();
        let early = site(pool, "early").await;
        upgrade_to(pool, "site_stages").await;
        let late = site(pool, "late").await;
        sqlx::query("UPDATE stage_config SET is_default = FALSE WHERE is_default")
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("UPDATE stage_config SET is_default = TRUE WHERE tag_id = $1")
            .bind(incoming)
            .execute(pool)
            .await
            .unwrap();
        upgrade(pool).await;
        for was in [&early, &late] {
            let stages: Vec<(String, bool)> = stages_of(pool, was.tenant)
                .await
                .into_iter()
                .map(|s| (s.0, s.4))
                .filter(|s| s.0 != "curated")
                .collect();
            assert_eq!(
                stages,
                [
                    ("incoming".to_string(), true),
                    ("review".to_string(), false)
                ]
            );
            let held: Vec<(String, String)> = sqlx::query_as(
                "SELECT r.machine_name::text, p.permission::text FROM role_permissions p \
                 JOIN roles r ON r.id = p.role_id WHERE r.tenant_id = $1 \
                 AND p.permission IN ('administer site stages', 'use stages', 'publish stages') \
                 ORDER BY 2",
            )
            .bind(was.tenant)
            .fetch_all(pool)
            .await
            .unwrap();
            let owners = ["administer site stages", "publish stages", "use stages"]
                .map(|p| ("owner".to_string(), p.to_string()));
            assert_eq!(held, owners);
        }
    });
}

/// What the database said, as the migration's log shows it.
static SAID: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

struct Listen;

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Listen {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        struct Words(String);
        impl tracing::field::Visit for Words {
            fn record_debug(&mut self, _: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                self.0 += &format!("{value:?} ");
            }
        }
        if event.metadata().target() == "sqlx::postgres::notice"
            && *event.metadata().level() <= tracing::Level::WARN
        {
            let mut words = Words(String::new());
            event.record(&mut words);
            SAID.lock().unwrap().push(words.0);
        }
    }
}

/// Behind a long transaction, a vacuum or an index being built, the files that take every
/// table let saves go on, say what they wait for, and start again in a new transaction.
///
/// A save waits only behind a request for its table, so the requests are counted, not the
/// time: none behind a transaction that writes, and for a vacuum one a try, for the table it
/// is on.
#[test]
fn the_upgrade_waits_for_a_long_transaction_and_stalls_no_save() {
    run_test(async {
        use tracing_subscriber::layer::SubscriberExt;
        tracing::subscriber::set_global_default(tracing_subscriber::registry().with(Listen))
            .expect("the only subscriber in this binary");
        side_by_side([
            tokio::spawn(waits_without_asking("ROW EXCLUSIVE", "site_stages", 0)),
            tokio::spawn(waits_without_asking(
                "SHARE UPDATE EXCLUSIVE",
                "site_stages_done",
                1,
            )),
            tokio::spawn(an_index_is_built_meanwhile()),
        ])
        .await;
    });
}

/// The file `waiting` of the upgrade behind a transaction that holds `item_revision` in
/// `mode`: it asks for that one `first` times before it says so, and never with others in its hands.
async fn waits_without_asking(mode: &'static str, waiting: &'static str, first: usize) {
    let db = scratch_db_migrated_before("s9_wait", BEFORE).await;
    let pool = db.pool().clone();
    let a = site(&pool, "a").await;
    let (page, _) = item(&pool, &a, LIVE, "page").await;
    // A vacuum the database starts by itself would be one more in the way.
    sqlx::query("ALTER TABLE item_revision SET (autovacuum_enabled = false)")
        .execute(&pool)
        .await
        .unwrap();
    if waiting == "site_stages_done" {
        upgrade_to(&pool, "site_stages_publishes").await;
    }
    let mut long = pool.begin().await.unwrap();
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "LOCK TABLE item_revision IN {mode} MODE"
    )))
    .execute(&mut *long)
    .await
    .unwrap();
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *long)
        .await
        .unwrap();
    let moving = tokio::spawn({
        let pool = pool.clone();
        async move { upgrade(&pool).await }
    });
    let said = || {
        SAID.lock()
            .unwrap()
            .iter()
            .any(|s| s.contains("item_revision") && s.contains(&format!("process {pid}")))
    };
    // Saves go on for as long as it takes to say so.
    let saves = async {
        while !said() {
            assert!(!moving.is_finished(), "{mode}: it waits");
            for sql in [
                "UPDATE item SET changed = changed + 1 WHERE id = $1",
                "UPDATE url_alias SET changed = changed WHERE item_id = $1",
            ] {
                sqlx::query(sql).bind(page).execute(&pool).await.unwrap();
            }
            tokio::task::yield_now().await;
        }
    };
    // Each request by the moment it began to wait, so one seen twice counts once. Only the
    // upgrade asks for a table in this mode. Asked for after `item`, every save waits.
    let mut asked = std::collections::BTreeSet::<(bool, String)>::new();
    let watch = async {
        loop {
            let now: Vec<(bool, String)> = sqlx::query_as(
                "SELECT EXISTS (SELECT 1 FROM pg_locks i WHERE i.pid = l.pid AND i.granted \
                                  AND i.database = l.database AND i.mode = l.mode \
                                  AND i.relation = 'item'::regclass), \
                        l.pid || ' since ' || l.waitstart \
                 FROM pg_locks l WHERE l.relation = 'item_revision'::regclass AND NOT l.granted \
                   AND l.database = (SELECT oid FROM pg_database WHERE datname = current_database()) \
                   AND l.mode = 'ShareRowExclusiveLock' AND l.waitstart IS NOT NULL",
            )
            .fetch_all(&pool)
            .await
            .unwrap();
            asked.extend(now);
            let whole = asked.iter().filter(|(all, _)| *all).count();
            assert!(
                whole == 0 && asked.len() <= first,
                "{mode}: it asked, and every save waited behind it: {asked:#?}"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        tokio::select! { () = saves => {}, () = watch => {} }
    })
    .await
    .unwrap_or_else(|_| panic!("{mode}: saves go on, and it says what it waits for"));
    // The start of another session's transaction is only shown to some roles.
    assert!(
        !SAID.lock().unwrap().iter().any(|s| s.contains("since )")),
        "{mode}: a time it may not read is left out"
    );
    long.rollback().await.unwrap();
    moving
        .await
        .expect("the next try gets through once it ends");
}

async fn save_again(conn: &mut sqlx::PgConnection, page: Uuid) {
    sqlx::query("UPDATE item SET changed = changed + 1 WHERE id = $1")
        .bind(page)
        .execute(conn)
        .await
        .expect("a save waits its turn at most");
}

/// An index built concurrently waits for every older transaction to end, and the upgrade for
/// the index: one of its tries ends, and both get through.
async fn an_index_is_built_meanwhile() {
    let db = scratch_db_migrated_before("s9_index", BEFORE).await;
    let pool = db.pool().clone();
    let a = site(&pool, "a").await;
    let (page, _) = item(&pool, &a, LIVE, "page").await;
    let mut long = pool.begin().await.unwrap();
    save_again(&mut long, page).await;
    let building = tokio::spawn({
        let pool = pool.clone();
        async move {
            sqlx::query("CREATE INDEX CONCURRENTLY built_meanwhile ON item (title)")
                .execute(&pool)
                .await
        }
    });
    let eventually = |what: &'static str, sql: &'static str| {
        let pool = pool.clone();
        async move {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
            while !sqlx::query_scalar::<_, bool>(sql)
                .fetch_one(&pool)
                .await
                .unwrap()
            {
                assert!(std::time::Instant::now() < deadline, "{what}");
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        }
    };
    eventually(
        "the index waits for the change",
        "SELECT EXISTS (SELECT 1 FROM pg_locks l WHERE NOT l.granted AND l.locktype = 'virtualxid' \
             AND l.pid IN (SELECT pid FROM pg_locks WHERE relation = 'item'::regclass \
                           AND mode = 'ShareUpdateExclusiveLock' \
                           AND database = (SELECT oid FROM pg_database WHERE datname = current_database())))",
    )
    .await;
    let moving = tokio::spawn({
        let pool = pool.clone();
        async move { upgrade(&pool).await }
    });
    // It makes its functions first, in the transaction that then waits: the only one that has
    // written something and holds nothing of `item`.
    eventually(
        "the upgrade is in its first file",
        "SELECT EXISTS (SELECT 1 FROM pg_locks l JOIN pg_stat_activity a ON a.pid = l.pid \
             WHERE l.locktype = 'transactionid' AND l.granted AND a.datname = current_database() \
               AND NOT EXISTS (SELECT 1 FROM pg_locks i WHERE i.pid = l.pid \
                               AND i.relation = 'item'::regclass))",
    )
    .await;
    long.rollback().await.unwrap();
    let both = tokio::time::timeout(std::time::Duration::from_secs(60), async {
        building.await.unwrap().expect("the index is built");
        moving.await.expect("the upgrade gets through");
    });
    both.await
        .expect("the upgrade and the index wait for each other");
}

/// Writers that overlap never leave the tables alone, and saves of one staged page never leave
/// it alone: the upgrade gets its turn all the same.
#[test]
fn the_upgrade_gets_its_turn_among_steady_writers() {
    run_test(async {
        let db = scratch_db_migrated_before("s9_steady", BEFORE).await;
        let pool = db.pool().clone();
        let curated = stage(&pool, "curated", "internal", 0).await;
        let a = site(&pool, "a").await;
        let mut pages = vec![];
        for n in 0..4 {
            pages.push(item(&pool, &a, curated, &format!("page {n}")).await.0);
        }
        let (moved, in_its_turn) = (
            std::sync::atomic::AtomicBool::new(false),
            std::sync::atomic::AtomicBool::new(false),
        );
        let done =
            |flag: &std::sync::atomic::AtomicBool| flag.load(std::sync::atomic::Ordering::Relaxed);
        // Four writers of 0.8 s each, 0.2 s apart, each on its own page, until the first file
        // is through.
        let writer = |n: usize| {
            let (pool, page, in_its_turn) = (pool.clone(), pages[n], &in_its_turn);
            async move {
                let pace = std::time::Duration::from_millis(200);
                tokio::time::sleep(pace * u32::try_from(n).unwrap()).await;
                while !done(in_its_turn) {
                    let mut save = pool.begin().await.unwrap();
                    save_again(&mut save, page).await;
                    tokio::time::sleep(pace * 4).await;
                    save.commit().await.expect("no save is given up");
                }
            }
        };
        // Then one save after another of the first page, each asked for before the last ends.
        let chain = async {
            tokio::join!(writer(0), writer(1), writer(2), writer(3));
            let mut last = pool.begin().await.unwrap();
            save_again(&mut last, pages[0]).await;
            while !done(&moved) {
                let mut next = pool.begin().await.unwrap();
                let (_, ()) = tokio::join!(
                    async {
                        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                        last.commit().await.expect("no save is given up");
                    },
                    save_again(&mut next, pages[0])
                );
                last = next;
            }
            last.commit().await.unwrap();
        };
        let upgrade = async {
            // The writers are at work.
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            let pool = pool.clone();
            let moving = tokio::spawn(async move { upgrade(&pool).await });
            (moving,)
        };
        let watch = async {
            for (sql, flag) in [
                ("SELECT to_regclass('site_stage') IS NOT NULL", &in_its_turn),
                (
                    "SELECT NOT EXISTS (SELECT 1 FROM item i JOIN site_stage s ON s.copied_from = i.stage_id)",
                    &moved,
                ),
            ] {
                while !sqlx::query_scalar::<_, bool>(sql)
                    .fetch_one(&pool)
                    .await
                    .unwrap()
                {
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }
                flag.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        };
        let (_, (moving,), ()) = tokio::time::timeout(std::time::Duration::from_secs(90), async {
            tokio::join!(chain, upgrade, watch)
        })
        .await
        .expect("the upgrade gets its turn");
        moving.await.expect("the upgrade gets through");
    });
}
