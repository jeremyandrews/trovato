#![allow(clippy::unwrap_used, clippy::expect_used)]
//! What the upgrade to group types per site does (hosted tenancy part S10,
//! `docs/design/hosted-tenancy.md`, "What S10 built"): every site has its own copy
//! of every type it had from the network, and no group, member, role, content or
//! access changes.
//!
//! Each test has a database of its own. Requires Postgres and Redis.

mod common;

use common::TestApp;
use serde_json::{Value, json};
use sqlx::PgPool;
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::models::{Item, SiteConfig};
use trovato_kernel::tap::UserContext;
use trovato_kernel::tenant_scope::{self, Scope};
use uuid::Uuid;

/// The migration of this part, by its description.
const MIGRATION: &str = "incompatible_group_types_per_site";

/// Everything a group is made of but its type, as it is stored.
const GROUPS: &str = "SELECT 'item' AS k, to_jsonb(i) AS v FROM item i \
     UNION ALL SELECT 'relationship', to_jsonb(r) FROM group_relationship r \
     UNION ALL SELECT 'role', to_jsonb(m) FROM group_membership_role m \
     UNION ALL SELECT 'stats', to_jsonb(s) FROM group_stats s \
     ORDER BY 1, 2";

/// The group types and the item types.
const TYPES: &str = "SELECT 'group' AS k, to_jsonb(g) AS v FROM group_type g \
     UNION ALL SELECT 'main', to_jsonb(t) FROM item_type t \
     UNION ALL SELECT 'site', to_jsonb(s) FROM site_item_type s \
     UNION ALL SELECT 'grant', to_jsonb(p) FROM role_permissions p \
     ORDER BY 1, 2";

async fn rows(pool: &PgPool, sql: &'static str) -> Vec<Value> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT to_jsonb(q) FROM ({sql}) q"
    )))
    .fetch_all(pool)
    .await
    .unwrap()
}

async fn add_site(pool: &PgPool, name: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO tenant (id, name, machine_name, created) VALUES ($1, $2, $2, 1)")
        .bind(id)
        .bind(name)
        .execute(pool)
        .await
        .expect("a site");
    id
}

/// An item type the main site wrote, as the release before stores it.
async fn add_item_type(pool: &PgPool, name: &str) {
    sqlx::query(
        "INSERT INTO item_type (type, label, plugin, settings, template) \
         VALUES ($1, $1, 'core', '{\"fields\": []}', TRUE)",
    )
    .bind(name)
    .execute(pool)
    .await
    .expect("an item type");
}

/// The site's copy of a type of the main site's.
async fn give_item_type(pool: &PgPool, site: Uuid, name: &str) {
    sqlx::query(
        "INSERT INTO site_item_type (tenant_id, type, label, plugin, settings) \
         SELECT $1, type, label, plugin, settings FROM item_type WHERE type = $2",
    )
    .bind(site)
    .bind(name)
    .execute(pool)
    .await
    .expect("a site's item type");
}

async fn add_group_type(pool: &PgPool, site: Option<Uuid>, name: &str, config: Value) {
    sqlx::query(
        "INSERT INTO group_type (machine_name, label, config, created, changed, tenant_id) \
         VALUES ($1, 'Label of ' || $1, $2, 11, 22, $3)",
    )
    .bind(name)
    .bind(config)
    .bind(site)
    .execute(pool)
    .await
    .expect("a group type");
}

/// The rules of a type of notes: who is outside sees what is public, a member may
/// change their own note and the steward of a group any.
fn rules(visibility: &str) -> Value {
    json!({
        "visibility": visibility, "join_policy": "request", "creator_membership": true,
        "creator_roles": ["steward"], "max_members": 7, "invite_expiry_days": 3,
        "path_key": "x", "governs": ["view", "update", "delete"],
        "content_types": [{ "item_type": "note", "cardinality": 3 }],
        "roles": [
            { "name": "guest", "label": "Guest", "scope": "outsider", "admin": false,
              "site_roles": ["anonymous", "authenticated"],
              "permissions": ["view group", "view content"] },
            { "name": "member", "label": "Member", "scope": "insider", "admin": false,
              "site_roles": ["authenticated"],
              "permissions": ["view group", "view content", "update own content"] },
            { "name": "steward", "label": "Steward", "scope": "individual", "admin": true,
              "site_roles": [], "permissions": [] },
        ],
    })
}

async fn add_item(pool: &PgPool, site: Uuid, item_type: &str, title: &str, author: Uuid) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO item (id, type, title, author_id, status, created, changed, fields, \
                           tenant_id, item_group_id, stage_id) \
         VALUES ($1, $2, $3, $4, 1, 1, 1, '{}', $5, $1, $6)",
    )
    .bind(id)
    .bind(item_type)
    .bind(title)
    .bind(author)
    .bind(site)
    .bind(LIVE_STAGE_ID)
    .execute(pool)
    .await
    .expect("an item");
    id
}

async fn relate(
    pool: &PgPool,
    site: Uuid,
    group: Uuid,
    kind: &str,
    target: Uuid,
    state: &str,
) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO group_relationship \
         (id, group_id, kind, target_type, target_id, state, created, tenant_id) \
         VALUES ($1, $2, $3, CASE $3 WHEN 'member' THEN 'user' ELSE 'item' END, $4, $5, 5, $6)",
    )
    .bind(id)
    .bind(group)
    .bind(kind)
    .bind(target)
    .bind(state)
    .bind(site)
    .execute(pool)
    .await
    .expect("a relationship");
    id
}

/// A group of a site with the people around it.
struct Group {
    site: Uuid,
    group_type: &'static str,
    id: Uuid,
    note: Uuid,
    outsider: Uuid,
    member: Uuid,
    steward: Uuid,
}

async fn add_group(pool: &PgPool, site: Uuid, group_type: &'static str) -> Group {
    let mut people = Vec::new();
    for who in ["outsider", "member", "steward"] {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO users (id, name, pass, mail, tenant_id) VALUES ($1, $2, 'x', $3, $4)",
        )
        .bind(id)
        .bind(format!("{who} {id}"))
        .bind(format!("{id}@example.invalid"))
        .bind(site)
        .execute(pool)
        .await
        .expect("an account");
        people.push(id);
    }
    let id = add_item(pool, site, group_type, "A group", people[2]).await;
    let note = add_item(pool, site, "note", "A note", people[1]).await;
    relate(pool, site, id, "content", note, "active").await;
    relate(pool, site, id, "member", people[1], "active").await;
    let steward = relate(pool, site, id, "member", people[2], "active").await;
    sqlx::query("INSERT INTO group_membership_role (relationship_id, role) VALUES ($1, 'steward')")
        .bind(steward)
        .execute(pool)
        .await
        .expect("a steward");
    sqlx::query("INSERT INTO group_stats (group_id, member_count, content_count, last_activity) VALUES ($1, 2, 1, 9)")
        .bind(id)
        .execute(pool)
        .await
        .expect("the counts");
    Group {
        site,
        group_type,
        id,
        note,
        outsider: people[0],
        member: people[1],
        steward: people[2],
    }
}

async fn migrate(pool: &PgPool) -> anyhow::Result<()> {
    trovato_kernel::db::run_migrations(pool).await?;
    SiteConfig::mark_installed(pool).await?;
    Ok(())
}

/// Who owns a type `name`, by machine name; the main site's is `default`.
async fn owners(pool: &PgPool, name: &str) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT COALESCE(t.machine_name, 'default') FROM group_type g \
         LEFT JOIN tenant t ON t.id = g.tenant_id WHERE g.machine_name = $1 ORDER BY 1",
    )
    .bind(name)
    .fetch_all(pool)
    .await
    .unwrap()
}

/// Two network types: one site uses both, one uses none, one has a type of its own
/// beside them. Every site gets both, nothing of a group is written, and an
/// outsider, a member and a steward may do with every group and every note what the
/// network's type let them do. A second start changes nothing.
#[tokio::test(flavor = "multi_thread")]
async fn the_upgrade_gives_each_site_its_types_and_changes_no_access() {
    let db = common::migrated_db::scratch_db_migrated_before("bg57s10_up", MIGRATION).await;
    let pool = db.pool().clone();
    let (busy, idle, maker) = (
        add_site(&pool, "busy").await,
        add_site(&pool, "idle").await,
        add_site(&pool, "maker").await,
    );
    for name in ["note", "open_club", "shut_club"] {
        add_item_type(&pool, name).await;
        for site in [busy, idle, maker] {
            give_item_type(&pool, site, name).await;
        }
    }
    sqlx::query(
        "INSERT INTO site_item_type (tenant_id, type, label, settings) \
         VALUES ($1, 'guild', 'Guild', '{\"fields\": []}')",
    )
    .bind(maker)
    .execute(&pool)
    .await
    .unwrap();
    add_group_type(&pool, None, "open_club", rules("public")).await;
    add_group_type(&pool, None, "shut_club", rules("private")).await;
    add_group_type(&pool, Some(maker), "guild", rules("private")).await;
    let mut groups = Vec::new();
    for (site, name) in [
        (busy, "open_club"),
        (busy, "shut_club"),
        (maker, "open_club"),
        (maker, "guild"),
        (DEFAULT_TENANT_ID, "open_club"),
        (DEFAULT_TENANT_ID, "shut_club"),
    ] {
        groups.push(add_group(&pool, site, name).await);
    }
    let before = rows(&pool, GROUPS).await;

    migrate(&pool).await.expect("the upgrade");
    assert_eq!(rows(&pool, GROUPS).await, before, "a group was written");
    for name in ["open_club", "shut_club"] {
        assert_eq!(
            owners(&pool, name).await,
            ["busy", "default", "idle", "maker"],
            "{name}"
        );
        let same: bool = sqlx::query_scalar(
            "SELECT count(DISTINCT (label, config, created, changed)) = 1 FROM group_type \
             WHERE machine_name = $1",
        )
        .bind(name)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(same, "a copy of {name} says something else");
    }
    assert_eq!(owners(&pool, "guild").await, ["maker"]);

    let url = db.url();
    let app = TestApp::for_site(move |config| {
        config.database_url = url;
        config.database_max_connections = 5;
        config.runtime.tenant_resolution = TenantResolution::Host;
        config.runtime.network_host = Some("network.bg57s10-up.invalid".to_string());
    })
    .await;
    for group in &groups {
        let scope = Scope {
            tenant: group.site,
            network_host: group.site == DEFAULT_TENANT_ID,
        };
        let open = group.group_type == "open_club";
        // May each see, change and delete the note; and the same of the group.
        let expected = [
            (
                UserContext::anonymous(),
                [open, false, false],
                [open, false, false],
            ),
            (
                signed_in(group.outsider),
                [open, false, false],
                [open, false, false],
            ),
            (
                signed_in(group.member),
                [true, true, false],
                [true, false, false],
            ),
            (
                signed_in(group.steward),
                [true, true, true],
                [true, true, true],
            ),
        ];
        for (viewer, of_note, of_group) in expected {
            for (id, wanted) in [(group.note, of_note), (group.id, of_group)] {
                let item = Item::find_by_id(&pool, id).await.unwrap().unwrap();
                let (mut decided, mut listed) = ([false; 3], [false; 3]);
                for (at, op) in ["view", "update", "delete"].into_iter().enumerate() {
                    decided[at] = tenant_scope::scope(
                        scope,
                        app.state.items().check_access(&item, op, &viewer),
                    )
                    .await
                    .unwrap();
                    let predicate = tenant_scope::scope(
                        scope,
                        app.state.groups().access_predicate(op, &viewer, None),
                    )
                    .await
                    .unwrap()
                    .expect("the types govern");
                    listed[at] = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                        "SELECT EXISTS (SELECT 1 FROM item WHERE id = $1 AND ({predicate}))"
                    )))
                    .bind(id)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
                }
                let who = viewer.id;
                assert_eq!(decided, wanted, "{} {id} for {who}", group.group_type);
                assert_eq!(listed, wanted, "{} {id} listed for {who}", group.group_type);
            }
        }
    }
    let after = rows(&pool, TYPES).await;
    trovato_kernel::db::run_migrations(&pool).await.unwrap();
    assert_eq!(rows(&pool, TYPES).await, after, "a second start wrote");
}

fn signed_in(id: Uuid) -> UserContext {
    UserContext::authenticated(id, vec!["access content".to_string()])
}

/// Rows the releases before took do not stop the upgrade: types whose settings miss
/// keys or hold another kind of value, one listing item types no site or not every
/// site has, one without an item type, and a disabled site. A site gets the item
/// types of its copies it lacks, with the comment type one names; what it has is
/// kept as it is.
#[tokio::test(flavor = "multi_thread")]
async fn the_upgrade_takes_every_old_row_and_gives_missing_item_types() {
    let db = common::migrated_db::scratch_db_migrated_before("bg57s10_odd", MIGRATION).await;
    let pool = db.pool().clone();
    let (lacks, has) = (add_site(&pool, "lacks").await, add_site(&pool, "has").await);
    sqlx::query("UPDATE tenant SET status = FALSE WHERE id = $1")
        .bind(has)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO roles (id, name, tenant_id, local_name, machine_name) \
         VALUES ($1, 'system@lacks', $2, 'system', 'system')",
    )
    .bind(Uuid::now_v7())
    .bind(lacks)
    .execute(&pool)
    .await
    .expect("the site's system role");
    sqlx::query(
        "INSERT INTO item_type (type, label, plugin, settings, kind, template) \
         VALUES ('remark', 'Remark', 'core', '{\"fields\": []}', 'comment', TRUE)",
    )
    .execute(&pool)
    .await
    .unwrap();
    for name in ["club", "note"] {
        add_item_type(&pool, name).await;
    }
    sqlx::query(
        "UPDATE item_type SET settings = '{\"fields\": [], \"comment_type\": \"remark\"}' \
         WHERE type = 'note'",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO site_search_field_config (tenant_id, item_type, field_name, weight) \
         VALUES ($1, 'note', 'field_x', 'A')",
    )
    .bind(DEFAULT_TENANT_ID)
    .execute(&pool)
    .await
    .unwrap();
    for name in ["club", "note"] {
        give_item_type(&pool, has, name).await;
    }
    sqlx::query("UPDATE site_item_type SET label = 'Ours' WHERE tenant_id = $1")
        .bind(has)
        .execute(&pool)
        .await
        .unwrap();
    add_group_type(&pool, None, "club", rules("public")).await;
    let odd = [
        ("bare", json!({})),
        ("no_list", json!({ "content_types": null })),
        (
            "not_a_list",
            json!({ "content_types": { "item_type": "note" } }),
        ),
        (
            "texts",
            json!({ "content_types": ["note", 3, null, { "cardinality": 1 }] }),
        ),
        (
            "gone",
            json!({ "content_types": [{ "item_type": "no_such_type" }] }),
        ),
        ("a_list", json!([])),
    ];
    for (name, config) in &odd {
        add_group_type(&pool, None, name, config.clone()).await;
    }
    let long = "x".repeat(64);
    add_group_type(&pool, None, &long, rules("private")).await;

    migrate(&pool).await.expect("the upgrade takes old rows");
    for name in odd.iter().map(|(name, _)| *name).chain(["club", &long]) {
        assert_eq!(
            owners(&pool, name).await,
            ["default", "has", "lacks"],
            "{name}"
        );
    }
    let labels: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT t.machine_name, s.type, s.label FROM site_item_type s \
         JOIN tenant t ON t.id = s.tenant_id WHERE s.type IN ('club', 'note', 'remark') \
         ORDER BY 1, 2",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    let labels: Vec<(&str, &str, &str)> = labels
        .iter()
        .map(|(a, b, c)| (a.as_str(), b.as_str(), c.as_str()))
        .collect();
    assert_eq!(
        labels,
        [
            ("has", "club", "Ours"),
            ("has", "note", "Ours"),
            ("lacks", "club", "club"),
            ("lacks", "note", "note"),
            ("lacks", "remark", "Remark"),
        ]
    );
    let weights: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM site_search_field_config WHERE tenant_id = $1 AND item_type = 'note'",
    )
    .bind(lacks)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(weights, 1, "the type comes with its search weights");
    let may: Vec<String> = sqlx::query_scalar(
        "SELECT permission FROM role_permissions p JOIN roles r ON r.id = p.role_id \
         WHERE r.tenant_id = $1 AND permission IN ('create club content', 'create note content') \
         ORDER BY 1",
    )
    .bind(lacks)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(may, ["create club content", "create note content"]);
}

/// A site with a type of a network type's name, which no release could store, stops
/// the upgrade before it changes anything, and the message names the rows. Once it
/// is settled the upgrade runs.
#[tokio::test(flavor = "multi_thread")]
async fn a_name_of_a_site_and_the_network_stops_the_upgrade() {
    let db = common::migrated_db::scratch_db_migrated_before("bg57s10_clash", MIGRATION).await;
    let pool = db.pool().clone();
    let site = add_site(&pool, "twice").await;
    add_group_type(&pool, None, "club", rules("public")).await;
    sqlx::query("ALTER TABLE group_type DISABLE TRIGGER group_type_no_shadow")
        .execute(&pool)
        .await
        .unwrap();
    add_group_type(&pool, Some(site), "club", rules("private")).await;
    sqlx::query("ALTER TABLE group_type ENABLE TRIGGER group_type_no_shadow")
        .execute(&pool)
        .await
        .unwrap();
    let before = rows(&pool, TYPES).await;
    let refused = format!("{:#}", migrate(&pool).await.expect_err("the upgrade stops"));
    for word in ["club", "twice"] {
        assert!(refused.contains(word), "{refused}");
    }
    assert_eq!(
        rows(&pool, TYPES).await,
        before,
        "the stop changed something"
    );
    sqlx::query("DELETE FROM group_type WHERE tenant_id = $1")
        .bind(site)
        .execute(&pool)
        .await
        .unwrap();
    migrate(&pool).await.expect("the upgrade runs");
    assert_eq!(owners(&pool, "club").await, ["default", "twice"]);
}
