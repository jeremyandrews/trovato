//! A docs menu as one page sees it: the tree with the page marked and its
//! ancestors open, and the pages before and after it in reading order.
//!
//! Built from the viewer's menu tree the page context already holds
//! ([`super::SiteMenus::menus_by_name`]), so it costs no query. Hidden links
//! and links the viewer may not follow are gone from that tree already.

use serde::Serialize;

use super::MenuTreeLink;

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
