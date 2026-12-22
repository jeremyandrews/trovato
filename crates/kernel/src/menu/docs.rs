//! A docs menu as one page sees it: the tree with the page marked and its
//! ancestors open, and the pages before and after it in reading order.
//!
//! Built from the viewer's menu tree the page context already holds
//! ([`super::SiteMenus::menus_by_name`]), so it costs no query. Hidden links
//! and links the viewer may not follow are gone from that tree already.
//! [`cards`] draws the menu's top level for a project's front page.

use std::collections::HashMap;

use serde::Serialize;
use uuid::Uuid;

use super::MenuTreeLink;
use super::navigation::{ConfigMenus, config_menus};
use crate::content::page_meta::plain_text;
use crate::display::brief;
use crate::state::AppState;
use crate::tap::UserContext;

/// One entry of a docs tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DocsLink {
    /// The link text.
    pub title: String,
    /// Where it goes.
    pub href: String,
    /// Whether this is the page being read.
    pub current: bool,
    /// Whether the page being read is this entry or one under it: its
    /// `<details>` is drawn open.
    pub open: bool,
    /// The entries under this one.
    pub children: Vec<DocsLink>,
}

/// A neighbour in reading order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PagerLink {
    /// The page's title.
    pub title: String,
    /// Where it is.
    pub href: String,
}

/// A page of a docs menu.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DocsPage {
    /// The whole menu, the page marked.
    pub tree: Vec<DocsLink>,
    /// The page before this one, depth first.
    pub prev: Option<PagerLink>,
    /// The page after this one, depth first.
    pub next: Option<PagerLink>,
}

/// A page of the docs menu on a project's front page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DocsCard {
    /// The link text.
    pub title: String,
    /// Where it goes.
    pub href: String,
    /// The first paragraph of the page's summary, else of its body, when the
    /// link leads to a page the viewer may read that has one.
    pub summary: Option<String>,
}

/// The first paragraph of each text field of a translation, as a plain text
/// value under the field's name: all of it a card needs, so the menu cache
/// never holds whole pages.
pub type Openings = serde_json::Map<String, serde_json::Value>;

/// A card for each of `links`, the top level of the `docs` menu as `viewer`
/// sees it in `language`. The pages come from the item cache and their
/// translations from the menu cache, so a warm front page runs no query for
/// them.
pub async fn cards(
    state: &AppState,
    viewer: &UserContext,
    language: &str,
    links: &[MenuTreeLink],
) -> Vec<DocsCard> {
    let menus = config_menus(state, crate::models::stage::LIVE_STAGE_ID, language).await;
    let known = state.known_languages();
    let targets: Vec<Option<Uuid>> = links
        .iter()
        .map(|link| menus.item_at(&link.path, &known))
        .collect();
    let ids: Vec<Uuid> = targets.iter().flatten().copied().collect();
    let mut pages = state.items().load_many(&ids).await.unwrap_or_else(|e| {
        tracing::warn!(error = %e, "failed to load the docs menu's pages");
        Vec::new()
    });
    if let Some(translated) = openings(state, &menus, language).await {
        for page in &mut pages {
            if let (Some(opening), Some(fields)) =
                (translated.get(&page.id), page.fields.as_object_mut())
            {
                fields.extend(opening.clone());
            }
        }
    }
    let summaries: HashMap<Uuid, String> = state
        .items()
        .filter_viewable(pages, viewer, "view")
        .await
        .into_iter()
        .filter_map(|page| {
            let definitions =
                crate::display::listing::definitions_for(state, &page.item_type, &[&page.fields]);
            let summary = brief::summary(&definitions, &page.fields, first_paragraph)?;
            Some((page.id, summary))
        })
        .collect();
    links
        .iter()
        .zip(targets)
        .map(|(link, target)| DocsCard {
            title: link.title.clone(),
            href: link.path.clone(),
            summary: target.and_then(|id| summaries.get(&id).cloned()),
        })
        .collect()
}

/// The openings of the docs menu's pages in `language`, read once per fill of
/// the menu cache; `None` where the site has no translations to read.
async fn openings<'a>(
    state: &AppState,
    menus: &'a ConfigMenus,
    language: &str,
) -> Option<&'a HashMap<Uuid, Openings>> {
    if language == state.default_language()
        || !state.is_plugin_enabled("trovato_content_translation")
    {
        return None;
    }
    menus
        .docs_openings
        .get_or_try_init(|| async {
            let ids = menus.items_of("docs");
            let translated = state.items().translated_fields_for(&ids, language).await?;
            anyhow::Ok(
                translated
                    .into_iter()
                    .filter_map(|(id, fields)| {
                        let openings = fields.as_object()?.iter().filter_map(|(name, value)| {
                            let text = brief::field_text(value, first_paragraph)?;
                            Some((name.clone(), text.into()))
                        });
                        Some((id, openings.collect()))
                    })
                    .collect(),
            )
        })
        .await
        .inspect_err(|e| tracing::warn!(error = %e, "failed to load the docs menu's translations"))
        .ok()
}

/// The first paragraph of `html` with any text, or all its text when it has
/// no paragraph.
fn first_paragraph(html: &str) -> String {
    html.split("</p>")
        .filter_map(|part| Some(&part[part.rfind("<p>").or_else(|| part.rfind("<p "))?..]))
        .map(plain_text)
        .find(|text| !text.is_empty())
        .unwrap_or_else(|| plain_text(html))
}

/// The page `is_page` picks out (by a link's path) in `menu`, or `None` when
/// no link of the menu is that page.
///
/// One walk gives the tree and the reading order. The order is the links'
/// depth first order, leaving out links to other hosts: the pager reads a
/// site's own pages in turn. When several links lead to the page (its alias
/// and its `/item/` path, say), the first is the page and the others are left
/// out of the order, so a neighbour is never the page itself.
pub fn docs_page(menu: &[MenuTreeLink], is_page: impl Fn(&str) -> bool) -> Option<DocsPage> {
    let mut order: Vec<(PagerLink, bool)> = Vec::new();
    let tree = walk(menu, &is_page, &mut order, &mut false);
    let at = order.iter().position(|(_, current)| *current)?;
    Some(DocsPage {
        tree,
        prev: at.checked_sub(1).map(|i| order[i].0.clone()),
        next: order.get(at + 1).map(|(link, _)| link.clone()),
    })
}

/// `found` is whether a link before this one was the page.
fn walk(
    links: &[MenuTreeLink],
    is_page: &impl Fn(&str) -> bool,
    order: &mut Vec<(PagerLink, bool)>,
    found: &mut bool,
) -> Vec<DocsLink> {
    links
        .iter()
        .map(|link| {
            let is_this = is_page(&link.path);
            let current = is_this && !*found;
            *found |= current;
            if is_local(&link.path) && (current || !is_this) {
                order.push((
                    PagerLink {
                        title: link.title.clone(),
                        href: link.path.clone(),
                    },
                    current,
                ));
            }
            let children = walk(&link.children, is_page, order, found);
            let open = current || children.iter().any(|child| child.open);
            DocsLink {
                title: link.title.clone(),
                href: link.path.clone(),
                current,
                open,
                children,
            }
        })
        .collect()
}

/// A path on this site: rooted, and not `//host/...` (nor `/\host`, which
/// a browser reads the same way).
fn is_local(path: &str) -> bool {
    path.starts_with('/') && !path.starts_with("//") && !path.starts_with("/\\")
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn link(path: &str, children: Vec<MenuTreeLink>) -> MenuTreeLink {
        MenuTreeLink {
            title: path.trim_start_matches('/').to_uppercase(),
            path: path.to_string(),
            active: false,
            children,
        }
    }

    /// start, install (setup, upgrade), https://example.com, tutorial (one).
    fn menu() -> Vec<MenuTreeLink> {
        vec![
            link("/start", vec![]),
            link(
                "/install",
                vec![link("/setup", vec![]), link("/upgrade", vec![])],
            ),
            link("https://example.com/elsewhere", vec![]),
            link("//example.com/also", vec![]),
            link("/\\example.com/too", vec![]),
            link("/tutorial", vec![link("/one", vec![])]),
        ]
    }

    #[test]
    fn neighbours_are_in_depth_first_order_skipping_other_hosts() {
        let href = |l: Option<PagerLink>| l.map(|l| l.href);
        for (page, prev, next) in [
            ("/start", None, Some("/install")),
            ("/install", Some("/start"), Some("/setup")),
            ("/upgrade", Some("/setup"), Some("/tutorial")),
            ("/tutorial", Some("/upgrade"), Some("/one")),
            ("/one", Some("/tutorial"), None),
        ] {
            let found = docs_page(&menu(), |p| p == page).unwrap();
            assert_eq!(href(found.prev).as_deref(), prev, "before {page}");
            assert_eq!(href(found.next).as_deref(), next, "after {page}");
        }
    }

    #[test]
    fn the_page_is_current_and_its_ancestors_open() {
        let found = docs_page(&menu(), |p| p == "/upgrade").unwrap();
        let install = &found.tree[1];
        assert!(install.open && !install.current);
        assert!(install.children[1].current && install.children[1].open);
        assert!(!install.children[0].open && !install.children[0].current);
        assert!(!found.tree[0].open && !found.tree[4].open);
    }

    #[test]
    fn a_page_not_in_the_menu_has_no_docs_page() {
        assert!(docs_page(&menu(), |p| p == "/elsewhere").is_none());
        assert!(docs_page(&[], |_| true).is_none());
    }

    /// The page's alias and its `/item/` path both in the menu, side by
    /// side: one link is current and the pager steps over the other.
    #[test]
    fn a_page_linked_twice_is_current_once_and_never_its_own_neighbour() {
        let menu = vec![
            link("/start", vec![]),
            link("/guide", vec![]),
            link("/item/1", vec![]),
            link("/end", vec![]),
        ];
        let found = docs_page(&menu, |p| p == "/guide" || p == "/item/1").unwrap();
        let current: Vec<bool> = found.tree.iter().map(|l| l.current).collect();
        assert_eq!(current, [false, true, false, false]);
        assert_eq!(found.prev.unwrap().href, "/start");
        assert_eq!(found.next.unwrap().href, "/end");
    }
}
