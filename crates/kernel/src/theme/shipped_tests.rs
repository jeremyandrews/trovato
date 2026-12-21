//! What the tests of the themes under `themes/` share: the shipped themes as
//! discovery loads them, and a template drawn by one of them.

use std::path::{Path, PathBuf};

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

/// `template` drawn by the shipped theme `theme` inside a request's render
/// scope (outside one every render is stock).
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
    let context = tera::Context::from_value(context).unwrap();
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(scope_request("/", async {
            let mut tera = engine.tera().clone();
            adjust(&mut tera);
            tera.render(template, &context).unwrap()
        }))
        .replace("&#x2F;", "/")
}
