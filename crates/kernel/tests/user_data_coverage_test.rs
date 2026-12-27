//! Every user identifier in the installed schema has an account erasure rule.
#![allow(clippy::expect_used)]

mod common;

use common::{project_root, run_test};
use std::collections::HashMap;
use trovato_kernel::plugin::{PluginInfo, migration, status};
use trovato_kernel::services::user_erasure::REGISTRY;

#[test]
fn every_user_column_has_an_erasure_rule() {
    run_test(async {
        let db = trovato_test_utils::ScratchDb::create("user_data_coverage").await;
        trovato_kernel::db::run_migrations(db.pool())
            .await
            .expect("kernel schema");
        let mut plugins = HashMap::new();
        for entry in std::fs::read_dir(project_root().join("plugins")).expect("stock plugins") {
            let path = entry.expect("plugin directory").path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name.starts_with("test_") || !path.join(format!("{name}.info.toml")).is_file() {
                continue;
            }
            let manifest = path.join(format!("{name}.info.toml"));
            plugins.insert(
                name.to_owned(),
                PluginInfo::parse(&manifest).expect("stock manifest"),
            );
        }
        for name in migration::resolve_migration_order(&plugins).expect("stock migration order") {
            let plugin = &plugins[&name];
            status::install_plugin(db.pool(), &name, &plugin.version)
                .await
                .expect("enable stock plugin");
            migration::run_plugin_migrations(
                db.pool(),
                &name,
                plugin,
                &project_root().join("plugins").join(&name),
            )
            .await
            .expect("stock plugin schema");
        }
        // Tables alone: a view, as `comment` is, keeps nothing of its own.
        let columns: Vec<String> = sqlx::query_scalar(
            "SELECT c.table_name || '.' || c.column_name FROM information_schema.columns c
             JOIN information_schema.tables t USING (table_schema, table_name)
             WHERE c.table_schema = 'public' AND t.table_type = 'BASE TABLE' AND (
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
        .fetch_all(db.pool())
        .await
        .expect("inspect live user references");
        let uncovered: Vec<_> = columns
            .iter()
            .filter(|c| !REGISTRY.iter().any(|r| r.column == c.as_str()))
            .collect();
        assert!(
            uncovered.is_empty(),
            "Uncovered user columns: {uncovered:?}. Add each entry to the erasure registry and add its account deletion test."
        );
    });
}
