//! A server of a test's own: its plugins, its templates and a database nobody
//! else uses, started as an upgrade or a restart starts one.

use std::path::PathBuf;

use serde_json::Value;
use trovato_kernel::state::AppState;

/// Plugins, templates and a database of a test's own.
pub struct Install {
    pub db: trovato_test_utils::ScratchDb,
    _root: tempfile::TempDir,
    plugins: PathBuf,
    templates: PathBuf,
}

impl Install {
    /// On `db`, with no plugin yet.
    pub fn on(db: trovato_test_utils::ScratchDb) -> Self {
        trovato_kernel::tls::install_crypto_provider();
        let root = tempfile::tempdir().unwrap();
        let base = root.path().canonicalize().unwrap();
        let (plugins, templates) = (base.join("plugins"), base.join("templates"));
        std::fs::create_dir_all(&plugins).unwrap();
        std::fs::create_dir_all(templates.join("pb")).unwrap();
        for file in std::fs::read_dir(super::common::project_root().join("templates/pb")).unwrap() {
            let file = file.unwrap();
            std::fs::copy(file.path(), templates.join("pb").join(file.file_name())).unwrap();
        }
        Self {
            db,
            _root: root,
            plugins,
            templates,
        }
    }

    /// A plugin `cookbook` whose `tap_item_info` answers `types`.
    pub fn cookbook(&self, types: &Value) {
        self.plugin("cookbook", types);
    }

    /// The directory of the plugin `name`.
    pub fn plugin_dir(&self, name: &str) -> PathBuf {
        self.plugins.join(name)
    }

    /// A plugin `name`, enabled by default, whose `tap_item_info` answers
    /// `types`.
    pub fn plugin(&self, name: &str, types: &Value) {
        let dir = self.plugin_dir(name);
        std::fs::create_dir_all(&dir).unwrap();
        let text = types.to_string();
        let bytes: String = text.bytes().map(|b| format!("\\{b:02x}")).collect();
        std::fs::write(
            dir.join(format!("{name}.wasm")),
            format!(
                r#"(module (memory (export "memory") 2)
                     (data (i32.const 2048) "{bytes}")
                     (func (export "tap_item_info") (param i32 i32) (result i64)
                       (i64.or (i64.shl (i64.const 2048) (i64.const 32)) (i64.const {}))))"#,
                text.len()
            ),
        )
        .unwrap();
        std::fs::write(
            dir.join(format!("{name}.info.toml")),
            format!(
                "name = \"{name}\"\ndescription = \"probe\"\nversion = \"1.0.0\"\n\
                 default_enabled = true\n[taps]\nimplements = [\"tap_item_info\"]\n"
            ),
        )
        .unwrap();
    }

    /// Start a server, as an upgrade or a restart does.
    pub async fn start(&self) -> AppState {
        self.try_start().await.expect("the server starts")
    }

    /// [`Self::start`], with what stopped it.
    pub async fn try_start(&self) -> anyhow::Result<AppState> {
        let mut config = trovato_kernel::config::Config::from_env().expect("config");
        config.templates_dirs = vec![self.templates.clone()];
        config.runtime.static_dirs = Vec::new();
        config.database_url = self.db.url();
        config.plugins_dirs = vec![self.plugins.clone()];
        config.database_max_connections = 5;
        AppState::new(&config).await
    }
}
