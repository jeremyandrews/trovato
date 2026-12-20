//! TEMPORARY diagnostic for B575af, removed before merge: samples what the
//! database is doing while the seed runs, straight to stderr so a passing
//! test still shows it.

use std::io::Write;

pub fn say(msg: &str) {
    let _ = writeln!(
        std::io::stderr(),
        "[b575af {}] {msg}",
        chrono::Utc::now().format("%H:%M:%S%.3f")
    );
}

/// Per session: log slow statements, lock waits, and auto_explain the slow
/// top level ones with their trigger times.
pub async fn session(conn: &mut sqlx::PgConnection) {
    for sql in [
        "LOAD 'auto_explain'",
        "SET log_min_duration_statement = 2000",
        "SET log_lock_waits = on",
        "SET auto_explain.log_min_duration = '2s'",
        "SET auto_explain.log_analyze = on",
        "SET auto_explain.log_timing = off",
        "SET auto_explain.log_triggers = on",
        "SET auto_explain.log_buffers = on",
        "SET auto_explain.log_nested_statements = on",
    ] {
        if let Err(e) = sqlx::query(sql).execute(&mut *conn).await {
            say(&format!("session setup '{sql}': {e}"));
        }
    }
}

const QUERIES: &[(&str, &str)] = &[
    (
        "activity",
        "SELECT string_agg(format('pid=%s %s state=%s wait=%s/%s xact=%ss q=%ss blockers=%s %s', pid, backend_type, state, wait_event_type, wait_event, round(extract(epoch FROM now() - xact_start)::numeric, 1), round(extract(epoch FROM now() - query_start)::numeric, 1), pg_blocking_pids(pid), left(regexp_replace(query, '\\s+', ' ', 'g'), 160)), E'\\n') FROM pg_stat_activity WHERE (datname = current_database() OR backend_type = 'autovacuum worker') AND pid <> pg_backend_pid() AND (state IS DISTINCT FROM 'idle' OR backend_type <> 'client backend')",
    ),
    (
        "tables",
        "SELECT string_agg(format('%s ins=%s del=%s live=%s dead=%s seq=%s/%s idx=%s/%s av=%s aa=%s avc=%s aac=%s relpages=%s reltuples=%s size=%s', s.relname, n_tup_ins, n_tup_del, n_live_tup, n_dead_tup, seq_scan, seq_tup_read, idx_scan, idx_tup_fetch, to_char(last_autovacuum, 'HH24:MI:SS'), to_char(last_autoanalyze, 'HH24:MI:SS'), autovacuum_count, autoanalyze_count, c.relpages, c.reltuples, pg_relation_size(c.oid)), E'\\n') FROM pg_stat_user_tables s JOIN pg_class c ON c.oid = s.relid WHERE s.relname IN ('item', 'group_relationship', 'group_stats', 'users', 'tenant', 'item_type', 'file_managed', 'item_reference')",
    ),
    (
        "progress",
        "SELECT concat_ws(E'\\n', (SELECT string_agg(format('vacuum pid=%s %s %s scanned=%s/%s idx_vac=%s', pid, relid::regclass, phase, heap_blks_scanned, heap_blks_total, index_vacuum_count), E'\\n') FROM pg_stat_progress_vacuum), (SELECT string_agg(format('analyze pid=%s %s %s', pid, relid::regclass, phase), E'\\n') FROM pg_stat_progress_analyze), (SELECT string_agg(format('create_index pid=%s %s %s', pid, relid::regclass, phase), E'\\n') FROM pg_stat_progress_create_index))",
    ),
    (
        "waiting locks",
        "SELECT string_agg(format('pid=%s %s %s %s', pid, locktype, relation::regclass, mode), E'\\n') FROM pg_locks WHERE NOT granted",
    ),
];

/// Every 10 s, what the database is doing; stops when the handle drops.
pub fn spawn_sampler() -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let url = std::env::var("DATABASE_URL").expect("DATABASE_URL");
        let mut conn = match <sqlx::PgConnection as sqlx::Connection>::connect(&url).await {
            Ok(c) => c,
            Err(e) => {
                say(&format!("sampler connect: {e}"));
                return;
            }
        };
        let mut tick = 0u64;
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(10)).await;
            tick += 1;
            let mut out = format!("sample {tick}");
            for (label, sql) in QUERIES {
                match sqlx::query_scalar::<_, Option<String>>(*sql)
                    .fetch_one(&mut conn)
                    .await
                {
                    Ok(Some(s)) if !s.is_empty() => out.push_str(&format!("\n  {label}:\n{s}")),
                    Ok(_) => {}
                    Err(e) => out.push_str(&format!("\n  {label}: error {e}")),
                }
            }
            if tick % 3 == 0 {
                out.push_str(&generic_plans(&mut conn).await);
            }
            say(&out);
        }
    })
}

/// The plans a generic plan of the per row statements would take now.
async fn generic_plans(conn: &mut sqlx::PgConnection) -> String {
    let mut out = String::new();
    let _ = sqlx::query("SET plan_cache_mode = force_generic_plan")
        .execute(&mut *conn)
        .await;
    for (name, sql) in [
        (
            "same_site",
            "SELECT 1 FROM item g WHERE g.id = $1::uuid AND g.tenant_id = $2::uuid",
        ),
        (
            "ri_item",
            "SELECT 1 FROM ONLY item x WHERE id OPERATOR(pg_catalog.=) $1::uuid FOR KEY SHARE OF x",
        ),
        (
            "ri_tenant",
            "SELECT 1 FROM ONLY tenant x WHERE id OPERATOR(pg_catalog.=) $1::uuid FOR KEY SHARE OF x",
        ),
    ] {
        let _ = sqlx::query(sqlx::AssertSqlSafe(format!("DEALLOCATE {name}")))
            .execute(&mut *conn)
            .await;
        let prep = format!("PREPARE {name} AS {sql}");
        if let Err(e) = sqlx::query(sqlx::AssertSqlSafe(prep))
            .execute(&mut *conn)
            .await
        {
            out.push_str(&format!("\n  plan {name}: {e}"));
            continue;
        }
        let args = if name == "ri_item" || name == "ri_tenant" {
            "(gen_random_uuid())"
        } else {
            "(gen_random_uuid(), gen_random_uuid())"
        };
        match sqlx::query_scalar::<_, String>(sqlx::AssertSqlSafe(format!(
            "EXPLAIN EXECUTE {name}{args}"
        )))
        .fetch_all(&mut *conn)
        .await
        {
            Ok(lines) => out.push_str(&format!("\n  plan {name}: {}", lines.join(" | "))),
            Err(e) => out.push_str(&format!("\n  plan {name}: {e}")),
        }
    }
    let _ = sqlx::query("RESET plan_cache_mode")
        .execute(&mut *conn)
        .await;
    out
}
