//! Kernel behaviours: the closed set of same origin ES modules a look or a
//! lens group may name (`docs/design/display.md`, section 2, "Behaviours").
//!
//! A look or layout ships no script of its own. It names a behaviour, the
//! plan collects the behaviours a page's tree uses, and the page attaches
//! each module once, only where used, from `/static/js/behaviours/`. The
//! markup a behaviour enhances carries `data-behaviour="<name>"` and works
//! without the script: a lightbox link opens the file, a carousel is a
//! scrolling list, tabs and accordions are headed sections, a trimmed text's
//! full version is one link away, a place's maps menu is a `details`.

use serde::{Deserialize, Serialize};

/// One kernel behaviour.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Behaviour {
    /// An image link opens the image in a modal dialog.
    Lightbox,
    /// Sibling `tabs` groups become one tab list.
    Tabs,
    /// `accordion` groups become disclosure buttons.
    Accordion,
    /// A scrolling list of slides gains previous and next buttons and a
    /// position count.
    Carousel,
    /// A pager's next link loads the next page in place.
    LoadMore,
    /// A trimmed text's full version is shown in place.
    ShowMore,
    /// A place's "open in maps" disclosure gains arrow keys and closes on
    /// Escape and on a click outside it.
    OpenInMaps,
}

impl Behaviour {
    /// Every behaviour, in a fixed order.
    pub const ALL: [Behaviour; 7] = [
        Behaviour::Lightbox,
        Behaviour::Tabs,
        Behaviour::Accordion,
        Behaviour::Carousel,
        Behaviour::LoadMore,
        Behaviour::ShowMore,
        Behaviour::OpenInMaps,
    ];

    /// The behaviour's name, as `data-behaviour` and a look file spell it.
    pub fn as_str(self) -> &'static str {
        match self {
            Behaviour::Lightbox => "lightbox",
            Behaviour::Tabs => "tabs",
            Behaviour::Accordion => "accordion",
            Behaviour::Carousel => "carousel",
            Behaviour::LoadMore => "load_more",
            Behaviour::ShowMore => "show_more",
            Behaviour::OpenInMaps => "open_in_maps",
        }
    }

    /// The module's address: same origin, under `/static`.
    pub fn script(self) -> String {
        format!(
            "/static/js/behaviours/{}.js",
            self.as_str().replace('_', "-")
        )
    }
}

/// The module addresses of `used`, each once, in a fixed order: what a
/// page's head attaches.
pub fn scripts(used: &std::collections::BTreeSet<Behaviour>) -> Vec<String> {
    Behaviour::ALL
        .iter()
        .filter(|b| used.contains(b))
        .map(|b| b.script())
        .collect()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// Every behaviour's module ships with the kernel.
    #[test]
    fn every_behaviour_has_its_module() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        for behaviour in Behaviour::ALL {
            let path = root.join(behaviour.script().trim_start_matches('/'));
            let source = std::fs::read_to_string(&path)
                .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            assert!(
                source.contains(&format!("[data-behaviour=\"{}\"]", behaviour.as_str())),
                "{} must enhance only its own markup",
                path.display()
            );
        }
    }

    #[test]
    fn scripts_are_listed_once_in_a_fixed_order() {
        let used: std::collections::BTreeSet<_> = [Behaviour::ShowMore, Behaviour::Lightbox]
            .into_iter()
            .collect();
        assert_eq!(
            scripts(&used),
            [
                "/static/js/behaviours/lightbox.js",
                "/static/js/behaviours/show-more.js"
            ]
        );
    }

    /// A page attaches a behaviour by an address with a version, and a
    /// module's own `import` writes none: a browser would run a behaviour
    /// that another module imports twice, as two modules. What behaviours
    /// share is in a module that is not a behaviour.
    #[test]
    fn no_module_imports_a_behaviour() {
        let dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../static/js/behaviours");
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let source = std::fs::read_to_string(&path).unwrap();
            for line in source.lines().filter(|l| l.starts_with("import ")) {
                for behaviour in Behaviour::ALL {
                    let file = format!("/{}.js\"", behaviour.as_str().replace('_', "-"));
                    assert!(!line.contains(&file), "{}: {line}", path.display());
                }
            }
        }
    }
}
