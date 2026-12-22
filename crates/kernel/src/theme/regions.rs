//! The regions a theme declares: the places a tile can be put on a page.
//!
//! The stock theme declares the standard set ([`STANDARD`]); every theme
//! inherits its base's regions and may add its own with `[[regions]]` in its
//! `theme.toml`. The kernel keeps no other list: the page, the tile form and
//! the tiles listing all ask the active theme.

use serde::{Deserialize, Serialize};

/// The landmark a region's wrapper carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Landmark {
    /// A `region` landmark: a labelled `section` (the region's label).
    Region,
    /// `complementary`: an `aside`, labelled.
    Complementary,
    /// `navigation`: a labelled `nav`.
    Navigation,
    /// `banner`: the page header.
    Banner,
    /// `contentinfo`: the page footer. The footer regions share one.
    Contentinfo,
    /// No landmark: a plain `div`, for a strip with no meaning of its own.
    None,
}

/// One region of a theme.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Region {
    /// The machine name tiles are placed by.
    pub name: String,
    /// The label the tile form shows, in English (translated on display).
    pub label: String,
    /// The landmark its markup carries.
    pub landmark: Landmark,
}

/// A region as `theme.toml` writes it: `[[regions]]` with `name`, `label`
/// and an optional `landmark` (default `region`).
#[derive(Debug, Clone, Deserialize)]
pub struct ManifestRegion {
    /// The machine name.
    pub name: String,
    /// The label; the machine name when blank.
    #[serde(default)]
    pub label: String,
    /// The landmark; `region` when absent.
    #[serde(default = "default_landmark")]
    pub landmark: Landmark,
}

fn default_landmark() -> Landmark {
    Landmark::Region
}

/// The longest region machine name.
const MAX_NAME: usize = 64;

/// Whether `name` may be a region's machine name: lowercase letters, digits
/// and underscores, starting with a letter.
pub fn is_region_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// The standard set: (machine name, label, landmark). Every theme supports
/// all of them. The first four of today's names (`header`, `navigation`,
/// `sidebar`, `footer`) keep their meaning, so no placement moves.
pub const STANDARD: &[(&str, &str, Landmark)] = &[
    ("top_bar", "Top bar", Landmark::None),
    ("header", "Header", Landmark::Banner),
    ("navigation", "Navigation", Landmark::Navigation),
    ("hero", "Hero", Landmark::Region),
    ("breadcrumb", "Breadcrumb", Landmark::Navigation),
    ("content_top", "Content top", Landmark::None),
    ("content_bottom", "Content bottom", Landmark::None),
    ("sidebar", "Sidebar", Landmark::Complementary),
    ("sidebar_second", "Second sidebar", Landmark::Complementary),
    ("footer_top", "Footer top", Landmark::Contentinfo),
    ("footer", "Footer", Landmark::Contentinfo),
    ("footer_bottom", "Footer bottom", Landmark::Contentinfo),
    // Inside the sticky bar the stock page draws when the theme setting
    // `sticky_bar` is on (templates/page.html), between Menu and Back to
    // top: a section menu, a page title.
    ("sticky_bar", "Sticky bar", Landmark::None),
];

/// The standard regions.
pub fn standard() -> Vec<Region> {
    STANDARD
        .iter()
        .map(|(name, label, landmark)| Region {
            name: (*name).to_string(),
            label: (*label).to_string(),
            landmark: *landmark,
        })
        .collect()
}

/// A theme's regions: `base`'s, then each of `own` added, one that names an
/// existing region replacing its label and landmark in place.
///
/// # Errors
///
/// A region whose name is not a region machine name.
pub fn combine(base: &[Region], own: &[ManifestRegion]) -> Result<Vec<Region>, String> {
    let mut regions = base.to_vec();
    for added in own {
        if !is_region_name(&added.name) {
            return Err(format!(
                "region {:?} is not a region machine name (lowercase letters, digits, underscores)",
                added.name
            ));
        }
        let standard_name = STANDARD.iter().any(|(n, _, _)| *n == added.name);
        if !standard_name && matches!(added.landmark, Landmark::Banner | Landmark::Contentinfo) {
            return Err(format!(
                "region {:?} cannot be a banner or contentinfo landmark: the page has one of each, the header and footer regions; use region, complementary, navigation or none",
                added.name
            ));
        }
        let region = Region {
            name: added.name.clone(),
            label: if added.label.trim().is_empty() {
                added.name.clone()
            } else {
                added.label.trim().to_string()
            },
            landmark: added.landmark,
        };
        match regions.iter_mut().find(|r| r.name == region.name) {
            Some(existing) => *existing = region,
            None => regions.push(region),
        }
    }
    Ok(regions)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn repo_root() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .to_path_buf()
    }

    /// Every theme in the repository (the stock theme, and each directory
    /// under `themes/`) supports every standard region.
    #[test]
    fn every_theme_in_the_repository_has_the_standard_regions() {
        let themes = crate::theme::registry::discover(&[repo_root().join("themes")]);
        assert!(!themes.is_empty());
        for theme in themes {
            for (name, _, _) in STANDARD {
                assert!(
                    theme.regions.iter().any(|r| r.name == *name),
                    "theme {} lacks the standard region {name}",
                    theme.machine_name
                );
            }
        }
    }

    /// Every standard region has a rule in the kernel sheet every theme
    /// links (`.region--NAME`, or `.region-band--NAME` for the two full width
    /// bands), so none is left unstyled.
    #[test]
    fn every_standard_region_is_styled() {
        let css = std::fs::read_to_string(repo_root().join("static/css/base.css")).unwrap();
        for (name, _, _) in STANDARD {
            let rest = [
                format!(".region--{name} {{"),
                format!(".region-band--{name} {{"),
            ]
            .iter()
            .find_map(|sel| css.find(sel.as_str()).map(|at| &css[at + sel.len()..]))
            .unwrap_or_else(|| panic!("no style for region {name}"));
            let body = &rest[..rest.find('}').expect("a closed rule")];
            assert!(body.contains(':'), "the rule for region {name} is empty");
        }
    }

    #[test]
    fn standard_has_thirteen_unique_valid_names() {
        let set = standard();
        assert_eq!(set.len(), 13);
        let mut names: Vec<_> = set.iter().map(|r| r.name.as_str()).collect();
        assert!(names.iter().all(|n| is_region_name(n)));
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), 13);
    }

    #[test]
    fn a_custom_region_cannot_be_a_page_landmark() {
        for landmark in [Landmark::Banner, Landmark::Contentinfo] {
            let own = vec![ManifestRegion {
                name: "promo".into(),
                label: "Promo".into(),
                landmark,
            }];
            assert!(combine(&standard(), &own).is_err());
        }
    }

    #[test]
    fn a_child_adds_and_may_relabel() {
        let own = vec![
            ManifestRegion {
                name: "promo".into(),
                label: "Promo".into(),
                landmark: Landmark::Region,
            },
            ManifestRegion {
                name: "hero".into(),
                label: "Banner image".into(),
                landmark: Landmark::Region,
            },
        ];
        let all = combine(&standard(), &own).unwrap();
        assert_eq!(all.len(), 14);
        assert_eq!(all.last().unwrap().name, "promo");
        assert_eq!(
            all.iter().find(|r| r.name == "hero").unwrap().label,
            "Banner image"
        );
    }

    #[test]
    fn a_bad_name_is_refused() {
        let own = vec![ManifestRegion {
            name: "Bad Name".into(),
            label: String::new(),
            landmark: Landmark::None,
        }];
        assert!(combine(&standard(), &own).is_err());
    }
}
