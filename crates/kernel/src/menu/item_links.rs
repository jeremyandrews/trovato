//! Menus made of menu link items (BG15 part 18), beside the ones of
//! [`super::navigation`] that pages draw from the same items: no page draws these
//! yet.
//!
//! [`load`] reads the enabled and disabled links of the named menus with what
//! decides each, in a number of statements that does not depend on how many
//! links there are: one for the links and the items they name, one for the
//! addresses of both, and, in a language other than the site's own, one for the
//! translated texts. [`ItemMenus::tree`] then draws one menu for one viewer.
//!
//! # What is drawn
//!
//! A link is drawn for whoever its access rule shows it to
//! ([`crate::access::menu_link`]) and only while it is enabled: a disabled link
//! is drawn for nobody, the people who edit the menu included, who find it on
//! its screen. A link that is not drawn takes the links under it with it. A link
//! under one that is not in the menu is drawn at the top, as in
//! [`super::navigation`], and no link is drawn under itself, so a circle ends.
//!
//! # Addresses
//!
//! A link to an item leads to the item's address of now. In another language it
//! leads to the item's page in that language when the item has a translation or
//! an address in it, and else to the page it has, the rule of the other menus.

use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result};
use serde_json::Value;
use sqlx::AssertSqlSafe;
use uuid::Uuid;

use super::navigation::{
    MenuTreeLink, RequestedPage, TreeNode, build_tree, item_id_from_source, path_in_language,
    strip_query, viewer_may_follow,
};
use crate::content::ItemService;
use crate::content::field_value::{form_text, link_target};
use crate::content::kind::menu_link_predicate_on;
use crate::models::stage::LIVE_STAGE_ID;
use crate::models::url_alias::BothWays;
use crate::models::{Item, UrlAlias};
use crate::services::site_menu::permission_here;
use crate::state::AppState;
use crate::tap::UserContext;
use crate::tenant_scope::write_tenant;

/// One link as its statement reads it, with the item it names beside it: the
/// columns the item access rule reads, all of them null for no item.
#[derive(sqlx::FromRow)]
struct LinkRow {
    id: Uuid,
    menu_name: String,
    title: String,
    status: i16,
    link: Option<Value>,
    parent: Option<Value>,
    weight: Option<Value>,
    target_id: Option<Uuid>,
    target_type: Option<String>,
    target_author: Option<Uuid>,
    target_status: Option<i16>,
    target_created: Option<i64>,
    target_changed: Option<i64>,
    target_stage: Option<Uuid>,
    target_language: Option<String>,
    target_group: Option<Uuid>,
    target_fields: Option<Value>,
    target_kind: Option<i16>,
}

impl LinkRow {
    /// The item the link names, as far as its access rule reads it.
    fn target(&mut self) -> Option<Item> {
        Some(Item {
            id: self.target_id?,
            current_revision_id: None,
            item_type: self.target_type.take()?,
            title: String::new(),
            author_id: self.target_author?,
            status: self.target_status?,
            created: self.target_created?,
            changed: self.target_changed?,
            promote: 0,
            sticky: 0,
            fields: self.target_fields.take().unwrap_or(Value::Null),
            stage_id: self.target_stage?,
            language: self.target_language.take()?,
            item_group_id: self.target_group?,
            retention_days: None,
            comment_mode: None,
            kind: self.target_kind?,
        })
    }
}

/// Where a link leads.
#[derive(Debug)]
enum LeadsTo {
    /// The item of this id, `None` for a value that leads nowhere: its item is
    /// gone.
    Item(Option<Uuid>),
    /// A path of the site or an address off it, without query or fragment, and
    /// what it is the alias of.
    Path(String, Option<String>),
}

/// One link of a menu, its text and address already in the page's language.
#[derive(Debug)]
struct ItemLink {
    id: Uuid,
    menu: String,
    title: String,
    path: String,
    parent: Option<Uuid>,
    weight: i64,
    enabled: bool,
    leads_to: LeadsTo,
}

/// The links of some menus in one language, for any viewer.
#[derive(Debug)]
pub struct ItemMenus {
    /// By weight, then text, then id.
    links: Vec<ItemLink>,
    /// The items they name, as far as the access rule reads them.
    targets: Vec<Item>,
    language: String,
}

/// The statement that reads the links of the menus named in `$1` of the site
/// `$2`, by `idx_item_menu_links`, each with the item it names, which is read
/// once by its key however many links name it.
///
/// Of that item's fields it reads only what an access plugin declared it reads
/// ([`crate::access::sql::declared_fields_sql`]), so a menu of links to long
/// posts reads no post.
pub fn links_sql(items: &ItemService) -> String {
    // The predicate and the declared fields are the kernel's own text, the
    // fields' names escaped where they are built.
    let fields = items
        .access_fields_sql("t.type", "t.fields")
        .unwrap_or_else(|| "NULL::jsonb".to_string());
    let links = menu_link_predicate_on("l");
    let linkable = crate::content::kind::standalone_predicate_on("t");
    format!(
        "WITH links AS MATERIALIZED ( \
             SELECT l.id, l.menu_name, l.title, l.status, l.fields -> 'link' AS link, \
                 l.fields -> 'parent' AS parent, l.fields -> 'weight' AS weight, \
                 CASE WHEN l.fields #>> '{{link,target_item}}' \
                     ~ '^[0-9a-fA-F]{{8}}(-[0-9a-fA-F]{{4}}){{3}}-[0-9a-fA-F]{{12}}$' \
                     THEN (l.fields #>> '{{link,target_item}}')::uuid END AS target \
             FROM item l \
             WHERE l.tenant_id = $2 AND l.menu_name = ANY($1) AND {links} \
                 AND l.stage_id = '{LIVE_STAGE_ID}' \
         ), targets AS MATERIALIZED ( \
             SELECT t.id AS target_id, t.type AS target_type, t.author_id AS target_author, \
                 t.status AS target_status, t.created AS target_created, \
                 t.changed AS target_changed, t.stage_id AS target_stage, \
                 t.language AS target_language, t.item_group_id AS target_group, \
                 {fields} AS target_fields, t.kind AS target_kind \
             FROM item t \
             WHERE t.id = ANY(ARRAY( \
                     SELECT DISTINCT target FROM links WHERE target IS NOT NULL)) \
                 AND t.tenant_id = $2 AND {linkable} \
         ) \
         SELECT * FROM links LEFT JOIN targets ON target_id = target"
    )
}

/// The menus called `menus` of the site written now, in `language`.
///
/// # Errors
///
/// A failed statement.
pub async fn load(state: &AppState, menus: &[&str], language: &str) -> Result<ItemMenus> {
    let names: Vec<String> = menus.iter().map(|name| (*name).to_string()).collect();
    let mut rows: Vec<LinkRow> = sqlx::query_as(AssertSqlSafe(links_sql(state.items())))
        .bind(&names)
        .bind(write_tenant())
        .fetch_all(state.db())
        .await
        .context("failed to read the links of a menu")?;

    let mut targets: HashMap<Uuid, Item> = HashMap::new();
    for row in &mut rows {
        if let Some(target) = row.target() {
            targets.entry(target.id).or_insert(target);
        }
    }
    let addresses = addresses(state, &rows, &targets, language).await?;

    let languages = state.languages();
    let prefixed = !languages.prefix(language).is_empty();
    let translated = prefixed && language != languages.default_language();
    // The texts of the links and of the items they name, in one statement. Only
    // the content translation plugin has the table.
    let texts = if translated && state.is_plugin_enabled(crate::plugin::names::CONTENT_TRANSLATION)
    {
        let ids: Vec<Uuid> = rows
            .iter()
            .map(|row| row.id)
            .chain(targets.keys().copied())
            .chain(rows.iter().filter_map(|row| {
                let uri = row.link.as_ref()?.get("uri")?.as_str()?;
                item_at(uri, &addresses)
            }))
            .collect();
        state.items().translated_titles_for(&ids, language).await?
    } else {
        HashMap::new()
    };
    let known = languages.known();

    let mut links: Vec<ItemLink> = rows
        .into_iter()
        .map(|row| {
            let link = row.link.unwrap_or(Value::Null);
            let mut title = row.title;
            let own_text = texts.get(&row.id).filter(|(text, _)| !text.is_empty());
            if let Some((text, _)) = own_text {
                title.clone_from(text);
            }
            let (path, leads_to) = match link_target(&link) {
                Some(id) if targets.contains_key(&id) => {
                    let source = format!("/item/{id}");
                    let (address, address_language) = addresses
                        .alias_of
                        .get(&source)
                        .cloned()
                        .unwrap_or((source, String::new()));
                    if own_text.is_none()
                        && let Some(text) = mirrored(&texts, id, &title)
                    {
                        title = text;
                    }
                    let there =
                        !translated || texts.contains_key(&id) || address_language == language;
                    let path = (prefixed && there)
                        .then(|| path_in_language(&address, language, &known))
                        .flatten()
                        .unwrap_or(address);
                    (path, LeadsTo::Item(Some(id)))
                }
                Some(_) => (String::new(), LeadsTo::Item(None)),
                None => match link.get("uri").and_then(Value::as_str) {
                    Some(uri) => {
                        let bare = strip_query(uri).to_string();
                        let source = addresses.source_of.get(&bare).cloned();
                        let item = item_at(uri, &addresses);
                        if own_text.is_none()
                            && let Some(text) = item.and_then(|id| mirrored(&texts, id, &title))
                        {
                            title = text;
                        }
                        // The page of an item with none in this language is left
                        // where it is; any other is served in every language.
                        let there = !translated || item.is_none_or(|id| texts.contains_key(&id));
                        let path = (prefixed && there)
                            .then(|| path_in_language(uri, language, &known))
                            .flatten()
                            .unwrap_or_else(|| uri.to_string());
                        (path, LeadsTo::Path(bare, source))
                    }
                    None => (String::new(), LeadsTo::Item(None)),
                },
            };
            ItemLink {
                id: row.id,
                menu: row.menu_name,
                title,
                path,
                parent: row.parent.as_ref().and_then(first_id),
                weight: row.weight.as_ref().map_or(0, weight_of),
                enabled: row.status == 1,
                leads_to,
            }
        })
        .collect();
    links.sort_by(|a, b| (a.weight, &a.title, a.id).cmp(&(b.weight, &b.title, b.id)));

    Ok(ItemMenus {
        links,
        targets: targets.into_values().collect(),
        language: language.to_string(),
    })
}

/// The item a path names or is the alias of.
fn item_at(uri: &str, addresses: &BothWays) -> Option<Uuid> {
    let path = strip_query(uri);
    item_id_from_source(addresses.source_of.get(path).map_or(path, String::as_str))
}

/// The translated title of item `id` when `title` is its title: a link's text
/// that says what the item is called says it in the page's language, and any
/// other is the editor's own.
fn mirrored(texts: &HashMap<Uuid, (String, String)>, id: Uuid, title: &str) -> Option<String> {
    texts
        .get(&id)
        .filter(|(text, original)| title == original && !text.is_empty())
        .map(|(text, _)| text.clone())
}

/// The one id a reference value names.
fn first_id(value: &Value) -> Option<Uuid> {
    let mut ids = std::collections::BTreeSet::new();
    crate::content::references::ids_in(value, &mut ids);
    ids.pop_first()
}

/// A stored weight, `0` for none.
fn weight_of(value: &Value) -> i64 {
    form_text(&trovato_sdk::types::FieldType::Integer, Some(value))
        .parse()
        .unwrap_or(0)
}

/// Both ways through the aliases, in one statement: the address of each item in
/// `targets`, in `language` where it has one, and what each path of `rows` stands
/// for.
async fn addresses(
    state: &AppState,
    rows: &[LinkRow],
    targets: &HashMap<Uuid, Item>,
    language: &str,
) -> Result<BothWays> {
    let sources: Vec<String> = targets.keys().map(|id| format!("/item/{id}")).collect();
    let mut paths: Vec<String> = rows
        .iter()
        .filter_map(|row| row.link.as_ref()?.get("uri")?.as_str())
        .map(|uri| strip_query(uri).to_string())
        .collect();
    paths.sort_unstable();
    paths.dedup();
    UrlAlias::both_ways(
        state.db(),
        &sources,
        &paths,
        LIVE_STAGE_ID,
        language,
        &state.default_language(),
    )
    .await
}

impl ItemMenus {
    /// The menu called `menu` as `viewer` gets it on the page at `requested`,
    /// each link under the one it is under.
    ///
    /// Whether the viewer may view the items the links name is decided once for
    /// all of them, in a fixed number of statements
    /// ([`ItemService::access_batch`]); most viewers' decisions take none.
    pub async fn tree(
        &self,
        state: &AppState,
        viewer: &UserContext,
        menu: &str,
        requested: &str,
    ) -> Vec<MenuTreeLink> {
        let of_menu: Vec<&ItemLink> = self.links.iter().filter(|l| l.menu == menu).collect();
        // Whom the rule shows every link of the site.
        let sees_all = viewer.can(permission_here());
        let open: HashSet<Uuid> = if sees_all {
            HashSet::new()
        } else {
            let named: HashSet<Uuid> = of_menu
                .iter()
                .filter(|link| link.enabled)
                .filter_map(|link| match link.leads_to {
                    LeadsTo::Item(id) => id,
                    LeadsTo::Path(..) => None,
                })
                .collect();
            let named: Vec<Item> = self
                .targets
                .iter()
                .filter(|item| named.contains(&item.id))
                .cloned()
                .collect();
            let allowed = state.items().access_batch(&named, "view", viewer).await;
            named
                .into_iter()
                .zip(allowed)
                .filter_map(|(item, allowed)| allowed.then_some(item.id))
                .collect()
        };
        let may_follow = |link: &ItemLink| match &link.leads_to {
            // Nowhere to go, whoever asks.
            LeadsTo::Item(None) => false,
            LeadsTo::Item(Some(id)) => sees_all || open.contains(id),
            LeadsTo::Path(path, source) => {
                sees_all
                    || (viewer_may_follow(state, viewer, path)
                        && source
                            .as_deref()
                            .is_none_or(|source| viewer_may_follow(state, viewer, source)))
            }
        };

        let in_menu: HashSet<Uuid> = of_menu.iter().map(|link| link.id).collect();
        let nodes: Vec<TreeNode> = of_menu
            .iter()
            .filter(|link| link.enabled && may_follow(link))
            .map(|link| TreeNode {
                key: link.id.to_string(),
                // A parent that is in the menu and not drawn is no node here, so
                // the link hangs under nothing and is not reached.
                parent: link
                    .parent
                    .filter(|parent| in_menu.contains(parent))
                    .map(|parent| parent.to_string()),
                title: link.title.clone(),
                path: link.path.clone(),
            })
            .collect();
        let languages = state.languages();
        let known = languages.known();
        let requested = RequestedPage::new(
            requested,
            &self.language,
            &known,
            !languages.prefix(&self.language).is_empty(),
        );
        build_tree(&nodes, None, &requested)
    }
}
