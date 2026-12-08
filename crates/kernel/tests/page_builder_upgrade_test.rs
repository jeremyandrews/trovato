//! Exercises the shipped upgrade grant against an isolated pre-upgrade permission table.

mod common;

#[test]
fn existing_role_grants_survive_upgrade() {
    common::run_test(async {
        let app = common::shared_app().await;
        let mut tx = app.db.begin().await.expect("begin isolated upgrade");
        sqlx::query("CREATE TEMP TABLE role_permissions (role_id INT, permission TEXT, PRIMARY KEY(role_id, permission)) ON COMMIT DROP")
            .execute(&mut *tx).await.expect("create private permission table");
        sqlx::query("INSERT INTO role_permissions VALUES (1,'access content'),(1,'edit page content'),(2,'access content'),(3,'create page content'),(4,'edit own page'),(5,'edit any page')")
            .execute(&mut *tx).await.expect("seed role permissions");
        let sql = std::fs::read_to_string(
            common::project_root()
                .join("crates/kernel/migrations/20261231000400_grant_use_page_builder.sql"),
        )
        .expect("read shipped migration");
        for _ in 0..2 {
            sqlx::raw_sql(&sql)
                .execute(&mut *tx)
                .await
                .expect("apply migration");
        }
        let granted: Vec<i32> = sqlx::query_scalar("SELECT role_id FROM role_permissions WHERE permission = 'use page builder' ORDER BY role_id")
            .fetch_all(&mut *tx).await.expect("read grants");
        assert_eq!(granted, [1, 3, 4, 5]);
        tx.rollback().await.expect("remove fixtures");
    });
}
