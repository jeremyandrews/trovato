//! A conversation data set for the plan test and the benchmark (B298d),
//! written with `generate_series` and removed again by `Seed::remove`.
//!
//! Users, conversations and messages get ids derived from a number, so any
//! statement can name the nth user without a lookup table. Everything the seed
//! writes carries its own two item types and a user name prefix, so removal is
//! by type and by prefix and cannot touch anything else.
//!
//! The seed writes straight to the tables (no revisions, no search index
//! rows, no triggers): it measures how the inbox and thread queries read, not
//! how a message is saved.

#![allow(dead_code)]

mod diag;

use sqlx::PgPool;
use trovato_kernel::gather::{GatherQueryBuilder, QueryDefinition};
use trovato_kernel::group::conversation::{self, group_type, message_fields};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

/// The shape of a seed.
#[derive(Clone, Copy, Debug)]
pub struct Shape {
    /// Users in all; the first `heavy` are the heavy ones.
    pub users: i64,
    /// Conversations of two members in all.
    pub conversations: i64,
    /// Heavy users, each in `heavy_conversations` conversations.
    pub heavy: i64,
    pub heavy_conversations: i64,
    /// Messages per conversation a heavy user is in; one elsewhere.
    pub heavy_messages: i64,
}

#[derive(Clone)]
pub struct Seed {
    pub shape: Shape,
    pub conversation: String,
    pub message: String,
    pub prefix: String,
}

/// `n` as the id of a user, conversation (`'c'`) or message (`'m'`, with its
/// message number below 16 in the low nibble): a SQL expression.
const USER_ID: &str = "('b298d000-0000-4000-8000-' || lpad(to_hex({n}), 12, '0'))::uuid";
const CONV_ID: &str = "('b298dc00-0000-4000-8000-' || lpad(to_hex({n}), 12, '0'))::uuid";
const MSG_ID: &str = "('b298dd00-0000-4000-8000-' || lpad(to_hex({n}), 12, '0'))::uuid";

fn expr(template: &str, n: &str) -> String {
    template.replace("{n}", n)
}

pub fn user_id(n: i64) -> Uuid {
    Uuid::parse_str(&format!("b298d000-0000-4000-8000-{n:012x}")).unwrap()
}

pub fn conversation_id(n: i64) -> Uuid {
    Uuid::parse_str(&format!("b298dc00-0000-4000-8000-{n:012x}")).unwrap()
}

pub fn message_id(conversation: i64, j: i64) -> Uuid {
    Uuid::parse_str(&format!(
        "b298dd00-0000-4000-8000-{:012x}",
        conversation * 16 + j
    ))
    .unwrap()
}

async fn run(pool: &PgPool, label: &str, sql: String) {
    let mut conn = pool.acquire().await.expect("connection");
    run_on(&mut conn, label, sql).await;
}

/// Run one seed statement on `conn`, so session state (the random seed) holds.
async fn run_on(conn: &mut sqlx::PgConnection, label: &str, sql: String) {
    diag::session(&mut *conn).await;
    diag::say(&format!("start {label}"));
    let started = std::time::Instant::now();
    let done = sqlx::query(sqlx::AssertSqlSafe(sql))
        .execute(conn)
        .await
        .unwrap_or_else(|e| panic!("seed step '{label}': {e}"));
    diag::say(&format!(
        "done {label} in {:.1}s",
        started.elapsed().as_secs_f64()
    ));
    println!(
        "seed: {label}: {} rows in {:.1}s",
        done.rows_affected(),
        started.elapsed().as_secs_f64()
    );
}

impl Seed {
    /// Create the item types and the group type (through the services), then
    /// write the data and `ANALYZE`.
    pub async fn write(app: &'static super::common::TestApp, shape: Shape) -> Self {
        let sfx = Uuid::now_v7().simple().to_string();
        let sfx = &sfx[sfx.len() - 8..];
        let seed = Seed {
            shape,
            conversation: format!("b298dc{sfx}"),
            message: format!("b298dm{sfx}"),
            prefix: format!("b298dseed_{sfx}_"),
        };
        diag::say("seed write starts");
        let sampler = diag::spawn_sampler();
        {
            let cleanup = seed.clone();
            super::common::defer_cleanup(move || async move {
                diag::say("remove starts");
                cleanup.remove(app).await;
                diag::say("remove done");
                sampler.abort();
                assert_eq!(cleanup.leftovers(&app.db).await, 0, "the seed is gone");
            });
        }
        app.state
            .content_types()
            .create(&seed.message, "B298d message", None, message_fields())
            .await
            .expect("message type");
        app.state
            .groups()
            .save_type(&group_type(&seed.conversation, &seed.message))
            .await
            .expect("conversation type");
        seed.rows(&app.db).await;
        seed
    }

    async fn rows(&self, pool: &PgPool) {
        let Shape {
            users,
            conversations,
            heavy,
            heavy_conversations,
            heavy_messages,
        } = self.shape;
        let heavy_total = heavy * heavy_conversations;
        assert!(heavy_total <= conversations && heavy < users);
        assert!(heavy_messages < 16);
        let mut conn = pool.acquire().await.expect("connection");
        sqlx::query("SELECT setseed(0.298)")
            .execute(&mut *conn)
            .await
            .unwrap();

        // Users.
        run(
            pool,
            "users",
            format!(
                "INSERT INTO users (id, name, pass, mail, status, is_admin) \
                 SELECT {id}, '{prefix}' || n, 'x', '{prefix}' || n || '@example.invalid', 1, false \
                 FROM generate_series(1, {users}) AS n",
                id = expr(USER_ID, "n"),
                prefix = self.prefix,
            ),
        )
        .await;

        // Which two users each conversation holds, and when it was last
        // active, in a table of its own so every later statement agrees.
        sqlx::query("DROP TABLE IF EXISTS b298d_seed_plan")
            .execute(pool)
            .await
            .unwrap();
        run_on(
            &mut conn,
            "plan table",
            format!(
                "CREATE TABLE b298d_seed_plan AS \
                 SELECT c, u1, u2, \
                        extract(epoch FROM now())::bigint - floor(random() * 365 * 86400)::bigint AS active, \
                        (c <= {heavy_total}) AS is_heavy \
                 FROM ( \
                   SELECT c, \
                          CASE WHEN c <= {heavy_total} THEN (c - 1) / {heavy_conversations} + 1 \
                               ELSE {heavy} + 1 + floor(random() * ({users} - {heavy}))::bigint END AS u1, \
                          {heavy} + 1 + floor(random() * ({users} - {heavy}))::bigint AS r2 \
                   FROM generate_series(1, {conversations}) AS c) p, \
                 LATERAL (SELECT CASE WHEN p.r2 = p.u1 THEN {heavy} + 1 + (p.u1 - {heavy}) % ({users} - {heavy}) \
                                      ELSE p.r2 END AS u2) q"
            ),
        )
        .await;
        sqlx::query("ALTER TABLE b298d_seed_plan ADD PRIMARY KEY (c)")
            .execute(pool)
            .await
            .unwrap();

        // Items, with the item triggers off for this one transaction: none of
        // their work (search vector, index queue) is part of what is measured.
        let mut tx = pool.begin().await.unwrap();
        diag::session(&mut *tx).await;
        sqlx::query("ALTER TABLE item DISABLE TRIGGER USER")
            .execute(&mut *tx)
            .await
            .expect("disable item triggers (needs the table owner)");
        let conv = format!(
            "INSERT INTO item (id, type, title, author_id, status, created, changed, fields) \
             SELECT {cid}, '{ty}', 'b298dseed conversation ' || c, {uid}, 1, active - 60, active, '{{}}'::jsonb \
             FROM b298d_seed_plan",
            cid = expr(CONV_ID, "c"),
            uid = expr(USER_ID, "u1"),
            ty = self.conversation,
        );
        let msgs = format!(
            "INSERT INTO item (id, type, title, author_id, status, created, changed, fields) \
             SELECT {mid}, '{ty}', 'b298dseed message ' || c || ' ' || j, \
                    CASE WHEN j % 2 = 0 THEN {u1} ELSE {u2} END, 1, \
                    active - (({heavy_messages}) - j) * 60, active - (({heavy_messages}) - j) * 60, \
                    '{{\"body\": {{\"value\": \"hello\", \"format\": \"plain_text\"}}}}'::jsonb \
             FROM b298d_seed_plan p, LATERAL generate_series(1, CASE WHEN p.is_heavy THEN {heavy_messages} ELSE 1 END) AS j",
            mid = expr(MSG_ID, "(c * 16 + j)"),
            u1 = expr(USER_ID, "u1"),
            u2 = expr(USER_ID, "u2"),
            ty = self.message,
        );
        for (label, sql) in [("conversation items", conv), ("message items", msgs)] {
            diag::say(&format!("start {label}"));
            let started = std::time::Instant::now();
            let done = sqlx::query(sqlx::AssertSqlSafe(sql))
                .execute(&mut *tx)
                .await
                .unwrap_or_else(|e| panic!("seed step '{label}': {e}"));
            diag::say(&format!(
                "done {label} in {:.1}s",
                started.elapsed().as_secs_f64()
            ));
            println!(
                "seed: {label}: {} rows in {:.1}s",
                done.rows_affected(),
                started.elapsed().as_secs_f64()
            );
        }
        sqlx::query("ALTER TABLE item ENABLE TRIGGER USER")
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();

        // Memberships, grouped content and the counts.
        run(
            pool,
            "memberships",
            format!(
                "INSERT INTO group_relationship (id, group_id, kind, target_type, target_id, owner_id, state, created) \
                 SELECT gen_random_uuid(), {cid}, 'member', 'user', {uid}, NULL, 'active', active - 60 \
                 FROM b298d_seed_plan, LATERAL (VALUES (u1), (u2)) AS m(u)",
                cid = expr(CONV_ID, "c"),
                uid = expr(USER_ID, "m.u"),
            ),
        )
        .await;
        run(
            pool,
            "grouped messages",
            format!(
                "INSERT INTO group_relationship (id, group_id, kind, target_type, target_id, owner_id, state, created) \
                 SELECT gen_random_uuid(), {cid}, 'content', 'item', {mid}, NULL, 'active', \
                        active - (({heavy_messages}) - j) * 60 \
                 FROM b298d_seed_plan p, LATERAL generate_series(1, CASE WHEN p.is_heavy THEN {heavy_messages} ELSE 1 END) AS j",
                cid = expr(CONV_ID, "c"),
                mid = expr(MSG_ID, "(c * 16 + j)"),
            ),
        )
        .await;
        run(
            pool,
            "stats",
            format!(
                "INSERT INTO group_stats (group_id, member_count, content_count, last_activity) \
                 SELECT {cid}, 2, CASE WHEN is_heavy THEN {heavy_messages} ELSE 1 END, active \
                 FROM b298d_seed_plan",
                cid = expr(CONV_ID, "c"),
            ),
        )
        .await;
        sqlx::query("DROP TABLE b298d_seed_plan")
            .execute(pool)
            .await
            .unwrap();
        for table in ["users", "item", "group_relationship", "group_stats"] {
            let started = std::time::Instant::now();
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "VACUUM (ANALYZE, PARALLEL 0) {table}"
            )))
            .execute(pool)
            .await
            .unwrap();
            println!(
                "seed: VACUUM ANALYZE {table}: {:.1}s",
                started.elapsed().as_secs_f64()
            );
            diag::say(&format!(
                "VACUUM ANALYZE {table} in {:.1}s",
                started.elapsed().as_secs_f64()
            ));
        }
    }

    /// The context a request by heavy user `n` (1 based) carries.
    pub fn viewer(&self, n: i64) -> UserContext {
        UserContext::authenticated(user_id(n), vec!["access content".to_string()])
            .with_roles(vec!["authenticated user".to_string()])
    }

    /// Remove everything the seed wrote, and the types. Item and user
    /// triggers are off for the one transaction that deletes in bulk (they
    /// would queue a search index row per message), so the memberships go
    /// by their group, which the foreign key cascades.
    pub async fn remove(&self, app: &super::common::TestApp) {
        let pool = &app.db;
        let _ = sqlx::query("DROP TABLE IF EXISTS b298d_seed_plan")
            .execute(pool)
            .await;
        let mut tx = pool.begin().await.expect("begin");
        diag::session(&mut *tx).await;
        sqlx::query("ALTER TABLE item DISABLE TRIGGER USER")
            .execute(&mut *tx)
            .await
            .expect("disable item triggers");
        sqlx::query("ALTER TABLE users DISABLE TRIGGER USER")
            .execute(&mut *tx)
            .await
            .expect("disable user triggers");
        diag::say("remove: DELETE FROM group_relationship");
        sqlx::query("DELETE FROM group_relationship WHERE group_id IN (SELECT id FROM item WHERE type = $1)")
            .bind(&self.conversation)
            .execute(&mut *tx)
            .await
            .unwrap();
        diag::say("remove: DELETE FROM item WHERE type = ");
        sqlx::query("DELETE FROM item WHERE type = $1 OR type = $2")
            .bind(&self.conversation)
            .bind(&self.message)
            .execute(&mut *tx)
            .await
            .unwrap();
        diag::say("remove: DELETE FROM users WHERE name L");
        sqlx::query("DELETE FROM users WHERE name LIKE $1")
            .bind(format!("{}%", self.prefix))
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query("ALTER TABLE item ENABLE TRIGGER USER")
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query("ALTER TABLE users ENABLE TRIGGER USER")
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.expect("commit");
        diag::say("remove: committed");
        let _ = app.state.groups().delete_type(&self.conversation).await;
        let _ = trovato_kernel::models::ItemType::delete(pool, &self.conversation).await;
        let _ = trovato_kernel::models::ItemType::delete(pool, &self.message).await;
        diag::say("remove: types deleted");
        for table in ["item", "group_relationship", "group_stats", "users"] {
            diag::say(&format!("remove: VACUUM {table}"));
            let _ = sqlx::query(sqlx::AssertSqlSafe(format!(
                "VACUUM (ANALYZE, PARALLEL 0) {table}"
            )))
            .execute(pool)
            .await;
        }
    }

    /// Rows of the seed still present: zero after `remove`.
    pub async fn leftovers(&self, pool: &PgPool) -> i64 {
        sqlx::query_scalar(
            "SELECT (SELECT COUNT(*) FROM item WHERE type = $1 OR type = $2) \
             + (SELECT COUNT(*) FROM users WHERE name LIKE $3) \
             + (SELECT COUNT(*) FROM group_type WHERE machine_name = $1) \
             + (SELECT COUNT(*) FROM item_type WHERE type = $1 OR type = $2) \
             + (SELECT COUNT(*) FROM group_relationship WHERE group_id::text LIKE 'b298dc00-%') \
+ (SELECT COUNT(*) FROM group_stats WHERE group_id::text LIKE 'b298dc00-%') \
             + (SELECT COUNT(*) FROM pg_class WHERE relname = 'b298d_seed_plan')",
        )
        .bind(&self.conversation)
        .bind(&self.message)
        .bind(format!("{}%", self.prefix))
        .fetch_one(pool)
        .await
        .expect("leftover count")
    }
}

impl Seed {
    /// The inbox SQL the gather service runs for `viewer`, for the window
    /// `offset`, `limit`: the shipped definition with `current_user` resolved
    /// and the group predicate the service adds.
    pub async fn inbox_sql(
        &self,
        app: &super::common::TestApp,
        viewer: &UserContext,
        offset: u64,
        limit: u64,
    ) -> String {
        let mut json = conversation::inbox_query(&self.conversation);
        assert_eq!(
            json["relationships"][0]["conditions"][1]["field"],
            "target_id"
        );
        assert_eq!(
            json["relationships"][0]["conditions"][1]["value"],
            "current_user"
        );
        json["relationships"][0]["conditions"][1]["value"] =
            serde_json::json!(viewer.id.to_string());
        self.build(app, viewer, json, &self.conversation, offset, limit)
            .await
    }

    /// The thread SQL for `conversation`, as `viewer`.
    pub async fn thread_sql(
        &self,
        app: &super::common::TestApp,
        viewer: &UserContext,
        conversation: Uuid,
        offset: u64,
        limit: u64,
    ) -> String {
        let mut json = conversation::thread_query(&self.message);
        assert_eq!(
            json["relationships"][0]["conditions"][1]["field"],
            "group_id"
        );
        json["relationships"][0]["conditions"][1]["value"] =
            serde_json::json!(conversation.to_string());
        self.build(app, viewer, json, &self.message, offset, limit)
            .await
    }

    async fn build(
        &self,
        app: &super::common::TestApp,
        viewer: &UserContext,
        json: serde_json::Value,
        item_type: &str,
        offset: u64,
        limit: u64,
    ) -> String {
        let definition: QueryDefinition = serde_json::from_value(json).expect("definition");
        let predicate = app
            .state
            .items()
            .group_rules()
            .predicate_expr("view", viewer, Some(&[item_type.to_string()]))
            .await
            .expect("group predicate");
        GatherQueryBuilder::new(definition, LIVE_STAGE_ID)
            .with_group_predicate(predicate)
            .with_viewer(Some(viewer.clone()))
            .build_window(offset, limit)
    }
}
