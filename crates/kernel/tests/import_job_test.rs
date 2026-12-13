#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Import jobs (B458): `trovato import` handed to the running server, which
//! runs the import inside its own process and its own tenant scope.
//!
//! These hold the server path to the in process one: the same file gives the
//! same rows either way, a failing line writes nothing, a dry run writes
//! nothing, deletes run as they do in process, a tenant's second job waits
//! until its first has finished, a job whose server stops ends failed with
//! nothing written and is never run again, and the upload is removed however
//! the job ends: by the server, by a later server pass when that removal
//! failed, and by the command only once its job is over. The tenant isolation of a job is
//! in `tenant_isolation_test.rs`.
//!
//! A job is run the way a server runs one: [`job::run_next`] claims the
//! oldest queued job of any test, so a test waits for its own job by running
//! whichever is next until its own has finished.

mod common;

use std::time::Duration;

use common::{TestApp, defer_cleanup, run_test, shared_app};
use serde_json::json;
use trovato_kernel::import::job::{self, Job, JobState};
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use uuid::Uuid;

/// 2014-01-01 and 2016-01-01 (UTC).
const Y2014: i64 = 1_388_534_400;
const Y2016: i64 = 1_451_606_400;

/// This test binary's name as a claimer.
const INSTANCE: &str = "import-job-test";

fn text(lines: &[serde_json::Value]) -> String {
    lines.iter().map(|l| format!("{l}\n")).collect()
}

/// Queue `lines` as a job for `tenant`, removed when the test ends.
async fn enqueue(app: &TestApp, tenant: Uuid, lines: &[serde_json::Value], dry_run: bool) -> Uuid {
    let storage = app.state.files().storage().clone();
    let id = job::enqueue(
        &app.db,
        storage.as_ref(),
        tenant,
        "import-job-test.ndjson",
        text(lines).as_bytes(),
        dry_run,
    )
    .await
    .expect("queue the job");
    forget_job(app, id);
    id
}

fn forget_job(app: &TestApp, id: Uuid) {
    let pool = app.db.clone();
    let storage = app.state.files().storage().clone();
    defer_cleanup(move || async move {
        let _ = storage.delete(&job::upload_uri(id)).await;
        let _ = sqlx::query("DELETE FROM import_job WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await;
    });
}

/// Run queued jobs, as a server does, until `id` has finished.
async fn finish(app: &TestApp, id: Uuid) -> Job {
    let deadline = std::time::Instant::now() + Duration::from_secs(120);
    loop {
        let current = job::load(&app.db, id).await.unwrap().expect("the job");
        if current.finished {
            return current;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "job {id} never finished: {current:?}"
        );
        if job::run_next(&app.state, INSTANCE).await.unwrap().is_none() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

/// A user to author imported content, removed after what it wrote.
async fn author(app: &TestApp, prefix: &str) -> Uuid {
    let name = common::username(prefix);
    app.create_test_user(&name, "test-password-123", &format!("{name}@example.com"))
        .await;
    let id = common::user_id_of(app, &name).await;
    let pool = app.db.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await;
    });
    id
}

/// Remove `items` (and what hangs off them) and `users` when the test ends.
fn forget(app: &TestApp, items: Vec<Uuid>, users: Vec<Uuid>) {
    let pool = app.db.clone();
    defer_cleanup(move || async move { remove(&pool, &items, &users).await });
}

async fn remove(pool: &sqlx::PgPool, items: &[Uuid], users: &[Uuid]) {
    for id in items {
        for sql in [
            "DELETE FROM comment WHERE item_id = $1",
            "DELETE FROM url_alias WHERE source = '/item/' || $1::text",
            "UPDATE item SET current_revision_id = NULL WHERE id = $1",
            "DELETE FROM item_revision WHERE item_id = $1",
            "DELETE FROM item WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(id).execute(pool).await;
        }
    }
    for id in users {
        let _ = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(pool)
            .await;
    }
}

fn item_line(id: Uuid, author: Uuid, title: &str) -> serde_json::Value {
    json!({
        "type": "item", "id": id, "item_type": "page", "title": title,
        "author_id": author, "created": Y2014, "changed": Y2016,
        "fields": {"body": {"value": format!("<p>{title}</p>"), "format": "filtered_html"}}
    })
}

async fn item_exists(app: &TestApp, id: Uuid) -> bool {
    sqlx::query_scalar::<_, i32>("SELECT 1 FROM item WHERE id = $1")
        .bind(id)
        .fetch_optional(&app.db)
        .await
        .unwrap()
        .is_some()
}

async fn upload_exists(app: &TestApp, job: &Job) -> bool {
    app.state
        .files()
        .storage()
        .exists(&job.file_uri)
        .await
        .unwrap()
}

/// A tenant of the test's own, removed (with its jobs) when the test ends.
async fn tenant(app: &TestApp, label: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO tenant (id, name, machine_name) VALUES ($1, $2, $3)")
        .bind(id)
        .bind(label)
        .bind(format!("{label}-{}", &id.simple().to_string()[20..]))
        .execute(&app.db)
        .await
        .unwrap();
    let pool = app.db.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM tenant WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await;
    });
    id
}

/// Every row the file below writes, as JSON, for comparing two imports.
async fn snapshot(app: &TestApp, item: Uuid, user: Uuid) -> Vec<serde_json::Value> {
    let mut rows = Vec::new();
    for sql in [
        "SELECT to_jsonb(u) - 'changed' - 'access' - 'login' FROM users u WHERE id = $1",
        "SELECT to_jsonb(i) FROM item i WHERE id = $1",
        "SELECT to_jsonb(r) FROM item_revision r WHERE item_id = $1 ORDER BY id",
        "SELECT to_jsonb(c) FROM comment c WHERE item_id = $1 ORDER BY id",
        "SELECT to_jsonb(a) FROM url_alias a WHERE source = '/item/' || $1::text ORDER BY id",
    ] {
        let bind = if sql.contains("FROM users") {
            user
        } else {
            item
        };
        let found: Vec<serde_json::Value> = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(bind)
            .fetch_all(&app.db)
            .await
            .unwrap();
        assert!(!found.is_empty(), "nothing for {sql}");
        rows.extend(found);
    }
    rows
}

#[test]
fn the_same_file_through_the_server_and_in_process_gives_identical_rows() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_plugin_enabled("trovato_comments").await;
        let (user, item) = (Uuid::now_v7(), Uuid::now_v7());
        let (revision, past, comment, alias) = (
            Uuid::now_v7(),
            Uuid::now_v7(),
            Uuid::now_v7(),
            Uuid::now_v7(),
        );
        forget(app, vec![item], vec![user]);
        let name = common::username("b458_same");
        let mut first = item_line(item, user, "B458 both paths");
        first["revision_id"] = json!(revision);
        let lines = vec![
            json!({"type": "user", "id": user, "name": name,
                   "mail": format!("{name}@example.com"), "created": "2012-05-06T07:08:09Z"}),
            first,
            json!({"type": "revision", "id": past, "item_id": item, "author_id": user,
                   "title": "B458 both paths (first)", "created": Y2014, "log": "first",
                   "fields": {"body": {"value": "<p>old</p>", "format": "filtered_html"}}}),
            json!({"type": "comment", "id": comment, "item_id": item, "author_id": user,
                   "subject": "B458", "body": "<p>a comment</p>", "created": Y2016,
                   "changed": Y2016}),
            json!({"type": "alias", "id": alias, "source": format!("/item/{item}"),
                   "alias": format!("/b458-both-{}", item.simple()), "created": Y2014,
                   "changed": Y2014}),
        ];

        let id = enqueue(app, DEFAULT_TENANT_ID, &lines, false).await;
        let done = finish(app, id).await;
        assert_eq!(done.state, JobState::Succeeded, "{done:?}");
        let report = done.report.clone().expect("a report");
        assert_eq!(report.records, 5);
        assert_eq!(report.changes(), 5);
        assert!(report.cache_note.is_some(), "the servers were told");
        assert!(!upload_exists(app, &done).await, "the upload is removed");
        assert!(done.upload_removed, "{done:?}");
        let through_server = snapshot(app, item, user).await;

        remove(&app.db, &[item], &[user]).await;
        assert!(!item_exists(app, item).await);
        let in_process = trovato_kernel::import::import(&app.state, text(&lines).as_bytes(), false)
            .await
            .expect("imports in process");
        assert_eq!(in_process.lines(), report.lines());
        assert_eq!(snapshot(app, item, user).await, through_server);
    });
}

#[test]
fn a_failing_line_through_the_server_writes_nothing_and_removes_the_upload() {
    run_test(async {
        let app = shared_app().await;
        let writer = author(app, "b458_fail").await;
        let item = Uuid::now_v7();
        forget(app, vec![item], vec![]);
        let lines = vec![
            item_line(item, writer, "B458 written then rolled back"),
            json!({"type": "item", "id": Uuid::now_v7(), "item_type": "no_such_type_b458",
                   "title": "x", "author_id": writer, "created": Y2014, "changed": Y2014}),
        ];

        let id = enqueue(app, DEFAULT_TENANT_ID, &lines, false).await;
        let done = finish(app, id).await;
        assert_eq!(done.state, JobState::Failed, "{done:?}");
        assert_eq!(done.error_line, Some(2), "{done:?}");
        assert!(
            done.error
                .as_deref()
                .unwrap_or_default()
                .contains("no_such_type_b458"),
            "{done:?}"
        );
        assert!(!item_exists(app, item).await, "line 1 was rolled back");
        assert!(!upload_exists(app, &done).await, "the upload is removed");
    });
}

#[test]
fn a_dry_run_through_the_server_writes_nothing() {
    run_test(async {
        let app = shared_app().await;
        let writer = author(app, "b458_dry").await;
        let item = Uuid::now_v7();
        forget(app, vec![item], vec![]);

        let id = enqueue(
            app,
            DEFAULT_TENANT_ID,
            &[item_line(item, writer, "B458 dry run")],
            true,
        )
        .await;
        let done = finish(app, id).await;
        assert_eq!(done.state, JobState::Succeeded, "{done:?}");
        let report = done.report.clone().expect("a report");
        assert!(report.dry_run);
        assert_eq!(report.of("item").created, 1);
        assert!(report.cache_note.is_none(), "a dry run tells no server");
        assert!(!item_exists(app, item).await, "nothing written");
        assert!(!upload_exists(app, &done).await, "the upload is removed");
    });
}

#[test]
fn a_second_job_for_the_same_tenant_waits_for_the_first() {
    run_test(async {
        let app = shared_app().await;
        let site = tenant(app, "b458-wait").await;

        // The tenant's first job, running on another server.
        let first = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO import_job (id, tenant_id, source, file_uri, dry_run, state, claimed_by, \
             created, started, heartbeat) VALUES ($1, $2, 'first', $3, true, 'running', \
             'another-server', EXTRACT(EPOCH FROM now())::bigint, \
             EXTRACT(EPOCH FROM now())::bigint, EXTRACT(EPOCH FROM now())::bigint)",
        )
        .bind(first)
        .bind(site)
        .bind(job::upload_uri(first))
        .execute(&app.db)
        .await
        .unwrap();
        forget_job(app, first);

        let second = enqueue(app, site, &[], true).await;
        for _ in 0..3 {
            let _ = job::run_next(&app.state, INSTANCE).await.unwrap();
        }
        let waiting = job::load(&app.db, second).await.unwrap().unwrap();
        assert_eq!(waiting.state, JobState::Queued, "{waiting:?}");

        // Two servers claiming the tenant at once: the database refuses the
        // second running job, whatever the claim query saw.
        let refused = sqlx::query("UPDATE import_job SET state = 'running' WHERE id = $1")
            .bind(second)
            .execute(&app.db)
            .await;
        assert!(refused.is_err(), "a tenant ran two imports at once");

        // The first job commits, and is still removing its upload and
        // recording its result: the tenant's turn is not free yet.
        sqlx::query("UPDATE import_job SET state = 'succeeded' WHERE id = $1")
            .bind(first)
            .execute(&app.db)
            .await
            .unwrap();
        for _ in 0..3 {
            let _ = job::run_next(&app.state, INSTANCE).await.unwrap();
        }
        let waiting = job::load(&app.db, second).await.unwrap().unwrap();
        assert_eq!(waiting.state, JobState::Queued, "{waiting:?}");

        sqlx::query(
            "UPDATE import_job SET finished = EXTRACT(EPOCH FROM now())::bigint WHERE id = $1",
        )
        .bind(first)
        .execute(&app.db)
        .await
        .unwrap();
        let done = finish(app, second).await;
        assert_eq!(done.state, JobState::Succeeded, "{done:?}");
        // Claimed by whichever server looked first: this test's loop, or
        // another test's worker.
        assert!(done.claimed_by.is_some_and(|by| by != "another-server"));
    });
}

/// A file whose second line waits on a lock the test holds, so the job is
/// caught mid run: line 1 created an item in the job's transaction, and
/// line 2 is changing `held`, an item the test has locked.
struct Stalled {
    job: Uuid,
    created: Uuid,
    held: Uuid,
    lock: sqlx::Transaction<'static, sqlx::Postgres>,
    task: tokio::task::JoinHandle<()>,
}

async fn stalled_job(app: &TestApp, prefix: &str, instance: &'static str) -> Stalled {
    // A tenant of its own: its running job holds that tenant's one turn.
    let site = tenant(app, &prefix.replace('_', "-")).await;
    let writer = author(app, prefix).await;
    // Content names an author of its own blog.
    let writer = app.account_on(site, writer).await;
    let (created, held) = (Uuid::now_v7(), Uuid::now_v7());
    forget(app, vec![created, held], vec![]);
    trovato_kernel::tenant_scope::scope(
        trovato_kernel::tenant_scope::Scope {
            tenant: site,
            network_host: false,
        },
        trovato_kernel::import::import(
            &app.state,
            text(&[item_line(held, writer, "B458 held")]).as_bytes(),
            false,
        ),
    )
    .await
    .expect("seed the held item");
    let mut lock = app.db.begin().await.unwrap();
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *lock)
        .await
        .unwrap();
    sqlx::query("SELECT 1 FROM item WHERE id = $1 FOR UPDATE")
        .bind(held)
        .execute(&mut *lock)
        .await
        .unwrap();

    // Queued already claimed, so no other test's server loop takes it.
    let job = Uuid::now_v7();
    let mut changed = item_line(held, writer, "B458 held, changed by the job");
    changed["changed"] = json!(Y2016 + 1);
    let body = text(&[
        item_line(created, writer, "B458 created by the job"),
        changed,
    ]);
    app.state
        .files()
        .storage()
        .write(&job::upload_uri(job), body.as_bytes())
        .await
        .unwrap();
    forget_job(app, job);
    sqlx::query(
        "INSERT INTO import_job (id, tenant_id, source, file_uri, dry_run, state, claimed_by, \
         created, started, heartbeat) VALUES ($1, $2, 'stalled', $3, false, 'running', $4, \
         EXTRACT(EPOCH FROM now())::bigint, EXTRACT(EPOCH FROM now())::bigint, \
         EXTRACT(EPOCH FROM now())::bigint)",
    )
    .bind(job)
    .bind(site)
    .bind(job::upload_uri(job))
    .bind(instance)
    .execute(&app.db)
    .await
    .unwrap();
    let claimed = job::load(&app.db, job).await.unwrap().unwrap();
    let state = app.state.clone();
    let task = tokio::spawn(async move { job::run_claimed(&state, claimed, instance).await });

    // Wait until the job is blocked on this test's lock: line 1 is written.
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    loop {
        let waiting: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pg_stat_activity \
             WHERE $1 = ANY(pg_blocking_pids(pid)))",
        )
        .bind(holder)
        .fetch_one(&app.db)
        .await
        .unwrap();
        if waiting {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the job never reached line 2"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Stalled {
        job,
        created,
        held,
        lock,
        task,
    }
}

async fn title_of(app: &TestApp, id: Uuid) -> String {
    sqlx::query_scalar("SELECT title FROM item WHERE id = $1")
        .bind(id)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

#[test]
fn a_job_orphaned_by_a_stopped_server_ends_failed_with_nothing_written() {
    run_test(async {
        let app = shared_app().await;
        let stalled = stalled_job(app, "b458_orphan", "b458-stopped-server").await;

        // The server stops: its job is cut off mid run, and its transaction
        // goes with it.
        stalled.task.abort();
        let _ = stalled.task.await;
        stalled.lock.rollback().await.unwrap();
        // A minute without a heartbeat, without waiting a minute.
        sqlx::query(
            "UPDATE import_job SET heartbeat = heartbeat - $2 WHERE id = $1 AND finished IS NULL",
        )
        .bind(stalled.job)
        .bind(job::ORPHAN_AFTER_SECS + 1)
        .execute(&app.db)
        .await
        .unwrap();

        // Seen next by any server, or by the command waiting on it.
        job::fail_orphans(&app.db, app.state.files().storage().as_ref())
            .await
            .unwrap();
        let failed = job::load(&app.db, stalled.job).await.unwrap().unwrap();
        assert_eq!(failed.state, JobState::Failed, "{failed:?}");
        assert!(failed.finished);
        assert!(
            failed
                .error
                .as_deref()
                .unwrap_or_default()
                .contains("stopped"),
            "{failed:?}"
        );
        assert!(!item_exists(app, stalled.created).await, "nothing written");
        assert_eq!(title_of(app, stalled.held).await, "B458 held");
        assert!(!upload_exists(app, &failed).await, "the upload is removed");

        // And it is never run again by itself.
        for _ in 0..3 {
            let _ = job::run_next(&app.state, INSTANCE).await.unwrap();
        }
        let still = job::load(&app.db, stalled.job).await.unwrap().unwrap();
        assert_eq!(still.state, JobState::Failed);
        assert!(!item_exists(app, stalled.created).await);
    });
}

#[test]
fn a_job_failed_as_abandoned_while_it_ran_does_not_commit() {
    run_test(async {
        let app = shared_app().await;
        let stalled = stalled_job(app, "b458_late", "b458-stalled-server").await;

        // Taken for abandoned while stalled, as `fail_orphans` would.
        sqlx::query(
            "UPDATE import_job SET state = 'failed', error = 'abandoned', \
             finished = EXTRACT(EPOCH FROM now())::bigint WHERE id = $1",
        )
        .bind(stalled.job)
        .execute(&app.db)
        .await
        .unwrap();
        // The stalled server carries on, and reaches its commit.
        stalled.lock.rollback().await.unwrap();
        stalled.task.await.unwrap();

        let after = job::load(&app.db, stalled.job).await.unwrap().unwrap();
        assert_eq!(after.state, JobState::Failed, "{after:?}");
        assert!(!item_exists(app, stalled.created).await, "nothing written");
        assert_eq!(title_of(app, stalled.held).await, "B458 held");
        assert!(!upload_exists(app, &after).await, "the upload is removed");
    });
}

#[test]
fn a_running_worker_says_so_and_runs_a_job() {
    run_test(async {
        let app = shared_app().await;
        let writer = author(app, "b458_worker").await;
        let item = Uuid::now_v7();
        forget(app, vec![item], vec![]);
        let shutdown = tokio_util::sync::CancellationToken::new();
        let worker = tokio::spawn(job::run_worker(app.state.clone(), shutdown.clone()));

        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while !job::server_present(&app.db).await.unwrap() {
            assert!(
                std::time::Instant::now() < deadline,
                "the worker never said it was there"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        let id = enqueue(
            app,
            DEFAULT_TENANT_ID,
            &[item_line(item, writer, "B458 by the worker")],
            false,
        )
        .await;
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        let done = loop {
            let current = job::load(&app.db, id).await.unwrap().unwrap();
            if current.finished {
                break current;
            }
            assert!(std::time::Instant::now() < deadline, "{current:?}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        shutdown.cancel();
        worker.await.unwrap();
        assert_eq!(done.state, JobState::Succeeded, "{done:?}");
        assert!(item_exists(app, item).await);
    });
}

/// A job of the test's own, as a server left it: `state`, `finished` or not,
/// with an upload in storage and `upload_removed` false.
async fn job_row(app: &TestApp, label: &str, state: &str, finished: bool) -> Job {
    let site = tenant(app, label).await;
    let id = Uuid::now_v7();
    app.state
        .files()
        .storage()
        .write(&job::upload_uri(id), b"{}\n")
        .await
        .unwrap();
    // Checked before the row exists: once it is a finished job, another test's
    // server pass may remove its upload at any moment.
    assert!(
        app.state
            .files()
            .storage()
            .exists(&job::upload_uri(id))
            .await
            .unwrap(),
        "the upload was written"
    );
    forget_job(app, id);
    sqlx::query(
        "INSERT INTO import_job (id, tenant_id, source, file_uri, dry_run, state, claimed_by, \
         created, started, heartbeat, finished) VALUES ($1, $2, 'left', $3, true, $4, \
         'another-server', EXTRACT(EPOCH FROM now())::bigint, \
         EXTRACT(EPOCH FROM now())::bigint, EXTRACT(EPOCH FROM now())::bigint, \
         CASE WHEN $5 THEN EXTRACT(EPOCH FROM now())::bigint END)",
    )
    .bind(id)
    .bind(site)
    .bind(job::upload_uri(id))
    .bind(state)
    .bind(finished)
    .execute(&app.db)
    .await
    .unwrap();
    job::load(&app.db, id).await.unwrap().unwrap()
}

#[test]
fn an_upload_a_finished_job_could_not_remove_is_removed_by_the_next_server_pass() {
    run_test(async {
        let app = shared_app().await;
        let left = job_row(app, "b458-left", "failed", true).await;

        let _ = job::run_next(&app.state, INSTANCE).await.unwrap();
        let after = job::load(&app.db, left.id).await.unwrap().unwrap();
        assert!(!upload_exists(app, &after).await, "the upload is removed");
        assert!(after.upload_removed, "{after:?}");
    });
}

#[test]
fn the_command_removes_its_upload_only_once_the_job_is_over() {
    run_test(async {
        let app = shared_app().await;
        let storage = app.state.files().storage().clone();
        let running = job_row(app, "b458-keep", "running", false).await;

        // Interrupted while a server runs it: the server reads it yet.
        let removed = job::remove_upload_if_over(&app.db, storage.as_ref(), running.id)
            .await
            .unwrap();
        assert!(!removed);
        assert!(upload_exists(app, &running).await, "the upload is kept");

        sqlx::query(
            "UPDATE import_job SET state = 'succeeded', \
             finished = EXTRACT(EPOCH FROM now())::bigint WHERE id = $1",
        )
        .bind(running.id)
        .execute(&app.db)
        .await
        .unwrap();
        let removed = job::remove_upload_if_over(&app.db, storage.as_ref(), running.id)
            .await
            .unwrap();
        assert!(removed);
        assert!(!upload_exists(app, &running).await, "the upload is removed");

        // A job withdrawn, or otherwise gone, is over too.
        let gone = Uuid::now_v7();
        storage
            .write(&job::upload_uri(gone), b"{}\n")
            .await
            .unwrap();
        forget_job(app, gone);
        assert!(
            job::remove_upload_if_over(&app.db, storage.as_ref(), gone)
                .await
                .unwrap()
        );
        assert!(!storage.exists(&job::upload_uri(gone)).await.unwrap());
    });
}

#[test]
fn deletes_through_the_server_remove_rows_and_refuse_a_create_and_delete_of_one_id() {
    run_test(async {
        let app = shared_app().await;
        let writer = author(app, "b458_delete").await;
        let (doomed, both) = (Uuid::now_v7(), Uuid::now_v7());
        forget(app, vec![doomed, both], vec![]);
        trovato_kernel::import::import(
            &app.state,
            text(&[item_line(doomed, writer, "B458 deleted by a job")]).as_bytes(),
            false,
        )
        .await
        .expect("seed the item");
        assert!(item_exists(app, doomed).await);

        let delete = |id: Uuid| json!({"type": "delete", "kind": "item", "id": id});
        let id = enqueue(app, DEFAULT_TENANT_ID, &[delete(doomed)], false).await;
        let done = finish(app, id).await;
        assert_eq!(done.state, JobState::Succeeded, "{done:?}");
        assert_eq!(done.report.expect("a report").of("item").deleted, 1);
        assert!(!item_exists(app, doomed).await, "the item is deleted");

        // A create and a delete of one id in one file: line 2 is refused,
        // and line 1 is not written either.
        let lines = [
            item_line(both, writer, "B458 created then deleted"),
            delete(both),
        ];
        let id = enqueue(app, DEFAULT_TENANT_ID, &lines, false).await;
        let done = finish(app, id).await;
        assert_eq!(done.state, JobState::Failed, "{done:?}");
        assert_eq!(done.error_line, Some(2), "{done:?}");
        assert!(!item_exists(app, both).await, "nothing was written");
    });
}
