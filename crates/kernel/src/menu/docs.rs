//! A docs menu as one page sees it: the tree with the page marked and its
//! ancestors open, and the pages before and after it in reading order.
//!
//! Built from the viewer's menu tree the page context already holds
//! ([`super::SiteMenus::menus_by_name`]), so it costs no query. Hidden links
//! and links the viewer may not follow are gone from that tree already.
//! [`cards`] draws the menu's top level for a project's front page.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use super::MenuTreeLink;
use super::navigation::{ConfigMenus, config_menus};
use crate::content::page_meta::plain_text;
use crate::content::translation::Part;
use crate::display::{brief, lens, listing};
use crate::models::stage::LIVE_STAGE_ID;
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

/// What a card reads of a [`MenuTreeLink`].
#[derive(Debug, Deserialize)]
pub struct CardLink<'a> {
    /// The link text.
    pub title: &'a str,
    /// Where it goes.
    pub path: &'a str,
}

/// An item a link leads to, as the menu cache holds it.
#[derive(Debug)]
pub struct LinkedPage {
    item: Uuid,
    /// The opening of its summary and of its body where a translation gives
    /// the field, by the field's name; empty where the translation empties it.
    translated: HashMap<String, String>,
}

/// How much of a stored text an opening is read from, so that a card costs
/// the same however long its page is.
const OPENING_SOURCE: usize = 8 * 1024;

/// A card for each of `links`, the top level of the `docs` menu as `viewer`
/// sees it in `language`. The pages come from the item cache and what the
/// links lead to from the menu cache, so a warm front page runs no statement
/// for them: a page whose access takes one (it may be in a group, or is off
/// Live) has its title alone.
pub async fn cards(
    state: &AppState,
    viewer: &UserContext,
    language: &str,
    links: &[CardLink<'_>],
) -> Vec<DocsCard> {
    let menus = config_menus(state, LIVE_STAGE_ID, language).await;
    let linked = linked_pages(state, &menus, language).await;
    let page_of = |link: &CardLink<'_>| linked.and_then(|pages| pages.get(link.path));
    let summaries = summaries(state, viewer, links.iter().filter_map(page_of)).await;
    links
        .iter()
        .map(|link| DocsCard {
            title: link.title.to_string(),
            href: link.path.to_string(),
            summary: page_of(link).and_then(|page| summaries.get(&page.item).cloned()),
        })
        .collect()
}

/// The opening of each of `linked` that `viewer` may read, by its item.
async fn summaries<'a>(
    state: &AppState,
    viewer: &UserContext,
    linked: impl Iterator<Item = &'a LinkedPage>,
) -> HashMap<Uuid, String> {
    let translated: HashMap<Uuid, &HashMap<String, String>> =
        linked.map(|page| (page.item, &page.translated)).collect();
    let ids: Vec<Uuid> = translated.keys().copied().collect();
    let items = state.items();
    let loaded = items.load_many(&ids).await.unwrap_or_else(|e| {
        tracing::warn!(error = %e, "failed to load the docs menu's pages");
        Vec::new()
    });
    let mut pages = Vec::new();
    for page in loaded {
        if page.stage_id == LIVE_STAGE_ID && !items.may_be_in_a_group(viewer, &page.item_type).await
        {
            pages.push(page);
        }
    }
    // Item access is decided on the item as stored, as its own page decides
    // it; the fields it then shows are the translation's.
    let mut allowed = items.access_batch(&pages, "view", viewer).await.into_iter();
    pages.retain(|_| allowed.next().unwrap_or(false));
    for page in &mut pages {
        let texts = translated[&page.id].iter();
        crate::content::translation::overlay_fields(
            &mut page.fields,
            texts.map(|(name, text)| (name.clone(), text.as_str().into())),
        );
        items.filter_fields_outside_groups(page, viewer).await;
    }
    pages
        .into_iter()
        .filter_map(|page| {
            let definitions = listing::definitions_for(state, &page.item_type, &[&page.fields]);
            let summary = brief::summary(&definitions, |name| {
                let value = page.fields.get(name)?;
                match translated[&page.id].get(name) {
                    Some(text) => Some(text.clone()).filter(|text| !text.is_empty()),
                    None => opening(value),
                }
            })?;
            Some((page.id, summary))
        })
        .collect()
}

/// The pages the docs menu's links lead to in `language`, read once per fill
/// of the menu cache; `None` when they cannot be read.
async fn linked_pages<'a>(
    state: &AppState,
    menus: &'a ConfigMenus,
    language: &str,
) -> Option<&'a HashMap<String, LinkedPage>> {
    let translates = language != state.default_language()
        && state.is_plugin_enabled(crate::plugin::names::CONTENT_TRANSLATION);
    menus
        .docs_pages
        .get_or_try_init(|| async {
            let links = menus.items_of("docs", &state.known_languages());
            let ids: Vec<Uuid> = links.iter().map(|(_, item)| *item).collect();
            let pages: HashMap<Uuid, HashMap<String, String>> = state
                .items()
                .types_and_translated_fields(&ids, translates.then_some(language))
                .await?
                .into_iter()
                .map(|(id, item_type, fields)| {
                    let texts = fields.map(|fields| translated_texts(state, &item_type, &fields));
                    (id, texts.unwrap_or_default())
                })
                .collect();
            anyhow::Ok(
                links
                    .into_iter()
                    .filter_map(|(path, item)| {
                        let translated = pages.get(&item)?.clone();
                        Some((path, LinkedPage { item, translated }))
                    })
                    .collect(),
            )
        })
        .await
        .inspect_err(|e| tracing::warn!(error = %e, "failed to read the docs menu's pages"))
        .ok()
}

/// The openings of the summary and the body `fields` gives an item of
/// `item_type`.
fn translated_texts(state: &AppState, item_type: &str, fields: &Value) -> HashMap<String, String> {
    let definitions = listing::definitions_for(state, item_type, &[fields]);
    [
        lens::summary_field(&definitions),
        lens::body_field(&definitions),
    ]
    .into_iter()
    .flatten()
    .filter(|field| Part::of(field) == Part::Whole)
    .filter_map(|field| {
        let text = opening(fields.get(&field.field_name)?).unwrap_or_default();
        Some((field.field_name.clone(), text))
    })
    .collect()
}

/// The first paragraph of a stored text, cut to a summary's length.
fn opening(value: &Value) -> Option<String> {
    brief::field_text(value, OPENING_SOURCE, first_paragraph)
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
