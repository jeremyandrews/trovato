//! The page builder on upgrade: the shipped `use page builder` grant and the
//! plugin's recorded state.
//!
//! Each test works on the real tables inside one transaction that it rolls
//! back, so what it writes is never seen by another test and nothing is left
//! behind. A temporary table shadowing the real one is not used: a statement
//! the pooled connection prepared earlier keeps reading the real table.

// Integration fixtures fail the test immediately on setup errors.
#![allow(clippy::expect_used)]

mod common;

use uuid::Uuid;

const GRANT: &str = include_str!("../migrations/20261231000400_grant_use_page_builder.sql");

/// A role that holds `permissions`, made inside `tx`.
async fn role_holding(tx: &mut sqlx::PgConnection, permissions: &[&str]) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO roles (id, name) VALUES ($1, $2)")
        .bind(id)
        .bind(format!("b537-upgrade-{}", id.simple()))
        .execute(&mut *tx)
        .await
        .expect("create fixture role");
    for permission in permissions {
        sqlx::query("INSERT INTO role_permissions (role_id, permission) VALUES ($1, $2)")
            .bind(id)
            .bind(permission)
            .execute(&mut *tx)
            .await
            .expect("grant fixture permission");
    }
    id
}

async fn holds_layout(tx: &mut sqlx::PgConnection, role: Uuid) -> bool {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM role_permissions \
         WHERE role_id = $1 AND permission = 'use page builder')",
    )
    .bind(role)
    .fetch_one(&mut *tx)
    .await
    .expect("read grant")
}

#[test]
fn the_grant_keeps_every_role_that_could_create_or_edit_content() {
    common::run_test(async {
        let app = common::shared_app().await;
        let mut tx = app.db.begin().await.expect("begin isolated upgrade");
        let covered = [
            role_holding(&mut tx, &["access content", "create content"]).await,
            role_holding(&mut tx, &["edit own content"]).await,
            role_holding(&mut tx, &["edit any content"]).await,
            role_holding(&mut tx, &["access content", "create page content"]).await,
            role_holding(&mut tx, &["edit own page"]).await,
            role_holding(&mut tx, &["edit any page"]).await,
        ];
        let reader = role_holding(&mut tx, &["access content"]).await;

        let applied = sqlx::raw_sql(GRANT)
            .execute(&mut *tx)
            .await
            .expect("apply the grant");
        assert!(applied.rows_affected() >= covered.len() as u64);
        for role in covered {
            assert!(holds_layout(&mut tx, role).await, "{role} keeps layouts");
        }
        assert!(
            !holds_layout(&mut tx, reader).await,
            "a reader gains nothing"
        );

        let again = sqlx::raw_sql(GRANT)
            .execute(&mut *tx)
            .await
            .expect("apply the grant again");
        assert_eq!(again.rows_affected(), 0, "a second run grants nothing");
        tx.rollback().await.expect("remove fixtures");
    });
}

#[test]
fn a_fresh_site_enables_the_plugin_and_a_recorded_disabled_state_stays() {
    common::run_test(async {
        let app = common::shared_app().await;
        let mut tx = app.db.begin().await.expect("begin isolated install");
        sqlx::query("DELETE FROM plugin_status WHERE name = 'trovato_page_builder'")
            .execute(&mut *tx)
            .await
            .expect("forget the recorded state");
        let dirs = [common::project_root().join("plugins")];
        for expected in [true, false] {
            let plugins = trovato_kernel::migrate::plugins_to_migrate(&mut tx, &dirs, &[])
                .await
                .expect("discover plugins");
            assert_eq!(plugins.contains_key("trovato_page_builder"), expected);
            if expected {
                sqlx::query(
                    "INSERT INTO plugin_status (name, status, version, installed_at, updated_at) \
                     VALUES ('trovato_page_builder', 0, '0.107.0', 0, 0)",
                )
                .execute(&mut *tx)
                .await
                .expect("record disabled state");
            }
        }
        tx.rollback().await.expect("remove fixtures");
    });
}
