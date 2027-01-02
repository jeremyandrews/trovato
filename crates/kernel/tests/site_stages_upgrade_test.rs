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
