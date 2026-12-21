//! What the tests of the themes under `themes/` share: the shipped themes as
//! discovery loads them, and a template drawn by one of them.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, PoisonError};

use super::registry::{ThemeInfo, discover_with_refusals};
use super::{ActiveThemes, ThemeEngine, scope_request};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The shipped theme `name`, which discovery loads with no theme refused.
pub(super) fn shipped(name: &str) -> ThemeInfo {
    let (themes, refused) = discover_with_refusals(&[root().join("themes")]);
    assert!(refused.is_empty(), "{refused:?}");
    themes
        .into_iter()
        .find(|t| t.machine_name == name)
        .unwrap_or_else(|| panic!("themes/{name}"))
}

/// `template` drawn by the shipped theme `theme`.
pub(super) fn render(theme: &str, template: &str, context: serde_json::Value) -> String {
    render_with(theme, template, context, |_| {})
}

/// [`render`], with `adjust` first changing a copy of the theme's templates.
pub(super) fn render_with(
    theme: &str,
    template: &str,
    context: serde_json::Value,
    adjust: impl FnOnce(&mut tera::Tera),
) -> String {
    let mut tera = templates(theme);
    adjust(&mut tera);
    let context = tera::Context::from_value(context).unwrap();
    runtime()
        .block_on(scope_request("/", async {
            tera.render(template, &context).unwrap()
        }))
        .replace("&#x2F;", "/")
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
}

/// The templates `theme` draws with, built once a process: building an
/// engine discovers every theme and checks every palette, which a test
/// rendering several templates would otherwise pay each time.
fn templates(theme: &str) -> tera::Tera {
    static BUILT: LazyLock<Mutex<HashMap<String, tera::Tera>>> = LazyLock::new(Mutex::default);
    let mut built = BUILT.lock().unwrap_or_else(PoisonError::into_inner);
    built
        .entry(theme.to_string())
        .or_insert_with(|| {
            let stock = root().join("templates");
            let (themes, _) = discover_with_refusals(&[root().join("themes")]);
            let engine = ThemeEngine::new(std::slice::from_ref(&stock), None, Default::default())
                .unwrap()
                .with_themes(themes, std::slice::from_ref(&stock), None);
            engine.set_active(ActiveThemes {
                default: theme.into(),
                admin: "stock".into(),
            });
            assert_eq!(engine.active().default, theme, "{theme} is not refused");
            // Outside a request's render scope every render is stock.
            runtime().block_on(scope_request("/", async { engine.tera().clone() }))
        })
        .clone()
}
