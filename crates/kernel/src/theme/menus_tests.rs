//! Every theme in the repository supports the six standard menus
//! ([`crate::services::standard_menus`]): it places a tile for each, in a
//! region its page template draws once, and leaves the menus to the tiles.
//! A theme added under `themes/` is held to it from its first commit. The
//! Theme accessibility job checks the same on a page
//! (`tests/theme-a11y/specs/menus.spec.mjs`).

use serde_json::{Map, json};

use super::ThemeEngine;
use super::bolina_tests::{draw_with, root};
use super::registry::{STOCK, discover};
use crate::services::standard_menus::{ALL, display_of, menu_of};

#[test]
fn every_theme_supports_the_standard_menus() {
    let stock = root().join("templates");
    let engine = ThemeEngine::new(std::slice::from_ref(&stock), None, Default::default())
        .unwrap()
        .with_themes(
            discover(&[root().join("themes")]),
            std::slice::from_ref(&stock),
            None,
        );
    assert!(engine.refused_themes().is_empty());
    let themes = engine.themes();
    let named = |name: &str| themes.iter().any(|theme| theme.machine_name == name);
    for entry in std::fs::read_dir(root().join("themes")).unwrap() {
        let name = entry.unwrap().file_name().into_string().unwrap();
        assert!(named(&name), "theme {name} is not loaded");
    }
    assert!(named(STOCK));
    for theme in &themes {
        let name = theme.machine_name.as_str();
        let mut regions = Map::new();
        for menu in &ALL {
            let shown: Vec<_> = theme
                .tiles
                .iter()
                .filter(|tile| tile.tile_type == "menu" && menu_of(&tile.config) == menu.menu)
                .collect();
            let [tile] = shown.as_slice() else {
                panic!(
                    "theme {name} places {} tiles for {}",
                    shown.len(),
                    menu.menu
                );
            };
            assert_eq!(display_of(&tile.config), menu.display, "theme {name}");
            assert!(
                theme
                    .regions
                    .iter()
                    .any(|region| region.name == tile.region),
                "theme {name} has no region {} for {}",
                tile.region,
                menu.menu
            );
            let marks = regions.entry(tile.region.clone()).or_insert(json!(""));
            *marks = json!(format!("{}[{}]", marks.as_str().unwrap(), menu.menu));

            let drawn = draw_with(
                &engine,
                name,
                json!({}),
                &format!("elements/tile--{}.html", menu.display),
                json!({
                    "tile": { "machine_name": menu.tile, "label": menu.label },
                    "title_level": 2,
                    "menu_name": menu.menu,
                    "links": [
                        { "title": "Here", "path": "/here", "active": true, "children": [] },
                        { "title": "There", "path": "/there", "active": false, "children": [] },
                    ],
                    "account_entries": [],
                    "user_authenticated": true,
                    "user_can_access_admin": true,
                    "language_prefix": "",
                }),
            );
            assert_eq!(drawn.matches("<nav").count(), 1, "{name}: {drawn}");
            assert!(
                drawn.contains(&format!("aria-label=\"{}\"", menu.label)),
                "{name}: {drawn}"
            );
            assert_eq!(drawn.matches("aria-current=\"page\"").count(), 1, "{drawn}");
            assert!(drawn.contains("href=\"/there\""), "{name}: {drawn}");
            assert_eq!(
                drawn.contains("<button type=\"submit\" form=\"site_logout_form\">"),
                menu.menu == "account",
                "{name}: {drawn}"
            );
        }

        assert!(
            !engine.theme_draws_its_own_menus(name),
            "a page template of theme {name} does not read `account_in_tiles`, so the \
             kernel takes it to draw the menus itself"
        );
        let page = draw_with(
            &engine,
            name,
            json!({}),
            "page.html",
            json!({
                "site_name": "Prova",
                "content": "<p>The page</p>",
                "regions": regions,
                "region_list": theme.regions,
                "account_in_tiles": true,
                "logout_form": "<form id=\"site_logout_form\"></form>",
            }),
        );
        for menu in &ALL {
            assert_eq!(
                page.matches(&format!("[{}]", menu.menu)).count(),
                1,
                "theme {name} draws {}: {page}",
                menu.menu
            );
        }
        // Nothing of its own beside them, and the form Logout posts.
        assert!(!page.contains("site-nav__account"), "{name}: {page}");
        assert!(!page.contains("class=\"footer-nav\""), "{name}: {page}");
        assert_eq!(page.matches("id=\"site_logout_form\"").count(), 1, "{name}");
    }
}
