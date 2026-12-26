//! How wide a theme's page is, and where its sidebars stand beside the
//! content: what the width of a spread's cells, and so the `sizes` of the
//! images in them, is worked out from (`docs/design/display.md`, section 4).
//!
//! ```toml
//! [page_layout]
//! content_max = 1152       # the widest the page's container grows, in CSS pixels
//!
//! [[page_layout.sidebars]]
//! region = "sidebar"       # one of the theme's regions
//! width = 256              # what it takes from the content, its gap included
//! from = 768               # the viewport width it stands beside from
//! from_alone = 768         # that width when no other sidebar holds a tile
//! column = "end"           # sidebars that name one column share it
//! when = ["right"]         # the `sidebar` settings it stands beside under
//! ```
//!
//! Only the numbers a stylesheet already holds; the theme's stylesheet still
//! lays the page out. A theme that declares no `[page_layout]` has none, not
//! its base's or the stock theme's: its images are then sized by the
//! viewport, which can only make a browser fetch a larger one.

use serde::{Deserialize, Serialize};

use super::regions::Region;
use super::settings::Sidebar;
use crate::display::cell_width::ContentRegion;

/// The widest page or sidebar a theme may declare, in CSS pixels.
const MAX_PX: u32 = 8192;

/// The regions drawn in the page's main column.
const MAIN_COLUMN: [&str; 2] = ["content_top", "content_bottom"];

/// One sidebar as the theme lays it out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SidebarColumn {
    /// The region.
    pub region: String,
    /// What it takes from the content beside it, its gap included. A gap
    /// that shrinks with the density setting is left out.
    pub width: u32,
    /// The viewport width from which it stands beside the content, whatever
    /// other sidebars there are.
    pub from: u32,
    /// The viewport width from which it stands beside the content when no
    /// other sidebar holds a tile; absent is `from`. For a page that wraps a
    /// second sidebar under the content until both fit.
    #[serde(default)]
    pub from_alone: Option<u32>,
    /// The column it stands in, when it shares one with another sidebar.
    #[serde(default)]
    pub column: Option<String>,
    /// The values of the theme's `sidebar` setting under which it stands
    /// beside the content; absent is any.
    #[serde(default)]
    pub when: Option<Vec<Sidebar>>,
}

/// `[page_layout]` in `theme.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PageLayout {
    /// The widest the page's container grows; none is as wide as the
    /// viewport.
    #[serde(default)]
    pub content_max: Option<u32>,
    /// The sidebars that stand beside the content.
    #[serde(default)]
    pub sidebars: Vec<SidebarColumn>,
}

impl PageLayout {
    /// The stock theme's (`static/css/base.css`, `.page-layout`): a
    /// container of 1200 pixels, each sidebar 300 beside a gap of 40 from the
    /// width where the page stops stacking. Beside the first, the second
    /// wraps under the content until all three fit.
    pub fn stock() -> Self {
        let sidebar = |region: &str, from, from_alone| SidebarColumn {
            region: region.to_string(),
            width: 340,
            from,
            from_alone,
            column: None,
            when: None,
        };
        Self {
            content_max: Some(1200),
            sidebars: vec![
                sidebar("sidebar", 769, None),
                sidebar("sidebar_second", 1048, Some(769)),
            ],
        }
    }

    /// Check a declaration against the theme's `regions`.
    ///
    /// # Errors
    ///
    /// What is wrong with it.
    pub fn check(&self, regions: &[Region]) -> Result<(), String> {
        let in_range = |px: u32| (1..=MAX_PX).contains(&px);
        if self.content_max.is_some_and(|px| !in_range(px)) {
            return Err(format!("[page_layout] content_max must be 1 to {MAX_PX}"));
        }
        for sidebar in &self.sidebars {
            let name = &sidebar.region;
            if !regions.iter().any(|r| r.name == *name) {
                return Err(format!(
                    "[page_layout] sidebar {name:?} is not a region of this theme"
                ));
            }
            if !in_range(sidebar.width)
                || !in_range(sidebar.from)
                || sidebar.from_alone.is_some_and(|px| !in_range(px))
            {
                return Err(format!(
                    "[page_layout] sidebar {name:?}: width, from and from_alone must be 1 to {MAX_PX}"
                ));
            }
        }
        Ok(())
    }

    /// The sidebars standing beside the content under the `sidebar` setting
    /// `setting`.
    fn beside(&self, setting: Option<Sidebar>) -> impl Iterator<Item = &SidebarColumn> {
        self.sidebars.iter().filter(move |s| {
            s.when
                .as_ref()
                .is_none_or(|when| setting.is_some_and(|v| when.contains(&v)))
        })
    }

    /// The regions whose sidebars can narrow the content.
    pub fn sidebar_regions(&self, setting: Option<Sidebar>) -> Vec<&str> {
        self.beside(setting).map(|s| s.region.as_str()).collect()
    }

    /// The page's main column, `filled` naming the regions that hold a tile
    /// on this page: an empty sidebar takes nothing.
    pub fn main_column(
        &self,
        setting: Option<Sidebar>,
        filled: &dyn Fn(&str) -> bool,
    ) -> ContentRegion {
        let mut columns: Vec<(Option<&str>, u32, u32)> = Vec::new();
        let beside: Vec<&SidebarColumn> =
            self.beside(setting).filter(|s| filled(&s.region)).collect();
        for sidebar in &beside {
            let shared = sidebar.column.as_deref();
            if shared.is_some() && columns.iter().any(|(column, _, _)| *column == shared) {
                continue;
            }
            let from = match sidebar.from_alone {
                Some(alone) if beside.len() == 1 => alone,
                _ => sidebar.from,
            };
            columns.push((shared, from, sidebar.width));
        }
        let columns: Vec<(u32, u32)> = columns.into_iter().map(|(_, f, w)| (f, w)).collect();
        ContentRegion::page(self.content_max, &columns)
    }

    /// The place a tile in `region` is drawn: its sidebar, the main column
    /// (its own sidebars not known while the tiles are drawn, so not taken
    /// off), or the viewport for any other region.
    pub fn tile_region(&self, setting: Option<Sidebar>, region: &str) -> ContentRegion {
        if let Some(sidebar) = self.beside(setting).find(|s| s.region == region) {
            return ContentRegion::sidebar(self.content_max, sidebar.from, sidebar.width);
        }
        let stacked = self.sidebars.iter().any(|s| s.region == region);
        if stacked || MAIN_COLUMN.contains(&region) {
            return ContentRegion::page(self.content_max, &[]);
        }
        ContentRegion::viewport()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::theme::regions::standard;

    /// The example in this module's documentation parses as written.
    #[test]
    fn the_documented_page_layout_parses() {
        #[derive(Deserialize)]
        struct File {
            page_layout: PageLayout,
        }
        let example: String = include_str!("page_layout.rs")
            .lines()
            .skip_while(|l| *l != "//! ```toml")
            .skip(1)
            .take_while(|l| *l != "//! ```")
            .map(|l| format!("{}\n", l.trim_start_matches("//!")))
            .collect();
        let layout = toml::from_str::<File>(&example).unwrap().page_layout;
        layout.check(&standard()).unwrap();
        assert_eq!(layout.content_max, Some(1152));
        assert_eq!(layout.sidebars[0].when, Some(vec![Sidebar::Right]));
    }

    #[test]
    fn only_a_sidebar_that_holds_a_tile_narrows_the_content() {
        let stock = PageLayout::stock();
        stock.check(&standard()).unwrap();
        let with = |names: &[&str]| stock.main_column(None, &|r| names.contains(&r));
        assert_eq!(with(&[]), ContentRegion::page(Some(1200), &[]));
        assert_eq!(
            with(&["sidebar", "footer"]),
            ContentRegion::page(Some(1200), &[(769, 340)])
        );
        assert_eq!(
            with(&["sidebar_second"]),
            ContentRegion::page(Some(1200), &[(769, 340)]),
            "alone it stands beside the content as soon as the first does"
        );
        assert_eq!(
            with(&["sidebar", "sidebar_second"]),
            ContentRegion::page(Some(1200), &[(769, 340), (1048, 340)])
        );
    }

    #[test]
    fn a_shared_column_counts_once_and_a_setting_can_stack_it() {
        let sidebar = |region: &str| SidebarColumn {
            region: region.into(),
            width: 256,
            from: 768,
            from_alone: None,
            column: Some("end".into()),
            when: Some(vec![Sidebar::Right]),
        };
        let layout = PageLayout {
            content_max: Some(1152),
            sidebars: vec![sidebar("sidebar"), sidebar("sidebar_second")],
        };
        assert_eq!(
            layout.main_column(Some(Sidebar::Right), &|_| true),
            ContentRegion::page(Some(1152), &[(768, 256)])
        );
        assert_eq!(
            layout.main_column(Some(Sidebar::None), &|_| true),
            ContentRegion::page(Some(1152), &[])
        );
        assert_eq!(
            layout.tile_region(Some(Sidebar::Right), "sidebar"),
            ContentRegion::sidebar(Some(1152), 768, 256)
        );
        assert_eq!(
            layout.tile_region(Some(Sidebar::None), "sidebar"),
            ContentRegion::page(Some(1152), &[])
        );
        assert_eq!(layout.tile_region(None, "hero"), ContentRegion::viewport());
    }

    #[test]
    fn a_bad_declaration_is_refused() {
        let layout = |region: &str, width| PageLayout {
            content_max: Some(1200),
            sidebars: vec![SidebarColumn {
                region: region.into(),
                width,
                from: 768,
                from_alone: None,
                column: None,
                when: None,
            }],
        };
        assert!(layout("sidebar", 300).check(&standard()).is_ok());
        assert!(layout("nowhere", 300).check(&standard()).is_err());
        assert!(layout("sidebar", 0).check(&standard()).is_err());
    }

    /// Every bundled theme declares its page, so its images are sized for
    /// it and not for the viewport.
    #[test]
    fn every_bundled_theme_declares_its_page_layout() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../themes");
        let themes = crate::theme::registry::discover(&[root]);
        assert!(!themes.is_empty());
        for theme in themes {
            assert!(
                theme.page_layout.content_max.is_some(),
                "theme {} declares no [page_layout]",
                theme.machine_name
            );
        }
    }
}
