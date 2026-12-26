//! The six menus every theme draws, and the tiles that draw them (BG100).
//!
//! Each of [`ALL`] is a menu, the tile that places it out of the box and the
//! way that tile shows it (`display` in the tile's config, drawn through
//! `elements/tile--<display>.html`). A theme places them on a site as it
//! places its own `[[tiles]]` ([`crate::theme::default_tiles`]), and a new
//! hosted site is made with them.
//!
//! Three of them, `main`, `footer` and `account`, the page template drew itself
//! before there were tiles for them, and still does for a site that was given
//! no tile, so its pages look as they did. [`Drawn`] says, for one page, which
//! of the three a tile draws; the template draws the others. A theme whose page
//! template does not ask ([`crate::theme::ThemeEngine::draws_its_own_menus`])
//! keeps drawing all three, and the tiles for them stand aside.

use std::collections::HashMap;

use serde_json::{Value, json};
use uuid::Uuid;

use crate::menu::navigation::{MenuTreeLink, SiteMenus};
use crate::middleware::TenantResolution;
use crate::models::tile::Tile;
use crate::state::AppState;
use crate::theme::default_tiles::{DefaultTile, PLACED_KEY};

/// The stylesheet of the standard menus, linked only on a page a tile draws
/// one on.
pub const STYLESHEET: &str = "/static/css/menus.css";

/// What the account menu was called before it was a standard one. The upgrade
/// renames it and an import maps it.
pub const OLD_ACCOUNT: &str = "user";

/// Set by the upgrade on a site that already had a menu of its own named
/// `account`. No page put that one with the account links, so no page template
/// does now; a tile that names it shows it.
pub const APART_KEY: &str = "account_menu_apart";

/// One standard menu and its placement out of the box.
#[derive(Debug)]
pub struct StandardMenu {
    /// The menu.
    pub menu: &'static str,
    /// The machine name of its tile.
    pub tile: &'static str,
    /// The tile's label: what the menu is called to a screen reader.
    pub label: &'static str,
    /// Where the tile goes.
    pub region: &'static str,
    /// Its weight there.
    pub weight: i32,
    /// How the tile shows the menu.
    pub display: &'static str,
    /// Whether the page template draws it on a site with no tile for it.
    pub in_template: bool,
}

/// The standard menus.
pub const ALL: [StandardMenu; 6] = [
    StandardMenu {
        menu: "main",
        tile: "main_menu",
        label: "Main menu",
        region: "navigation",
        weight: 0,
        display: "main_nav",
        in_template: true,
    },
    StandardMenu {
        menu: "footer",
        tile: "footer_menu",
        label: "Footer",
        region: "footer",
        weight: 0,
        display: "footer_nav",
        in_template: true,
    },
    StandardMenu {
        menu: "social",
        tile: "social_menu",
        label: "Social links",
        region: "footer",
        weight: 10,
        display: "social_nav",
        in_template: false,
    },
    StandardMenu {
        menu: "legal",
        tile: "legal_menu",
        label: "Legal",
        region: "footer_bottom",
        weight: 0,
        display: "legal_nav",
        in_template: false,
    },
    StandardMenu {
        menu: "utility",
        tile: "utility_menu",
        label: "Utility",
        region: "top_bar",
        weight: 0,
        display: "utility_nav",
        in_template: false,
    },
    StandardMenu {
        menu: "account",
        tile: "account_menu",
        label: "Account",
        region: "top_bar",
        weight: 10,
        display: "account_nav",
        in_template: true,
    },
];

impl StandardMenu {
    /// Its tile, as a theme places it.
    pub fn placement(&self) -> DefaultTile {
        DefaultTile {
            machine_name: self.tile.to_string(),
            label: self.label.to_string(),
            region: self.region.to_string(),
            tile_type: "menu".to_string(),
            config: json!({ "menu_name": self.menu, "display": self.display }),
            weight: self.weight,
        }
    }

    /// Whether a tile of this type and config shows this menu as this menu is
    /// shown.
    pub fn shown_by(&self, tile_type: &str, config: &Value) -> bool {
        tile_type == "menu" && menu_of(config) == self.menu && display_of(config) == self.display
    }
}

/// The menu a `menu` tile's config names.
pub fn menu_of(config: &Value) -> &str {
    match config.get("menu_name").and_then(Value::as_str) {
        None | Some("") => "main",
        Some(name) => name,
    }
}

/// How a `menu` tile's config shows its menu; empty for the plain list.
pub fn display_of(config: &Value) -> &str {
    config
        .get("display")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

/// The standard menu whose tile is named `machine_name`.
pub fn of_tile(machine_name: &str) -> Option<&'static StandardMenu> {
    ALL.iter().find(|menu| menu.tile == machine_name)
}

/// Whether `display` is one of the standard menus'.
pub fn is_display(display: &str) -> bool {
    ALL.iter().any(|menu| menu.display == display)
}

/// The tile of each standard menu, as the stock theme places it.
pub fn placements() -> Vec<DefaultTile> {
    ALL.iter().map(StandardMenu::placement).collect()
}

/// Which of the menus a page template can draw itself a tile draws on this
/// page, and what the account menu's tile adds to the kernel's own links.
#[derive(Debug, Default, Clone)]
pub struct Drawn {
    /// The main menu.
    pub main: bool,
    /// The footer menu.
    pub footer: bool,
    /// The account links.
    pub account: bool,
    /// The plugins' entries under `/user`.
    pub account_entries: Vec<MenuTreeLink>,
    /// The links of the `user` menu a site kept beside its `account` menu.
    pub old_account: Vec<MenuTreeLink>,
}

impl Drawn {
    /// Whether a tile showing `menu` as `display` is drawn: not when the page
    /// template draws that menu.
    pub fn allows(&self, menu: &str, display: &str) -> bool {
        match (menu, display) {
            ("main", "main_nav") => self.main,
            ("footer", "footer_nav") => self.footer,
            ("account", "account_nav") => self.account,
            _ => true,
        }
    }
}

/// Decide, for a page of the site this request is on, whether the template or
/// a tile draws each menu both can, and leave out of `menus` what the template
/// then must not draw. `config` is what the site is configured with
/// ([`crate::models::SiteConfig::all_shown_here`]), `tiles` its active ones.
///
/// A tile draws a menu once the site was given the tile, wherever its owner
/// has since put it, and also on a page that shows (`on_page`) a tile of theirs
/// drawing the menu as its standard kind. Where such a tile is hidden, by its
/// rules or by its region, the template draws the menu.
pub fn settle(
    state: &AppState,
    config: &HashMap<String, Value>,
    tiles: &[Tile],
    menus: &mut SiteMenus,
    on_page: impl Fn(&Tile) -> bool,
) -> Drawn {
    let hosted = state.runtime().tenant_resolution == TenantResolution::Host;
    let placed = |name: &str| {
        config
            .get(PLACED_KEY)
            .and_then(Value::as_array)
            .is_some_and(|names| names.iter().any(|placed| placed == name))
    };
    let own = state.theme().draws_its_own_menus();
    let by_tile = |menu: &StandardMenu| {
        placed(menu.tile)
            || tiles
                .iter()
                .any(|tile| menu.shown_by(&tile.tile_type, &tile.config) && on_page(tile))
    };
    let mut drawn = Drawn::default();
    for menu in ALL.iter().filter(|menu| menu.in_template) {
        match menu.menu {
            // A hosted site's main menu is its tile's under any theme (BG79).
            "main" => {
                drawn.main = if own {
                    hosted && placed(menu.tile)
                } else {
                    by_tile(menu)
                }
            }
            "footer" => drawn.footer = !own && by_tile(menu),
            _ => drawn.account = !own && by_tile(menu),
        }
    }
    if drawn.main {
        // On a single site with no main menu the plugins' entries are it.
        if !menus.main_menu_owned {
            menus
                .menus_by_name
                .insert("main".to_string(), menus.menus_tree.clone());
        }
        menus.main_menu_owned = false;
        menus.main_menu.clear();
        menus.menus.clear();
        menus.menus_tree.clear();
    }
    if drawn.footer {
        menus.footer_menu.clear();
    }
    if menus.old_account_owned {
        drawn.old_account = menus
            .menus_by_name
            .get(OLD_ACCOUNT)
            .cloned()
            .unwrap_or_default();
    }
    let apart = config.get(APART_KEY).and_then(Value::as_bool) == Some(true);
    if !apart && let Some(account) = menus.menus_by_name.get("account").cloned() {
        // The name templates have always read it by.
        menus
            .menus_by_name
            .entry(OLD_ACCOUNT.to_string())
            .or_default()
            .extend(account);
    }
    drawn.account_entries = menus
        .menus_by_parent
        .get("/user")
        .cloned()
        .unwrap_or_default();
    drawn
}

/// Give `site` the tile of each standard menu but `main`, whose tile comes
/// with its links ([`super::site_menu`]), inside the caller's transaction.
pub(crate) async fn place_on_new_site(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    site: Uuid,
) -> anyhow::Result<()> {
    let tiles: Vec<DefaultTile> = ALL
        .iter()
        .filter(|menu| menu.menu != "main")
        .map(StandardMenu::placement)
        .collect();
    crate::theme::default_tiles::place_in(tx, site, &tiles).await?;
    Ok(())
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// Every standard menu has a record's name, a tile and a display of its
    /// own, a region every theme has, and a template that draws it.
    #[test]
    fn each_standard_menu_is_complete() {
        let templates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../templates");
        let regions = crate::theme::regions::standard();
        crate::theme::default_tiles::check(&placements(), &regions).unwrap();
        for (at, menu) in ALL.iter().enumerate() {
            assert!(crate::models::menu::is_standard(menu.menu), "{}", menu.menu);
            assert!(menu.shown_by("menu", &menu.placement().config));
            assert!(
                templates
                    .join(format!("elements/tile--{}.html", menu.display))
                    .exists(),
                "{}",
                menu.display
            );
            for other in &ALL[at + 1..] {
                assert!(menu.menu != other.menu && menu.tile != other.tile);
                assert!(menu.display != other.display);
            }
        }
        assert_eq!(ALL.len(), crate::models::menu::STANDARD_MENUS.len());
    }

    /// A tile the template stands in for is left out, and no other is.
    #[test]
    fn a_tile_stands_aside_only_for_the_menu_the_template_draws() {
        let none = Drawn::default();
        for (menu, display, allowed) in [
            ("main", "main_nav", false),
            ("footer", "footer_nav", false),
            ("account", "account_nav", false),
            ("main", "", true),
            ("hours", "main_nav", true),
            ("social", "social_nav", true),
        ] {
            assert_eq!(none.allows(menu, display), allowed, "{menu} {display}");
        }
    }
}
