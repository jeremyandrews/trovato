//! Every user identifier in the installed schema has an account erasure rule.
#![allow(clippy::expect_used)]

mod common;

use common::{project_root, run_test, shared_app};
use trovato_kernel::services::user_erasure::REGISTRY;

#[test]
fn every_user_column_has_an_erasure_rule() {
    run_test(async {
        let app = shared_app().await;
        for entry in std::fs::read_dir(project_root().join("plugins")).expect("stock plugins") {
            let path = entry.expect("plugin directory").path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if !name.starts_with("trovato_") {
                continue;
            }
            app.ensure_plugin_enabled(name).await;
            common::ensure_plugin_tables(app, name);
        }
        let columns: Vec<String> = sqlx::query_scalar(
            "SELECT c.table_name || '.' || c.column_name FROM information_schema.columns c
             WHERE c.table_schema = 'public' AND (
                c.column_name IN ('user_id','author_id','owner_id','actor_id','uid','created_by',
                                  'updated_by','deleted_by','locked_by','recipient','mail','email')
                OR EXISTS (
                  SELECT 1 FROM pg_constraint k
                  JOIN pg_attribute a ON a.attrelid = k.conrelid AND a.attnum = ANY(k.conkey)
                  JOIN pg_attribute u ON u.attrelid = k.confrelid AND u.attnum = ANY(k.confkey)
                  WHERE k.contype = 'f' AND k.confrelid = 'public.users'::regclass
                    AND u.attname = 'id' AND k.conrelid = to_regclass(format('public.%I', c.table_name))
                    AND a.attname = c.column_name))
             ORDER BY 1",
        )
        .fetch_all(&app.db)
        .await
        .expect("inspect live user references");
        let uncovered: Vec<_> = columns.iter().filter(|c| !REGISTRY.iter().any(|r| r.column == c.as_str())).collect();
        assert!(uncovered.is_empty(), "Uncovered user columns: {uncovered:?}. Add each entry to the erasure registry and add its account deletion test.");
    });
}
