//! Navigation as templates get it: config menus loaded once per stage and
//! language and cached, then filtered per viewer and built into trees, beside
//! the plugin entries the menu registry holds.
//!
//! # The cache
//!
//! Every menu link of a stage is read in one query, which also reads what the site says of
//! the entries of plugins ([`super::entries`]), every path's alias
//! source in one more, and, for a language other than the site default, every
//! translated target title in a third. The result is held in one `moka` cache
//! with a TTL, keyed by site (in `host` mode), stage and language, so a warm render costs no menu,
//! alias or translation query at all. What varies per viewer (which links they
//! may follow, and which one is active) is decided in memory on every render.
//!
//! The cache is process-wide rather than held by a service, because the writes
//! that change its answer are made in model functions that hold only a pool
//! ([`MenuLink`] and
//! [`UrlAlias`](crate::models::UrlAlias) create, update and delete), and in
//! config import, stage publishing and item translation. Each of them calls
//! [`invalidate_config_menus`] after it writes. A write made from outside the
//! process (`trovato config import` run on its own) is seen when the TTL runs
//! out, which is the same contract the permission cache has.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use moka::sync::Cache;
use serde::Serialize;
use uuid::Uuid;

use super::MenuDefinition;
use super::entries::{MainHasEntries, Overrides, Placed};
use crate::content::link_pages::PageOfLink;
use crate::group::GroupTypeSet;
use crate::metrics::CacheName;
use crate::models::MenuLink;
use crate::models::menu_link::StageMenus;
use crate::state::AppState;
use crate::tap::UserContext;

/// How long a stage's menus are served from the cache without being reread.
///
/// The bound on staleness for a write the process cannot see (an import run as
/// its own process); every in-process write invalidates at once.
const CONFIG_MENUS_TTL: Duration = Duration::from_secs(300);

/// How much [`CONFIG_MENUS`] holds at once, in [`config_menus_weight`]
/// units: about one per link and alias held, so the bound is on what the
/// cache keeps in memory rather than on how many sites it keeps. Half a
/// million is every site of a 100,000 site network with a few links each, or
/// a thousand sites with 500 links each, and at a few hundred bytes a link
/// some 150 MB at most. It was 64 entries whatever their size, which on a
/// network of more sites than that refused a newly read site's menus once the
/// busier sites' filled it, so that site reread its links on every request
/// (B575j).
const CONFIG_MENUS_CAPACITY: u64 = 500_000;

/// Every config menu of one stage in one language, keyed `(tenant, stage,
/// language)`: a site never reads another's menus. The tenant is the request's
/// site in `host` mode and `None` outside one, where reads are not filtered.
static CONFIG_MENUS: LazyLock<ConfigMenusCache> = LazyLock::new(config_menus_cache);

/// The cache [`CONFIG_MENUS`] is: `(site, stage, language)` to its menus.
type ConfigMenusCache = Cache<(Option<Uuid>, Uuid, String), Arc<ConfigMenus>>;

/// How many times [`CONFIG_MENUS`] has been cleared, guarded so that a fill
/// and a clear never interleave: a load that began before a clear must not be
/// stored after it (B575ac).
static CONFIG_MENUS_EPOCH: Mutex<u64> = Mutex::new(0);

/// The epoch to take before a read of the links, to pass to
/// [`store_config_menus`] with what the read found.
fn config_menus_epoch(epoch_lock: &Mutex<u64>) -> u64 {
    *epoch_lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Store `menus` unless the cache was cleared since `epoch` was taken: such a
/// read may predate the write that cleared it, and storing it would serve the
/// old menus until the TTL. Check and insert are one step against a clear.
fn store_config_menus(
    cache: &ConfigMenusCache,
    epoch_lock: &Mutex<u64>,
    epoch: u64,
    key: (Option<Uuid>, Uuid, String),
    menus: &Arc<ConfigMenus>,
) {
    let current = epoch_lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if *current == epoch {
        cache.insert(key, Arc::clone(menus));
    }
}

/// Clear `cache` and move `epoch_lock` on, as one step against a fill.
fn clear_config_menus(cache: &ConfigMenusCache, epoch_lock: &Mutex<u64>) {
    let mut epoch = epoch_lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *epoch = epoch.wrapping_add(1);
    cache.invalidate_all();
}

/// An empty config menu cache, built as [`CONFIG_MENUS`] is.
fn config_menus_cache() -> ConfigMenusCache {
    Cache::builder()
        .max_capacity(CONFIG_MENUS_CAPACITY)
        .weigher(|_, menus: &Arc<ConfigMenus>| config_menus_weight(menus))
        .time_to_live(CONFIG_MENUS_TTL)
        .build()
}

/// What one stage's menus weigh in [`CONFIG_MENUS`]: one for the entry, one
/// for each link, each alias and each override of an entry it holds, and [`DOCS_PAGE_WEIGHT`] for each
/// page [`ConfigMenus::docs_pages`] may come to hold: it is filled after the
/// entry is weighed.
fn config_menus_weight(menus: &ConfigMenus) -> u32 {
    let held = menus
        .links
        .len()
        .saturating_add(menus.sources.len())
        .saturating_add(menus.overrides.values().map(BTreeMap::len).sum())
        .saturating_add(menus.top_level("docs").count() * DOCS_PAGE_WEIGHT);
    u32::try_from(held).map_or(u32::MAX, |held| held.saturating_add(1))
}

/// A docs page's two openings, each at most 200 characters, in links.
const DOCS_PAGE_WEIGHT: usize = 4;

/// Drop every cached config menu.
///
/// Called after every write that changes what a menu renders: a menu link, a
/// URL alias or an item translation created, updated or deleted, a config
/// import and a stage publish.
pub fn invalidate_config_menus() {
    clear_local_config_menus();
    crate::cache::generation::bump(crate::cache::generation::CacheKind::Menus);
    crate::edge_cache::purge([crate::edge_cache::tags::SITE]);
}

/// Drop this server's cached config menus only: what another server's bump
/// does here. The cached alias answers for gather route paths go with them
/// ([`crate::middleware::path_alias::clear_exact_alias_cache`]): every write
/// that changes a URL alias comes through here.
pub fn clear_local_config_menus() {
    clear_config_menus(&CONFIG_MENUS, &CONFIG_MENUS_EPOCH);
    crate::middleware::path_alias::clear_exact_alias_cache();
}

/// One link of a navigation tree, as a template draws it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MenuTreeLink {
    /// The link text.
    pub title: String,
    /// Where it goes.
    pub path: String,
    /// Whether the page being rendered is this link's page or one under it
    /// (see [`is_active`]).
    pub active: bool,
    /// The links under this one, weight ordered.
    pub children: Vec<MenuTreeLink>,
}

/// One menu link as the cache holds it.
#[derive(Debug, Clone)]
struct CachedLink {
    /// The row, its path and title already localized for the entry's language.
    link: MenuLink,
    /// The row's path as stored, without query or fragment: what the viewer
    /// filter checks.
    follow_path: String,
    /// The title its page has in the entry's language, when the link is without words of
    /// its own there and its text is the page's title. The link's row holds the text.
    page_title: Option<PageTitle>,
}

/// The title of a page in the language of a menu, which a viewer is shown who may see
/// the page.
#[derive(Debug, Clone)]
struct PageTitle {
    title: String,
    page: Arc<PageOfLink>,
}

/// Every config menu of one stage, in one language.
#[derive(Debug, Default)]
pub struct ConfigMenus {
    /// Every link of every menu, ordered by menu name, weight and title.
    links: Vec<CachedLink>,
    /// What each link path that is an alias stands for.
    sources: HashMap<String, String>,
    /// What the site says of the entries plugins put in its menus, by menu.
    overrides: BTreeMap<String, Overrides>,
    /// The pages the top level of the `docs` menu leads to, by the link's path
    /// as drawn: read when a page first draws them ([`super::docs::cards`])
    /// and dropped with the menus.
    pub(super) docs_pages: tokio::sync::OnceCell<HashMap<String, super::docs::LinkedPage>>,
}

impl ConfigMenus {
    /// The links [`config_trees`] can draw at the top level of the menu called
    /// `name`: those with no parent in it.
    fn top_level<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a CachedLink> {
        let of_menu = move |c: &&CachedLink| c.link.menu_name == name && !c.link.hidden;
        let ids: HashSet<Uuid> = self
            .links
            .iter()
            .filter(|c| c.link.menu_name == name)
            .map(|c| c.link.id)
            .collect();
        self.links
            .iter()
            .filter(of_menu)
            .filter(move |c| c.link.parent_id.is_none_or(|p| !ids.contains(&p)))
    }

    /// Each top level link of the menu called `name` that leads to an item: its
    /// path as drawn, and the item.
    pub(super) fn items_of(&self, name: &str, known_languages: &[String]) -> Vec<(String, Uuid)> {
        self.top_level(name)
            .filter_map(|c| {
                let page = without_language(&c.follow_path, known_languages);
                let source = self.sources.get(&c.follow_path);
                let source = source.or_else(|| self.sources.get(&page));
                let item = item_id_from_source(source.unwrap_or(&page))?;
                Some((c.link.path.clone(), item))
            })
            .collect()
    }

    /// Whether the stage has a menu called `name` at all, whoever is looking.
    pub fn has_menu(&self, name: &str) -> bool {
        self.links.iter().any(|c| c.link.menu_name == name)
    }

    /// Every link of every menu that `viewer` may follow, localized.
    ///
    /// A link is dropped when [`viewer_may_follow`] refuses its path or the
    /// page its alias stands for, and every link under a dropped one goes with
    /// it. The network's administrators keep every link; a site's own may not
    /// open every page, so theirs are checked.
    ///
    /// `groups` are the group types of the site. A link that is drawn with the title of its
    /// page is so only for who may see the page
    /// ([`ItemService::sees_pages_of_links`](crate::content::ItemService::sees_pages_of_links));
    /// anybody else is shown the text of the link.
    fn links_viewer_may_follow(
        &self,
        state: &AppState,
        viewer: &UserContext,
        groups: Option<&GroupTypeSet>,
    ) -> Vec<MenuLink> {
        let refused: HashSet<Uuid> = if opens_every_page(viewer) {
            HashSet::new()
        } else {
            self.links
                .iter()
                .filter(|cached| {
                    let path = cached.follow_path.as_str();
                    let target = self.sources.get(path).map_or(path, String::as_str);
                    !viewer_may_follow(state, viewer, path)
                        || !viewer_may_follow(state, viewer, target)
                })
                .map(|cached| cached.link.id)
                .collect()
        };
        let sees = state.items().sees_pages_of_links(viewer, groups);
        let links: Vec<MenuLink> = self
            .links
            .iter()
            .map(|cached| {
                let mut link = cached.link.clone();
                if let Some(page) = cached.page_title.as_ref().filter(|p| sees(&p.page)) {
                    link.title.clone_from(&page.title);
                }
                link
            })
            .collect();
        without_descendants_of(links, refused)
    }
}

/// The config menus of `stage` in `language`, from the cache or loaded into it.
///
/// A load that fails is served as no menus and not cached, so the next render
/// tries again.
pub async fn config_menus(state: &AppState, stage: Uuid, language: &str) -> Arc<ConfigMenus> {
    let key = (crate::tenant_scope::tenant(), stage, language.to_string());
    if let Some(cached) = state
        .metrics()
        .cache_lookup(CacheName::Menu, CONFIG_MENUS.get(&key))
    {
        return cached;
    }
    fill_config_menus(&CONFIG_MENUS, &CONFIG_MENUS_EPOCH, key, || {
        load_config_menus(state, stage, language)
    })
    .await
    .unwrap_or_else(|e| {
        tracing::warn!(error = %e, %stage, %language, "failed to load config menus");
        Arc::new(ConfigMenus::default())
    })
}

/// Load menus with `load` and store them under `key`, unless a clear came
/// between the epoch taken here, before the read, and the store. The one path
/// by which [`config_menus`] fills the cache.
async fn fill_config_menus<F, Fut>(
    cache: &ConfigMenusCache,
    epoch_lock: &Mutex<u64>,
    key: (Option<Uuid>, Uuid, String),
    load: F,
) -> anyhow::Result<Arc<ConfigMenus>>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<ConfigMenus>>,
{
    let epoch = config_menus_epoch(epoch_lock);
    let menus = Arc::new(load().await?);
    store_config_menus(cache, epoch_lock, epoch, key, &menus);
    Ok(menus)
}

async fn load_config_menus(
    state: &AppState,
    stage: Uuid,
    language: &str,
) -> anyhow::Result<ConfigMenus> {
    // Words are the content translation plugin's. Without it every link shows the original.
    let plugin = state.is_plugin_enabled(crate::plugin::names::CONTENT_TRANSLATION);
    let translated = plugin && language != state.default_language();
    // A link has words in the default language when it was written in another one.
    let worded = plugin && state.known_languages().len() > 1;
    let StageMenus {
        links,
        overrides,
        words,
    } = if worded {
        MenuLink::find_by_stage_in(state.db(), stage, language).await?
    } else {
        MenuLink::find_by_stage(state.db(), stage).await?
    };

    // One alias lookup for both uses: the viewer filter asks what a path
    // without its query stands for, localization what the path as written does.
    let mut paths: Vec<String> = links
        .iter()
        .flat_map(|link| [strip_query(&link.path).to_string(), link.path.clone()])
        .collect();
    paths.sort();
    paths.dedup();
    let sources = crate::models::UrlAlias::sources_for_aliases(
        state.db(),
        &paths,
        &[crate::models::stage::LIVE_STAGE_ID],
        &state.default_language(),
    )
    .await?;

    let follow_paths: Vec<String> = links
        .iter()
        .map(|link| strip_query(&link.path).to_string())
        .collect();
    let links = localize_menu_links(state, links, &sources, language, translated, words).await?;
    Ok(ConfigMenus {
        links: links
            .into_iter()
            .zip(follow_paths)
            .map(|((link, page_title), follow_path)| CachedLink {
                link,
                follow_path,
                page_title,
            })
            .collect(),
        sources,
        overrides,
        docs_pages: tokio::sync::OnceCell::new(),
    })
}

/// Point a menu at the pages it has in `language`, and leave the rest alone.
///
/// A site serving `/it/why` rendered its navigation with default-language
/// addresses, so every click out of the menu left the translation. This rewrites
/// a link when, and only when, the page behind it exists in `language`. The one
/// rule for that:
///
/// - a link to an item (its source path, or an alias of one) exists in
///   `language` when the item has a translation into it;
/// - any other link exists in every language when it is a local path served
///   under a language prefix ([`path_in_language`]): a gather page, a term, the
///   front page, a plugin route. An external URL, or a system path language
///   negotiation passes through (`/static`, `/api`), does not.
///
/// A link that exists in `language` gains the `/{language}` prefix, so the click
/// stays in the language. An item link whose target has no translation keeps its address,
/// which opens the original.
///
/// What a link shows, the first there is of:
///
/// - its own words in `language`, which are in `words`, by the link;
/// - the translated title of its page **when the link's own title is the page's
///   default-language title**, for a viewer who may see the page: the second part of each
///   answer. A label somebody wrote by hand is theirs, and is left as they wrote it;
/// - its title as stored.
///
/// One query for every menu of the stage, made when the cache is filled: `sources`
/// is the alias resolution the loader already holds. `translated` is whether pages are
/// translated into `language`, which they are not into the default one: there a link
/// shows its own words or its title as stored.
async fn localize_menu_links(
    state: &AppState,
    mut links: Vec<MenuLink>,
    sources: &HashMap<String, String>,
    language: &str,
    translated: bool,
    words: HashMap<Uuid, String>,
) -> anyhow::Result<Vec<(MenuLink, Option<PageTitle>)>> {
    for link in &mut links {
        if let Some(own) = words.get(&link.id) {
            crate::content::translation::overlay_title(&mut link.title, own);
        }
    }
    let languages = state.languages();
    if links.is_empty() || languages.prefix(language).is_empty() {
        return Ok(links.into_iter().map(|link| (link, None)).collect());
    }
    // The default language on a site that prefixes it: every link the
    // language serves gains `/{default}`, and there is nothing to translate.
    if language == languages.default_language() {
        let known = languages.known();
        return Ok(links
            .into_iter()
            .map(|mut link| {
                if let Some(path) = path_in_language(&link.path, language, &known) {
                    link.path = path;
                }
                (link, None)
            })
            .collect());
    }

    // What each link points at. A path is either an item source path already or
    // an alias standing in for one; anything else is not content and cannot be
    // translated. The query and fragment are not part of the page: `/why#faq`
    // is the item at `/why`, and must be judged by that item's translations, not
    // taken for a page that exists in every language.
    let targets: Vec<Option<Uuid>> = links
        .iter()
        .map(|link| {
            let page = strip_query(&link.path);
            item_id_from_source(page).or_else(|| {
                sources
                    .get(&link.path)
                    .or_else(|| sources.get(page))
                    .and_then(|s| item_id_from_source(s))
            })
        })
        .collect();

    let ids: Vec<Uuid> = targets.iter().flatten().copied().collect();
    // Translations live in the content translation plugin's table, which a
    // site without that plugin does not have: reading it there failed the
    // whole load, and every menu on the page came back empty (B371).
    let pages = if translated {
        state.items().pages_of_links(&ids, language).await?
    } else {
        HashMap::new()
    };

    Ok(links
        .into_iter()
        .zip(targets)
        .map(|(mut link, target)| {
            let Some(id) = target else {
                // Not an item: a gather page, a term, the front page, a plugin
                // route. Those are served under every language's prefix.
                if let Some(path) = path_in_language(&link.path, language, &state.known_languages())
                {
                    link.path = path;
                }
                return (link, None);
            };
            let Some(page) = pages.get(&id) else {
                return (link, None);
            };

            link.path = format!("/{language}{}", link.path);
            let page_title =
                (!words.contains_key(&link.id) && link.title == page.original).then(|| {
                    let mut title = link.title.clone();
                    crate::content::translation::overlay_title(&mut title, &page.translated);
                    PageTitle {
                        title,
                        page: Arc::clone(&page.facts),
                    }
                });
            (link, page_title)
        })
        .collect())
}

/// `links` without `dropped` and without every link under one, however deep.
fn without_descendants_of(links: Vec<MenuLink>, mut dropped: HashSet<Uuid>) -> Vec<MenuLink> {
    loop {
        let before = dropped.len();
        for link in &links {
            if link
                .parent_id
                .is_some_and(|parent| dropped.contains(&parent))
            {
                dropped.insert(link.id);
            }
        }
        if dropped.len() == before {
            break;
        }
    }
    links
        .into_iter()
        .filter(|link| !dropped.contains(&link.id))
        .collect()
}

/// Whether no page there is refuses `viewer`, so no link needs a check: the
/// network's administrator. A site's own is refused the network's pages.
fn opens_every_page(viewer: &UserContext) -> bool {
    viewer.is_network_admin()
}

/// Whether `viewer` could follow a link to `path`, as far as the kernel can tell
/// without making the request.
///
/// Refused when the path serves a gather the viewer may not run (the same
/// [`authorize_gather`](crate::gather::authorize_gather) check the gather's own
/// routes make), or a plugin route whose registered permission they lack.
/// An address off the site is never hidden: nobody here can say who may read it.
/// Anything else is assumed reachable: this hides links, it does not gate pages.
pub fn viewer_may_follow(state: &AppState, viewer: &UserContext, path: &str) -> bool {
    if super::link_path::leaves_site(path) {
        return true;
    }
    if let Some(query) = state.gather().query_for_path(path)
        && crate::gather::authorize_gather(viewer, &query).is_err()
    {
        return false;
    }
    match state.menu_registry().match_path(path) {
        Some(route) => {
            route.menu.permission.is_empty()
                || crate::models::role::holds_here(viewer, &route.menu.permission)
        }
        None => true,
    }
}

/// A link path without its query string or fragment.
pub(crate) fn strip_query(path: &str) -> &str {
    path.split(['?', '#']).next().unwrap_or(path)
}

/// `path` in `language`: the same address behind `/{language}`, or `None` when
/// that would not be an address the site serves.
///
/// `None` for anything that is not a local path (an external URL, a
/// protocol-relative one, a bare fragment), for a path language negotiation
/// does not serve per language
/// ([`is_served_per_language`](crate::middleware::language::is_served_per_language)),
/// and for a path already in a language. `/` becomes `/{language}`, the address
/// the front page route reads a language back from.
pub(crate) fn path_in_language(
    path: &str,
    language: &str,
    known_languages: &[String],
) -> Option<String> {
    if !path.starts_with('/') || path.starts_with("//") {
        return None;
    }
    let bare = strip_query(path);
    if !crate::middleware::language::is_served_per_language(bare)
        || without_language(bare, known_languages) != bare
    {
        return None;
    }
    let rest = if bare == "/" { &path[1..] } else { path };
    Some(format!("/{language}{rest}"))
}

/// `path` without a leading `/{language}` for a known language: the form the
/// router serves it in, and the form active links are compared in.
fn without_language(path: &str, known_languages: &[String]) -> String {
    crate::middleware::path_alias::strip_language_prefix(path, known_languages).0
}

/// The item a source path names, or `None` if it names something else.
pub(super) fn item_id_from_source(path: &str) -> Option<Uuid> {
    path.strip_prefix("/item/")
        .and_then(|id| Uuid::parse_str(id).ok())
}

/// Whether a link to `link_path` is active on the page at `requested`.
///
/// The one active rule: the page is the link's page, or one under it (the
/// requested path starts with the link path followed by `/`), so `/devices`
/// is active on `/devices/new`. `/` is active only on `/`, or it would be
/// active everywhere. A link's query string and fragment are not part of the
/// comparison. A link off the site is never active.
pub fn is_active(link_path: &str, requested: &str) -> bool {
    if super::link_path::leaves_site(link_path) {
        return false;
    }
    let link_path = strip_query(link_path);
    if link_path == requested {
        return true;
    }
    let base = link_path.trim_end_matches('/');
    !base.is_empty()
        && requested
            .strip_prefix(base)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// The page a tree is built for, as its links are matched against it.
pub(super) trait Requested {
    /// Whether a link to `link_path` is active on this page.
    fn is_active(&self, link_path: &str) -> bool;
}

/// A path as given, compared as it stands.
impl Requested for str {
    fn is_active(&self, link_path: &str) -> bool {
        is_active(link_path, self)
    }
}

/// The page being rendered, in the language it is rendered in.
///
/// A link and the address asked for are compared without their language
/// prefix, the form the router serves both in. Otherwise a link either side of
/// the prefix never matches: `/plain` (an untranslated item, left unprefixed)
/// on `/it/plain`, or `/it/recipes` on `/recipes` read in Italian by session.
/// A link that names another language explicitly is a different page, and is
/// never active: `/it/recipes` is not the current page on English `/recipes`.
pub(super) struct RequestedPage<'a> {
    /// The address asked for, without its language prefix.
    path: String,
    /// The language the page is rendered in.
    language: &'a str,
    known_languages: &'a [String],
    /// Whether links on this page carry `/{language}`: any language but the
    /// default, and the default too on a site that prefixes it (B161).
    prefixed: bool,
}

impl<'a> RequestedPage<'a> {
    pub(super) fn new(
        requested: &str,
        language: &'a str,
        known_languages: &'a [String],
        prefixed: bool,
    ) -> Self {
        Self {
            path: without_language(requested, known_languages),
            language,
            known_languages,
            prefixed,
        }
    }
}

impl Requested for RequestedPage<'_> {
    fn is_active(&self, link_path: &str) -> bool {
        let (link_path, link_language) = crate::middleware::path_alias::strip_language_prefix(
            strip_query(link_path),
            self.known_languages,
        );
        link_language.is_none_or(|l| l == self.language) && is_active(&link_path, &self.path)
    }
}

/// One node handed to [`build_tree`]: a key, the key of its parent, and what
/// the template draws.
pub(super) struct TreeNode {
    pub(super) key: String,
    pub(super) parent: Option<String>,
    pub(super) title: String,
    pub(super) path: String,
}

/// The one tree builder: the links under `root` (`None` for the top level),
/// each with the links under it, in the order `nodes` is in.
///
/// No node is drawn under itself, nor is `root`: where it would be, it is left out with what
/// is under it. Depth is bounded too.
pub(super) fn build_tree<R: Requested + ?Sized>(
    nodes: &[TreeNode],
    root: Option<&str>,
    requested: &R,
) -> Vec<MenuTreeLink> {
    fn level<'a, R: Requested + ?Sized>(
        under: &HashMap<Option<&'a str>, Vec<&'a TreeNode>>,
        parent: Option<&'a str>,
        requested: &R,
        above: &mut Vec<&'a str>,
    ) -> Vec<MenuTreeLink> {
        const MAX_DEPTH: usize = 16;
        if above.len() > MAX_DEPTH {
            return Vec::new();
        }
        let mut links = Vec::new();
        for node in under.get(&parent).into_iter().flatten() {
            if above.contains(&node.key.as_str()) {
                continue;
            }
            above.push(&node.key);
            links.push(MenuTreeLink {
                title: node.title.clone(),
                path: node.path.clone(),
                active: requested.is_active(&node.path),
                children: level(under, Some(&node.key), requested, above),
            });
            above.pop();
        }
        links
    }
    // Grouped once, so a menu costs what it holds and not its square.
    let mut under: HashMap<Option<&str>, Vec<&TreeNode>> = HashMap::new();
    for node in nodes {
        under.entry(node.parent.as_deref()).or_default().push(node);
    }
    level(&under, root, requested, &mut root.into_iter().collect())
}

/// Config links as trees, one per menu name, leaving out hidden links and
/// everything under them.
///
/// A link whose parent is not in the same menu is drawn at the top level, so
/// no link is lost to a parent it cannot be placed under. Every menu the stage
/// has is present, empty when the viewer may follow none of its links.
fn config_trees(
    links: &[MenuLink],
    requested: &RequestedPage<'_>,
) -> BTreeMap<String, Vec<MenuTreeLink>> {
    let hidden: HashSet<Uuid> = links.iter().filter(|l| l.hidden).map(|l| l.id).collect();
    let shown = without_descendants_of(links.to_vec(), hidden);
    let mut by_menu: BTreeMap<String, Vec<TreeNode>> = BTreeMap::new();
    for link in links {
        by_menu.entry(link.menu_name.clone()).or_default();
    }
    for link in &shown {
        let parent = link
            .parent_id
            .filter(|p| {
                shown
                    .iter()
                    .any(|other| other.id == *p && other.menu_name == link.menu_name)
            })
            .map(|p| p.to_string());
        by_menu
            .entry(link.menu_name.clone())
            .or_default()
            .push(TreeNode {
                key: link.id.to_string(),
                parent,
                title: link.title.clone(),
                path: link.path.clone(),
            });
    }
    by_menu
        .into_iter()
        .map(|(name, nodes)| (name, build_tree(&nodes, None, requested)))
        .collect()
}

/// The `placed` plugin entries this viewer may see as trees: the root entries, and the
/// entries under every parent path, keyed by that path.
///
/// An entry's own children hang under it, so `/user`'s list carries the
/// entries under each of its entries too.
///
/// A plugin route is served under every language's prefix like any other local
/// path, so on a page in a non-default language each entry's address carries
/// that language ([`path_in_language`]). The registered path stays the key, so
/// `menus_by_parent` is looked up the same way in every language.
fn plugin_trees(
    placed: &Placed<'_>,
    viewer: &UserContext,
    requested: &RequestedPage<'_>,
) -> (Vec<MenuTreeLink>, BTreeMap<String, Vec<MenuTreeLink>>) {
    let parents: Vec<String> = placed.parents().into_iter().map(str::to_string).collect();
    let in_language = |path: String| -> String {
        if !requested.prefixed {
            return path;
        }
        path_in_language(&path, requested.language, requested.known_languages).unwrap_or(path)
    };
    let node = |parent: Option<&str>, (registered, entry): (String, MenuDefinition)| TreeNode {
        key: registered,
        parent: parent.map(str::to_string),
        title: entry.title,
        path: in_language(entry.path),
    };
    let mut nodes: Vec<TreeNode> = placed
        .roots_for(viewer)
        .into_iter()
        .map(|entry| node(None, entry))
        .collect();
    for parent in &parents {
        nodes.extend(
            placed
                .children_for(parent, viewer)
                .into_iter()
                .map(|entry| node(Some(parent), entry)),
        );
    }
    let roots = build_tree(&nodes, None, requested);
    let by_parent = parents
        .into_iter()
        .map(|parent| {
            let tree = build_tree(&nodes, Some(&parent), requested);
            (parent, tree)
        })
        .collect();
    (roots, by_parent)
}

/// Everything about navigation that a page context carries, built once per
/// render from the cached config menus and the menu registry.
#[derive(Debug, Clone, Serialize)]
pub struct SiteMenus {
    /// The `main` config menu, flat, filtered and localized: the shape themes
    /// have always had.
    pub main_menu: Vec<MenuLink>,
    /// The `footer` config menu, the same way.
    pub footer_menu: Vec<MenuLink>,
    /// Whether the site has a `main` config menu at all, whoever is looking.
    pub main_menu_owned: bool,
    /// Plugin root entries this viewer may see: what a single site's header
    /// draws when it has no `main` menu. None on a hosted network, where a
    /// site's main navigation is its own `main` menu and nothing else (BG79).
    pub menus: Vec<MenuDefinition>,
    /// The same entries as a tree, each with the entries under it and its
    /// active flag.
    pub menus_tree: Vec<MenuTreeLink>,
    /// Every config menu as a tree, by menu name.
    pub menus_by_name: BTreeMap<String, Vec<MenuTreeLink>>,
    /// Whether the site has a `user` menu beside its `account` one, which the
    /// `user` menu became (`services::standard_menus`).
    #[serde(skip)]
    pub old_account_owned: bool,
    /// Plugin entries this viewer may see as trees, by parent path.
    pub menus_by_parent: BTreeMap<String, Vec<MenuTreeLink>>,
}

/// The navigation for one render: `viewer` reading the Live stage in
/// `language`, at `requested` (the address as asked for, which is what a link
/// is matched against, without its language prefix).
///
/// No query on a warm cache: the config menus come from [`config_menus`], and
/// everything per viewer is decided in memory.
pub async fn site_menus(
    state: &AppState,
    viewer: &UserContext,
    language: &str,
    requested: &str,
) -> SiteMenus {
    let config = config_menus(state, crate::models::stage::LIVE_STAGE_ID, language).await;
    // This server's copy, which is read from the database when a type changes.
    let groups = if config
        .links
        .iter()
        .any(|cached| cached.page_title.is_some())
    {
        state.items().group_rules().types().await.ok()
    } else {
        None
    };
    let followable = config.links_viewer_may_follow(state, viewer, groups.as_deref());
    let menu = |name: &str| -> Vec<MenuLink> {
        followable
            .iter()
            .filter(|link| link.menu_name == name)
            .cloned()
            .collect()
    };
    let languages = state.languages();
    let known_languages = languages.known();
    let requested = RequestedPage::new(
        requested,
        language,
        &known_languages,
        !languages.prefix(language).is_empty(),
    );
    let main = MainHasEntries::on(state);
    let overrides = config.overrides.iter();
    let placed = Placed::new(
        state.menu_registry(),
        main,
        overrides.map(|(menu, overrides)| (menu.as_str(), overrides)),
    );
    let (mut menus_tree, menus_by_parent) = plugin_trees(&placed, viewer, &requested);
    let mut menus: Vec<MenuDefinition> = placed
        .roots_for(viewer)
        .into_iter()
        .map(|(_, entry)| entry)
        .collect();
    if !main.0 {
        menus.clear();
        menus_tree.clear();
    }
    SiteMenus {
        main_menu: menu("main"),
        footer_menu: menu("footer"),
        main_menu_owned: config.has_menu("main"),
        old_account_owned: config.has_menu(crate::services::standard_menus::OLD_ACCOUNT),
        menus,
        menus_tree,
        menus_by_name: config_trees(&followable, &requested),
        menus_by_parent,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The main menu a single site draws of `entries` with the overrides `said`, as
    /// `/a(/b /c(/d))`.
    fn main_entries(entries: serde_json::Value, said: serde_json::Value) -> String {
        fn text(links: &[MenuTreeLink]) -> String {
            let one = |link: &MenuTreeLink| match link.children.as_slice() {
                [] => link.path.clone(),
                under => format!("{}({})", link.path, text(under)),
            };
            links.iter().map(one).collect::<Vec<_>>().join(" ")
        }
        let plugin = vec![("p".to_string(), entries.to_string())];
        let registry = super::super::MenuRegistry::from_tap_results(plugin);
        let said = super::super::entries::stored(&said);
        let placed = Placed::new(&registry, MainHasEntries(true), [("main", &said)]);
        let viewer = UserContext::administrator(Uuid::from_u128(7), Vec::new());
        let requested = RequestedPage::new("/none", "en", &[], false);
        let (roots, by_parent) = plugin_trees(&placed, &viewer, &requested);
        for (parent, tree) in &by_parent {
            let drawn = text(tree);
            let mut paths = drawn.split(['(', ')', ' ']);
            assert!(
                paths.all(|path| path != parent),
                "{parent} is under itself: {drawn}"
            );
        }
        text(&roots)
    }

    /// An entry a plugin registered at two places can be above and under another when that
    /// one is moved. It is never drawn under itself, and where that is not so it stays.
    #[test]
    fn no_entry_is_drawn_under_itself() {
        use serde_json::json;
        let twice = json!([
            { "path": "/a", "title": "A" },
            { "path": "/b", "title": "B" },
            { "path": "/x", "title": "X", "parent": "/b", "method": "POST" },
            { "path": "/x", "title": "X", "parent": "/a" }
        ]);
        assert_eq!(main_entries(twice.clone(), json!({})), "/a(/x) /b(/x)");
        let moved = json!({ "/b": { "parent": "/x" } });
        assert_eq!(main_entries(twice, moved), "/a(/x(/b))");

        // By way of an entry that its plugin, or the site, hides.
        for (shown, hidden) in [(false, json!({})), (true, json!({ "shown": false }))] {
            let by_way = json!([
                { "path": "/a", "title": "A" },
                { "path": "/x", "title": "X", "parent": "/a" },
                { "path": "/x", "title": "X", "parent": "/b", "method": "POST" },
                { "path": "/h", "title": "H", "parent": "/x", "visible": shown },
                { "path": "/b", "title": "B", "parent": "/h" }
            ]);
            let mut said = json!({ "/b": { "parent": "/x" } });
            if shown {
                assert_eq!(main_entries(by_way.clone(), json!({})), "/a(/x(/h(/b)))");
                said["/h"] = hidden;
            }
            assert_eq!(main_entries(by_way, said), "/a(/x(/b))");
        }

        // What is hidden makes no round: the second place of `/x` stays.
        let broken = json!([
            { "path": "/a", "title": "A" },
            { "path": "/m", "title": "M" },
            { "path": "/y", "title": "Y", "parent": "/a" },
            { "path": "/y", "title": "Y", "parent": "/m", "method": "POST" },
            { "path": "/x", "title": "X", "parent": "/a" },
            { "path": "/x", "title": "X", "parent": "/y", "method": "POST" }
        ]);
        let said = json!({ "/m": { "parent": "/x", "shown": false } });
        assert_eq!(main_entries(broken, said), "/a(/y(/x) /x)");

        // Two entries at two places each: every branch goes as far as it can.
        let two = json!([
            { "path": "/a", "title": "A" },
            { "path": "/m", "title": "M" },
            { "path": "/k", "title": "K", "parent": "/m" },
            { "path": "/b", "title": "B", "parent": "/m" },
            { "path": "/x", "title": "X", "parent": "/b", "method": "POST" },
            { "path": "/x", "title": "X", "parent": "/a" },
            { "path": "/b", "title": "B", "parent": "/k", "method": "POST" }
        ]);
        let said = json!({ "/m": { "parent": "/x" } });
        assert_eq!(main_entries(two, said), "/a(/x(/m(/k(/b) /b)))");
    }

    /// Every site of a large network keeps its menus cached. A cache holding
    /// fewer entries than the network has sites evicts one site's menus for
    /// another's, and a site whose entry went reads its links again on its
    /// next request: an extra statement per request on most sites of a busy
    /// network (B575j).
    /// A site's own administrator is checked link by link (B656).
    #[test]
    fn only_the_networks_administrator_keeps_every_link() {
        let admin = UserContext::administrator(Uuid::now_v7(), Vec::new());
        assert!(opens_every_page(&admin));
        assert!(!opens_every_page(&admin.with_site_admin(true)));
    }

    #[test]
    fn the_menu_cache_holds_every_site_of_a_thousand_site_network() {
        let cache = config_menus_cache();
        let stage = Uuid::nil();
        let sites: Vec<Uuid> = (1..=1_000u128).map(Uuid::from_u128).collect();
        for site in &sites {
            cache.insert(
                (Some(*site), stage, "en".to_string()),
                Arc::new(ConfigMenus::default()),
            );
        }
        // Eviction runs in moka's maintenance, which this applies now.
        cache.run_pending_tasks();
        let evicted = sites
            .iter()
            .filter(|site| !cache.contains_key(&(Some(**site), stage, "en".to_string())))
            .count();
        assert_eq!(
            evicted, 0,
            "{evicted} of 1,000 sites lost their cached menus to the others'"
        );
    }

    /// A site first read once the cache is full of busier sites' menus keeps
    /// its own cached. moka admits a new entry to a full cache only when it
    /// is read more often than the entry it would evict, so with room for
    /// fewer sites than a network has, a new site's menus were refused on
    /// every request and each of its requests read its links again: a
    /// statement per request on that site, which the thousand sites test
    /// forbids (B575j).
    #[test]
    fn a_site_first_read_after_busier_sites_keeps_its_menus_cached() {
        let cache = config_menus_cache();
        let stage = Uuid::nil();
        let key = |site: u128| (Some(Uuid::from_u128(site)), stage, "en".to_string());
        // What `config_menus` does: a hit, or a load that is inserted.
        let read = |key: &(Option<Uuid>, Uuid, String)| {
            if cache.get(key).is_some() {
                return true;
            }
            cache.insert(key.clone(), Arc::new(ConfigMenus::default()));
            false
        };
        // Eighty busy sites, each read thirty times.
        for _ in 0..30 {
            for site in 1..=80 {
                read(&key(site));
            }
        }
        cache.run_pending_tasks();
        // Then a new site, read as the thousand sites test reads one: once to
        // warm, twenty more to measure.
        let loads = (0..21)
            .filter(|_| {
                let hit = read(&key(1_000));
                cache.run_pending_tasks();
                !hit
            })
            .count();
        assert_eq!(
            loads, 1,
            "the new site's menus were loaded {loads} times in 21 reads, not once"
        );
    }

    /// The cache is bounded by the links and aliases it holds, not by how
    /// many menu sets: a few sites with very large menus cannot grow it past
    /// its capacity, while a thousand sites with small ones all fit (above).
    #[test]
    fn the_menu_cache_is_bounded_by_what_its_menus_hold() {
        let cache = config_menus_cache();
        let stage = Uuid::nil();
        // Twenty sites whose menus hold 100,000 aliases each: four times the
        // capacity between them.
        let large = Arc::new(ConfigMenus {
            links: Vec::new(),
            sources: (0..100_000)
                .map(|n| (format!("/alias-{n}"), format!("/item/{n}")))
                .collect(),
            ..ConfigMenus::default()
        });
        assert_eq!(config_menus_weight(&large), 100_001);
        // A docs page's openings count from the start, though read later.
        let docs = |parent_id, hidden| CachedLink {
            link: MenuLink {
                id: Uuid::now_v7(),
                menu_name: "docs".to_string(),
                path: "/a".to_string(),
                title: "A".to_string(),
                parent_id,
                weight: 0,
                hidden,
                plugin: "core".to_string(),
                stage_id: stage,
                follows_page: false,
                created: 0,
                changed: 0,
            },
            follow_path: "/a".to_string(),
            page_title: None,
        };
        let top = docs(None, false);
        let under = docs(Some(top.link.id), false);
        let elsewhere = docs(Some(Uuid::now_v7()), false);
        let menus = ConfigMenus {
            links: vec![top, under, elsewhere, docs(None, true)],
            ..ConfigMenus::default()
        };
        assert_eq!(config_menus_weight(&menus), 1 + 4 + 2 * 4);
        for site in 1..=20u128 {
            cache.insert(
                (Some(Uuid::from_u128(site)), stage, "en".to_string()),
                Arc::clone(&large),
            );
            cache.run_pending_tasks();
        }
        let held = cache.weighted_size();
        assert!(
            held <= CONFIG_MENUS_CAPACITY,
            "the cache holds {held} links and aliases, more than its capacity of \
             {CONFIG_MENUS_CAPACITY}"
        );
        assert!(held > 0, "the cache refused every large menu set");
        // Counted in entries, all twenty would be held.
        let entries = cache.entry_count();
        assert!(
            entries <= CONFIG_MENUS_CAPACITY / 100_001,
            "the cache holds {entries} of the twenty large menu sets"
        );
        assert_eq!(config_menus_weight(&ConfigMenus::default()), 1);
    }

    #[test]
    fn a_link_is_active_on_its_page_and_every_page_under_it() {
        assert!(is_active("/devices", "/devices"));
        assert!(is_active("/devices", "/devices/new"));
        assert!(is_active("/devices/", "/devices/new"));
        assert!(is_active("/devices?sort=name", "/devices/new"));
        assert!(!is_active("/devices", "/devices-old"));
        assert!(!is_active("/devices/new", "/devices"));
    }

    #[test]
    fn home_is_active_only_on_home() {
        assert!(is_active("/", "/"));
        assert!(!is_active("/", "/devices"));
    }

    fn node(key: &str, parent: Option<&str>) -> TreeNode {
        TreeNode {
            key: key.to_string(),
            parent: parent.map(str::to_string),
            title: key.to_string(),
            path: format!("/{key}"),
        }
    }

    /// B575ac: a render reads the menus, a save commits and clears the cache,
    /// and only then does the render store what it read. The stale menus must
    /// not be stored, or the next render misses the saved link until the TTL.
    #[tokio::test]
    async fn a_fill_that_began_before_a_clear_is_not_stored() {
        let cache = config_menus_cache();
        let lock = Mutex::new(0_u64);
        let key = (None, Uuid::nil(), "en".to_string());

        // The fill the render uses, with the clear landing mid load.
        let filled = fill_config_menus(&cache, &lock, key.clone(), || async {
            clear_config_menus(&cache, &lock); // the save commits and invalidates
            Ok(ConfigMenus::default())
        })
        .await;
        assert!(filled.is_ok(), "the render still gets what it read");
        assert!(
            cache.get(&key).is_none(),
            "a read from before the clear was stored"
        );

        let refilled = fill_config_menus(&cache, &lock, key.clone(), || async {
            Ok(ConfigMenus::default())
        })
        .await;
        assert!(refilled.is_ok(), "a load with no clear in flight");
        assert!(cache.get(&key).is_some());
    }

    #[test]
    fn a_tree_nests_children_under_their_parent_in_order() {
        let nodes = [
            node("a", None),
            node("a1", Some("a")),
            node("b", None),
            node("a2", Some("a")),
        ];
        let tree = build_tree(&nodes, None, "/a2");
        let titles: Vec<&str> = tree.iter().map(|l| l.title.as_str()).collect();
        assert_eq!(titles, ["a", "b"]);
        let children: Vec<&str> = tree[0].children.iter().map(|l| l.title.as_str()).collect();
        assert_eq!(children, ["a1", "a2"]);
        assert!(tree[0].children[1].active);
        assert!(!tree[1].active);
    }

    #[test]
    fn a_parent_cycle_does_not_recurse_forever() {
        let nodes = [node("a", Some("b")), node("b", Some("a"))];
        assert!(build_tree(&nodes, Some("a"), "/").len() == 1);
    }

    fn languages() -> Vec<String> {
        vec!["en".to_string(), "es".to_string()]
    }

    fn in_spanish(path: &str) -> Option<String> {
        path_in_language(path, "es", &languages())
    }

    #[test]
    fn a_local_page_gains_the_language_prefix() {
        assert_eq!(in_spanish("/recipes").as_deref(), Some("/es/recipes"));
        assert_eq!(
            in_spanish("/recipes?sort=new#top").as_deref(),
            Some("/es/recipes?sort=new#top")
        );
        assert_eq!(in_spanish("/term/x").as_deref(), Some("/es/term/x"));
        assert_eq!(in_spanish("/").as_deref(), Some("/es"));
        assert_eq!(in_spanish("/?a=b").as_deref(), Some("/es?a=b"));
    }

    #[test]
    fn what_is_not_served_per_language_keeps_its_address() {
        for path in [
            "https://example.com/recipes",
            "//cdn.example.com/x",
            "mailto:a@example.com",
            "#top",
            "/static/brochure.pdf",
            "/api/v1/items",
            "/health",
            "/install",
            "/es/recipes",
            "/es",
        ] {
            assert_eq!(in_spanish(path), None, "{path}");
        }
    }

    #[test]
    fn active_compares_link_and_page_without_their_language() {
        let languages = languages();
        let here = RequestedPage::new("/es/recipes", "es", &languages, true);
        assert!(here.is_active("/es/recipes"));
        assert!(here.is_active("/recipes"));
        assert!(!here.is_active("/es/about"));

        let under = RequestedPage::new("/es/recipes/paella", "es", &languages, true);
        assert!(under.is_active("/es/recipes"));

        let home = RequestedPage::new("/es", "es", &languages, true);
        assert!(home.is_active("/es"));
        assert!(!home.is_active("/es/recipes"));
        assert!(RequestedPage::new("/es/", "es", &languages, true).is_active("/es"));

        let english = RequestedPage::new("/recipes", "en", &languages, false);
        assert!(english.is_active("/recipes"));
        assert!(!english.is_active("/about"));
        assert!(!RequestedPage::new("/", "en", &languages, false).is_active("/recipes"));
    }

    #[test]
    fn a_link_into_another_language_is_never_the_current_page() {
        let languages = vec!["en".to_string(), "es".to_string(), "fr".to_string()];
        let english = RequestedPage::new("/recipes", "en", &languages, false);
        assert!(english.is_active("/recipes"));
        assert!(!english.is_active("/es/recipes"));

        let spanish = RequestedPage::new("/es/recipes", "es", &languages, true);
        assert!(spanish.is_active("/es/recipes"));
        assert!(!spanish.is_active("/fr/recipes"));

        // Read in Spanish by session, without a prefix in the address.
        let by_session = RequestedPage::new("/recipes", "es", &languages, true);
        assert!(by_session.is_active("/es/recipes"));
    }
}
