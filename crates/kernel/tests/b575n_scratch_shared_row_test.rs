//! B575n scratch (never merged): two tests that write one shared row.

mod common;

use common::{TestApp, run_test, shared_app};

const KEY: &str = "b575n_scratch_shared";

async fn write_then_read(app: &TestApp, key: &str, value: i64) {
    sqlx::query(
        "INSERT INTO site_config (key, value) VALUES ($1, $2) \
         ON CONFLICT (tenant_id, key) DO UPDATE SET value = EXCLUDED.value",
    )
    .bind(key)
    .bind(serde_json::json!(value))
    .execute(&app.db)
    .await
    .expect("write the row");
    // What a real test does between its write and its check.
    for _ in 0..5 {
        sqlx::query("SELECT 1").execute(&app.db).await.expect("a query");
    }
    let read: serde_json::Value = sqlx::query_scalar("SELECT value FROM site_config WHERE key = $1")
        .bind(key)
        .fetch_one(&app.db)
        .await
        .expect("read the row");
    assert_eq!(read, serde_json::json!(value), "the row holds what this test wrote");
}

/// Writes 1 to the shared row and reads it back.
#[test]
fn writer_one_reads_its_value() {
    run_test(async {
        write_then_read(shared_app().await, KEY, 1).await;
    });
}

/// Writes 2 to the shared row and reads it back.
#[test]
fn writer_two_reads_its_value() {
    run_test(async {
        let app = shared_app().await;
        // Its own setup first, as a longer test has.
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        write_then_read(app, KEY, 2).await;
    });
}
