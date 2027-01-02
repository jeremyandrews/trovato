//! RSS 2.0 and Atom 1.0 feeds for gather queries.
//!
//! A gather query declares a feed in its display config
//! ([`GatherFeed`]) and gets an RSS document
//! at the path it names and an Atom document at that path's `.atom` sibling
//! ([`atom_path`]). Routes are built once at startup, the same shape
//! [`crate::routes::gather_routes::build_gather_route_router`] uses for gather
//! route aliases.
//!
//! Which feed serves which path is settled by [`plan_feeds`], gathers in
//! query id order so the outcome is the same on every start. RSS and Atom
//! paths are claimed separately: two RSS paths that derive one Atom path
//! (`/blog/feed`, `/blog/feed.xml`) are both served, sharing the Atom document
//! within one gather; across two gathers the later one is served as RSS only.
//!
//! # Why this is kernel rather than a plugin
//!
//! Feeds are a feature, and the kernel-minimality rule sends features to
//! plugins. The blocker is that a feed is a rendering of a *query result*, and
//! query execution is kernel infrastructure: `execute_query_only` applies the
//! stage filter, the access filter and the D-26 over-fetch bounds for a
//! specific viewer. Plugin space has no seam onto it — the `item-api` host
//! interface offers `query-items`, which is an unordered, unfiltered
//! `SELECT ... LIMIT 100` with no viewer, so a plugin-built feed would leak
//! whatever the access filter exists to withhold. The plugin-facing seam that
//! would fix that is plugin-contract surface, and the contract is frozen before
//! 1.0.
//!
//! The precedent is `crate::routes::sitemap`, which serves `sitemap.xml` and
//! `robots.txt` from the kernel for the same reason.
//!
//! # What a feed shows
//!
//! Whatever the viewer's own execution of the query returns. A feed URL fetched
//! by an anonymous aggregator is an anonymous execution, so it carries exactly
//! the rows an anonymous visitor would see on the query's page. Nothing about a
//! feed is cached on the server: each request runs the query as its viewer.
//!
//! # Feeds with an argument
//!
//! A feed path may carry one argument as a whole segment
//! (`/blog/author/{user}/feed.xml`), and `GatherFeed::paths` lists more
//! addresses for the same feed. The argument is bound by the gather's own
//! `display.routes` mapping with the same segment name and resolved by
//! `gather_routes::resolve_route_params`, the code the gather's page route runs, so a feed
//! and its page cannot disagree about what `/author/{user}` means. An argument
//! that names nothing is a 404. A page reached with an argument advertises the
//! feed with the same argument ([`argument_feed_links`]).
//!
//! # What an entry carries
//!
//! - an id that never changes: `urn:uuid:<item id>`, so a new URL alias does
//!   not make every reader show old posts as new;
//! - the absolute link, from `SITE_URL` and the row's URL alias;
//! - the author's display name when set, else their account name
//!   (`dc:creator`, Atom `<author>`); a login name that looks like an email is
//!   never published, a display name the account chose always is;
//! - every taxonomy term on the item (`<category>`);
//! - a plain-text summary and, unless the feed says `full_content: false`,
//!   the full text as HTML too (B664), both drawn through the `feed` lens
//!   (`docs/design/display.md`, section 3): its first field is the summary
//!   (by default the item's summary field when it has one, otherwise its body
//!   with the markup stripped, cut at a word boundary near 300 characters),
//!   the rest the content, with every address in it absolute and nothing in
//!   it that only works on the site (`for_reader`).
//!
//! An entry is drawn from its whole item, whatever columns the gather lists:
//! an item gather is fetched without its field list (`entry_query`), its
//! filters, order, size, stage, item access and field access unchanged, so
//! each row carries its type, its fields as this viewer may see them, and
//! each text's format.
//!
//! Authors and terms are loaded in one batched query each, whatever the number
//! of entries; the alias is already on the row (the gather service resolves it).
//!
//! # Escaping
//!
//! One rule, the one B123 settled for search snippets: text is extracted from
//! stored markup with `content::page_meta::plain_text` and escaped
//! exactly once ([`xml_escape`]). The only HTML a feed carries is the
//! full text, drawn by the `feed` lens's looks (the body through
//! its text format) and then either wrapped in CDATA (RSS; a `]]>` inside it
//! splits the section) or escaped once as the text of a `type="html"`
//! element (Atom).
//!
//! # Polling
//!
//! Every response carries an `ETag`, and one of content a `Last-Modified`. The `ETag` hashes
//! the entries' ids, their `changed` timestamps, links and author names, a
//! stamp for the taxonomy terms the entries carry (B172), the resolved
//! channel link, and the feed's config. `Last-Modified` is the latest of the
//! newest entry's `changed` (or `created`), the gather's own `changed` (so a
//! title, description or other config edit moves it, not only the `ETag`),
//! and, when the channel link resolves through a `url_alias` row rather than
//! a fixed path, that row's own `changed` (so repointing the link moves it
//! too). A request whose `If-None-Match` (or, with none, `If-Modified-Since`)
//! still matches is answered `304` before terms are loaded or anything is
//! rendered.
//!
//! An item's title, summary and body are not hashed directly: they can only
//! change through an edit to the item, which is the same write that bumps
//! `changed`, so `changed` already stands in for them exactly. An author's
//! account name and a term's label are edited on a different row (`users`,
//! a tag item) that an entry's `changed` knows nothing about, which is
//! what B172 fixed: the author name actually fetched for the entry goes into
//! the hash, and so does each printed term's id and label, read in one
//! batched query for the whole response before the `304` check (never one
//! per entry). A global counter such as the `Categories` cache generation
//! would have saved that query, but it moves on any tag write anywhere on the
//! install, so no feed would ever see two polls with the same `ETag` while
//! anyone edits tags; the labels themselves move only the feeds that print
//! them.
//!
//! Who is shown a field is no time of an entry either: its visibility, the roles it is
//! limited to, what those roles may do, and whether the type still has it. So the names
//! of the fields this viewer is shown of each entry go into the `ETag`, from the rows,
//! which hold no others. None of that has a time, so `Last-Modified` cannot tell of it.
//! Where the entries are of a kind whose fields are somebody's own to close, as of
//! profiles and comments (any but content), the answer has no `Last-Modified`, and
//! `If-Modified-Since` alone is always answered with the document.
//!
//! A change to what a feed carries that no stored row records, as when the
//! full text became the default (B664), moves every feed by its gather's
//! `changed`: that release's migration
//! (`migrations/*_feeds_carry_the_full_text.sql`) marks every gather with a
//! feed changed, so its `ETag` and its `Last-Modified` both move once, and a
//! reader polling with either from before the upgrade gets the new document.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::sync::Arc;

use crate::routes::routing::get;
use axum::{
    Router,
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use tower_sessions::Session;
use uuid::Uuid;

use crate::content::page_meta::plain_text;
use crate::gather::types::{GatherFeed, GatherQuery, GatherRouteParam, QueryDisplay};
use crate::models::stage::LIVE_STAGE_ID;
use crate::routes::gather::ExecuteParams;
use crate::routes::gather_routes::{RouteParamError, resolve_route_params};
use crate::routes::helpers::xml_escape;
use crate::state::AppState;

/// Largest number of entries a feed will carry, whatever its config asks for.
///
/// A feed is fetched unauthenticated and on a timer by every aggregator
/// subscribed to it, so its cost is not bounded by human patience the way a page
/// is.
const MAX_FEED_ITEMS: u32 = 200;

/// `max-age` for a feed fetched without a signed-in session.
const ANONYMOUS_MAX_AGE_SECS: u32 = 300;

/// The two documents one feed declaration serves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FeedFormat {
    Rss,
    Atom,
}

impl FeedFormat {
    fn content_type(self) -> &'static str {
        match self {
            Self::Rss => "application/rss+xml; charset=utf-8",
            Self::Atom => "application/atom+xml; charset=utf-8",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Rss => "rss",
            Self::Atom => "atom",
        }
    }
}

/// One registered feed.
#[derive(Debug, Clone)]
struct FeedConfig {
    /// Gather query to execute.
    query_id: String,
    /// RSS path, as declared (a pattern when the feed takes an argument).
    path: String,
    /// Atom path, derived from `path`; `None` when another gather serves
    /// the derived path, so this feed is served as RSS only.
    atom_path: Option<String>,
    /// Channel / feed title.
    title: String,
    /// Channel description / Atom subtitle.
    description: String,
    /// Number of entries to carry.
    items: u32,
    /// Carry the full text as HTML as well as the summary: on unless the
    /// feed says `full_content: false`.
    full_content: bool,
    /// The page the feed is a feed of: for an argument feed, the gather route
    /// with the same argument when there is one; else the query's canonical
    /// URL; else the outbound URL alias of its `/gather/{query_id}` page, when
    /// one exists; else that page itself.
    home_path: HomePath,
    /// The gather query's own `changed`, so a config edit changes the `ETag`.
    query_changed: i64,
    /// The path argument and the `display.routes` mapping that binds it.
    argument: Option<GatherRouteParam>,
}

/// Where a feed's channel link comes from.
///
/// The first two tiers are literal paths, known at registration from the
/// query's own config (an argument route or `canonical_url`), the same way
/// `display.routes` and `canonical_url` are already read once at startup
/// elsewhere in this file — editing either needs a restart to reach a running
/// feed. The third has no config to read: whether `/gather/{query_id}` has an
/// outbound alias is a fact of the `url_alias` table, resolved per request
/// (through [`crate::gather::GatherService::outbound_alias_for_gather`]'s
/// cache, so this costs no query once warm) so that an alias written after
/// startup reaches the feed without one.
#[derive(Debug, Clone)]
enum HomePath {
    /// The argument's own route, or the query's `canonical_url`.
    Fixed(String),
    /// Neither of the above: resolved at request time to the outbound alias
    /// of `/gather/{query_id}`, else that path itself.
    GatherDefault,
}

/// A feed as a template sees it, for autodiscovery link tags.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct FeedLink {
    /// Path the RSS document is served at.
    pub path: String,
    /// Path the Atom document is served at; empty when this link carries no
    /// Atom URL (the feed is served as RSS only, or another path of the same
    /// feed already advertises its Atom document).
    pub atom_path: String,
    /// Human-readable feed title.
    pub title: String,
}

/// Every declared path of a feed: `path`, then `paths`.
fn declared_paths(feed: &GatherFeed) -> impl Iterator<Item = &String> {
    std::iter::once(&feed.path).chain(feed.paths.iter())
}

/// What the feed router serves for one declared RSS path, once every
/// collision has been settled ([`plan_feeds`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedFeed {
    /// The gather the path belongs to.
    pub query_id: String,
    /// The RSS path, as declared (a pattern when the feed takes an argument).
    pub path: String,
    /// Whether the RSS path is served. `false` only when another declaration
    /// already holds the same path.
    pub served: bool,
    /// The Atom path this feed serves and advertises: its derived sibling,
    /// unless another gather derives the same one first, in which case this
    /// feed is served as RSS only and advertises no Atom URL.
    pub atom: Option<String>,
    /// Whether this declaration registers the Atom route. Paths of one gather
    /// that derive the same Atom path share one route: the first registers it.
    pub serves_atom: bool,
}

/// Every feed the router serves, settled once from the gathers at startup.
#[derive(Debug, Clone, Default)]
pub struct FeedPlan {
    feeds: Vec<PlannedFeed>,
    /// `(query_id, path)` → index into `feeds`, so a page's lookup is one
    /// hash probe per argument path.
    index: HashMap<(String, String), usize>,
    /// Every gather the plan was settled from, feed or none.
    known: HashSet<String>,
}

impl FeedPlan {
    /// Every declared path that could be registered, in registration order:
    /// gathers by query id, each gather's paths as declared.
    pub fn feeds(&self) -> &[PlannedFeed] {
        &self.feeds
    }

    /// The settled entry for `path` of gather `query_id`, if it was planned.
    pub fn get(&self, query_id: &str, path: &str) -> Option<&PlannedFeed> {
        self.index
            .get(&(query_id.to_string(), path.to_string()))
            .map(|&n| &self.feeds[n])
    }

    /// Whether gather `query_id` was among the gathers the plan was settled
    /// from.
    pub fn knows(&self, query_id: &str) -> bool {
        self.known.contains(query_id)
    }

    fn new(feeds: Vec<PlannedFeed>, known: HashSet<String>) -> Self {
        let mut index = HashMap::new();
        for (n, feed) in feeds.iter().enumerate() {
            index
                .entry((feed.query_id.clone(), feed.path.clone()))
                .or_insert(n);
        }
        Self {
            feeds,
            index,
            known,
        }
    }
}

/// One usable declared feed path, with what it registers.
struct DeclaredFeed<'a> {
    query: &'a GatherQuery,
    path: &'a String,
    atom: String,
    binding: Option<GatherRouteParam>,
    /// The RSS and Atom routes as axum sees them: two patterns that differ
    /// only in their argument's name are one route.
    path_key: String,
    atom_key: String,
}

/// Every usable path `query` declares, in declaration order. An unusable one
/// is skipped with a warning when `warn` is set: a path that is not absolute or
/// takes more than one argument, an argument the gather's `display.routes`
/// does not bind, or a path with no `.atom` sibling of its own.
fn usable_paths(query: &GatherQuery, warn: bool) -> Vec<DeclaredFeed<'_>> {
    let Some(feed) = query.display.feed.as_ref() else {
        return Vec::new();
    };
    let mut usable = Vec::new();
    for path in declared_paths(feed) {
        let argument = match path_argument(path) {
            Ok(argument) => argument,
            Err(reason) => {
                if warn {
                    tracing::warn!(
                        query_id = %query.query_id,
                        path = %path,
                        reason,
                        "skipping feed with an unusable path"
                    );
                }
                continue;
            }
        };
        let binding = match argument.as_deref() {
            None => None,
            Some(segment) => match binding_for(query, segment) {
                Some(binding) => Some(binding),
                None => {
                    if warn {
                        tracing::warn!(
                            query_id = %query.query_id,
                            path = %path,
                            segment,
                            "skipping feed whose argument no display.routes parameter binds"
                        );
                    }
                    continue;
                }
            },
        };
        let Some(atom) = atom_path(path) else {
            if warn {
                tracing::warn!(
                    query_id = %query.query_id,
                    path = %path,
                    "skipping feed whose path has no distinct .atom sibling"
                );
            }
            continue;
        };
        let route_key = |p: &str| match argument.as_deref() {
            Some(segment) => p.replace(&format!("{{{segment}}}"), "{}"),
            None => p.to_string(),
        };
        let (path_key, atom_key) = (route_key(path), route_key(&atom));
        usable.push(DeclaredFeed {
            query,
            path,
            atom,
            binding,
            path_key,
            atom_key,
        });
    }
    usable
}

/// The gathers in registration order: by query id, so which of two colliding
/// declarations wins never depends on the order the registry lists them in,
/// which changes between starts.
fn by_query_id(queries: &[GatherQuery]) -> Vec<&GatherQuery> {
    let mut sorted: Vec<&GatherQuery> = queries.iter().collect();
    sorted.sort_by(|a, b| a.query_id.cmp(&b.query_id));
    sorted
}

/// Settle which feed serves which path. Logs nothing: the router, built from
/// the same gathers, logs every path it skips ([`build_feed_router`]).
///
/// RSS and Atom paths are claimed separately, gathers in query id order:
///
/// - a declared RSS path is skipped only when that RSS path itself is
///   already held, by an earlier gather or an earlier path of the same one;
/// - an Atom path already derived by another gather is not registered again:
///   the later feed is served as RSS only and advertises no Atom URL;
/// - paths of one gather that derive the same Atom path (`/blog/feed` and
///   `/blog/feed.xml`) share one Atom route.
pub fn plan_feeds(queries: &[GatherQuery]) -> FeedPlan {
    settle(queries, false).0
}

/// [`plan_feeds`], with each served declaration beside its settled entry, and
/// logging only when `warn` is set.
fn settle(queries: &[GatherQuery], warn: bool) -> (FeedPlan, Vec<(DeclaredFeed<'_>, PlannedFeed)>) {
    // Route key → the gather holding it, and whether as its Atom path.
    let mut taken: HashMap<String, (&str, FeedFormat)> = HashMap::new();
    let mut feeds = Vec::new();
    let mut declared = Vec::new();

    for query in by_query_id(queries) {
        for feed in usable_paths(query, warn) {
            let query_id = query.query_id.as_str();
            if let Some((holder, _)) = taken.get(&feed.path_key) {
                if warn {
                    tracing::warn!(
                        query_id,
                        path = %feed.path,
                        served_by = %holder,
                        "skipping feed path already served by gather {holder}; \
                         rename one of the two"
                    );
                }
                feeds.push(PlannedFeed {
                    query_id: query_id.to_string(),
                    path: feed.path.clone(),
                    served: false,
                    atom: None,
                    serves_atom: false,
                });
                continue;
            }
            taken.insert(feed.path_key.clone(), (query_id, FeedFormat::Rss));

            let (atom, serves_atom) = match taken.get(&feed.atom_key) {
                None => {
                    taken.insert(feed.atom_key.clone(), (query_id, FeedFormat::Atom));
                    (Some(feed.atom.clone()), true)
                }
                Some((holder, FeedFormat::Atom)) if *holder == query_id => {
                    (Some(feed.atom.clone()), false)
                }
                Some((holder, _)) => {
                    if warn {
                        tracing::warn!(
                            query_id,
                            path = %feed.path,
                            atom_path = %feed.atom,
                            served_by = %holder,
                            "serving feed as RSS only: its Atom path is already served by \
                             gather {holder}; rename one of the two paths"
                        );
                    }
                    (None, false)
                }
            };
            let planned = PlannedFeed {
                query_id: query_id.to_string(),
                path: feed.path.clone(),
                served: true,
                atom,
                serves_atom,
            };
            feeds.push(planned.clone());
            declared.push((feed, planned));
        }
    }

    let known = queries.iter().map(|q| q.query_id.clone()).collect();
    (FeedPlan::new(feeds, known), declared)
}

/// Why `display`'s feed cannot be saved as gather `query_id` beside `others`:
/// one message per declared path whose RSS path, or derived Atom path, another
/// gather's feed already declares or derives, naming that gather and the path.
///
/// Paths of the same gather that derive one Atom path are not a collision:
/// they share it. `others` may include `query_id` itself (the stored copy of
/// the gather being saved); it is ignored.
pub fn feed_path_conflicts(
    query_id: &str,
    display: &QueryDisplay,
    others: &[GatherQuery],
) -> Vec<String> {
    feed_path_collisions(query_id, display, others)
        .iter()
        .map(|collision| collision.message(""))
        .collect()
}

/// How one of a gather's feed paths collides with another gather's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FeedPathClash {
    /// The other gather's feed declares the same RSS path.
    SamePath,
    /// Both paths derive the Atom path `atom`; the other's RSS path is
    /// `theirs`.
    SameAtom {
        /// The Atom path both derive.
        atom: String,
        /// The other gather's RSS path.
        theirs: String,
    },
    /// One gather's RSS path is the other's Atom path; the other's RSS path
    /// is `theirs`.
    Crossed {
        /// The other gather's RSS path.
        theirs: String,
    },
}

/// One collision [`feed_path_collisions`] found: which of the saved gather's
/// feed paths, against which other gather, and how.
#[derive(Debug, Clone)]
pub struct FeedPathCollision<'a> {
    /// The gather already holding the path.
    pub other: &'a GatherQuery,
    /// The saved gather's feed path that collides.
    pub path: String,
    /// How it collides.
    pub clash: FeedPathClash,
}

impl FeedPathCollision<'_> {
    /// The refusal, with `place` written after the other gather's name
    /// (`" on this site"`, `" on site 'x'"`, or empty for a shared gather,
    /// whose message reads as it always has).
    pub fn message(&self, place: &str) -> String {
        let (path, other) = (&self.path, &self.other.query_id);
        match &self.clash {
            FeedPathClash::SamePath => format!(
                "Feed path {path} is already the feed path of gather '{other}'{place}. Rename \
                 one of the two."
            ),
            FeedPathClash::SameAtom { atom, theirs } => format!(
                "Feed path {path} gives the Atom path {atom}, which gather '{other}'{place} \
                 already gives from its feed path {theirs}. Rename one of the two paths."
            ),
            FeedPathClash::Crossed { theirs } if place.is_empty() => format!(
                "Feed path {path} collides with gather '{other}''s feed path {theirs}. Rename \
                 one of the two."
            ),
            FeedPathClash::Crossed { theirs } => format!(
                "Feed path {path} collides with the feed path {theirs} of gather \
                 '{other}'{place}. Rename one of the two."
            ),
        }
    }
}

/// The collisions behind [`feed_path_conflicts`], each once, in the other
/// gathers' query id order: what a caller that says where each other gather
/// lives formats itself.
pub fn feed_path_collisions<'a>(
    query_id: &str,
    display: &QueryDisplay,
    others: impl IntoIterator<Item = &'a GatherQuery>,
) -> Vec<FeedPathCollision<'a>> {
    if display.feed.is_none() {
        return Vec::new();
    }
    let candidate = GatherQuery {
        query_id: query_id.to_string(),
        label: String::new(),
        description: None,
        definition: Default::default(),
        display: display.clone(),
        plugin: String::new(),
        created: 0,
        changed: 0,
    };
    let own = usable_paths(&candidate, false);
    if own.is_empty() {
        return Vec::new();
    }

    let mut sorted: Vec<&GatherQuery> = others.into_iter().collect();
    sorted.sort_by(|a, b| a.query_id.cmp(&b.query_id));
    let mut collisions: Vec<FeedPathCollision<'a>> = Vec::new();
    for other in sorted {
        if other.query_id == query_id {
            continue;
        }
        for theirs in usable_paths(other, false) {
            for mine in &own {
                let clash = if overlap(&mine.path_key, &theirs.path_key) {
                    FeedPathClash::SamePath
                } else if overlap(&mine.atom_key, &theirs.atom_key) {
                    FeedPathClash::SameAtom {
                        atom: mine.atom.clone(),
                        theirs: theirs.path.clone(),
                    }
                } else if overlap(&mine.path_key, &theirs.atom_key)
                    || overlap(&mine.atom_key, &theirs.path_key)
                {
                    FeedPathClash::Crossed {
                        theirs: theirs.path.clone(),
                    }
                } else {
                    continue;
                };
                // One gather's two paths can meet another's the same way.
                if !collisions.iter().any(|c| {
                    c.other.query_id == other.query_id && c.path == *mine.path && c.clash == clash
                }) {
                    collisions.push(FeedPathCollision {
                        other,
                        path: mine.path.clone(),
                        clash,
                    });
                }
            }
        }
    }
    collisions
}

/// Whether two route keys can answer one URL: the same number of segments,
/// each equal or an argument (`{}`) on either side. `/author/{}/feed.atom` and
/// `/author/alice/feed.atom` overlap: axum sends Alice's address to the literal
/// route, so the argument feed would advertise another gather's document there.
fn overlap(a: &str, b: &str) -> bool {
    let (a, b): (Vec<&str>, Vec<&str>) = (a.split('/').collect(), b.split('/').collect());
    a.len() == b.len()
        && a.iter()
            .zip(&b)
            .all(|(x, y)| x == y || *x == "{}" || *y == "{}")
}

/// Every feed declared by a gather query that takes no argument, for the
/// `<link rel="alternate">` tags on every page. A feed with an argument is
/// advertised only on the page showing the same argument
/// ([`argument_feed_links`]).
///
/// Only what the router serves ([`plan_feeds`]): a skipped path is not
/// advertised, and an Atom URL appears once, on the path that registers it,
/// never on a feed served as RSS only. Sorted by path so the head is stable
/// between restarts rather than following registry iteration order.
pub fn feed_links(queries: &[GatherQuery]) -> Vec<FeedLink> {
    feed_links_in(&settle(queries, false).0, queries)
}

/// [`feed_links`] from an already settled plan.
pub fn feed_links_in(plan: &FeedPlan, queries: &[GatherQuery]) -> Vec<FeedLink> {
    let titles: HashMap<&str, String> = queries
        .iter()
        .map(|query| (query.query_id.as_str(), feed_title(query)))
        .collect();
    let mut links: Vec<FeedLink> = plan
        .feeds()
        .iter()
        .filter(|feed| feed.served && matches!(path_argument(&feed.path), Ok(None)))
        .map(|feed| FeedLink {
            path: feed.path.clone(),
            atom_path: if feed.serves_atom {
                feed.atom.clone().unwrap_or_default()
            } else {
                String::new()
            },
            title: titles
                .get(feed.query_id.as_str())
                .cloned()
                .unwrap_or_default(),
        })
        .collect();
    links.sort_by(|a, b| a.path.cmp(&b.path));
    links.dedup_by(|a, b| a.path == b.path);
    links
}

/// The feeds of `query` that take one of the arguments a page of the same
/// gather was reached with, filled in with the page's values: what
/// `/blog/author/jeremy` advertises is `/blog/author/jeremy/feed.xml`.
///
/// `segments` are the page route's raw path segments, before resolution, which
/// is what the feed's own path takes. Settled as if `query` were the only
/// gather; a page uses [`argument_feed_links_in`] with the plan the router was
/// built from.
pub fn argument_feed_links(
    query: &GatherQuery,
    segments: &HashMap<String, String>,
) -> Vec<FeedLink> {
    argument_feed_links_in(
        &settle(std::slice::from_ref(query), false).0,
        query,
        segments,
    )
}

/// [`argument_feed_links`] against `plan`, the plan the router was built
/// from: only what the router serves is advertised. A path the router skipped
/// is not, a feed served as RSS only advertises no Atom URL, and a path a
/// gather the plan knows has declared since startup (not served until the
/// next restart) is not advertised either. A gather registered since startup,
/// which the plan never saw, is settled on its own.
pub fn argument_feed_links_in(
    plan: &FeedPlan,
    query: &GatherQuery,
    segments: &HashMap<String, String>,
) -> Vec<FeedLink> {
    let Some(feed) = query.display.feed.as_ref() else {
        return Vec::new();
    };
    let alone;
    let plan = if plan.knows(&query.query_id) {
        plan
    } else {
        alone = settle(std::slice::from_ref(query), false).0;
        &alone
    };
    let title = feed_title(query);
    declared_paths(feed)
        .filter_map(|path| {
            let segment = path_argument(path).ok()??;
            let value = segments.get(&segment)?;
            binding_for(query, &segment)?;
            let planned = plan.get(&query.query_id, path)?;
            if !planned.served {
                return None;
            }
            let atom = if planned.serves_atom {
                planned
                    .atom
                    .as_deref()
                    .map(|atom| fill(atom, &segment, value))
                    .unwrap_or_default()
            } else {
                String::new()
            };
            Some(FeedLink {
                path: fill(path, &segment, value),
                atom_path: atom,
                title: argument_title(&title, value),
            })
        })
        .collect()
}

/// The Atom sibling of an RSS feed path: the last segment's extension replaced
/// by `.atom`, or `.atom` appended when it has none.
///
/// `/rss/blog.xml` → `/rss/blog.atom`, `/blog/feed` → `/blog/feed.atom`. Derived
/// rather than declared so that every feed gets Atom with no config change and
/// no second path to keep unique; `None` for a path already ending in `.atom`,
/// which has no sibling distinct from itself.
pub fn atom_path(path: &str) -> Option<String> {
    let (dir, last) = path.rsplit_once('/')?;
    if last.contains('{') || last.contains('}') {
        return None;
    }
    let stem = match last.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => {
            if ext == "atom" {
                return None;
            }
            stem
        }
        _ => last,
    };
    if stem.is_empty() {
        return None;
    }
    Some(format!("{dir}/{stem}.atom"))
}

/// The argument a feed path takes, if any.
///
/// A feed path is absolute and may carry at most one argument, `{name}`, as a
/// whole segment that is not the last: the last segment names the document
/// and gives the Atom sibling. `Err` is a path that cannot be registered.
fn path_argument(path: &str) -> Result<Option<String>, &'static str> {
    if !path.starts_with('/') {
        return Err("a feed path must be absolute");
    }
    let segments: Vec<&str> = path.split('/').skip(1).collect();
    let mut argument = None;
    for (n, segment) in segments.iter().enumerate() {
        if !segment.contains('{') && !segment.contains('}') {
            continue;
        }
        let name = segment
            .strip_prefix('{')
            .and_then(|s| s.strip_suffix('}'))
            .filter(|name| {
                !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            })
            .ok_or("a feed path argument must be a whole segment, {name}")?;
        if n + 1 == segments.len() {
            return Err("a feed path argument cannot be its last segment");
        }
        if argument.replace(name.to_string()).is_some() {
            return Err("a feed path takes at most one argument");
        }
    }
    Ok(argument)
}

/// The `display.routes` parameter mapping that binds `segment`: the same
/// binding the gather's page route applies to it.
fn binding_for(query: &GatherQuery, segment: &str) -> Option<GatherRouteParam> {
    query
        .display
        .routes
        .iter()
        .flat_map(|route| route.params.iter())
        .find(|param| param.segment == segment)
        .cloned()
}

/// The page an argument feed is a feed of: the gather route taking just that
/// argument, when the gather has one.
fn argument_home_path(query: &GatherQuery, segment: &str) -> Option<String> {
    query
        .display
        .routes
        .iter()
        .find(|route| route.params.len() == 1 && route.params[0].segment == segment)
        .map(|route| route.path.clone())
}

/// `pattern` with `{segment}` replaced by `value`, percent-encoded.
fn fill(pattern: &str, segment: &str, value: &str) -> String {
    pattern.replace(&format!("{{{segment}}}"), &urlencoding::encode(value))
}

/// The title of a feed narrowed by an argument.
fn argument_title(title: &str, value: &str) -> String {
    format!("{title}: {value}")
}

/// Build a router serving every gather query that declares a feed.
///
/// Called once at startup after gather queries are loaded. Which feed serves
/// which path is settled by [`plan_feeds`], gathers in query id order, so the
/// outcome is the same on every start whatever order `queries` comes in. A
/// declaration that cannot be served is skipped with a warning naming its
/// gather and path rather than registered: axum panics on a route conflict,
/// and a config entity must not be able to take the process down by declaring
/// a duplicate.
pub fn build_feed_router(queries: &[GatherQuery]) -> Router<AppState> {
    let mut router = Router::new();

    for (feed, planned) in settle(queries, true).1 {
        let query = feed.query;
        let canonical = query
            .display
            .canonical_url
            .clone()
            .filter(|p| p.starts_with('/'));
        let home_path = feed
            .binding
            .as_ref()
            .and_then(|binding| argument_home_path(query, &binding.segment))
            .or(canonical)
            .map(HomePath::Fixed)
            .unwrap_or(HomePath::GatherDefault);
        let Some(declared) = query.display.feed.as_ref() else {
            continue;
        };

        let config = Arc::new(FeedConfig {
            query_id: query.query_id.clone(),
            path: feed.path.clone(),
            atom_path: planned.atom.clone(),
            title: feed_title(query),
            description: declared
                .description
                .clone()
                .or_else(|| query.description.clone())
                .unwrap_or_default(),
            items: declared.items.clamp(1, MAX_FEED_ITEMS),
            full_content: declared.full_content,
            home_path,
            query_changed: query.changed,
            argument: feed.binding.clone(),
        });

        tracing::info!(
            query_id = %query.query_id,
            path = %feed.path,
            atom_path = planned.atom.as_deref().unwrap_or("(none)"),
            "registering feed"
        );

        let mut routes = vec![(feed.path.as_str(), FeedFormat::Rss)];
        if planned.serves_atom {
            routes.push((feed.atom.as_str(), FeedFormat::Atom));
        }
        for (route_path, format) in routes {
            let config = Arc::clone(&config);
            router = if config.argument.is_some() {
                router.route(
                    route_path,
                    get(
                        move |state: State<AppState>,
                              session: Session,
                              headers: HeaderMap,
                              Path(segments): Path<HashMap<String, String>>| {
                            let config = Arc::clone(&config);
                            async move {
                                serve_feed(state, session, headers, &config, format, segments)
                                    .await
                            }
                        },
                    ),
                )
            } else {
                router.route(
                    route_path,
                    get(
                        move |state: State<AppState>, session: Session, headers: HeaderMap| {
                            let config = Arc::clone(&config);
                            async move {
                                serve_feed(state, session, headers, &config, format, HashMap::new())
                                    .await
                            }
                        },
                    ),
                )
            };
        }
    }

    router
}

/// Whether a feed path can be registered: absolute, at most one argument.
#[cfg(test)]
fn is_valid_feed_path(path: &str) -> bool {
    path_argument(path).is_ok()
}

/// The feed's title: its own, else the query's label.
fn feed_title(query: &GatherQuery) -> String {
    query
        .display
        .feed
        .as_ref()
        .and_then(|f| f.title.clone())
        .unwrap_or_else(|| query.label.clone())
}

/// The gather as its feed fetches it. An item gather that lists its columns
/// is fetched without them, as a page drawn through a lens fetches it
/// (`crate::display::spread::fetched`): each entry is drawn from its whole
/// item, its type, fields and text format, so it does not depend on which
/// columns the gather lists (B664). Its includes go too, since no entry
/// prints them. Filters, sorts, the size, the stage and item and field
/// access are the gather's own. A gather over another table, over a record
/// type, or with a summary clause (grouped, aggregated or distinct rows) is
/// fetched as it is.
fn entry_query(mut query: GatherQuery) -> GatherQuery {
    if crate::display::spread::rows_are_items(&query)
        && query.definition.record_type.is_none()
        && !query.definition.fields.is_empty()
    {
        query.definition.fields.clear();
        query.definition.includes.clear();
    }
    query
}

/// Elements a feed reader has no use for: what only works on the site
/// (scripts, forms and their controls, inert templates) or styles the page
/// around it. Removed from an entry's content with what they hold.
const SITE_ONLY_ELEMENTS: &str =
    "script, style, form, button, input, select, textarea, template, noscript, link, meta";

/// An entry's HTML as a feed reader can use it, outside the site.
///
/// Every address in it (`href`, `src`, `poster`, each `srcset` candidate) is
/// made absolute against the entry's own `link`, which is built from the
/// site's address: `/files/a.png` and `#notes` mean the same in a reader as on
/// the item page. Markup that only works on the site
/// ([`SITE_ONLY_ELEMENTS`]), event handler attributes and `javascript:`
/// links are removed, so nothing in the content runs or submits anything
/// from a reader. The text format has already sanitized the content as the
/// item page shows it; this changes nothing a visitor reads.
///
/// Content that cannot be rewritten (lol_html refuses it) is dropped rather
/// than sent with its relative addresses: the entry keeps its summary.
fn for_reader(html: &str, link: &str) -> Option<String> {
    use lol_html::{RewriteStrSettings, element, rewrite_str};

    let base = url::Url::parse(link).ok()?;
    let absolute = |value: &str| -> Option<String> {
        let value = value.trim();
        if value.is_empty() {
            return None;
        }
        base.join(value).ok().map(String::from)
    };
    let srcset = |value: &str| -> String {
        srcset_candidates(value)
            .into_iter()
            .map(|(address, descriptor)| {
                let address = absolute(address).unwrap_or_else(|| address.to_string());
                match descriptor {
                    "" => address,
                    descriptor => format!("{address} {descriptor}"),
                }
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    rewrite_str(
        html,
        RewriteStrSettings {
            element_content_handlers: vec![
                element!(SITE_ONLY_ELEMENTS, |el| {
                    el.remove();
                    Ok(())
                }),
                element!("*", |el| {
                    let handlers: Vec<String> = el
                        .attributes()
                        .iter()
                        .map(|a| a.name())
                        .filter(|name| name.starts_with("on"))
                        .collect();
                    for name in handlers {
                        el.remove_attribute(&name);
                    }
                    for name in ["href", "src", "poster"] {
                        let Some(value) = el.get_attribute(name) else {
                            continue;
                        };
                        if value
                            .trim()
                            .get(..11)
                            .is_some_and(|scheme| scheme.eq_ignore_ascii_case("javascript:"))
                        {
                            el.remove_attribute(name);
                        } else if let Some(address) = absolute(&value) {
                            el.set_attribute(name, &address)?;
                        }
                    }
                    if let Some(value) = el.get_attribute("srcset") {
                        el.set_attribute("srcset", &srcset(&value))?;
                    }
                    Ok(())
                }),
            ],
            ..RewriteStrSettings::default()
        },
    )
    .ok()
}

/// The candidates of a `srcset`, each its address and its descriptor (`""`
/// when it has none), read as the HTML standard reads them: an address runs to
/// the next white space and may hold commas (`/a.jpg?crop=1,2 2x`); commas at
/// its end end the candidate; otherwise its descriptor runs to the next comma
/// outside parentheses.
fn srcset_candidates(value: &str) -> Vec<(&str, &str)> {
    let mut candidates = Vec::new();
    let mut rest = value;
    loop {
        rest = rest.trim_start_matches(|c: char| c.is_ascii_whitespace() || c == ',');
        if rest.is_empty() {
            return candidates;
        }
        let end = rest
            .find(|c: char| c.is_ascii_whitespace())
            .unwrap_or(rest.len());
        let (address, after) = rest.split_at(end);
        rest = after;
        if address.ends_with(',') {
            candidates.push((address.trim_end_matches(','), ""));
            continue;
        }
        let mut depth = 0usize;
        let stop = rest
            .char_indices()
            .find(|&(_, c)| {
                match c {
                    '(' => depth += 1,
                    ')' => depth = depth.saturating_sub(1),
                    ',' if depth == 0 => return true,
                    _ => {}
                }
                false
            })
            .map_or(rest.len(), |(i, _)| i);
        let (descriptor, after) = rest.split_at(stop);
        candidates.push((address, descriptor.trim()));
        rest = after;
    }
}

/// The most stored item data, in bytes, one full text response is drawn
/// from. A feed whose newest posts are larger carries fewer entries, the
/// newest first and always at least one, rather than cutting any short:
/// every copy a response makes of its posts (drawn, made readable, escaped
/// into the document) stays near this size whatever the posts weigh.
const MAX_FULL_TEXT_BYTES: usize = 8 * 1024 * 1024;

/// How many of `rows`, from the first, fit in `budget` bytes of stored
/// data (the length of every string a row holds, its fields included);
/// never fewer than one of a non-empty list.
fn rows_within(rows: &[&serde_json::Value], budget: usize) -> usize {
    fn weight(value: &serde_json::Value) -> usize {
        match value {
            serde_json::Value::String(s) => s.len(),
            serde_json::Value::Array(values) => values.iter().map(weight).sum(),
            serde_json::Value::Object(map) => map.iter().map(|(k, v)| k.len() + weight(v)).sum(),
            _ => 8,
        }
    }
    let mut total = 0usize;
    rows.iter()
        .position(|row| {
            total = total.saturating_add(weight(row));
            total > budget
        })
        .map_or(rows.len(), |over| over.max(1))
}

/// Execute the query as this viewer and render the result as RSS or Atom.
///
/// `segments` are the request's path arguments, empty for a feed that takes
/// none.
async fn serve_feed(
    State(state): State<AppState>,
    session: Session,
    headers: HeaderMap,
    config: &FeedConfig,
    format: FeedFormat,
    segments: HashMap<String, String>,
) -> Response {
    let viewer = crate::routes::item::get_user_context(&session, &state).await;
    // The argument, resolved by the same code the gather's page route uses:
    // an unknown tag or author is a 404, not an empty feed, and so is a tag
    // of a vocabulary this viewer may not read.
    let (url_args, raw_value) = match &config.argument {
        None => (HashMap::new(), None),
        Some(binding) => {
            match resolve_route_params(&state, &viewer, std::slice::from_ref(binding), &segments)
                .await
            {
                Ok(resolved) => (resolved, segments.get(&binding.segment).cloned()),
                Err(RouteParamError::NotFound) => {
                    return (StatusCode::NOT_FOUND, "Feed not found").into_response();
                }
                Err(RouteParamError::Failed) => {
                    return (StatusCode::INTERNAL_SERVER_ERROR, "Failed to build feed")
                        .into_response();
                }
            }
        }
    };
    let filled = |pattern: &str| match (&config.argument, &raw_value) {
        (Some(binding), Some(value)) => fill(pattern, &binding.segment, value),
        _ => pattern.to_string(),
    };

    // A signed-in viewer's feed is that viewer's execution of the query, so no
    // shared cache may keep it; an anonymous one is the same for every
    // anonymous reader.
    let cache_control = if viewer.authenticated {
        "private, no-cache".to_string()
    } else {
        format!("public, max-age={ANONYMOUS_MAX_AGE_SECS}")
    };

    let Some(stored) = state.gather().get_query(&config.query_id) else {
        tracing::error!(query_id = %config.query_id, "the feed's gather query is gone");
        return (StatusCode::INTERNAL_SERVER_ERROR, "Failed to build feed").into_response();
    };
    // The gather's own item type, for rows that do not carry theirs: what
    // the `feed` lens is resolved for, and what its version is read for.
    let item_type = stored.definition.item_type.clone();
    let of_content =
        (stored.definition.kinds.iter()).all(|k| k == crate::content::kind::CONTENT_KIND);
    let params = ExecuteParams::new(1, LIVE_STAGE_ID.to_string(), url_args);
    let mut result = match crate::routes::gather::execute_gather_only(
        &state,
        entry_query(stored),
        params,
        None,
        viewer.clone(),
        // The feed's own size, not the page's: `items: 20` on a gather that
        // shows ten a page used to carry ten.
        Some(config.items),
        None,
    )
    .await
    {
        Ok(result) => result,
        // An aggregator has no login page to be sent to: a feed of a gather the
        // viewer may not run is simply refused.
        Err(e) if e.downcast_ref::<crate::gather::GatherDenied>().is_some() => {
            return (StatusCode::FORBIDDEN, "Access denied").into_response();
        }
        Err(e) => {
            tracing::error!(
                query_id = %config.query_id,
                error = %e,
                "failed to execute gather query for feed"
            );
            return (StatusCode::INTERNAL_SERVER_ERROR, "Failed to build feed").into_response();
        }
    };

    // A passed-through argument is not looked up, so the only sign that it
    // names nothing is that nothing matched it. That is a 404 too: an
    // aggregator subscribed to a typo should be told, not fed an empty feed.
    if config
        .argument
        .as_ref()
        .is_some_and(|b| b.tag_category.is_none() && !b.user)
        && result.items.is_empty()
    {
        return (StatusCode::NOT_FOUND, "Feed not found").into_response();
    }

    // The site's own address (hosted tenancy part 5), `SITE_URL` on a single
    // site; never the request's `Host`.
    let site_url = state.base_url().into_owned();
    // An entry is its row's own item: its link, guid, author, dates and text are
    // read by this id, with no access check of their own, so a gather field
    // called `id` must not name another.
    for (row, id) in result.items.iter_mut().zip(&result.item_ids) {
        if let Some(shown) = row.get_mut("id") {
            *shown = serde_json::Value::String(id.to_string());
        }
    }
    let mut rows: Vec<&serde_json::Value> =
        result.items.iter().take(config.items as usize).collect();
    if config.full_content {
        rows.truncate(rows_within(&rows, MAX_FULL_TEXT_BYTES));
    }
    let item_ids: Vec<Uuid> = rows.iter().filter_map(|row| row_uuid(row)).collect();
    let meta = load_entry_meta(&state, &item_ids).await;
    // The labels the document prints, in one query for the whole response:
    // they go into the validators (see "Polling" above), so they are read
    // before a `304`, not after.
    let term_ids: Vec<Uuid> = {
        let mut seen = HashSet::new();
        rows.iter()
            .flat_map(|row| row_term_ids(row))
            .filter(|id| seen.insert(*id))
            .collect()
    };
    let terms = load_term_labels(&state, &viewer, &term_ids).await;

    let rss_path = filled(&config.path);
    // Resolved before the validators, not after: the channel link is part of
    // the document, so an alias write that changes it must change the ETag
    // and, through `home_path_changed`, `Last-Modified`.
    let (home_path, home_path_changed) = resolve_home_path(&state, config, &filled).await;
    let validators = Validators::compute(
        config,
        format,
        &site_url,
        &rss_path,
        &home_path,
        home_path_changed,
        &rows,
        &meta,
        &terms,
    )
    .with_lens_versions(&feed_lens_versions(item_type.as_deref(), &rows))
    .with_shown_fields(
        &shown_fields(&state, item_type.as_deref(), &rows),
        of_content,
    );
    let cache_headers = validators.headers(&cache_control);
    if validators.matches(&headers) {
        return (StatusCode::NOT_MODIFIED, cache_headers).into_response();
    }

    // Each entry's text, drawn through the `feed` lens (the first field its
    // summary, the rest its content), with one batched load for the whole
    // document. The rows went through the field access filter in the gather
    // service, so a field this viewer may not see is in neither.
    let texts = entry_texts(
        &state,
        &viewer,
        &rows,
        item_type.as_deref(),
        config.full_content,
    )
    .await;
    let entries: Vec<Entry> = rows
        .iter()
        .map(|row| {
            let text = row_uuid(row)
                .and_then(|id| texts.get(&id).cloned())
                .unwrap_or_default();
            Entry::from_row(row, &site_url, &meta, &terms, text)
        })
        .collect();

    let title = match &raw_value {
        Some(value) => argument_title(&config.title, value),
        None => config.title.clone(),
    };
    let channel = Channel {
        title: &title,
        description: &config.description,
        home_url: format!("{site_url}{home_path}"),
        rss_url: format!("{site_url}{rss_path}"),
        atom_url: config
            .atom_path
            .as_deref()
            .map(|atom| format!("{site_url}{}", filled(atom)))
            .unwrap_or_default(),
        updated: validators.last_modified.unwrap_or(config.query_changed),
    };

    let body = match format {
        FeedFormat::Rss => render_rss(&channel, &entries),
        FeedFormat::Atom => render_atom(&channel, &entries),
    };

    let mut response = (StatusCode::OK, cache_headers, body).into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(format.content_type()),
    );
    response
}

/// The feed's channel link: `config.home_path`, filled with the request's
/// argument when it has a literal pattern, else the outbound URL alias of
/// `/gather/{query_id}` (cached — see
/// [`crate::gather::GatherService::outbound_alias_for_gather`]), else that
/// path itself.
///
/// Also the alias row's own `changed`, when the link came from one: a
/// `Fixed` link is part of the gather's own config (an argument route or
/// `canonical_url`), so editing it already moves `config.query_changed`, and
/// no separate time is needed.
async fn resolve_home_path(
    state: &AppState,
    config: &FeedConfig,
    filled: &impl Fn(&str) -> String,
) -> (String, Option<i64>) {
    match &config.home_path {
        HomePath::Fixed(pattern) => (filled(pattern), None),
        HomePath::GatherDefault => match state
            .gather()
            .outbound_alias_for_gather(&config.query_id)
            .await
        {
            Some((alias, changed)) => (alias, Some(changed)),
            None => (format!("/gather/{}", config.query_id), None),
        },
    }
}

/// What the feed needs from the `item` table for each entry: what the row may
/// not carry (a query with an explicit field list need not select `changed`),
/// and the author's name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct EntryMeta {
    changed: i64,
    author: Option<String>,
}

/// One row of [`load_entry_meta`]'s query: an item's id, `changed`, and its
/// author's display name and login name, loaded separately so only the
/// login name is ever checked for looking like an email address.
#[derive(sqlx::FromRow)]
struct EntryMetaRow {
    id: Uuid,
    changed: i64,
    display_name: Option<String>,
    name: Option<String>,
}

/// Load `changed` and the author's name for every entry, in one query.
///
/// Only ids the viewer's own execution of the query returned are asked about,
/// and only columns the item page shows anyone who can see the item.
async fn load_entry_meta(state: &AppState, ids: &[Uuid]) -> HashMap<Uuid, EntryMeta> {
    if ids.is_empty() {
        return HashMap::new();
    }
    let rows: Result<Vec<EntryMetaRow>, _> = sqlx::query_as(
        "SELECT i.id, i.changed, NULLIF(btrim(u.display_name), '') AS display_name, u.name \
         FROM item i LEFT JOIN users u ON u.id = i.author_id \
         WHERE i.id = ANY($1)",
    )
    .bind(ids)
    .fetch_all(state.db())
    .await;
    match rows {
        Ok(rows) => rows
            .into_iter()
            .map(|row| {
                (
                    row.id,
                    EntryMeta {
                        changed: row.changed,
                        author: author_name(row.display_name.as_deref(), row.name.as_deref()),
                    },
                )
            })
            .collect(),
        Err(e) => {
            // A feed without authors is worth more than no feed.
            tracing::warn!(error = %e, "failed to load authors for feed");
            HashMap::new()
        }
    }
}

/// The name to publish for an author: the display name when the account set
/// one, as is, since the account chose it deliberately; otherwise the login
/// name, unless it is empty or an email address, which a feed must never
/// carry as a name nobody chose for that purpose.
fn author_name(display_name: Option<&str>, name: Option<&str>) -> Option<String> {
    if let Some(display_name) = display_name {
        return Some(display_name.to_string());
    }
    let name = name.unwrap_or("").trim();
    if name.is_empty() || name.contains('@') {
        None
    } else {
        Some(name.to_string())
    }
}

/// The labels of the category terms `ids` name that `viewer` may read, in one
/// query: a tag of the feed's own site, or a workflow stage, whose category the
/// owned vocabulary read rule shows them, as everywhere a term is printed
/// ([`crate::display::listing::load_terms`]). Any text of a row that is a UUID is
/// asked for, so an id may name anything.
async fn load_term_labels(
    state: &AppState,
    viewer: &crate::tap::UserContext,
    ids: &[Uuid],
) -> HashMap<Uuid, String> {
    if ids.is_empty() {
        return HashMap::new();
    }
    crate::content::owned_vocabulary::visible_labels(state, viewer, ids)
        .await
        .unwrap_or_else(|e| {
            tracing::warn!(error = %e, "failed to load terms for feed");
            HashMap::new()
        })
}

/// The row's item id, whatever JSON shape the query's field config produced.
fn row_id(row: &serde_json::Value) -> Option<String> {
    match row.get("id")? {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Null => None,
        other => Some(other.to_string()),
    }
}

fn row_uuid(row: &serde_json::Value) -> Option<Uuid> {
    row_id(row).and_then(|id| Uuid::parse_str(&id).ok())
}

/// Every uuid a row's field values hold, as candidates for taxonomy terms.
///
/// Term references are stored as uuid strings, one or a list, under whatever
/// name the content type gave the field. Every candidate goes to
/// [`load_term_labels`], which keeps only the ones that are terms, so a
/// reference to another item is not mistaken for one. Only the fields the
/// gather returned to this viewer are read, so a field the field-access seam
/// withheld cannot leak its terms here.
fn row_term_ids(row: &serde_json::Value) -> Vec<Uuid> {
    let mut ids = Vec::new();
    let mut push = |value: &serde_json::Value| {
        let mut one = |v: &serde_json::Value| {
            let s = v
                .as_str()
                .or_else(|| v.get("target_id").and_then(|t| t.as_str()));
            if let Some(id) = s.and_then(|s| Uuid::parse_str(s).ok())
                && !ids.contains(&id)
            {
                ids.push(id);
            }
        };
        match value {
            serde_json::Value::Array(values) => values.iter().for_each(&mut one),
            other => one(other),
        }
    };
    if let Some(fields) = row.get("fields").and_then(|f| f.as_object()) {
        fields.values().for_each(&mut push);
    }
    if let Some(object) = row.as_object() {
        object
            .iter()
            .filter(|(key, _)| key.starts_with("field_"))
            .for_each(|(_, value)| push(value));
    }
    ids
}

/// One feed entry, format-neutral.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    /// `urn:uuid:<item id>`: never changes for the life of the item.
    id: String,
    title: String,
    /// Absolute URL of the item's page.
    link: String,
    /// Plain text.
    summary: String,
    /// HTML, rendered through the body's text format, with `full_content`.
    content_html: Option<String>,
    published: Option<i64>,
    updated: Option<i64>,
    author: Option<String>,
    categories: Vec<String>,
}

impl Entry {
    fn from_row(
        row: &serde_json::Value,
        site_url: &str,
        meta: &HashMap<Uuid, EntryMeta>,
        terms: &HashMap<Uuid, String>,
        text: EntryText,
    ) -> Self {
        let title = row
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or("Untitled")
            .to_string();

        let raw_id = row_id(row);
        let uuid = raw_id.as_deref().and_then(|id| Uuid::parse_str(id).ok());

        // `url` is the item's alias, resolved by the gather service for the
        // whole result set, or `/item/{id}`.
        let path = row
            .get("url")
            .and_then(|v| v.as_str())
            .filter(|p| p.starts_with('/'))
            .map(str::to_string)
            .or_else(|| raw_id.as_ref().map(|id| format!("/item/{id}")));
        let link = path
            .map(|p| format!("{site_url}{p}"))
            .unwrap_or_else(|| site_url.to_string());

        let id = match uuid {
            Some(uuid) => format!("urn:uuid:{uuid}"),
            None => link.clone(),
        };

        let item_meta = uuid.and_then(|u| meta.get(&u));
        let created = row.get("created").and_then(|v| v.as_i64());
        let updated = item_meta
            .map(|m| m.changed)
            .or_else(|| row.get("changed").and_then(|v| v.as_i64()))
            .or(created);

        let categories = row_term_ids(row)
            .iter()
            .filter_map(|id| terms.get(id).cloned())
            .collect();
        // Read outside the site: its addresses absolute, against the entry's
        // own link, and nothing in it that only works on the site.
        let content_html = text.content_html.and_then(|html| for_reader(&html, &link));

        Entry {
            id,
            title,
            link,
            summary: text.summary,
            content_html,
            published: created,
            updated,
            author: item_meta.and_then(|m| m.author.clone()),
            categories,
        }
    }
}

/// An entry's text, as the `feed` lens draws it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct EntryText {
    /// Plain text: the lens's first field.
    summary: String,
    /// HTML: the lens's other fields, with `full_content`.
    content_html: Option<String>,
}

impl EntryText {
    /// The text of one entry from its drawn `feed` lens: the first field
    /// as plain text, the rest, drawn, as the content when the feed carries
    /// it and they show anything.
    fn from_lens(lens: &crate::display::tree::LensNode, full_content: bool) -> Self {
        let mut fields = lens.fields();
        let summary = fields
            .next()
            .map(|field| plain_text(&field.html).trim().to_string())
            .unwrap_or_default();
        let content: String = fields.map(|field| field.html.as_str()).collect();
        Self {
            summary,
            content_html: (full_content && shows_anything(&content)).then_some(content),
        }
    }
}

/// Elements that show something with no text of their own.
const EMBEDDED_ELEMENTS: [&str; 8] = [
    "<img", "<picture", "<video", "<audio", "<iframe", "<svg", "<object", "<embed",
];

/// Whether drawn `html` shows a reader anything: text, or an image or other
/// embedded element with none (a post that is only a photograph).
fn shows_anything(html: &str) -> bool {
    if !plain_text(html).trim().is_empty() {
        return true;
    }
    let lower = html.to_ascii_lowercase();
    EMBEDDED_ELEMENTS.iter().any(|tag| {
        lower.match_indices(tag).any(|(at, _)| {
            lower[at + tag.len()..]
                .chars()
                .next()
                .is_none_or(|c| c.is_ascii_whitespace() || c == '>' || c == '/')
        })
    })
}

/// Every item row's [`EntryText`], by id, drawn through the `feed` lens in
/// one batch. A row that is not an item has none. `item_type` is the
/// gather's own, for rows that do not carry their type.
async fn entry_texts(
    state: &AppState,
    viewer: &crate::tap::UserContext,
    rows: &[&serde_json::Value],
    item_type: Option<&str>,
    full_content: bool,
) -> HashMap<Uuid, EntryText> {
    let rows: Vec<crate::display::listing::Row> = rows
        .iter()
        .filter_map(|row| crate::display::listing::Row::from_gather(row, item_type))
        .collect();
    if rows.is_empty() {
        return HashMap::new();
    }
    let language = state.default_language();
    let stages = [LIVE_STAGE_ID];
    let mut options =
        crate::display::listing::Options::new(crate::display::lens::FEED, &language, &stages);
    options.templates = false;
    // Without full content an entry is its summary alone: the fields after
    // the first are never planned or formatted.
    if !full_content {
        options.first_entries = Some(1);
    }
    crate::display::listing::render(state, viewer, rows, options)
        .await
        .rows
        .into_iter()
        .filter_map(|drawn| {
            Some((
                drawn.id?,
                EntryText::from_lens(&drawn.tree.lens, full_content),
            ))
        })
        .collect()
}

/// The version of the `feed` lens each entry's type is drawn with, by type,
/// in type order: the gather's own type, else each row's.
fn feed_lens_versions(item_type: Option<&str>, rows: &[&serde_json::Value]) -> Vec<(String, i64)> {
    let types: std::collections::BTreeSet<String> = match item_type {
        Some(t) => std::iter::once(t.to_string()).collect(),
        None => rows
            .iter()
            .filter_map(|row| row.get("type").and_then(|t| t.as_str()))
            .map(str::to_string)
            .collect(),
    };
    types
        .into_iter()
        .map(|t| {
            let version = crate::display::store::stored_version(&t, crate::display::lens::FEED);
            (t, version)
        })
        .collect()
}

/// The fields of each entry that `rows`, read for the viewer, hold and its type has, a
/// line each.
fn shown_fields(
    state: &AppState,
    item_type: Option<&str>,
    rows: &[&serde_json::Value],
) -> Vec<String> {
    let mut types = HashMap::new();
    rows.iter()
        .map(|row| {
            let of = row.get("type").and_then(|t| t.as_str()).or(item_type);
            let definition = types
                .entry(of)
                .or_insert_with(|| of.and_then(|name| state.content_types().get(name)));
            let mut names: Vec<&String> = row
                .get("fields")
                .and_then(|fields| fields.as_object())
                .into_iter()
                .flat_map(|fields| fields.keys())
                .filter(|name| {
                    (definition.as_ref())
                        .is_none_or(|d| d.fields.iter().any(|f| f.field_name == **name))
                })
                .collect();
            names.sort();
            format!("{}={names:?}", row_id(row).unwrap_or_default())
        })
        .collect()
}

/// The validators for one feed response.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Validators {
    etag: String,
    /// The latest of: the newest entry's `changed` (or `created`), the
    /// feed's own `config.query_changed` (so a title, description or other
    /// config edit moves it, not only the `ETag`), and `home_path_changed`
    /// (so does an edit to the `url_alias` row the channel link resolves
    /// through, when it resolves through one). Always `Some`:
    /// `config.query_changed` is always a real timestamp, so a feed with no
    /// entries still has a `Last-Modified`.
    last_modified: Option<i64>,
    /// Whether `last_modified` tells of every change of the document, so that it is sent
    /// and asked by; see "Polling" above.
    dated: bool,
}

impl Validators {
    /// Hash everything the document is a function of that can change between
    /// polls without a restart: each entry's id, `changed`, link and author
    /// name, in order, the terms it carries, the site URL, and the resolved
    /// channel link — a `HomePath::GatherDefault` feed's is a `url_alias` row
    /// the query's own `changed` knows nothing about, so it must be hashed as
    /// given, already resolved, rather than recomputed from `config`. The
    /// feed's config is in too, with its query's `changed`, so editing the
    /// feed declaration invalidates old copies.
    ///
    /// `home_path_changed` is `home_path`'s own change time when it came from
    /// a `url_alias` row (`None` for a `Fixed` link, whose edits already move
    /// `config.query_changed`); it folds into `last_modified` only, since the
    /// resolved `home_path` string is already in the `ETag` hash.
    ///
    /// `terms` is every printed term id to its label, loaded once by the
    /// caller: a relabelled term changes the hash of exactly the feeds that
    /// print it, and no write anywhere else on the site does.
    #[allow(clippy::too_many_arguments)] // each is a distinct input the hash covers
    fn compute(
        config: &FeedConfig,
        format: FeedFormat,
        site_url: &str,
        request_path: &str,
        home_path: &str,
        home_path_changed: Option<i64>,
        rows: &[&serde_json::Value],
        meta: &HashMap<Uuid, EntryMeta>,
        terms: &HashMap<Uuid, String>,
    ) -> Self {
        let mut hasher = Sha256::new();
        let mut line = |s: &str| {
            hasher.update(s.as_bytes());
            hasher.update(b"\n");
        };
        line(format.name());
        line(site_url);
        line(&config.query_id);
        line(&config.path);
        // The argument's value: two authors' feeds are two documents.
        line(request_path);
        line(home_path);
        line(&config.title);
        line(&config.description);
        line(&config.items.to_string());
        line(&config.full_content.to_string());
        line(&config.query_changed.to_string());

        // The channel's own floor: always a real timestamp, so a feed with no
        // entries still gets a `Last-Modified`.
        let mut newest = config.query_changed;
        if let Some(home_path_changed) = home_path_changed {
            newest = newest.max(home_path_changed);
        }
        for row in rows {
            let uuid = row_uuid(row);
            let entry_meta = uuid.and_then(|u| meta.get(&u));
            let changed = entry_meta
                .map(|m| m.changed)
                .or_else(|| row.get("changed").and_then(|v| v.as_i64()))
                .or_else(|| row.get("created").and_then(|v| v.as_i64()));
            if let Some(changed) = changed {
                newest = newest.max(changed);
            }
            line(&row_id(row).unwrap_or_default());
            line(&changed.unwrap_or_default().to_string());
            line(row.get("url").and_then(|v| v.as_str()).unwrap_or_default());
            // The author's account name, not an id: a feed never prints the
            // id, so an id-only change (impossible) must not matter and a
            // name-only change (an account rename) must.
            line(entry_meta.and_then(|m| m.author.as_deref()).unwrap_or(""));
            // Each term the entry prints, by id and by its label: a tag added
            // or removed moves the ids, a relabel moves the label, and neither
            // needs to touch the item.s `changed`.
            let printed: Vec<String> = row_term_ids(row)
                .iter()
                .map(|id| format!("{id}={}", terms.get(id).map(String::as_str).unwrap_or("")))
                .collect();
            line(&printed.join(","));
        }
        let digest = hasher.finalize();
        let hex: String = digest[..16].iter().map(|b| format!("{b:02x}")).collect();

        Validators {
            etag: format!("\"{hex}\""),
            last_modified: Some(newest),
            dated: true,
        }
    }

    /// These validators moved by the `feed` lens each entry type is drawn
    /// with, `(item type, version)`: a stored lens's version is its change
    /// time, so editing only the lens changes the `ETag` and, when it is the
    /// newest change, `Last-Modified`. A generated lens is version 0 and
    /// moves nothing but the hash.
    fn with_lens_versions(self, versions: &[(String, i64)]) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(self.etag.as_bytes());
        let mut newest = self.last_modified;
        for (item_type, version) in versions {
            hasher.update(format!("\nlens:{item_type}={version}").as_bytes());
            newest = newest.max(Some(*version));
        }
        let digest = hasher.finalize();
        let hex: String = digest[..16].iter().map(|b| format!("{b:02x}")).collect();
        Validators {
            etag: format!("\"{hex}\""),
            last_modified: newest,
            dated: self.dated,
        }
    }

    /// These validators moved by the fields the viewer is shown of each entry, and with
    /// a time only when `dated`.
    fn with_shown_fields(self, shown: &[String], dated: bool) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(self.etag.as_bytes());
        for entry in shown {
            hasher.update(format!("\nshown:{entry}").as_bytes());
        }
        let digest = hasher.finalize();
        let hex: String = digest[..16].iter().map(|b| format!("{b:02x}")).collect();
        Validators {
            etag: format!("\"{hex}\""),
            last_modified: self.last_modified,
            dated,
        }
    }

    /// `ETag`, `Last-Modified`, `Cache-Control` and `Vary`, for a `200` and a
    /// `304` alike.
    fn headers(&self, cache_control: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        if let Ok(v) = HeaderValue::from_str(&self.etag) {
            headers.insert(header::ETAG, v);
        }
        if let Some(v) = self
            .last_modified
            .filter(|_| self.dated)
            .and_then(http_date)
            .and_then(|d| HeaderValue::from_str(&d).ok())
        {
            headers.insert(header::LAST_MODIFIED, v);
        }
        if let Ok(v) = HeaderValue::from_str(cache_control) {
            headers.insert(header::CACHE_CONTROL, v);
        }
        headers.insert(header::VARY, HeaderValue::from_static("Cookie"));
        headers
    }

    /// Whether the request's conditional headers still match: `If-None-Match`
    /// when it is sent, `If-Modified-Since` only when it is not (RFC 9110
    /// §13.2.2).
    fn matches(&self, request: &HeaderMap) -> bool {
        if request.contains_key(header::IF_NONE_MATCH) {
            return super::static_files::none_match(request, &self.etag);
        }
        let (Some(ims), Some(newest)) =
            (request.get(header::IF_MODIFIED_SINCE), self.last_modified)
        else {
            return false;
        };
        if !self.dated {
            return false;
        }
        ims.to_str()
            .ok()
            .and_then(|s| chrono::DateTime::parse_from_rfc2822(s).ok())
            .is_some_and(|since| newest <= since.timestamp())
    }
}

/// An HTTP-date (`Sun, 06 Nov 1994 08:49:37 GMT`).
fn http_date(timestamp: i64) -> Option<String> {
    chrono::DateTime::from_timestamp(timestamp, 0)
        .map(|dt| dt.format("%a, %d %b %Y %H:%M:%S GMT").to_string())
}

/// RFC 822, which is what RSS 2.0 `<pubDate>` wants.
fn rfc822(timestamp: i64) -> Option<String> {
    chrono::DateTime::from_timestamp(timestamp, 0).map(|dt| dt.to_rfc2822())
}

/// RFC 3339, which is what Atom's dates want.
fn rfc3339(timestamp: i64) -> Option<String> {
    chrono::DateTime::from_timestamp(timestamp, 0)
        .map(|dt| dt.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
}

/// What both envelopes say about the feed itself.
struct Channel<'a> {
    title: &'a str,
    description: &'a str,
    /// The page the feed is a feed of.
    home_url: String,
    rss_url: String,
    atom_url: String,
    /// Newest entry, or the query's own `changed` for an empty feed.
    updated: i64,
}

/// Render an RSS 2.0 document.
fn render_rss(channel: &Channel<'_>, entries: &[Entry]) -> String {
    let mut feed = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <rss version=\"2.0\" xmlns:atom=\"http://www.w3.org/2005/Atom\" \
         xmlns:dc=\"http://purl.org/dc/elements/1.1/\" \
         xmlns:content=\"http://purl.org/rss/1.0/modules/content/\">\n\
         \x20 <channel>\n",
    );

    // Infallible: writing to a String.
    let _ = write!(
        feed,
        "    <title>{}</title>\n\
         \x20   <link>{}</link>\n\
         \x20   <description>{}</description>\n\
         \x20   <atom:link href=\"{}\" rel=\"self\" type=\"application/rss+xml\"/>\n",
        xml_escape(channel.title),
        xml_escape(&channel.home_url),
        xml_escape(channel.description),
        xml_escape(&channel.rss_url),
    );
    if let Some(date) = rfc822(channel.updated) {
        let _ = writeln!(feed, "    <lastBuildDate>{date}</lastBuildDate>");
    }

    for entry in entries {
        feed.push_str(&render_rss_item(entry));
    }

    feed.push_str("  </channel>\n</rss>\n");
    feed
}

/// Render one RSS `<item>`.
fn render_rss_item(entry: &Entry) -> String {
    let mut item = String::from("    <item>\n");
    // Infallible: writing to a String.
    let _ = write!(
        item,
        "      <title>{}</title>\n\
         \x20     <link>{}</link>\n\
         \x20     <guid isPermaLink=\"false\">{}</guid>\n",
        xml_escape(&entry.title),
        xml_escape(&entry.link),
        xml_escape(&entry.id),
    );
    if let Some(author) = &entry.author {
        let _ = writeln!(
            item,
            "      <dc:creator>{}</dc:creator>",
            xml_escape(author)
        );
    }
    for category in &entry.categories {
        let _ = writeln!(item, "      <category>{}</category>", xml_escape(category));
    }
    if !entry.summary.is_empty() {
        let _ = writeln!(
            item,
            "      <description>{}</description>",
            xml_escape(&entry.summary)
        );
    }
    if let Some(html) = &entry.content_html {
        let _ = writeln!(
            item,
            "      <content:encoded><![CDATA[{}]]></content:encoded>",
            cdata_escape(html)
        );
    }
    if let Some(date) = entry.published.and_then(rfc822) {
        let _ = writeln!(item, "      <pubDate>{date}</pubDate>");
    }
    item.push_str("    </item>\n");
    item
}

/// Render an Atom 1.0 document.
fn render_atom(channel: &Channel<'_>, entries: &[Entry]) -> String {
    let mut feed = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <feed xmlns=\"http://www.w3.org/2005/Atom\">\n",
    );
    // Infallible: writing to a String.
    let _ = write!(
        feed,
        "  <title type=\"text\">{}</title>\n\
         \x20 <id>{}</id>\n\
         \x20 <link rel=\"self\" type=\"application/atom+xml\" href=\"{}\"/>\n\
         \x20 <link rel=\"alternate\" type=\"text/html\" href=\"{}\"/>\n\
         \x20 <updated>{}</updated>\n",
        xml_escape(channel.title),
        xml_escape(&channel.atom_url),
        xml_escape(&channel.atom_url),
        xml_escape(&channel.home_url),
        rfc3339(channel.updated).unwrap_or_else(|| "1970-01-01T00:00:00Z".to_string()),
    );
    if !channel.description.is_empty() {
        let _ = writeln!(
            feed,
            "  <subtitle type=\"text\">{}</subtitle>",
            xml_escape(channel.description)
        );
    }
    // Atom requires an author on every entry or on the feed; the feed's own
    // title stands in for an entry whose author has no publishable name.
    if entries.iter().any(|e| e.author.is_none()) {
        let _ = writeln!(
            feed,
            "  <author><name>{}</name></author>",
            xml_escape(channel.title)
        );
    }

    for entry in entries {
        feed.push_str(&render_atom_entry(entry, channel.updated));
    }
    feed.push_str("</feed>\n");
    feed
}

/// Render one Atom `<entry>`.
fn render_atom_entry(entry: &Entry, fallback_updated: i64) -> String {
    let mut out = String::from("  <entry>\n");
    let updated = entry
        .updated
        .or(entry.published)
        .unwrap_or(fallback_updated);
    // Infallible: writing to a String.
    let _ = write!(
        out,
        "    <title type=\"text\">{}</title>\n\
         \x20   <link rel=\"alternate\" type=\"text/html\" href=\"{}\"/>\n\
         \x20   <id>{}</id>\n\
         \x20   <updated>{}</updated>\n",
        xml_escape(&entry.title),
        xml_escape(&entry.link),
        xml_escape(&entry.id),
        rfc3339(updated).unwrap_or_default(),
    );
    if let Some(date) = entry.published.and_then(rfc3339) {
        let _ = writeln!(out, "    <published>{date}</published>");
    }
    if let Some(author) = &entry.author {
        let _ = writeln!(
            out,
            "    <author><name>{}</name></author>",
            xml_escape(author)
        );
    }
    for category in &entry.categories {
        let _ = writeln!(out, "    <category term=\"{}\"/>", xml_escape(category));
    }
    if !entry.summary.is_empty() {
        let _ = writeln!(
            out,
            "    <summary type=\"text\">{}</summary>",
            xml_escape(&entry.summary)
        );
    }
    if let Some(html) = &entry.content_html {
        let _ = writeln!(
            out,
            "    <content type=\"html\">{}</content>",
            xml_escape(html)
        );
    }
    out.push_str("  </entry>\n");
    out
}

/// Make a string safe inside a CDATA section.
///
/// A CDATA section ends at the first `]]>`, so content containing that sequence
/// would otherwise break out of it and inject markup into the document. The
/// sequence is split across two sections, which is the standard encoding and
/// preserves the text exactly.
fn cdata_escape(input: &str) -> String {
    input.replace("]]>", "]]]]><![CDATA[>")
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::gather::types::{GatherFeed, QueryDefinition, QueryDisplay};

    const ID: &str = "01234567-89ab-7def-8123-456789abcdef";
    const TAG_A: &str = "0193a5a0-0000-7000-8000-00000000000a";
    const TAG_B: &str = "0193a5a0-0000-7000-8000-00000000000b";

    fn query(query_id: &str, label: &str, feed: Option<GatherFeed>) -> GatherQuery {
        GatherQuery {
            query_id: query_id.to_string(),
            label: label.to_string(),
            description: Some("A description".to_string()),
            definition: QueryDefinition::default(),
            display: QueryDisplay {
                feed,
                ..QueryDisplay::default()
            },
            plugin: "core".to_string(),
            created: 0,
            changed: 0,
        }
    }

    fn feed(path: &str) -> GatherFeed {
        GatherFeed {
            path: path.to_string(),
            title: None,
            description: None,
            paths: Vec::new(),
            items: 20,
            full_content: false,
        }
    }

    fn config() -> FeedConfig {
        FeedConfig {
            query_id: "q".to_string(),
            path: "/rss/q.xml".to_string(),
            atom_path: Some("/rss/q.atom".to_string()),
            title: "Q".to_string(),
            description: "D".to_string(),
            items: 20,
            full_content: false,
            home_path: HomePath::Fixed("/".to_string()),
            query_changed: 0,
            argument: None,
        }
    }

    fn meta(author: Option<&str>, changed: i64) -> HashMap<Uuid, EntryMeta> {
        HashMap::from([(
            Uuid::parse_str(ID).unwrap(),
            EntryMeta {
                changed,
                author: author.map(str::to_string),
            },
        )])
    }

    fn terms() -> HashMap<Uuid, String> {
        HashMap::from([
            (Uuid::parse_str(TAG_A).unwrap(), "Rust".to_string()),
            (
                Uuid::parse_str(TAG_B).unwrap(),
                "Feeds & Readers".to_string(),
            ),
        ])
    }

    fn entry(row: &serde_json::Value) -> Entry {
        Entry::from_row(
            row,
            "https://example.com",
            &meta(Some("jeremy"), 1_700_000_500),
            &terms(),
            EntryText::default(),
        )
    }

    fn blog_row() -> serde_json::Value {
        serde_json::json!({
            "id": ID,
            "title": "A Post",
            "url": "/blog/a-post",
            "created": 1_700_000_000,
            "fields": {
                "field_body": {"value": "<p>Body text.</p>", "format": "filtered_html"},
                "field_tags": [TAG_A, TAG_B],
            },
        })
    }

    fn channel() -> Channel<'static> {
        Channel {
            title: "My Feed",
            description: "Desc",
            home_url: "https://example.com/blog".to_string(),
            rss_url: "https://example.com/rss.xml".to_string(),
            atom_url: "https://example.com/rss.atom".to_string(),
            updated: 1_700_000_500,
        }
    }

    #[test]
    fn only_queries_declaring_a_feed_get_one() {
        let queries = vec![
            query("with", "With Feed", Some(feed("/rss/with.xml"))),
            query("without", "No Feed", None),
        ];

        assert_eq!(
            feed_links(&queries),
            vec![FeedLink {
                path: "/rss/with.xml".to_string(),
                atom_path: "/rss/with.atom".to_string(),
                title: "With Feed".to_string(),
            }]
        );
    }

    #[test]
    fn the_atom_path_is_the_rss_paths_sibling() {
        assert_eq!(
            atom_path("/rss/blog.xml").as_deref(),
            Some("/rss/blog.atom")
        );
        assert_eq!(atom_path("/blog/feed").as_deref(), Some("/blog/feed.atom"));
        assert_eq!(atom_path("/feed.rss").as_deref(), Some("/feed.atom"));
        assert_eq!(atom_path("/a.b/feed").as_deref(), Some("/a.b/feed.atom"));
        assert_eq!(atom_path("/rss/blog.atom"), None, "no distinct sibling");
        assert_eq!(atom_path("/"), None);
    }

    #[test]
    fn a_feed_title_falls_back_to_the_query_label() {
        let mut with_title = feed("/rss/a.xml");
        with_title.title = Some("Custom Title".to_string());

        assert_eq!(
            feed_title(&query("a", "Label", Some(with_title))),
            "Custom Title"
        );
        assert_eq!(
            feed_title(&query("b", "Label", Some(feed("/rss/b.xml")))),
            "Label"
        );
    }

    /// A feed path is config, so a bad one must be skipped rather than
    /// registered — a relative path or a route pattern would panic axum or
    /// capture segments nothing can fill.
    #[test]
    fn an_unusable_feed_path_is_refused() {
        for path in ["rss/relative.xml", "", "/rss/{slug}.xml"] {
            assert!(!is_valid_feed_path(path), "{path} must be refused");
        }
        assert!(is_valid_feed_path("/rss/blog.xml"));
    }

    /// Two queries claiming one path would panic axum at startup; so would one
    /// query's RSS path landing on another's Atom sibling.
    #[test]
    fn a_duplicate_feed_path_is_registered_once() {
        let queries = vec![
            query("first", "First", Some(feed("/rss/same.xml"))),
            query("second", "Second", Some(feed("/rss/same.xml"))),
            query("third", "Third", Some(feed("/rss/same.rss"))),
        ];

        assert_eq!(feed_links(&queries).len(), 2);
        // Building the router must not panic either.
        let _router = build_feed_router(&queries);
    }

    /// Gathers are settled in query id order, so the plan is the same in every
    /// input order, and RSS and Atom paths are claimed separately.
    #[test]
    fn the_plan_follows_query_ids_not_input_order() {
        let mut own = feed("/own/feed");
        own.paths.push("/own/feed.xml".to_string());
        let queries = vec![
            query("b", "B", Some(feed("/blog/feed.xml"))),
            query("a", "A", Some(feed("/blog/feed"))),
            query("c", "C", Some(feed("/blog/feed"))),
            query("d", "D", Some(own)),
        ];
        let mut reversed = queries.clone();
        reversed.reverse();
        assert_eq!(plan_feeds(&queries).feeds(), plan_feeds(&reversed).feeds());

        let plan = plan_feeds(&queries);
        let a = plan.get("a", "/blog/feed").unwrap();
        assert!(a.served && a.serves_atom);
        assert_eq!(a.atom.as_deref(), Some("/blog/feed.atom"));
        let b = plan.get("b", "/blog/feed.xml").unwrap();
        assert!(b.served && !b.serves_atom && b.atom.is_none(), "{b:?}");
        assert!(!plan.get("c", "/blog/feed").unwrap().served);
        let own = plan.get("d", "/own/feed.xml").unwrap();
        assert!(own.served && !own.serves_atom);
        assert_eq!(
            own.atom.as_deref(),
            Some("/own/feed.atom"),
            "shared, not lost"
        );
    }

    #[test]
    fn a_feed_path_another_gather_serves_is_a_conflict() {
        let others = vec![
            query("blog", "Blog", Some(feed("/blog/feed"))),
            query("mine", "Mine", Some(feed("/elsewhere.xml"))),
        ];
        let display = |f: GatherFeed| QueryDisplay {
            feed: Some(f),
            ..QueryDisplay::default()
        };

        let same = feed_path_conflicts("mine", &display(feed("/blog/feed")), &others);
        assert_eq!(same.len(), 1, "{same:?}");
        assert!(same[0].contains("'blog'") && same[0].contains("/blog/feed"));

        let atom = feed_path_conflicts("mine", &display(feed("/blog/feed.xml")), &others);
        assert_eq!(atom.len(), 1, "{atom:?}");
        assert!(atom[0].contains("'blog'") && atom[0].contains("/blog/feed.atom"));

        let mut own = feed("/own/feed");
        own.paths.push("/own/feed.xml".to_string());
        assert!(feed_path_conflicts("mine", &display(own), &others).is_empty());
        assert!(
            feed_path_conflicts("blog", &display(feed("/blog/feed")), &others).is_empty(),
            "a gather never collides with its own stored copy"
        );
    }

    /// A literal path inside another gather's argument pattern is the same
    /// address for one value of the argument: refused either way round.
    #[test]
    fn a_literal_path_inside_an_argument_pattern_is_a_conflict() {
        let mut authors = query("authors", "Authors", Some(feed("/author/{user}/feed.xml")));
        authors.display.routes = serde_json::from_value(serde_json::json!([
            {"path": "/author/{user}", "params": [{"segment": "user", "param": "author", "user": true}]},
        ]))
        .unwrap();
        let alice = query("alice", "Alice", Some(feed("/author/alice/feed")));

        let refused = feed_path_conflicts("alice", &alice.display, std::slice::from_ref(&authors));
        assert_eq!(refused.len(), 1, "{refused:?}");
        assert!(refused[0].contains("'authors'") && refused[0].contains("/author/alice/feed.atom"));

        let refused =
            feed_path_conflicts("authors", &authors.display, std::slice::from_ref(&alice));
        assert_eq!(refused.len(), 1, "{refused:?}");
        assert!(refused[0].contains("'alice'"));

        let elsewhere = query("bob", "Bob", Some(feed("/author/alice/more/feed")));
        assert!(
            feed_path_conflicts("bob", &elsewhere.display, std::slice::from_ref(&authors))
                .is_empty()
        );
    }

    /// BG55: a message says where the other gather lives, when it is a
    /// site's own; a shared one reads as before.
    #[test]
    fn a_collision_message_says_where_the_other_gather_lives() {
        let own = query("own", "Own", Some(feed("/own/feed")));
        let display = |f: GatherFeed| QueryDisplay {
            feed: Some(f),
            ..QueryDisplay::default()
        };
        let same = feed_path_collisions("mine", &display(feed("/own/feed")), [&own]);
        assert_eq!(same.len(), 1, "{same:?}");
        assert_eq!(
            same[0].message(""),
            "Feed path /own/feed is already the feed path of gather 'own'. Rename one of the two."
        );
        assert_eq!(
            same[0].message(" on this site"),
            "Feed path /own/feed is already the feed path of gather 'own' on this site. Rename \
             one of the two."
        );
        let atom = feed_path_collisions("mine", &display(feed("/own/feed.xml")), [&own]);
        assert_eq!(atom.len(), 1, "{atom:?}");
        assert!(
            atom[0]
                .message(" on site 'one'")
                .contains("gather 'own' on site 'one' already gives"),
            "{atom:?}"
        );
        let crossed = FeedPathCollision {
            other: &own,
            path: "/x".to_string(),
            clash: FeedPathClash::Crossed {
                theirs: "/own/feed".to_string(),
            },
        };
        assert_eq!(
            crossed.message(""),
            "Feed path /x collides with gather 'own''s feed path /own/feed. Rename one of the two."
        );
        assert_eq!(
            crossed.message(" on site 'one'"),
            "Feed path /x collides with the feed path /own/feed of gather 'own' on site 'one'. \
             Rename one of the two."
        );
        let feedless = QueryDisplay::default();
        assert!(feed_path_collisions("mine", &feedless, [&own]).is_empty());
    }

    #[test]
    fn autodiscovery_links_are_ordered_by_path() {
        let queries = vec![
            query("b", "B", Some(feed("/rss/b.xml"))),
            query("a", "A", Some(feed("/rss/a.xml"))),
        ];

        let paths: Vec<String> = feed_links(&queries).into_iter().map(|f| f.path).collect();

        assert_eq!(paths, vec!["/rss/a.xml", "/rss/b.xml"]);
    }

    /// B144: a site reached by IP address still builds absolute feed links —
    /// `SITE_URL` feeds `Entry::from_row` as a plain string, with no dependency
    /// on WebAuthn's effective-domain rule.
    #[test]
    fn a_feed_entry_link_is_absolute_under_an_ip_site_url() {
        let entry = Entry::from_row(
            &blog_row(),
            "http://10.20.250.7",
            &meta(Some("jeremy"), 1_700_000_500),
            &terms(),
            EntryText::default(),
        );
        assert_eq!(entry.link, "http://10.20.250.7/blog/a-post");
    }

    /// The defect: an entry carried title, link, description and date only.
    #[test]
    fn an_entry_has_a_creator_categories_and_a_uuid_id() {
        let entry = entry(&blog_row());

        assert_eq!(entry.id, format!("urn:uuid:{ID}"));
        assert_eq!(entry.link, "https://example.com/blog/a-post");
        assert_eq!(entry.author.as_deref(), Some("jeremy"));
        assert_eq!(entry.categories, vec!["Rust", "Feeds & Readers"]);
        assert_eq!(entry.updated, Some(1_700_000_500));

        let rss = render_rss_item(&entry);
        assert!(rss.contains("<dc:creator>jeremy</dc:creator>"), "{rss}");
        assert!(rss.contains("<category>Rust</category>"), "{rss}");
        assert!(
            rss.contains("<category>Feeds &amp; Readers</category>"),
            "{rss}"
        );
        assert!(
            rss.contains(&format!("<guid isPermaLink=\"false\">urn:uuid:{ID}</guid>")),
            "{rss}"
        );

        let atom = render_atom_entry(&entry, 0);
        assert!(
            atom.contains("<author><name>jeremy</name></author>"),
            "{atom}"
        );
        assert!(atom.contains("<category term=\"Rust\"/>"), "{atom}");
        assert!(atom.contains(&format!("<id>urn:uuid:{ID}</id>")), "{atom}");
    }

    /// The defect: the guid was the link, so a new alias re-announced the post.
    #[test]
    fn an_alias_change_leaves_the_id_unchanged() {
        let before = entry(&blog_row());
        let mut moved = blog_row();
        moved["url"] = serde_json::json!("/blog/2026/a-post-renamed");
        let after = entry(&moved);

        assert_ne!(before.link, after.link);
        assert_eq!(before.id, after.id);
    }

    #[test]
    fn a_login_name_that_looks_like_an_email_is_never_an_author_name() {
        assert_eq!(author_name(None, Some("someone@example.com")), None);
        assert_eq!(author_name(None, Some("  ")), None);
        assert_eq!(author_name(None, None), None);
        assert_eq!(author_name(None, Some("jeremy")).as_deref(), Some("jeremy"));
    }

    #[test]
    fn a_display_name_is_published_as_is_even_with_an_at_sign() {
        // An account chose this name deliberately; unlike a login name that
        // happens to look like an email address, a feed must still carry it.
        assert_eq!(
            author_name(Some("Writer @ Home"), Some("jeremy")).as_deref(),
            Some("Writer @ Home")
        );
    }

    #[test]
    fn a_reference_that_is_not_a_term_is_not_a_category() {
        let mut row = blog_row();
        row["fields"]["field_related"] = serde_json::json!(Uuid::now_v7().to_string());
        assert_eq!(entry(&row).categories, vec!["Rust", "Feeds & Readers"]);
    }

    fn field(html: &str) -> crate::display::tree::FieldNode {
        crate::display::tree::FieldNode {
            field: "field_body".into(),
            look: "text_formatted".into(),
            settings: serde_json::Map::new(),
            label: String::new(),
            label_position: crate::display::lens::LabelPosition::Hidden,
            values: crate::display::tree::Prepared::Values { values: Vec::new() },
            join: crate::display::lens::Join::Separator,
            separator: None,
            hide_empty: true,
            class: None,
            html: html.to_string(),
        }
    }

    fn lens(fields: Vec<crate::display::tree::FieldNode>) -> crate::display::tree::LensNode {
        crate::display::tree::LensNode {
            lens: "feed".into(),
            item_id: None,
            item_type: "blog".into(),
            title: "A Post".into(),
            url: String::new(),
            layout: crate::display::lens::Layout::Stack,
            layout_html: None,
            regions: vec![crate::display::tree::RegionNode {
                name: "body".into(),
                items: fields
                    .into_iter()
                    .map(|field| crate::display::tree::Part::Field { field })
                    .collect(),
            }],
        }
    }

    /// The `feed` lens's first field is the summary, as plain text; the
    /// rest is the content, only with `full_content` and only when it shows
    /// anything.
    #[test]
    fn the_feed_lens_gives_the_summary_and_the_content() {
        let drawn = lens(vec![
            field("<div class=\"field\"><em>Short</em> &amp; sweet.</div>"),
            field("<div class=\"field\"><p>Body <strong>text</strong>.</p></div>"),
        ]);
        let text = EntryText::from_lens(&drawn, false);
        assert_eq!(text.summary, "Short & sweet.");
        assert_eq!(text.content_html, None);
        let text = EntryText::from_lens(&drawn, true);
        assert_eq!(
            text.content_html.as_deref(),
            Some("<div class=\"field\"><p>Body <strong>text</strong>.</p></div>")
        );

        let empty = lens(vec![field("<p>Only a summary.</p>"), field("<div> </div>")]);
        assert_eq!(EntryText::from_lens(&empty, true).content_html, None);

        // A post that is only a photograph has no text, and is still content.
        let photo = "<div class=\"field\"><p><IMG src=\"/files/p.jpg\" alt=\"\"></p></div>";
        let only_photo = lens(vec![field("<p>A summary.</p>"), field(photo)]);
        assert_eq!(
            EntryText::from_lens(&only_photo, true)
                .content_html
                .as_deref(),
            Some(photo)
        );
        // An element whose name only starts like an image's is not one.
        let no_image = lens(vec![field("<p>A summary.</p>"), field("<imgx></imgx>")]);
        assert_eq!(EntryText::from_lens(&no_image, true).content_html, None);
        assert_eq!(
            EntryText::from_lens(&lens(Vec::new()), true),
            EntryText::default()
        );
    }

    #[test]
    fn full_content_is_carried_split_and_escaped() {
        let row = blog_row();
        let without = entry(&row);
        assert_eq!(without.content_html, None);

        let text = EntryText {
            summary: "Hi there".into(),
            content_html: Some("<p>Hi ]]> there</p>".into()),
        };
        let with = Entry::from_row(&row, "https://example.com", &HashMap::new(), &terms(), text);
        assert_eq!(with.summary, "Hi there");

        let rss = render_rss_item(&with);
        assert!(rss.contains("<content:encoded><![CDATA["), "{rss}");
        assert!(
            !rss.contains("]]> there"),
            "the terminator must be split: {rss}"
        );
        let atom = render_atom_entry(&with, 0);
        assert!(atom.contains("<content type=\"html\">&lt;p&gt;"), "{atom}");
    }

    #[test]
    fn xml_special_characters_in_a_title_are_escaped_once() {
        let row = serde_json::json!({"id": "x", "title": "Salt & <Pepper>"});
        let rss = render_rss_item(&entry(&row));
        assert!(
            rss.contains("<title>Salt &amp; &lt;Pepper&gt;</title>"),
            "{rss}"
        );
    }

    #[test]
    fn a_row_without_an_alias_links_its_item_path() {
        let row = serde_json::json!({"id": ID, "title": "T"});
        assert_eq!(entry(&row).link, format!("https://example.com/item/{ID}"));
    }

    #[test]
    fn the_envelopes_carry_self_links_and_updated() {
        let entries = vec![entry(&blog_row())];

        let rss = render_rss(&channel(), &entries);
        assert!(rss.starts_with("<?xml version=\"1.0\""));
        assert!(rss.contains(
            "<atom:link href=\"https://example.com/rss.xml\" rel=\"self\" \
             type=\"application/rss+xml\"/>"
        ));
        assert!(
            rss.contains("<link>https://example.com/blog</link>"),
            "{rss}"
        );
        assert!(rss.contains("<lastBuildDate>"), "{rss}");
        assert!(rss.ends_with("</channel>\n</rss>\n"));

        let atom = render_atom(&channel(), &entries);
        assert!(
            atom.contains(
                "<link rel=\"self\" type=\"application/atom+xml\" \
                 href=\"https://example.com/rss.atom\"/>"
            ),
            "{atom}"
        );
        assert!(
            atom.contains("<updated>2023-11-14T22:21:40Z</updated>"),
            "{atom}"
        );
        assert!(
            !atom.contains("<author><name>My Feed"),
            "every entry has an author, so the feed needs none: {atom}"
        );
    }

    /// [`Validators::compute`] with no term labels loaded, for tests not about
    /// the labels themselves.
    fn compute(
        config: &FeedConfig,
        format: FeedFormat,
        site_url: &str,
        request_path: &str,
        home_path: &str,
        home_path_changed: Option<i64>,
        rows: &[&serde_json::Value],
        meta: &HashMap<Uuid, EntryMeta>,
    ) -> Validators {
        Validators::compute(
            config,
            format,
            site_url,
            request_path,
            home_path,
            home_path_changed,
            rows,
            meta,
            &HashMap::new(),
        )
    }

    #[test]
    fn the_etag_follows_the_entries_and_the_config() {
        let row = blog_row();
        let rows = vec![&row];
        let base = compute(
            &config(),
            FeedFormat::Rss,
            "https://e",
            "/rss/q.xml",
            "/blog",
            None,
            &rows,
            &meta(None, 10),
        );

        assert_eq!(
            base,
            compute(
                &config(),
                FeedFormat::Rss,
                "https://e",
                "/rss/q.xml",
                "/blog",
                None,
                &rows,
                &meta(None, 10)
            ),
            "the same feed must give the same validators"
        );
        assert_eq!(base.last_modified, Some(10));
        assert_ne!(
            base.etag,
            compute(
                &config(),
                FeedFormat::Rss,
                "https://e",
                "/rss/q.xml",
                "/blog",
                None,
                &rows,
                &meta(None, 11)
            )
            .etag,
            "an edited entry changes the etag"
        );
        assert_ne!(
            base.etag,
            compute(
                &config(),
                FeedFormat::Atom,
                "https://e",
                "/rss/q.xml",
                "/blog",
                None,
                &rows,
                &meta(None, 10)
            )
            .etag,
            "RSS and Atom are different representations"
        );
        let mut edited = config();
        edited.full_content = true;
        assert_ne!(
            base.etag,
            compute(
                &edited,
                FeedFormat::Rss,
                "https://e",
                "/rss/q.xml",
                "/blog",
                None,
                &rows,
                &meta(None, 10)
            )
            .etag,
            "a config change changes the etag"
        );
        // The defect: an alias write that moves the channel link does not touch
        // `query.changed`, so without this the ETag would not follow it.
        assert_ne!(
            base.etag,
            compute(
                &config(),
                FeedFormat::Rss,
                "https://e",
                "/rss/q.xml",
                "/gather/q",
                None,
                &rows,
                &meta(None, 10)
            )
            .etag,
            "a changed channel link changes the etag"
        );
        // The defect this change fixes: a title/description edit (`query.changed`)
        // or an alias edit (`home_path_changed`) left `Last-Modified` where it
        // was, so a reader polling with only `If-Modified-Since` kept the old
        // channel values.
        let mut config_edited = config();
        config_edited.query_changed = 20;
        assert_eq!(
            compute(
                &config_edited,
                FeedFormat::Rss,
                "https://e",
                "/rss/q.xml",
                "/blog",
                None,
                &rows,
                &meta(None, 10),
            )
            .last_modified,
            Some(20),
            "a config edit newer than the entries moves Last-Modified"
        );
        assert_eq!(
            compute(
                &config(),
                FeedFormat::Rss,
                "https://e",
                "/rss/q.xml",
                "/blog",
                Some(30),
                &rows,
                &meta(None, 10),
            )
            .last_modified,
            Some(30),
            "an alias edit newer than the entries moves Last-Modified"
        );
    }

    /// B172: an account rename or a tag relabel leaves every entry's id,
    /// `changed` and link untouched, so the hash must carry the printed name
    /// and a stamp for the printed labels directly, not only derive them from
    /// `changed`.
    #[test]
    fn a_renamed_author_changes_the_etag_though_nothing_else_moved() {
        let row = blog_row();
        let rows = vec![&row];

        let before = compute(
            &config(),
            FeedFormat::Rss,
            "https://e",
            "/rss/q.xml",
            "/blog",
            None,
            &rows,
            &meta(Some("jeremy"), 10),
        );
        let renamed = compute(
            &config(),
            FeedFormat::Rss,
            "https://e",
            "/rss/q.xml",
            "/blog",
            None,
            &rows,
            &meta(Some("jeremy-dev"), 10),
        );
        assert_ne!(
            before.etag, renamed.etag,
            "the account name changed, so the document now reads differently"
        );
        assert_eq!(
            before.last_modified, renamed.last_modified,
            "a rename is not an edit to the item"
        );

        let no_name = compute(
            &config(),
            FeedFormat::Rss,
            "https://e",
            "/rss/q.xml",
            "/blog",
            None,
            &rows,
            &meta(None, 10),
        );
        assert_ne!(
            before.etag, no_name.etag,
            "an author gaining or losing a publishable name changes the document"
        );
    }

    /// The `feed` lens decides each entry's text, so editing only the lens
    /// is a new document: a new `ETag`, and a `Last-Modified` no older than
    /// the edit, while nothing else the hash covers moved.
    #[test]
    fn a_feed_lens_edit_changes_the_validators() {
        let row = blog_row();
        let rows = vec![&row];
        let base = compute(
            &config(),
            FeedFormat::Rss,
            "https://e",
            "/rss/q.xml",
            "/blog",
            None,
            &rows,
            &meta(Some("jeremy"), 10),
        );
        let generated = base.clone().with_lens_versions(&[("blog".into(), 0)]);
        let edited = base
            .clone()
            .with_lens_versions(&[("blog".into(), 4_102_444_800)]);
        let edited_again = base.with_lens_versions(&[("blog".into(), 4_102_444_801)]);
        assert_ne!(generated.etag, edited.etag);
        assert_ne!(edited.etag, edited_again.etag);
        assert_eq!(edited.last_modified, Some(4_102_444_800));
        assert_eq!(
            generated.last_modified,
            generated.clone().with_lens_versions(&[]).last_modified
        );
    }

    /// A term's label lives on its tag item, not on the entry, so relabelling
    /// one moves neither the entry's `changed` nor its term ids: the label
    /// itself has to be in the hash.
    #[test]
    fn a_relabelled_term_changes_the_etag_though_the_terms_are_the_same() {
        let row = blog_row();
        let rows = vec![&row];
        let tag_a: Uuid = TAG_A.parse().unwrap();
        let tag_b: Uuid = TAG_B.parse().unwrap();
        let labels = |a: &str| -> HashMap<Uuid, String> {
            [(tag_a, a.to_string()), (tag_b, "Other".to_string())]
                .into_iter()
                .collect()
        };
        let with = |terms: &HashMap<Uuid, String>| {
            Validators::compute(
                &config(),
                FeedFormat::Rss,
                "https://e",
                "/rss/q.xml",
                "/blog",
                None,
                &rows,
                &meta(None, 10),
                terms,
            )
        };

        let before = with(&labels("Before"));
        assert_eq!(
            before,
            with(&labels("Before")),
            "the same labels give the same validators"
        );
        let after = with(&labels("After"));
        assert_ne!(
            before.etag, after.etag,
            "the document prints the new label, so it is a new document"
        );
        assert_eq!(
            before.last_modified, after.last_modified,
            "relabelling a term is not an edit to the item"
        );
    }

    /// An entry's own term ids are hashed directly (free: already parsed off
    /// the row), so gaining or losing a tag changes the `ETag` even if nothing
    /// relabels anything.
    #[test]
    fn an_entrys_changed_term_ids_change_the_etag() {
        let with_both = blog_row();
        let mut one_tag = blog_row();
        one_tag["fields"]["field_tags"] = serde_json::json!([TAG_A]);

        let rows_both = vec![&with_both];
        let rows_one = vec![&one_tag];
        let before = compute(
            &config(),
            FeedFormat::Rss,
            "https://e",
            "/rss/q.xml",
            "/blog",
            None,
            &rows_both,
            &meta(None, 10),
        );
        let after = compute(
            &config(),
            FeedFormat::Rss,
            "https://e",
            "/rss/q.xml",
            "/blog",
            None,
            &rows_one,
            &meta(None, 10),
        );
        assert_ne!(before.etag, after.etag);
    }

    #[test]
    fn a_matching_if_none_match_or_if_modified_since_is_not_modified() {
        let v = Validators {
            etag: "\"abc\"".to_string(),
            last_modified: Some(1_700_000_000),
            dated: true,
        };
        let with = |name: header::HeaderName, value: &str| {
            let mut h = HeaderMap::new();
            h.insert(name, HeaderValue::from_str(value).unwrap());
            h
        };

        assert!(v.matches(&with(header::IF_NONE_MATCH, "\"abc\"")));
        assert!(v.matches(&with(header::IF_NONE_MATCH, "\"x\", W/\"abc\"")));
        assert!(!v.matches(&with(header::IF_NONE_MATCH, "\"other\"")));
        assert!(!v.matches(&HeaderMap::new()));

        let at = http_date(1_700_000_000).unwrap();
        let before = http_date(1_699_999_999).unwrap();
        assert!(v.matches(&with(header::IF_MODIFIED_SINCE, &at)));
        assert!(!v.matches(&with(header::IF_MODIFIED_SINCE, &before)));
    }
    /// A blog gather the way `trovato_blog` declares it: routes binding `user`
    /// and `tag`, one feed declaration with three paths.
    fn blog_query() -> GatherQuery {
        let mut q = query("blog", "Blog", None);
        q.display.routes = serde_json::from_value(serde_json::json!([
            {"path": "/blog/author/{user}", "params": [{"segment": "user", "param": "author", "user": true}]},
            {"path": "/blog/tag/{tag}", "params": [{"segment": "tag", "param": "tag", "tag_category": "tags"}]},
        ]))
        .unwrap();
        q.display.feed = Some(
            serde_json::from_value(serde_json::json!({
                "path": "/blog/feed.xml",
                "paths": ["/blog/author/{user}/feed.xml", "/blog/tag/{tag}/feed.xml"],
            }))
            .unwrap(),
        );
        q
    }

    #[test]
    fn a_feed_path_takes_at_most_one_whole_segment_argument() {
        assert_eq!(path_argument("/blog/feed.xml"), Ok(None));
        assert_eq!(
            path_argument("/blog/{user}/feed").unwrap().as_deref(),
            Some("user")
        );
        assert_eq!(
            path_argument("/tag/{term}/rss.xml").unwrap().as_deref(),
            Some("term")
        );
        for refused in [
            "/rss/{slug}.xml",
            "/rss/{slug}",
            "/a/{x}/{y}/feed",
            "/a/x{y}/feed",
            "/a/{}/feed",
            "/a/{x-y}/feed",
            "relative/{x}/feed",
        ] {
            assert!(path_argument(refused).is_err(), "{refused} must be refused");
        }
    }

    #[test]
    fn an_argument_feed_is_not_advertised_site_wide() {
        let links = feed_links(&[blog_query()]);
        let paths: Vec<&str> = links.iter().map(|l| l.path.as_str()).collect();
        assert_eq!(paths, vec!["/blog/feed.xml"]);
    }

    #[test]
    fn a_page_with_an_argument_advertises_the_matching_feed() {
        let q = blog_query();
        let author = HashMap::from([("user".to_string(), "jeremy".to_string())]);
        assert_eq!(
            argument_feed_links(&q, &author),
            vec![FeedLink {
                path: "/blog/author/jeremy/feed.xml".to_string(),
                atom_path: "/blog/author/jeremy/feed.atom".to_string(),
                title: "Blog: jeremy".to_string(),
            }]
        );

        let tag = HashMap::from([("tag".to_string(), "rust lang".to_string())]);
        let links = argument_feed_links(&q, &tag);
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].path, "/blog/tag/rust%20lang/feed.xml");

        assert!(argument_feed_links(&q, &HashMap::new()).is_empty());
    }

    #[test]
    fn an_argument_feed_binds_through_the_gathers_route_mapping() {
        let q = blog_query();
        let binding = binding_for(&q, "user").unwrap();
        assert_eq!(binding.param, "author");
        assert!(binding.user);
        assert_eq!(
            binding_for(&q, "tag").unwrap().tag_category.as_deref(),
            Some("tags")
        );
        assert!(binding_for(&q, "nothing").is_none());
        assert_eq!(
            argument_home_path(&q, "user").as_deref(),
            Some("/blog/author/{user}")
        );
    }

    /// An argument no route binds, and two patterns differing only in the
    /// argument's name, would otherwise reach axum: one as a route nothing can
    /// fill, the other as a conflict that panics.
    #[test]
    fn an_unbound_or_conflicting_argument_feed_is_skipped_not_registered() {
        let mut q = blog_query();
        if let Some(feed) = q.display.feed.as_mut() {
            feed.paths.push("/blog/author/{who}/feed.xml".to_string());
            feed.paths.push("/blog/tag/{user}/feed.xml".to_string());
        }
        let _router = build_feed_router(&[q]);
    }

    /// B664: a full entry is read outside the site, so every address in it
    /// is absolute, against the entry's own link, and nothing that only
    /// works on the site is left.
    #[test]
    fn content_is_made_for_a_reader() {
        let link = "https://example.org/blog/a-post";
        let html = concat!(
            "<p><a href=\"/about\">About</a> <a href=\"#notes\">Notes</a> ",
            "<a href=\"other\">Other</a> <a href=\"https://elsewhere.test/x\">Away</a> ",
            "<a href=\"mailto:a@example.org\">Mail</a> <a href=\"javascript:alert(1)\">Bad</a></p>",
            "<img src=\"/files/a.png\" srcset=\"/files/a.png 1x, /files/a@2x.png 2x\" alt=\"A\" onerror=\"alert(1)\">",
            "<video src=\"/files/v.mp4\" poster=\"/files/v.jpg\"></video>",
            "<pre><code>let x = 1;</code></pre><button class=\"copy\">Copy</button>",
            "<script>alert(1)</script><form action=\"/vote\"><input name=\"q\"></form>",
            "<p>Text with ]]&gt; inside.</p>",
        );
        let read = for_reader(html, link).expect("rewritten");
        for wanted in [
            "href=\"https://example.org/about\"",
            "href=\"https://example.org/blog/a-post#notes\"",
            "href=\"https://example.org/blog/other\"",
            "href=\"https://elsewhere.test/x\"",
            "href=\"mailto:a@example.org\"",
            "src=\"https://example.org/files/a.png\"",
            "srcset=\"https://example.org/files/a.png 1x, https://example.org/files/a@2x.png 2x\"",
            "src=\"https://example.org/files/v.mp4\"",
            "poster=\"https://example.org/files/v.jpg\"",
            "<pre><code>let x = 1;</code></pre>",
            "<p>Text with ]]&gt; inside.</p>",
            ">Bad</a>",
        ] {
            assert!(read.contains(wanted), "{wanted} in {read}");
        }
        for unwanted in [
            "javascript:",
            "onerror",
            "<script",
            "alert(1)",
            "<form",
            "<input",
            "<button",
            "Copy",
            "=\"/",
            "=\"#",
        ] {
            assert!(!read.contains(unwanted), "{unwanted} in {read}");
        }
    }

    /// A `srcset` address may hold commas; each candidate keeps its address
    /// whole and its descriptor, and only the address is made absolute.
    #[test]
    fn srcset_addresses_keep_their_commas() {
        assert_eq!(
            srcset_candidates("/p.jpg?crop=10,20,300,400 2x, /q.jpg 1x"),
            vec![("/p.jpg?crop=10,20,300,400", "2x"), ("/q.jpg", "1x")]
        );
        assert_eq!(
            srcset_candidates(" /a,b.jpg, /c.jpg 100w,/d.jpg (x, y) 2x ,"),
            vec![
                ("/a,b.jpg", ""),
                ("/c.jpg", "100w"),
                ("/d.jpg", "(x, y) 2x")
            ]
        );
        assert_eq!(srcset_candidates(" , "), Vec::<(&str, &str)>::new());

        let read = for_reader(
            "<img src=\"/p.jpg\" srcset=\"/p.jpg?crop=10,20,300,400 2x, /q.jpg 1x\">",
            "https://example.org/blog/a-post",
        )
        .expect("rewritten");
        assert!(
            read.contains(
                "srcset=\"https://example.org/p.jpg?crop=10,20,300,400 2x, https://example.org/q.jpg 1x\""
            ),
            "{read}"
        );
    }

    /// A full text response is drawn from at most a budget of stored data:
    /// the newest rows that fit, never fewer than one, none cut short.
    #[test]
    fn a_full_text_response_carries_fewer_entries_past_its_budget() {
        let row =
            |n: usize| serde_json::json!({ "fields": { "body": { "value": "x".repeat(n) } } });
        let rows = [row(400), row(400), row(400)];
        let refs: Vec<&serde_json::Value> = rows.iter().collect();
        assert_eq!(rows_within(&refs, 10_000), 3, "all fit");
        assert_eq!(rows_within(&refs, 900), 2, "the newest two fit");
        assert_eq!(rows_within(&refs, 10), 1, "the newest is always carried");
        assert_eq!(rows_within(&[], 10), 0);
    }

    /// B664: an item gather is fetched for its feed without the columns it
    /// lists, so each entry is drawn from its whole item; every other gather
    /// is fetched as it is.
    #[test]
    fn a_feed_fetches_whole_items_whatever_columns_its_gather_lists() {
        let gather = |definition: serde_json::Value| -> GatherQuery {
            serde_json::from_value(serde_json::json!({
                "query_id": "q",
                "label": "Q",
                "definition": definition,
                "display": {},
                "plugin": "core"
            }))
            .unwrap()
        };
        let listed = serde_json::json!([{ "field_name": "id" }, { "field_name": "title" }]);
        let fetched = entry_query(gather(serde_json::json!({
            "base_table": "item",
            "fields": listed,
            "filters": [{ "field": "status", "operator": "equals", "value": 1 }],
            "sorts": [{ "field": "created", "direction": "desc", "nulls": null }],
        })));
        assert!(fetched.definition.fields.is_empty());
        assert_eq!(fetched.definition.filters.len(), 1, "its filters stay");
        assert_eq!(fetched.definition.sorts.len(), 1, "its order stays");

        for kept in [
            serde_json::json!({ "base_table": "users", "fields": listed }),
            serde_json::json!({ "base_table": "item", "record_type": "r", "fields": listed }),
            serde_json::json!({
                "base_table": "item",
                "fields": listed,
                "distinct": true
            }),
            serde_json::json!({
                "base_table": "item",
                "fields": listed,
                "group_by": ["type"]
            }),
        ] {
            let query = gather(kept.clone());
            assert_eq!(
                entry_query(query.clone()).definition.fields.len(),
                query.definition.fields.len(),
                "{kept}"
            );
        }
    }
}
