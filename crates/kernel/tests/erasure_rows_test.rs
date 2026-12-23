//! Check erased and surviving rows against the same seeded database.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{TestApp, run_test};
use serde_json::Value;
use std::collections::BTreeMap;
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

async fn snapshot(db: &sqlx::PgPool, account: Uuid) -> BTreeMap<String, Value> {
    sqlx::query_as::<_, (String, Value)>(include_str!("fixtures/account-erasure/snapshot.sql"))
        .bind(account)
        .fetch_all(db)
        .await
        .unwrap()
        .into_iter()
        .collect()
}

#[test]
fn registered_account_rows_are_erased_and_bystander_rows_survive() {
    run_test(async {
        let db = trovato_test_utils::ScratchDb::create("account_erasure_rows").await;
        trovato_kernel::db::run_migrations(db.pool()).await.unwrap();
        let app = TestApp::with_config(|config| config.database_url = db.url()).await;
        for plugin in [
            "trovato_content_locking",
            "trovato_record_ref",
            "trovato_oidc_login",
            "trovato_oauth2",
        ] {
            common::ensure_plugin_tables(&app, plugin);
            app.ensure_plugin_enabled(plugin).await;
        }
        sqlx::raw_sql(include_str!("fixtures/account-erasure/seed.sql"))
            .execute(&app.db)
            .await
            .unwrap();
        let subject = Uuid::parse_str("beb00000-0000-4000-8000-000000000001").unwrap();
        let bystander = Uuid::parse_str("beb00000-0000-4000-8000-000000000002").unwrap();
        let before = snapshot(&app.db, subject).await;
        let other = snapshot(&app.db, bystander).await;
        assert_eq!(before.len(), 30, "every fixture must exist before deletion");
        assert_eq!(
            before.keys().collect::<Vec<_>>(),
            other.keys().collect::<Vec<_>>()
        );
        sqlx::query("ALTER TABLE security_audit_log ADD CONSTRAINT refuse_erasure_event CHECK (kind <> 'account.deleted') NOT VALID")
            .execute(&app.db).await.unwrap();
        let aborted = app
            .state
            .users()
            .delete(
                subject,
                &UserContext::authenticated(subject, vec![]),
                app.state.session_registry(),
            )
            .await;
        assert!(format!("{:#}", aborted.unwrap_err()).contains("refuse_erasure_event"));
        assert_eq!(snapshot(&app.db, subject).await, before);
        assert_eq!(snapshot(&app.db, bystander).await, other);
        sqlx::query("ALTER TABLE security_audit_log DROP CONSTRAINT refuse_erasure_event")
            .execute(&app.db)
            .await
            .unwrap();
        assert!(
            app.state
                .users()
                .delete(
                    subject,
                    &UserContext::authenticated(subject, vec![]),
                    app.state.session_registry()
                )
                .await
                .unwrap()
        );
        let provenance: (Option<Uuid>, Option<Uuid>, Option<Uuid>) = sqlx::query_as(
            "SELECT g.owner_id,a.resolved_by,t.decided_by FROM group_relationship g
             JOIN ai_proposal a ON a.id=g.id JOIN tool_proposal t ON t.id=g.id
             WHERE g.id='beb00000-0000-4000-8000-000000000033'",
        )
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(provenance, (None, None, None));
        let remaining = snapshot(&app.db, subject).await;
        assert_eq!(snapshot(&app.db, bystander).await, other);
        let mut expected = BTreeMap::new();
        for (table, fields) in [
            ("category", &[][..]),
            ("mail_suppression", &[]),
            ("config_revision", &["author_id"]),
            ("stage_deletion", &["deleted_by"]),
            ("stage_publish", &["user_id"]),
            ("tool_invocation", &["user_id"]),
            ("security_audit_log", &["actor_id", "user_id", "ip_address"]),
        ] {
            let mut row = before[table].clone();
            for key in fields {
                row[*key] = Value::Null;
            }
            expected.insert(table.to_string(), row);
        }
        assert_eq!(remaining, expected, "unexpected surviving data");
    });
}
