//! The two blog background flood (BG66b): blog A queues a backlog of plugin
//! jobs, timers and mail, blog B queues one of each (and a password reset),
//! and a claim must reach B's within a stated number of claims while A's
//! backlog drains.
//!
//! Everything is seeded inside the caller's transaction, which the caller rolls
//! back, so the scenario owns nothing and leaves nothing: no blog, queue row,
//! timer, mail, or turn row outlives the test. Fairness is counted in claims,
//! never in wall clock time. The capacity load test (BG64) seeds the same
//! shape at 1,000 to 10,000 blogs by calling [`seed`] with a bigger [`Flood`]
//! and seeding more blogs beside the two.

use sqlx::PgConnection;
use uuid::Uuid;

/// How much blog A floods.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Flood {
    /// Plugin queue rows.
    pub queue: i64,
    /// Plugin timers, all due.
    pub timers: i64,
    /// Mail rows, all account mail (the same priority as a password reset).
    pub mail: i64,
    /// Text messages.
    pub messages: i64,
}

impl Default for Flood {
    /// The numbers the design records: 50,000 jobs, 5,000 timers, 2,000 mails.
    fn default() -> Self {
        Self {
            queue: 50_000,
            timers: 5_000,
            mail: 2_000,
            messages: 2_000,
        }
    }
}

/// The two blogs and the names their rows carry.
#[derive(Debug, Clone)]
pub struct TwoBlogs {
    /// The blog that floods.
    pub a: Uuid,
    /// The blog with one of everything, queued after the flood.
    pub b: Uuid,
    /// The plugin name of every queue row.
    pub plugin: String,
    /// The queue name of every queue row.
    pub queue: &'static str,
    /// The owner of every timer.
    pub owner: String,
    /// The address blog B's password reset goes to.
    pub reset_recipient: String,
    /// What blog A flooded.
    pub flood: Flood,
}

/// Queue row `payload` of blog B, to tell it from A's.
pub const B_PAYLOAD: &str = "blog-b";

/// Seed both blogs in `conn` (a transaction the caller rolls back). `tag`
/// makes the names unique to the caller.
pub async fn seed(conn: &mut PgConnection, tag: &str, flood: Flood) -> TwoBlogs {
    let a = Uuid::now_v7();
    let b = Uuid::now_v7();
    for (id, label) in [(a, "a"), (b, "b")] {
        sqlx::query("INSERT INTO tenant (id, name, machine_name) VALUES ($1, $2, $2)")
            .bind(id)
            .bind(format!("bg66b-{label}-{}", &id.simple().to_string()[20..]))
            .execute(&mut *conn)
            .await
            .expect("insert a blog");
    }
    let scenario = TwoBlogs {
        a,
        b,
        plugin: format!("bg66b_{tag}"),
        queue: "work",
        owner: format!("bg66b-{tag}"),
        reset_recipient: format!("reset-{tag}@bg66b.test"),
        flood,
    };

    // Plugin queue: A's rows are older than B's one.
    for (tenant, n, created, payload) in [
        (a, flood.queue, 1_i64, "blog-a"),
        (b, 1, 2_000_000_000, B_PAYLOAD),
    ] {
        sqlx::query(
            "INSERT INTO plugin_queue \
               (plugin_name, queue_name, payload, created_at, priority, max_attempts, \
                next_attempt_at, status, attempts, locked_until, tenant_id) \
             SELECT $1, $2, jsonb_build_object('blog', $3::text), $4 + g, 0, 3, 0, 'ready', 0, 0, $5 \
             FROM generate_series(1, $6::bigint) g",
        )
        .bind(&scenario.plugin)
        .bind(scenario.queue)
        .bind(payload)
        .bind(created)
        .bind(tenant)
        .bind(n)
        .execute(&mut *conn)
        .await
        .expect("seed the plugin queue");
    }

    // Timers: A's are all due and older than B's.
    for (tenant, n, age_secs) in [(a, flood.timers, 7200_i64), (b, 1, 60)] {
        sqlx::query(
            "INSERT INTO scheduled_timer (owner, name, run_at, slot_at, tenant_id) \
             SELECT $1, $2 || g, now() - make_interval(secs => $3) + g * interval '1 millisecond', \
                    now() - make_interval(secs => $3) + g * interval '1 millisecond', $4 \
             FROM generate_series(1, $5::bigint) g",
        )
        .bind(&scenario.owner)
        .bind(format!("{}-", &tenant.simple().to_string()[20..]))
        .bind(age_secs as f64)
        .bind(tenant)
        .bind(n)
        .execute(&mut *conn)
        .await
        .expect("seed the timers");
    }

    // Mail: A's flood is account mail, the lane a password reset is in.
    for (tenant, n, age_secs, category, recipient) in [
        (
            a,
            flood.mail,
            7200_i64,
            "verify",
            format!("a-{tag}@bg66b.test"),
        ),
        (b, 1, 60, "password_reset", scenario.reset_recipient.clone()),
    ] {
        sqlx::query(
            "INSERT INTO mail_outbox \
               (tenant_id, kind, priority, category, recipient, subject, next_attempt_at) \
             SELECT $1, 'transactional', 0, $2, $3, 'bg66b', \
                    now() - make_interval(secs => $4) + g * interval '1 millisecond' \
             FROM generate_series(1, $5::bigint) g",
        )
        .bind(tenant)
        .bind(category)
        .bind(recipient)
        .bind(age_secs as f64)
        .bind(n)
        .execute(&mut *conn)
        .await
        .expect("seed the mail outbox");
    }

    // Text messages.
    for (tenant, n, age_secs) in [(a, flood.messages, 7200_i64), (b, 1, 60)] {
        sqlx::query(
            "INSERT INTO message_outbox (tenant_id, recipient, body, origin, next_attempt_at) \
             SELECT $1, '+15550000000', 'bg66b', 'cli', \
                    now() - make_interval(secs => $2) + g * interval '1 millisecond' \
             FROM generate_series(1, $3::bigint) g",
        )
        .bind(tenant)
        .bind(age_secs as f64)
        .bind(n)
        .execute(&mut *conn)
        .await
        .expect("seed the message outbox");
    }
    scenario
}

/// What a run of claims did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Served {
    /// Claims made until blog B was first served; `None` if it never was.
    pub claims_to_serve_b: Option<usize>,
    /// Rows of blog A claimed in those claims.
    pub a_rows: usize,
    /// The most rows one claim returned.
    pub most_in_one_claim: usize,
}

impl Served {
    /// Record claim number `n` (counting from 1), which returned `blogs`, the
    /// blog of every row it took. `true` once blog B has been served, which is
    /// when the caller stops claiming. Counts claims, never time.
    pub fn record(&mut self, n: usize, blogs: &[Option<Uuid>], a: Uuid, b: Uuid) -> bool {
        self.most_in_one_claim = self.most_in_one_claim.max(blogs.len());
        self.a_rows += blogs.iter().filter(|t| **t == Some(a)).count();
        if self.claims_to_serve_b.is_none() && blogs.contains(&Some(b)) {
            self.claims_to_serve_b = Some(n);
            return true;
        }
        false
    }
}
