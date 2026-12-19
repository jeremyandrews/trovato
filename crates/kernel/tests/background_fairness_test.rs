#![allow(clippy::unwrap_used, clippy::expect_used)]
//! One site cannot starve another in the background (BG66b).
//!
//! The two site scenario of `common::background_flood`: site A floods 50,000
//! plugin queue rows, 5,000 timers, 2,000 account mails and 2,000 text
//! messages, site B queues one of each (and a password reset), and site B's
//! must be claimed within a stated number of claims while A's backlog drains.
//! Fairness is counted in claims, never in wall clock time.
//!
//! Every test seeds inside a transaction it rolls back, so it owns nothing and
//! the suite can run twice against one database (`defer_cleanup` has nothing to
//! register). `docs/design/hosted-tenancy.md`, "Background fairness", records
//! the numbers.

mod common;

use common::background_flood::{self, Flood, Served, TwoSites};
use common::{run_test, shared_app};
use sqlx::{PgConnection, Row};
use trovato_kernel::background_fair;
use trovato_kernel::cron::{QUEUE_CLAIM_SQL, claim_queue_fair};
use trovato_kernel::services::mail_worker::MAIL_CLAIM_FAIR_SQL;
use trovato_kernel::services::message::MESSAGE_CLAIM_FAIR_SQL;
use trovato_kernel::timer::{CLAIM_FAIR_SQL, CLAIM_SQL};
use uuid::Uuid;

const MAX_CLAIMS: usize = 20;

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

fn tenants(rows: &[sqlx::postgres::PgRow]) -> Vec<Option<Uuid>> {
    rows.iter()
        .map(|r| r.try_get::<Option<Uuid>, _>("tenant_id").unwrap())
        .collect()
}

async fn queue_claim(conn: &mut PgConnection, s: &TwoSites, limit: usize) -> Vec<Option<Uuid>> {
    let now = now();
    let rows = claim_queue_fair(conn, &s.plugin, s.queue, limit, now, now + 60)
        .await
        .unwrap();
    assert!(
        rows.len() <= limit,
        "a claim of {limit} took {}",
        rows.len()
    );
    tenants(&rows)
}

async fn timer_claim(conn: &mut PgConnection, s: &TwoSites, limit: usize) -> Vec<Option<Uuid>> {
    let (ring, cap) = background_fair::shares(limit);
    let rows = sqlx::query(CLAIM_FAIR_SQL)
        .bind(format!("timers:{}", s.owner))
        .bind(ring)
        .bind(cap)
        .bind(limit as i64)
        .bind(vec![s.owner.clone()])
        .bind("bg66b")
        .bind(60.0_f64)
        .fetch_all(conn)
        .await
        .unwrap();
    assert!(
        rows.len() <= limit,
        "a claim of {limit} took {}",
        rows.len()
    );
    tenants(&rows)
}

async fn mail_claim(conn: &mut PgConnection, s: &TwoSites, limit: usize) -> Vec<Option<Uuid>> {
    let (ring, cap) = background_fair::shares(limit);
    let rows = sqlx::query(MAIL_CLAIM_FAIR_SQL)
        .bind(format!("mail:{}", s.owner))
        .bind(ring)
        .bind(cap)
        .bind(limit as i64)
        .bind(true)
        .bind(vec![0_i16, 1, 2])
        .bind(60.0_f64)
        .bind("bg66b")
        .fetch_all(conn)
        .await
        .unwrap();
    assert!(
        rows.len() <= limit,
        "a claim of {limit} took {}",
        rows.len()
    );
    tenants(&rows)
}

async fn message_claim(conn: &mut PgConnection, s: &TwoSites, limit: usize) -> Vec<Option<Uuid>> {
    let (ring, cap) = background_fair::shares(limit);
    let rows = sqlx::query(MESSAGE_CLAIM_FAIR_SQL)
        .bind(format!("message:{}", s.owner))
        .bind(ring)
        .bind(cap)
        .bind(limit as i64)
        .bind(60.0_f64)
        .bind("bg66b")
        .fetch_all(conn)
        .await
        .unwrap();
    assert!(
        rows.len() <= limit,
        "a claim of {limit} took {}",
        rows.len()
    );
    tenants(&rows)
}

/// How many sites have ready rows in `table`: the most claims site B can wait,
/// when each claim visits one site.
async fn ready_sites(conn: &mut PgConnection, ready_sql: &str) -> usize {
    let n: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT count(*) FROM ({ready_sql}) r"
    )))
    .fetch_one(conn)
    .await
    .unwrap();
    n as usize
}

/// (a) Site B's queue row is claimed within as many claims as there are sites
/// with ready rows, while A has 50,000 ready rows in the same queue and A's
/// backlog drains in those same claims.
#[test]
fn a_queued_job_of_site_b_is_claimed_while_site_a_floods_the_queue() {
    run_test(async {
        let app = shared_app().await;
        for limit in [1_usize, 4] {
            let mut tx = app.db.begin().await.unwrap();
            let s = background_flood::seed(
                &mut tx,
                "queue",
                Flood {
                    timers: 0,
                    mail: 0,
                    messages: 0,
                    ..Flood::default()
                },
            )
            .await;
            let sites = ready_sites(
                &mut tx,
                &format!(
                    "SELECT DISTINCT tenant_id FROM plugin_queue WHERE plugin_name = '{}' AND status = 'ready'",
                    s.plugin
                ),
            )
            .await;
            assert_eq!(sites, 2);
            let mut served = Served::default();
            for n in 1..=MAX_CLAIMS {
                let claimed = queue_claim(&mut tx, &s, limit).await;
                if served.record(n, &claimed, s.a, s.b) {
                    break;
                }
            }
            tx.rollback().await.unwrap();
            let claims = served.claims_to_serve_b.expect("site B was never served");
            // One claim visits `ring` sites, so with two sites B waits at most
            // ceil(2 / ring) claims.
            let (ring, _) = background_fair::shares(limit);
            assert!(
                claims <= 2usize.div_ceil(ring as usize),
                "limit {limit}: site B waited {claims} claims"
            );
            assert!(served.a_rows >= 1, "site A's backlog must drain too");
            eprintln!(
                "queue limit {limit}: site B served at claim {claims}, A took {}",
                served.a_rows
            );
        }
    });
}

/// The same claim as today's, so the numbers a flood cost B before: the oldest
/// rows first means B's row waits behind all of A's.
#[test]
fn the_single_site_queue_claim_still_takes_the_oldest_first() {
    run_test(async {
        let app = shared_app().await;
        assert!(
            !background_fair::hosted(),
            "a single site never takes turns"
        );
        let mut tx = app.db.begin().await.unwrap();
        let flood = Flood {
            queue: 40,
            timers: 0,
            mail: 0,
            messages: 0,
        };
        let s = background_flood::seed(&mut tx, "single", flood).await;
        let now = now();
        let mut b_at = None;
        let mut claims = 0;
        while b_at.is_none() && claims < 20 {
            claims += 1;
            let rows = sqlx::query(QUEUE_CLAIM_SQL)
                .bind(&s.plugin)
                .bind(now + 60)
                .bind(now)
                .bind(4_i64)
                .bind(s.queue)
                .fetch_all(&mut *tx)
                .await
                .unwrap();
            assert!(rows.len() <= 4);
            if tenants(&rows).contains(&Some(s.b)) {
                b_at = Some(claims);
            }
        }
        tx.rollback().await.unwrap();
        // 40 older rows of A, four to a claim: B is in the eleventh claim. At
        // 50,000 rows it is claim 12,501, which is what a flood cost B.
        assert_eq!(b_at, Some(11));
        assert_eq!(
            background_fair::site_cap(),
            background_fair::DEFAULT_SITE_CAP
        );
    });
}

/// (b) The same for timers.
#[test]
fn a_timer_of_site_b_fires_while_site_a_floods_the_timers() {
    run_test(async {
        let app = shared_app().await;
        for limit in [1_usize, 4] {
            let mut tx = app.db.begin().await.unwrap();
            let s = background_flood::seed(
                &mut tx,
                "timers",
                Flood {
                    queue: 0,
                    mail: 0,
                    messages: 0,
                    ..Flood::default()
                },
            )
            .await;
            let mut served = Served::default();
            for n in 1..=MAX_CLAIMS {
                let claimed = timer_claim(&mut tx, &s, limit).await;
                if served.record(n, &claimed, s.a, s.b) {
                    break;
                }
            }
            // The old claim: A's older timers first.
            let ahead: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM scheduled_timer WHERE owner = $1 AND tenant_id = $2",
            )
            .bind(&s.owner)
            .bind(s.a)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
            tx.rollback().await.unwrap();
            let claims = served
                .claims_to_serve_b
                .expect("site B's timer never fired");
            let (ring, _) = background_fair::shares(limit);
            assert!(
                claims <= 2usize.div_ceil(ring as usize),
                "limit {limit}: {claims}"
            );
            assert!(served.a_rows >= 1);
            eprintln!(
                "timers limit {limit}: site B served at claim {claims}; before, {ahead} timers of A ahead = claim {}",
                (ahead as usize).div_ceil(limit) + 1
            );
        }
    });
}

/// The timer claim of a single site still takes the earliest due first.
#[test]
fn the_single_site_timer_claim_still_takes_the_earliest_first() {
    run_test(async {
        let app = shared_app().await;
        let mut tx = app.db.begin().await.unwrap();
        let flood = Flood {
            timers: 10,
            queue: 0,
            mail: 0,
            messages: 0,
        };
        let s = background_flood::seed(&mut tx, "timers-single", flood).await;
        let rows = sqlx::query(CLAIM_SQL)
            .bind(Some(vec![s.owner.clone()]))
            .bind(4_i64)
            .bind("bg66b")
            .bind(60.0_f64)
            .fetch_all(&mut *tx)
            .await
            .unwrap();
        tx.rollback().await.unwrap();
        assert_eq!(rows.len(), 4);
        assert!(
            tenants(&rows).iter().all(|t| *t == Some(s.a)),
            "the oldest timers are site A's"
        );
    });
}

/// (c) Site B's password reset leaves the outbox within as many claims as there
/// are sites with due mail, while A has 2,000 queued ahead of it. The same for
/// text messages.
#[test]
fn a_password_reset_of_site_b_is_claimed_while_site_a_floods_the_outbox() {
    run_test(async {
        let app = shared_app().await;
        let mut tx = app.db.begin().await.unwrap();
        let s = background_flood::seed(
            &mut tx,
            "mail",
            Flood {
                queue: 0,
                timers: 0,
                messages: 0,
                ..Flood::default()
            },
        )
        .await;
        let mail_sites = ready_sites(
            &mut tx,
            "SELECT DISTINCT tenant_id FROM mail_outbox \
             WHERE status = 'queued' AND next_attempt_at <= now()",
        )
        .await;
        let message_sites = ready_sites(
            &mut tx,
            "SELECT DISTINCT tenant_id FROM message_outbox \
             WHERE status = 'queued' AND next_attempt_at <= now()",
        )
        .await;
        let mut mail = Served::default();
        let mut message = Served::default();
        // One site a claim, as a transactional worker claims.
        for n in 1..=MAX_CLAIMS.max(mail_sites + 1) {
            let claimed = mail_claim(&mut tx, &s, 1).await;
            if mail.record(n, &claimed, s.a, s.b) {
                break;
            }
        }
        for n in 1..=MAX_CLAIMS.max(message_sites + 1) {
            let claimed = message_claim(&mut tx, &s, 1).await;
            if message.record(n, &claimed, s.a, s.b) {
                break;
            }
        }
        // And the reset itself is what was claimed.
        let reset: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM mail_outbox WHERE recipient = $1 AND status = 'sending'",
        )
        .bind(&s.reset_recipient)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        tx.rollback().await.unwrap();
        let claims = mail
            .claims_to_serve_b
            .expect("the password reset was never claimed");
        assert!(
            claims <= mail_sites,
            "{claims} claims for {mail_sites} sites"
        );
        assert_eq!(reset, 1);
        let claims_m = message
            .claims_to_serve_b
            .expect("site B's message never claimed");
        assert!(
            claims_m <= message_sites,
            "{claims_m} claims for {message_sites} sites"
        );
        assert!(mail.a_rows >= 1 || claims == 1);
        eprintln!(
            "mail: site B served at claim {claims} of {mail_sites} sites; before, claim 2001. messages: {claims_m} of {message_sites}"
        );
    });
}

/// (d) Site B's import starts while A has three imports queued ahead of it:
/// A's first import finishes, and B goes before A's second.
#[test]
fn an_import_of_site_b_starts_before_site_as_second_import() {
    run_test(async {
        let app = shared_app().await;
        let mut tx = app.db.begin().await.unwrap();
        let s = background_flood::seed(
            &mut tx,
            "imports",
            Flood {
                queue: 1,
                timers: 1,
                mail: 1,
                messages: 1,
            },
        )
        .await;
        // Older than any real job, so these are the ones claimed.
        for (tenant, created) in [(s.a, 1_i64), (s.a, 2), (s.a, 3), (s.b, 4)] {
            sqlx::query(
                "INSERT INTO import_job (id, tenant_id, source, file_uri, dry_run, state, created) \
                 VALUES ($1, $2, 'bg66b', 'private://bg66b', true, 'queued', $3)",
            )
            .bind(Uuid::now_v7())
            .bind(tenant)
            .bind(created)
            .execute(&mut *tx)
            .await
            .unwrap();
        }
        let mut order = Vec::new();
        for _ in 0..4 {
            let job = trovato_kernel::import::job::claim_with(&mut *tx, "bg66b", true)
                .await
                .unwrap()
                .expect("a queued job");
            order.push(job.tenant_id);
            // Finish it, as the server does, so the site's next one may start.
            sqlx::query(
                "UPDATE import_job SET state = 'succeeded', finished = created WHERE id = $1",
            )
            .bind(job.id)
            .execute(&mut *tx)
            .await
            .unwrap();
        }
        tx.rollback().await.unwrap();
        assert_eq!(
            order,
            vec![s.a, s.b, s.a, s.a],
            "site B takes its turn second"
        );
    });
}

/// (e) With only site A holding work it uses every slot of a claim of four;
/// with site B holding work too, A gets no more than the per site cap.
#[test]
fn one_site_with_work_uses_every_slot_and_two_share_them() {
    run_test(async {
        let app = shared_app().await;
        let mut tx = app.db.begin().await.unwrap();
        let alone = background_flood::seed(
            &mut tx,
            "slots-alone",
            Flood {
                queue: 40,
                timers: 1,
                mail: 1,
                messages: 1,
            },
        )
        .await;
        // Take site B's row away: only A has work.
        sqlx::query("DELETE FROM plugin_queue WHERE plugin_name = $1 AND tenant_id = $2")
            .bind(&alone.plugin)
            .bind(alone.b)
            .execute(&mut *tx)
            .await
            .unwrap();
        let claimed = queue_claim(&mut tx, &alone, 4).await;
        assert_eq!(claimed.len(), 4, "site A alone uses every slot");
        assert!(claimed.iter().all(|t| *t == Some(alone.a)));

        let shared = background_flood::seed(
            &mut tx,
            "slots-shared",
            Flood {
                queue: 40,
                timers: 1,
                mail: 1,
                messages: 1,
            },
        )
        .await;
        sqlx::query(
            "UPDATE plugin_queue SET created_at = 1 WHERE plugin_name = $1 AND tenant_id = $2",
        )
        .bind(&shared.plugin)
        .bind(shared.b)
        .execute(&mut *tx)
        .await
        .unwrap();
        // Site B has four rows, so no slot goes unused.
        sqlx::query(
            "INSERT INTO plugin_queue (plugin_name, queue_name, payload, created_at, priority, \
               max_attempts, next_attempt_at, status, attempts, locked_until, tenant_id) \
             SELECT plugin_name, queue_name, payload, created_at + g, priority, max_attempts, \
               next_attempt_at, status, attempts, locked_until, tenant_id \
             FROM plugin_queue, generate_series(1, 3) g \
             WHERE plugin_name = $1 AND tenant_id = $2",
        )
        .bind(&shared.plugin)
        .bind(shared.b)
        .execute(&mut *tx)
        .await
        .unwrap();
        let claimed = queue_claim(&mut tx, &shared, 4).await;
        tx.rollback().await.unwrap();
        let of_a = claimed.iter().filter(|t| **t == Some(shared.a)).count();
        assert_eq!(claimed.len(), 4);
        assert!(
            of_a <= background_fair::site_cap(),
            "site A held {of_a} of 4 slots while site B had work"
        );
    });
}

/// (g) A claim of N takes at most N rows, on a table with almost nothing in it
/// (B371): the statement's rows are picked once.
#[test]
fn a_claim_of_n_takes_at_most_n_rows_on_a_near_empty_table() {
    run_test(async {
        let app = shared_app().await;
        let mut tx = app.db.begin().await.unwrap();
        let s = background_flood::seed(
            &mut tx,
            "b371",
            Flood {
                queue: 8,
                timers: 1,
                mail: 1,
                messages: 1,
            },
        )
        .await;
        for limit in [1_usize, 2, 3] {
            let claimed = queue_claim(&mut tx, &s, limit).await;
            assert!(
                claimed.len() <= limit,
                "a claim of {limit} took {}",
                claimed.len()
            );
            assert!(!claimed.is_empty());
        }
        let still_ready: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM plugin_queue WHERE plugin_name = $1 AND status = 'ready'",
        )
        .bind(&s.plugin)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        tx.rollback().await.unwrap();
        assert!(
            still_ready >= 9 - 6,
            "the rest must still be waiting: {still_ready}"
        );
    });
}

/// The plan of each fair claim on 100,000 rows across 100 sites: found by the
/// loose index scan, never by reading a table. Prints the plans, which the
/// design records, and refuses a sequential scan of the claimed table.
#[test]
fn every_fair_claim_is_planned_on_its_index_across_a_hundred_sites() {
    run_test(async {
        let app = shared_app().await;
        let mut tx = app.db.begin().await.unwrap();
        for n in 0..100 {
            let id = Uuid::now_v7();
            sqlx::query("INSERT INTO tenant (id, name, machine_name) VALUES ($1, $2, $2)")
                .bind(id)
                .bind(format!(
                    "bg66b-explain-{n}-{}",
                    &id.simple().to_string()[20..]
                ))
                .execute(&mut *tx)
                .await
                .unwrap();
        }
        let owner = "bg66b-explain";
        // 1,000 rows of every site in each table.
        sqlx::query(
            "INSERT INTO plugin_queue (plugin_name, queue_name, payload, created_at, priority, \
               max_attempts, next_attempt_at, status, attempts, locked_until, tenant_id) \
             SELECT 'bg66b_explain', 'work', '{}'::jsonb, g, 0, 3, 0, 'ready', 0, 0, \
                    (ids)[1 + g % 100] \
             FROM generate_series(1, 100000) g, \
                  (SELECT array_agg(id) ids FROM tenant WHERE machine_name LIKE 'bg66b-explain-%') t",
        )
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO scheduled_timer (owner, name, run_at, slot_at, tenant_id) \
             SELECT $1, g::text, now() - interval '1 hour', now() - interval '1 hour', (ids)[1 + g % 100] \
             FROM generate_series(1, 100000) g, \
                  (SELECT array_agg(id) ids FROM tenant WHERE machine_name LIKE 'bg66b-explain-%') t",
        )
        .bind(owner)
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO mail_outbox (tenant_id, kind, priority, category, recipient, subject) \
             SELECT (ids)[1 + g % 100], 'transactional', 0, 'verify', 'x@bg66b.test', 'x' \
             FROM generate_series(1, 100000) g, \
                  (SELECT array_agg(id) ids FROM tenant WHERE machine_name LIKE 'bg66b-explain-%') t",
        )
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO message_outbox (tenant_id, recipient, body, origin) \
             SELECT (ids)[1 + g % 100], '+15550000000', 'x', 'cli' \
             FROM generate_series(1, 100000) g, \
                  (SELECT array_agg(id) ids FROM tenant WHERE machine_name LIKE 'bg66b-explain-%') t",
        )
        .execute(&mut *tx)
        .await
        .unwrap();
        for table in [
            "plugin_queue",
            "scheduled_timer",
            "mail_outbox",
            "message_outbox",
        ] {
            sqlx::query(sqlx::AssertSqlSafe(format!("ANALYZE {table}")))
                .execute(&mut *tx)
                .await
                .unwrap();
        }

        let now = now();
        let mut plans = Vec::new();
        for (table, sql) in [
            ("plugin_queue", trovato_kernel::cron::QUEUE_CLAIM_FAIR_SQL),
            ("scheduled_timer", CLAIM_FAIR_SQL),
            ("mail_outbox", MAIL_CLAIM_FAIR_SQL),
            ("message_outbox", MESSAGE_CLAIM_FAIR_SQL),
        ] {
            let explain = sqlx::AssertSqlSafe(format!(
                "EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY ON) {sql}"
            ));
            let query = sqlx::query_scalar::<_, String>(explain).bind("bg66b-explain");
            let lines: Vec<String> = match table {
                "plugin_queue" => query
                    .bind(2_i64)
                    .bind(2_i64)
                    .bind(4_i64)
                    .bind("bg66b_explain")
                    .bind("work")
                    .bind(now)
                    .bind(now + 60)
                    .fetch_all(&mut *tx)
                    .await
                    .unwrap(),
                "scheduled_timer" => query
                    .bind(2_i64)
                    .bind(2_i64)
                    .bind(4_i64)
                    .bind(vec![owner.to_string()])
                    .bind("bg66b")
                    .bind(60.0_f64)
                    .fetch_all(&mut *tx)
                    .await
                    .unwrap(),
                "mail_outbox" => query
                    .bind(2_i64)
                    .bind(2_i64)
                    .bind(4_i64)
                    .bind(true)
                    .bind(vec![0_i16, 1, 2])
                    .bind(60.0_f64)
                    .bind("bg66b")
                    .fetch_all(&mut *tx)
                    .await
                    .unwrap(),
                _ => query
                    .bind(2_i64)
                    .bind(2_i64)
                    .bind(4_i64)
                    .bind(60.0_f64)
                    .bind("bg66b")
                    .fetch_all(&mut *tx)
                    .await
                    .unwrap(),
            };
            plans.push((table, lines.join("\n")));
        }
        tx.rollback().await.unwrap();
        // ANALYZE's row estimates are not rolled back: take true ones again.
        for table in [
            "plugin_queue",
            "scheduled_timer",
            "mail_outbox",
            "message_outbox",
        ] {
            sqlx::query(sqlx::AssertSqlSafe(format!("ANALYZE {table}")))
                .execute(&app.db)
                .await
                .unwrap();
        }
        for (table, plan) in &plans {
            eprintln!("=== {table}\n{plan}");
            assert!(
                !plan.contains(&format!("Seq Scan on {table}")),
                "{table}: a fair claim read the whole table:\n{plan}"
            );
        }
    });
}

/// Insert sites (ordered by id) and `rows[i]` ready rows of one queue for
/// site `i`; returns the site ids in order.
async fn seed_sites(conn: &mut PgConnection, plugin: &str, rows: &[i64]) -> Vec<Uuid> {
    let mut sites: Vec<Uuid> = rows.iter().map(|_| Uuid::now_v7()).collect();
    sites.sort();
    for (site, n) in sites.iter().zip(rows) {
        sqlx::query("INSERT INTO tenant (id, name, machine_name) VALUES ($1, $2, $2)")
            .bind(site)
            .bind(format!("bg66b-turn-{}", &site.simple().to_string()[20..]))
            .execute(&mut *conn)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO plugin_queue \
               (plugin_name, queue_name, payload, created_at, priority, max_attempts, \
                next_attempt_at, status, attempts, locked_until, tenant_id) \
             SELECT $1, 'work', '{}'::jsonb, g, 0, 3, 0, 'ready', 0, 0, $2 \
             FROM generate_series(1, $3::bigint) g",
        )
        .bind(plugin)
        .bind(site)
        .bind(n)
        .execute(&mut *conn)
        .await
        .unwrap();
    }
    sites
}

/// A claim's refill pass moves the turn to the last site that gave rows, not
/// to the last site it visited: the sites after it are next, none is passed
/// over.
#[test]
fn the_turn_moves_past_only_the_sites_that_were_served() {
    run_test(async {
        let app = shared_app().await;
        let mut tx = app.db.begin().await.unwrap();
        let plugin = format!("bg66b_turn_{}", &Uuid::now_v7().simple().to_string()[20..]);
        let sites = seed_sites(&mut tx, &plugin, &[1, 1, 9, 9]).await;
        let now = now();
        let first = claim_queue_fair(&mut tx, &plugin, "work", 4, now, now + 60)
            .await
            .unwrap();
        assert_eq!(first.len(), 4);
        let next = claim_queue_fair(&mut tx, &plugin, "work", 1, now, now + 60)
            .await
            .unwrap();
        assert_eq!(tenants(&next), vec![Some(sites[3])]);
        tx.rollback().await.unwrap();
    });
}

/// A width-two queue gives no site both slots while another has ready rows.
#[test]
fn a_width_two_claim_gives_two_sites_one_slot_each() {
    run_test(async {
        let app = shared_app().await;
        let mut tx = app.db.begin().await.unwrap();
        let plugin = format!("bg66b_wide_{}", &Uuid::now_v7().simple().to_string()[20..]);
        let sites = seed_sites(&mut tx, &plugin, &[9, 9]).await;
        let now = now();
        let rows = claim_queue_fair(&mut tx, &plugin, "work", 2, now, now + 60)
            .await
            .unwrap();
        let mut got = tenants(&rows);
        got.sort();
        assert_eq!(got, vec![Some(sites[0]), Some(sites[1])]);
        tx.rollback().await.unwrap();
    });
}

/// A plugin enabled on two sites reads and cancels only its own site's timer.
#[test]
fn a_sites_plugin_cannot_read_or_cancel_another_sites_timer() {
    use trovato_kernel::host::timer::{cancel_for, get_for, set_for};
    use trovato_kernel::tenant_scope;
    run_test(async {
        let app = shared_app().await;
        let pool = app.db.clone();
        let (a, b) = (Uuid::now_v7(), Uuid::now_v7());
        for id in [a, b] {
            sqlx::query("INSERT INTO tenant (id, name, machine_name) VALUES ($1, $2, $2)")
                .bind(id)
                .bind(format!("bg66b-timer-{}", &id.simple().to_string()[20..]))
                .execute(&pool)
                .await
                .unwrap();
        }
        let cleanup = pool.clone();
        common::defer_cleanup(move || async move {
            // One statement per site, never `id = ANY`: deleting a site
            // locks its `system` role and that role's grants, while creating
            // a network type locks every site's `system` role, and deleting
            // one every site's grant for it, in another order. Two sites in
            // one statement deadlock with a concurrent type seed (BG106e).
            for id in [a, b] {
                let _ = sqlx::query("DELETE FROM tenant WHERE id = $1")
                    .bind(id)
                    .execute(&cleanup)
                    .await;
            }
        });
        let plugin = format!("bg66b_timer_{}", &a.simple().to_string()[20..]);
        let at = chrono::Utc::now().timestamp() + 3600;
        let request = format!(r#"{{"name":"mine","run_at":{at}}}"#);
        assert_eq!(
            tenant_scope::for_job(Some(a), set_for(&pool, &plugin, &request)).await,
            0
        );
        assert!(
            tenant_scope::for_job(Some(b), get_for(&pool, &plugin, "mine"))
                .await
                .unwrap()
                .is_none(),
            "site B cannot read site A's timer"
        );
        assert_eq!(
            tenant_scope::for_job(Some(b), cancel_for(&pool, &plugin, "mine")).await,
            0,
            "site B cannot cancel site A's timer"
        );
        assert!(
            tenant_scope::for_job(Some(a), get_for(&pool, &plugin, "mine"))
                .await
                .unwrap()
                .is_some()
        );
        assert_eq!(
            tenant_scope::for_job(Some(a), cancel_for(&pool, &plugin, "mine")).await,
            1
        );
    });
}

/// Outside `host` mode the import claim is the oldest queued job, whichever
/// site it belongs to.
#[test]
fn outside_host_mode_imports_are_claimed_oldest_first() {
    run_test(async {
        let app = shared_app().await;
        let mut tx = app.db.begin().await.unwrap();
        let s = background_flood::seed(
            &mut tx,
            "imports-plain",
            Flood {
                queue: 0,
                timers: 0,
                mail: 0,
                messages: 0,
            },
        )
        .await;
        for (tenant, created) in [(s.a, 1_i64), (s.a, 2), (s.b, 3)] {
            sqlx::query(
                "INSERT INTO import_job (id, tenant_id, source, file_uri, dry_run, state, created) \
                 VALUES ($1, $2, 'bg66b', 'private://bg66b', true, 'queued', $3)",
            )
            .bind(Uuid::now_v7())
            .bind(tenant)
            .bind(created)
            .execute(&mut *tx)
            .await
            .unwrap();
        }
        let mut order = Vec::new();
        for _ in 0..3 {
            let job = trovato_kernel::import::job::claim_with(&mut *tx, "bg66b", false)
                .await
                .unwrap()
                .expect("a queued job");
            order.push(job.tenant_id);
            sqlx::query(
                "UPDATE import_job SET state = 'succeeded', finished = created WHERE id = $1",
            )
            .bind(job.id)
            .execute(&mut *tx)
            .await
            .unwrap();
        }
        tx.rollback().await.unwrap();
        assert_eq!(order, vec![s.a, s.a, s.b]);
    });
}
