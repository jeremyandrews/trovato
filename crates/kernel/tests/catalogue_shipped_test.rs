#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The catalogue's shipped definitions are what the code ships (hosted tenancy
//! part S4).
//!
//! Installs a fresh scratch database, enables every in tree plugin that is
//! built and is not a test fixture, starts the kernel on it, and reads each
//! network item type, gather and text format it then holds. Each owner's
//! definitions must equal its generated file under `crates/kernel/catalogue/`,
//! and the start must have written exactly the compiled in hashes to
//! `catalogue_definition`. When a definition changes, the test fails naming
//! the command that rewrites the files:
//!
//! ```sh
//! UPDATE_CATALOGUE=1 cargo test -p trovato-kernel --test catalogue_shipped_test
//! ```
//!
//! The scratch database is dropped when the test ends. Requires Postgres,
//! Redis and the plugins built (`./scripts/ci-build-plugins.sh`); runs in CI.

mod common;

use std::collections::{BTreeMap, BTreeSet};

use common::{TestApp, run_test};
use trovato_kernel::catalogue::{self, REGENERATE};

/// The in tree plugins a fresh install could enable: every plugin
/// `scripts/ci-build-plugins.sh` builds but the test fixtures (`test_*`).
/// `goose` and `trovato_block_editor`, which it does not build, have no file.
fn shipped_plugins() -> Vec<String> {
    let root = common::project_root();
    let out = std::process::Command::new("bash")
        .arg(root.join("scripts/ci-build-plugins.sh"))
        .arg("--list")
        .output()
        .expect("list the plugins the tests build");
    assert!(out.status.success(), "ci-build-plugins.sh --list failed");
    let mut names: Vec<String> = String::from_utf8(out.stdout)
        .expect("plugin names")
        .lines()
        .map(str::trim)
        .filter(|name| !name.is_empty() && !name.starts_with("test_"))
        .map(|name| {
            let module = root.join(format!("plugins/{name}/{name}.wasm"));
            assert!(
                module.is_file(),
                "{name} is not built: run ./scripts/ci-build-plugins.sh"
            );
            name.to_string()
        })
        .collect();
    names.sort();
    names.dedup();
    names
}

#[test]
fn the_catalogue_files_are_what_a_fresh_install_holds() {
    run_test(async {
        let db = trovato_test_utils::ScratchDb::create("bg57s4_shipped").await;
        trovato_kernel::db::run_migrations(db.pool()).await.unwrap();
        // Installed as `trovato install` and the install form install a site:
        // that step ships a definition too (the `page` body's editor).
        assert!(
            trovato_kernel::services::install::finish_site_setup(
                db.pool(),
                "Catalogue",
                None,
                None
            )
            .await
            .is_ok(),
            "install the site"
        );
        let plugins = shipped_plugins();
        for name in &plugins {
            trovato_kernel::plugin::status::install_plugin(db.pool(), name, "1.0.0")
                .await
                .unwrap_or_else(|e| panic!("enable {name}: {e}"));
        }
        let url = db.url();
        let app = TestApp::with_config(move |config| {
            config.database_url = url;
            config.plugins_dirs = vec![common::project_root().join("plugins")];
            config.disabled_plugins = Vec::new();
        })
        .await;

        let mut by_owner: BTreeMap<String, Vec<(String, String, serde_json::Value)>> =
            BTreeMap::new();
        for s in catalogue::stored(&app.db).await.unwrap() {
            // A plugin's rows name it with or without its `trovato_` prefix.
            let prefixed = format!("trovato_{}", s.owner);
            let owner = if s.owner == catalogue::KERNEL || plugins.contains(&s.owner) {
                s.owner.clone()
            } else if plugins.contains(&prefixed) {
                prefixed
            } else {
                panic!(
                    "{} {} names {:?}, which is neither the kernel nor a plugin",
                    s.kind.as_str(),
                    s.id,
                    s.owner
                )
            };
            by_owner.entry(owner).or_default().push((
                s.kind.as_str().to_string(),
                s.id,
                s.definition,
            ));
        }

        let dir = common::project_root().join("crates/kernel/catalogue");
        let update = std::env::var_os("UPDATE_CATALOGUE").is_some();
        let mut stale = Vec::new();
        for (owner, definitions) in &by_owner {
            let path = dir.join(format!("{owner}.tsv"));
            let expected = catalogue::render_file(definitions);
            let on_disk = std::fs::read_to_string(&path).unwrap_or_default();
            if on_disk != expected {
                if update {
                    std::fs::write(&path, &expected).unwrap();
                }
                stale.push(path.display().to_string());
            }
        }
        // A file whose owner ships nothing any more.
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let owner = path.file_stem().unwrap().to_string_lossy().into_owned();
            if !by_owner.contains_key(&owner) {
                if update {
                    std::fs::remove_file(&path).unwrap();
                }
                stale.push(format!("{} (ships nothing)", path.display()));
            }
        }
        assert!(
            stale.is_empty() || update,
            "the catalogue files are out of date: {stale:?}. Rewrite them with\n  {REGENERATE}"
        );
        let listed: BTreeSet<&str> = catalogue::owners();
        let wanted: BTreeSet<&str> = by_owner.keys().map(String::as_str).collect();
        assert_eq!(
            listed, wanted,
            "SHIPPED_FILES in crates/kernel/src/catalogue.rs lists one file per owner"
        );
        assert!(stale.is_empty(), "rewrote {stale:?}: run the test again");

        // The start wrote what the code ships, and a second write changes
        // nothing.
        let recorded: Vec<(String, String, String, String)> = sqlx::query_as(
            "SELECT owner::text, kind::text, id::text, sha256::text FROM catalogue_definition \
             ORDER BY owner, kind, id",
        )
        .fetch_all(&app.db)
        .await
        .unwrap();
        let mut shipped: Vec<(String, String, String, String)> =
            catalogue::shipped_by(|name| plugins.iter().any(|p| p == name))
                .unwrap()
                .into_iter()
                .map(|s| (s.owner, s.kind, s.id, s.sha256))
                .collect();
        shipped.sort();
        assert_eq!(recorded, shipped);
        let again = catalogue::record_shipped(&app.db, |name| plugins.iter().any(|p| p == name))
            .await
            .unwrap();
        assert_eq!(again, 0, "nothing changed, nothing written");
        for entry in catalogue::report(&app.db).await.unwrap() {
            assert_eq!(
                entry.state,
                catalogue::DefinitionState::Shipped,
                "{} {} {}",
                entry.owner,
                entry.kind,
                entry.id
            );
        }
    });
}
