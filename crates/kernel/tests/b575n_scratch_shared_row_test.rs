//! B575n scratch (never merged): the shared row made a row of each test's own.

mod common;

use common::{TestApp, defer_cleanup, owned_name, run_test, shared_app};

/// A row of the test's own, removed when the test ends.
fn own_key(app: &TestApp) -> String {
    let key = owned_name("b575n_scratch");
    let (db, k) = (app.db.clone(), key.clone());
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM site_config WHERE key = $1").bind(k).execute(&db).await;
    });
    key
}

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

/// Writes 1 to a row of its own and reads it back.
#[test]
fn writer_one_reads_its_value() {
    run_test(async {
        let app = shared_app().await;
        let key = own_key(app);
        write_then_read(app, &key, 1).await;
    });
}

/// Writes 2 to a row of its own and reads it back.
#[test]
fn writer_two_reads_its_value() {
    run_test(async {
        let app = shared_app().await;
        // Its own setup first, as a longer test has.
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        let key = own_key(app);
        write_then_read(app, &key, 2).await;
    });
}
