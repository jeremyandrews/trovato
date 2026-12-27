//! Kernel behaviours: the closed set of same origin ES modules a look or a
//! lens group may name (`docs/design/display.md`, section 2, "Behaviours").
//!
//! A look or layout ships no script of its own. It names a behaviour, the
//! plan collects the behaviours a page's tree uses, and the page attaches
//! each module once, only where used, from `/static/js/behaviours/`. The
//! markup a behaviour enhances carries `data-behaviour="<name>"` and works
//! without the script: a lightbox link opens the file, a carousel is a
//! scrolling list, tabs and accordions are headed sections, a trimmed text's
//! full version is one link away, a place's maps menu is a `details`, a
//! map is the list of its places with their maps menus.
//!
//! A page a plugin draws gets the same modules: [`named_in`] reads the
//! behaviours its markup names (`routes::plugin_api`, `themed_response`).

use std::collections::BTreeSet;
use std::sync::LazyLock;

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
    /// A list of places becomes a movable, zoomable map with a marker for
    /// each (`static/js/behaviours/map.js`, over Leaflet in
    /// `static/vendor/leaflet/`), and a list of cards is tied to the map
    /// beside it (the `map` spread, or a plugin's page). Its popups and those
    /// cards hold the `open_in_maps` menu, so it brings that behaviour with
    /// it.
    Map,
}

impl Behaviour {
    /// Every behaviour, in a fixed order.
    pub const ALL: [Behaviour; 8] = [
        Behaviour::Lightbox,
        Behaviour::Tabs,
        Behaviour::Accordion,
        Behaviour::Carousel,
        Behaviour::LoadMore,
        Behaviour::ShowMore,
        Behaviour::OpenInMaps,
        Behaviour::Map,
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
            Behaviour::Map => "map",
        }
    }

    /// The behaviour a `data-behaviour` value names, if any.
    pub fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|b| b.as_str() == name)
    }

    /// The behaviours this one brings with it: a map's popups hold the
    /// `open_in_maps` menu.
    fn brings(self) -> &'static [Behaviour] {
        match self {
            Behaviour::Map => &[Behaviour::OpenInMaps],
            _ => &[],
        }
    }

    /// The stylesheets the behaviour needs beside the site's own, attached
    /// only on a page that uses it: for the lightbox its
    /// dialog's, for a map Leaflet's and those of its pins and routes. The
    /// rules for the markup itself, with or without script, are in `static/css/base.css`.
    pub fn stylesheets(self) -> &'static [&'static str] {
        match self {
            Behaviour::Lightbox => &[LIGHTBOX_STYLESHEET],
            Behaviour::Map => &[MAP_STYLESHEET, MAP_ROUTES_STYLESHEET],
            _ => &[],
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

/// Leaflet's stylesheet, served from the site (`static/vendor/leaflet/`).
pub const MAP_STYLESHEET: &str = "/static/vendor/leaflet/leaflet.css";

/// The styles of the lightbox's dialog, which its script makes.
const LIGHTBOX_STYLESHEET: &str = "/static/css/lightbox.css";

/// The styles of a map's pins, its start and its driving routes: a page
/// without a map does not load them.
const MAP_ROUTES_STYLESHEET: &str = "/static/css/map.css";

/// The styles of a list with its map (the `map` spread declares them too).
const MAP_LIST_STYLESHEET: &str = "/static/css/spreads/map.css";

/// The stylesheets a plugin's markup needs beside its behaviours' own: those
/// of a list with its map, when it writes one (`data-map-list`). They come
/// with maps switched off too, when the numbered list is the page.
pub fn stylesheets_named_in(html: &str) -> Vec<String> {
    if html.contains("data-map-list") {
        vec![MAP_LIST_STYLESHEET.to_string()]
    } else {
        Vec::new()
    }
}

/// Leaflet's script, which the map module loads itself, from the address
/// the kernel writes with its version on a page with a map.
pub const MAP_LEAFLET: &str = "/static/vendor/leaflet/leaflet.js";

/// `used` with what each behaviour brings with it.
fn with_brought(used: &BTreeSet<Behaviour>) -> BTreeSet<Behaviour> {
    let mut all = used.clone();
    for behaviour in used {
        all.extend(behaviour.brings().iter().copied());
    }
    all
}

/// The module addresses of `used`, and of what they bring, each once, in a
/// fixed order: what a page attaches.
pub fn scripts(used: &BTreeSet<Behaviour>) -> Vec<String> {
    let all = with_brought(used);
    Behaviour::ALL
        .iter()
        .filter(|b| all.contains(b))
        .map(|b| b.script())
        .collect()
}

/// The stylesheets of `used`, each once, in a fixed order.
pub fn stylesheets(used: &BTreeSet<Behaviour>) -> Vec<String> {
    let all = with_brought(used);
    let mut sheets: Vec<String> = Vec::new();
    for behaviour in Behaviour::ALL.iter().filter(|b| all.contains(b)) {
        for sheet in behaviour.stylesheets() {
            if !sheets.iter().any(|s| s == sheet) {
                sheets.push((*sheet).to_string());
            }
        }
    }
    sheets
}

/// The lightbox module's address, without its version.
pub static LIGHTBOX_SCRIPT: LazyLock<String> = LazyLock::new(|| Behaviour::Lightbox.script());

/// The map module's address, without its version: what marks a page's
/// modules as holding a map.
pub static MAP_SCRIPT: LazyLock<String> = LazyLock::new(|| Behaviour::Map.script());

/// Output nobody reads: [`named_in`] only looks at the markup.
struct Discard;

impl lol_html::OutputSink for Discard {
    fn handle_chunk(&mut self, _: &[u8]) {}
}

/// The kernel behaviours `html` names in a `data-behaviour` attribute of
/// an element: what a page a plugin draws needs attached. The markup is read
/// by an HTML tokenizer, as a browser reads it: a comment, the text of a
/// `script`, the inert content of a `template`, or words inside another
/// attribute's value name nothing, and a `>` inside a quoted attribute
/// does not end the element. A name outside the closed set is ignored.
pub fn named_in(html: &str) -> BTreeSet<Behaviour> {
    use std::cell::RefCell;
    use std::rc::Rc;
    // Most plugin pages name no behaviour: no tokenizer for them.
    const ATTRIBUTE: &[u8] = b"data-behaviour";
    if !html
        .as_bytes()
        .windows(ATTRIBUTE.len())
        .any(|w| w.eq_ignore_ascii_case(ATTRIBUTE))
    {
        return BTreeSet::new();
    }
    let found = Rc::new(RefCell::new(BTreeSet::new()));
    let into = Rc::clone(&found);
    // How many `template` elements the tokenizer is inside: their content is
    // inert, never an element of the page.
    let templates = Rc::new(std::cell::Cell::new(0usize));
    let seen = Rc::clone(&templates);
    let opened = Rc::clone(&templates);
    let mut rewriter = lol_html::HtmlRewriter::new(
        lol_html::Settings {
            element_content_handlers: vec![
                lol_html::element!("[data-behaviour]", move |el| {
                    if seen.get() == 0
                        && let Some(behaviour) = el
                            .get_attribute("data-behaviour")
                            .and_then(|name| Behaviour::named(&name.trim().to_ascii_lowercase()))
                    {
                        into.borrow_mut().insert(behaviour);
                    }
                    Ok(())
                }),
                lol_html::element!("template", move |el| {
                    opened.set(opened.get() + 1);
                    let closed = Rc::clone(&opened);
                    // A template always has an end tag, written or implied.
                    let _ = el.on_end_tag(move |_| {
                        closed.set(closed.get().saturating_sub(1));
                        Ok(())
                    });
                    Ok(())
                }),
            ],
            ..lol_html::Settings::default()
        },
        Discard,
    );
    // A page the tokenizer cannot finish names what it found before.
    let _ = rewriter.write(html.as_bytes());
    let _ = rewriter.end();
    found.take()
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

    /// A map brings the maps menu its popups hold, Leaflet's stylesheet and
    /// its own; the lightbox brings its dialog's; nothing else brings any.
    #[test]
    fn a_map_brings_the_maps_menu_and_its_stylesheet() {
        let map: BTreeSet<_> = [Behaviour::Map].into_iter().collect();
        assert_eq!(
            scripts(&map),
            [
                "/static/js/behaviours/open-in-maps.js",
                "/static/js/behaviours/map.js"
            ]
        );
        assert_eq!(
            stylesheets(&map),
            ["/static/vendor/leaflet/leaflet.css", "/static/css/map.css"]
        );
        let others: BTreeSet<_> = Behaviour::ALL
            .into_iter()
            .filter(|b| *b != Behaviour::Map)
            .collect();
        assert_eq!(stylesheets(&others), ["/static/css/lightbox.css"]);
        assert!(!scripts(&others).contains(&Behaviour::Map.script()));
        assert_eq!(*MAP_SCRIPT, "/static/js/behaviours/map.js");
    }

    /// Every way an element can name a behaviour is read; a name outside the
    /// closed set and text that only mentions one are not.
    #[test]
    fn the_behaviours_markup_names_are_read() {
        let html = r#"<div class="map" data-behaviour="map" role="region"><details
            data-behaviour='open_in_maps'></details><span data-behaviour=tabs>x</span>
            <p data-behaviour="confetti">no</p><p>data-behaviour="lightbox" is text</p></div>"#;
        let found: Vec<_> = named_in(html).into_iter().collect();
        assert_eq!(
            found,
            [Behaviour::Tabs, Behaviour::OpenInMaps, Behaviour::Map]
        );
        assert!(named_in("<p>No behaviour here.</p>").is_empty());
        assert!(named_in("<div data-behaviours=\"map\"></div>").is_empty());
    }

    /// Only an element the browser builds names a behaviour: a comment, a
    /// script's text and another attribute's value hold none, and a `>` in
    /// an earlier quoted attribute does not hide the one that follows.
    #[test]
    fn only_real_elements_name_a_behaviour() {
        for decoy in [
            r#"<!-- <div data-behaviour="map"></div> -->"#,
            r#"<p title='<b data-behaviour="map">'>text</p>"#,
            r#"<p title="x data-behaviour=map y">text</p>"#,
            r#"<script type="text/plain"><div data-behaviour="map"></div></script>"#,
            r#"<textarea><div data-behaviour="map"></div></textarea>"#,
            r#"<template><div data-behaviour="map"></div></template>"#,
        ] {
            assert!(named_in(decoy).is_empty(), "{decoy}");
        }
        let hidden = r#"<div title="a > b" data-behaviour="map"></div>"#;
        assert_eq!(
            named_in(hidden).into_iter().collect::<Vec<_>>(),
            [Behaviour::Map]
        );
        assert_eq!(
            named_in(r#"<DIV DATA-BEHAVIOUR="MAP"></DIV>"#)
                .into_iter()
                .collect::<Vec<_>>(),
            [Behaviour::Map]
        );
    }

    #[test]
    fn scripts_are_listed_once_in_a_fixed_order() {
        let used: BTreeSet<_> = [Behaviour::ShowMore, Behaviour::Lightbox]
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

    /// A page's modules may come from two builds: while servers are upgraded
    /// one at a time an `import` can reach the other build, and a module that
    /// asks for a file or a name the other lacks does not run at all. So what
    /// the modules import from each other is this list, and a change to it has
    /// to work with the release before (`docs/design/themes.md`, "Modules").
    #[test]
    fn the_modules_import_only_what_every_build_serves() {
        let dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../static/js/behaviours");
        // Any quoted path to a script, so every form of `import` is seen.
        let script = regex::Regex::new(r#"["'`]([./][^"'`\s]*\.m?js)[^"'`\s]*["'`]"#).unwrap();
        let mut imports = Vec::new();
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            let source = std::fs::read_to_string(&path).unwrap();
            for found in script.captures_iter(&source) {
                imports.push((name.clone(), found[1].to_string()));
            }
        }
        assert_eq!(
            imports,
            [("tabs.js".to_string(), "./accordion.js".to_string())]
        );
        let accordion = std::fs::read_to_string(dir.join("accordion.js")).unwrap();
        for name in ["disclose", "undisclose"] {
            assert!(
                accordion.contains(&format!("export function {name}(")),
                "{name}"
            );
        }
    }
}
