//! Menu links as items (BG15 part 18): what [`ItemService`] does with an item
//! of kind `menu_link`.
//!
//! A menu link item is in one menu of its site (`item.menu_name`, a `menu`
//! record). Its title is the link's text, its `link` field where it leads, its
//! `parent` field the link it is under, its status whether it is enabled. It is
//! made by [`ItemService::create_menu_link`], edited and deleted as any item is
//! ([`ItemService::update`], [`ItemService::delete`]), and decided by a rule of
//! its own ([`crate::access::menu_link`]). [`crate::menu::item_links`] reads the
//! menus made of them for one viewer. The menus of a page, their screens, the item
//! form, stages and config read the same items as [`crate::models::MenuLink`]s
//! (`models::menu_link_store`).
//!
//! # What is checked
//!
//! A parent must be a link of the same menu. That links form no circle, are not
//! nested deeper than their menu says (`menu.max_depth`) and are not too many
//! is checked under a lock on the menu ([`crate::content::menu_tree`]).

use anyhow::{Context, Result};
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, PgConnection};
use tracing::warn;
use uuid::Uuid;

use super::field_value;
use super::field_values::{FieldValueError, InvalidFieldValues};
use super::item_service::ItemService;
use super::kind::{
    COMMENT_KIND, LiveOnly, MENU_LINK_CODE, MENU_LINK_KIND, TRANSLATION_KIND, stands_alone,
};
use crate::models::menu::STANDARD_MENUS;
use crate::models::menu_link_store::LinkWrite;
#[allow(unused_imports)] // Named in the documentation.
use crate::models::menu_link_store::PathTaken;
use crate::models::stage::LIVE_STAGE_ID;
use crate::models::{CreateItem, Item, UpdateItem};
use crate::services::site_menu::permission_here;
use crate::tap::UserContext;
use trovato_sdk::types::{ContentTypeDefinition, FieldDefinition};

/// The type of a menu link item: the one the kernel seeds.
pub const MENU_LINK_TYPE: &str = "menu_link";

/// The field holding where the link leads.
pub const LINK: &str = "link";
/// The field naming the link this one is under.
pub const PARENT: &str = "parent";
/// The field holding the link's place among its neighbours, lightest first.
pub const WEIGHT: &str = "weight";
/// The field saying whether the links under it are shown open.
const EXPANDED: &str = "expanded";
/// The field holding what the link is about.
const DESCRIPTION: &str = "description";

/// The fields every menu link has. Who may change the site's menus decides who
/// changes them, whatever a limit on a field of an item says.
pub(crate) const KERNEL_FIELDS: [&str; 5] = [LINK, PARENT, WEIGHT, EXPANDED, DESCRIPTION];

/// The names of the controls a link's own form has, which no field of a link may
/// have: they are posted beside the fields.
const FORM_NAMES: [&str; 16] = [
    "title",
    "status",
    "log",
    "op",
    "path",
    "path_shown",
    "parent_id",
    "hidden",
    "leads",
    "leads_page",
    "leads_path",
    "found",
    "page",
    "page_autocomplete",
    "find_pages",
    "revision",
];

/// Whether `name` is taken on the type `item_type`, by a control of the form of a
/// menu link.
pub(super) fn takes_name(item_type: &str, name: &str) -> bool {
    item_type == MENU_LINK_TYPE && FORM_NAMES.contains(&name)
}

/// `content_type`, the type of a menu link, with only the fields the site gave its
/// links: those a link's form shows after its own controls.
pub(crate) fn added_fields(mut content_type: ContentTypeDefinition) -> ContentTypeDefinition {
    content_type.fields.retain(|field| {
        let name = field.field_name.as_str();
        !KERNEL_FIELDS.contains(&name) && !FORM_NAMES.contains(&name)
    });
    content_type
}

/// The setting that lets a menu link's own field hold any address a menu may lead
/// to ([`crate::menu::link_path`]), `mailto:` and `tel:` among them, where another
/// `Link` field holds a web address or a path.
const MENU_ADDRESS: &str = "menu_address";

/// Say in the field `definitions` of a menu link type that [`LINK`] takes the
/// addresses of a menu.
pub(super) fn take_menu_addresses(definitions: &mut [FieldDefinition]) {
    for field in definitions.iter_mut().filter(|d| d.field_name == LINK) {
        if !field.settings.is_object() {
            field.settings = json!({});
        }
        field.settings[MENU_ADDRESS] = json!(true);
    }
}

/// Whether `field` takes the addresses of a menu.
pub(super) fn takes_menu_address(field: &FieldDefinition) -> bool {
    field.settings.get(MENU_ADDRESS) == Some(&json!(true))
}

/// A menu link to make.
#[derive(Debug, Clone)]
pub struct NewMenuLink {
    /// The menu it is in, by name: one the site has, or a standard one.
    pub menu: String,
    /// Its text.
    pub title: String,
    /// Where it leads, a `Link` value: `{"uri": …}` or `{"target_item": …}`.
    pub link: Value,
    /// The link of the same menu it is under.
    pub parent: Option<Uuid>,
    /// Its place among its neighbours, lightest first.
    pub weight: i64,
    /// Whether the links under it are shown open.
    pub expanded: bool,
    /// What it is about.
    pub description: Option<String>,
    /// Whether it is drawn at all.
    pub enabled: bool,
    /// The language it is written in; the site's default when `None`.
    pub language: Option<String>,
    /// The stage it is made in: Live, the only one a menu link may be on, when
    /// `None`.
    pub stage_id: Option<Uuid>,
    /// The values of the fields a site gave its links, by name.
    pub more: serde_json::Map<String, Value>,
}

impl NewMenuLink {
    /// An enabled link at the top of `menu`, in the site's default language.
    pub fn new(menu: &str, title: &str, link: Value) -> Self {
        Self {
            menu: menu.to_string(),
            title: title.to_string(),
            link,
            parent: None,
            weight: 0,
            expanded: false,
            description: None,
            enabled: true,
            language: None,
            stage_id: None,
            more: serde_json::Map::new(),
        }
    }

    /// Its field map.
    fn fields(&self) -> Value {
        let mut fields = Value::Object(self.more.clone());
        fields[LINK] = self.link.clone();
        fields[WEIGHT] = json!(self.weight);
        if let Some(parent) = self.parent {
            fields[PARENT] = json!(parent);
        }
        if self.expanded {
            fields[EXPANDED] = json!(true);
        }
        if let Some(description) = &self.description {
            fields[DESCRIPTION] = json!(description);
        }
        fields
    }
}

/// Why a write of a menu link was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuLinkRefused {
    /// The writer may not change the menus of the site.
    Denied,
    /// The site has no menu of that name.
    UnknownMenu,
    /// A menu link written without its menu: only
    /// [`ItemService::create_menu_link`] makes one.
    NoMenu,
    /// The type `menu_link` is not the kernel's.
    NoMenuLinkType,
}

impl std::fmt::Display for MenuLinkRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Denied => "access denied",
            Self::UnknownMenu => "This site has no such menu",
            Self::NoMenu => "A menu link is made in a menu",
            Self::NoMenuLinkType => "This site has no menu link type",
        })
    }
}

impl std::error::Error for MenuLinkRefused {}

/// Refuse an item of `kind` written by a path that cannot say where it is: a
/// comment, which is on a host, a menu link, which is in a menu, a translation,
/// which is of another item, and a profile, which is an account's.
///
/// # Errors
///
/// The kind's own refusal.
pub(crate) fn refuse_unplaced(kind: Option<&str>) -> Result<()> {
    match kind {
        Some(COMMENT_KIND) => Err(super::comment_kind::CommentRefused::NoHost.into()),
        Some(MENU_LINK_KIND) => Err(MenuLinkRefused::NoMenu.into()),
        Some(TRANSLATION_KIND) => Err(super::item_service::TranslationRefused::OfNoItem.into()),
        kind => super::profile_kind::refuse_making(kind),
    }
}

/// Hold the menu `name` of the site written now until the transaction on `conn`
/// ends, so that it is neither deleted nor renamed under the link about to be
/// stored in it, and lock it ([`crate::content::menu_tree::lock_menus`]), so
/// that no other write changes its links meanwhile. A standard menu without a
/// record, which every site has all the same, is given one.
///
/// # Errors
///
/// [`MenuLinkRefused::UnknownMenu`], or a statement's failure.
pub(crate) async fn hold_menu(conn: &mut PgConnection, name: &str) -> Result<()> {
    let tenant = crate::tenant_scope::write_tenant();
    if lock_menu(conn, tenant, name).await? {
        return super::menu_tree::lock_menus(conn, &[name]).await;
    }
    if let Some((name, label)) = STANDARD_MENUS.iter().find(|(menu, _)| *menu == name) {
        sqlx::query(
            "INSERT INTO menu (tenant_id, name, label) VALUES ($1, $2, $3) \
             ON CONFLICT (tenant_id, name) DO NOTHING",
        )
        .bind(tenant)
        .bind(name)
        .bind(label)
        .execute(&mut *conn)
        .await
        .context("failed to give a standard menu its record")?;
        if lock_menu(conn, tenant, name).await? {
            return super::menu_tree::lock_menus(conn, &[name]).await;
        }
    }
    Err(MenuLinkRefused::UnknownMenu.into())
}

/// The menu the link `id` of the request's site is in.
///
/// # Errors
///
/// The statement's failure.
pub(crate) async fn menu_of(pool: &sqlx::PgPool, id: Uuid) -> Result<Option<String>> {
    let menu: Option<Option<String>> = sqlx::query_scalar(
        "SELECT menu_name FROM item WHERE id = $1 AND kind = $2 AND tenant_id = $3",
    )
    .bind(id)
    .bind(MENU_LINK_CODE)
    .bind(crate::tenant_scope::write_tenant())
    .fetch_optional(pool)
    .await
    .context("failed to read a link's menu")?;
    Ok(menu.flatten())
}

/// Lock the menu's row, saying whether there is one.
async fn lock_menu(conn: &mut PgConnection, tenant: Uuid, name: &str) -> Result<bool> {
    let row: Option<i32> =
        sqlx::query_scalar("SELECT 1 FROM menu WHERE tenant_id = $1 AND name = $2 FOR KEY SHARE")
            .bind(tenant)
            .bind(name)
            .fetch_optional(conn)
            .await
            .context("failed to hold the link's menu")?;
    Ok(row.is_some())
}

/// The refusal of a link's `parent`.
fn bad_parent() -> anyhow::Error {
    InvalidFieldValues(vec![FieldValueError::on_field(
        PARENT,
        "Parent link: is not a link of the same menu.",
    )])
    .into()
}

/// The link `fields` say theirs is under: `Ok(None)` for none, `Err` for a value
/// that names no link id as one is written ([`super::menu_tree::parent_in`]).
fn parent_of(fields: &Value) -> Result<Option<Uuid>> {
    super::menu_tree::parent_in(fields).map_err(|_| bad_parent())
}

/// Where a link of a menu is, for its check.
#[derive(Debug, Clone, Copy)]
pub(super) enum LinkIn<'a> {
    /// A new link, in this menu.
    New(&'a str),
    /// The stored link of this id, in the menu it is in.
    Stored(Uuid),
}

impl ItemService {
    /// Make a menu link: the one way one is made (`trovato generate` aside).
    ///
    /// `user` must be one who may change the site's menus
    /// ([`permission_here`]). Its title and fields are judged as any item's are,
    /// its parent must be a link of the same menu, and its menu is held until it
    /// is stored: one deleted meanwhile refuses it.
    ///
    /// # Errors
    ///
    /// [`MenuLinkRefused`], [`LiveOnly`] when it names a stage,
    /// [`InvalidFieldValues`], or a failed statement;
    /// nothing is stored.
    pub async fn create_menu_link(&self, new: NewMenuLink, user: &UserContext) -> Result<Item> {
        self.create_link(new, LinkWrite::default(), user).await
    }

    /// [`Self::create_menu_link`] for a link a person writes on a screen or with
    /// a tool, with what they ask for that a field cannot say. The address they
    /// lead it to must be free in the menu.
    ///
    /// # Errors
    ///
    /// As [`Self::create_menu_link`], and [`PathTaken`].
    pub async fn create_link(
        &self,
        mut new: NewMenuLink,
        write: LinkWrite,
        user: &UserContext,
    ) -> Result<Item> {
        if let Some(leads) = &write.leads {
            new.link = leads.value();
        }
        if !user.can(permission_here()) {
            warn!(user_id = %user.id, "menu link refused: the user may not change menus");
            return Err(MenuLinkRefused::Denied.into());
        }
        if new.stage_id.is_some_and(|stage| stage != LIVE_STAGE_ID) {
            return Err(LiveOnly {
                kind: MENU_LINK_KIND.to_string(),
            }
            .into());
        }
        let fields = new.fields();
        let input = CreateItem {
            item_type: MENU_LINK_TYPE.to_string(),
            title: new.title,
            author_id: user.id,
            status: Some(i16::from(new.enabled)),
            promote: Some(0),
            sticky: Some(0),
            fields: Some(fields),
            stage_id: Some(LIVE_STAGE_ID),
            language: new.language,
            log: None,
        };
        let made = self.create_in_menu(input, user, &new.menu, &write).await?;
        crate::menu::invalidate_config_menus();
        Ok(made)
    }

    /// Change the menu link `id`: [`Self::update_expecting`], with what a person
    /// asks for that a field cannot say. `None` when the site has no such link.
    ///
    /// # Errors
    ///
    /// As [`Self::update`], [`crate::models::item::RevisionChanged`] when the
    /// link is no longer at revision `expected`, and [`PathTaken`].
    pub async fn update_link(
        &self,
        id: Uuid,
        mut input: UpdateItem,
        write: &LinkWrite,
        expected: Option<Uuid>,
        user: &UserContext,
    ) -> Result<Option<Item>> {
        if self
            .load(id)
            .await?
            .is_none_or(|item| item.kind != MENU_LINK_CODE)
        {
            return Ok(None);
        }
        if let (Some(leads), Some(fields)) = (&write.leads, &mut input.fields) {
            fields[LINK] = leads.value();
        }
        self.update_as_link(id, input, write, expected, user).await
    }

    /// Check what a menu link alone must keep: it has a text, and its parent is
    /// another link of the same menu. One statement when it has a parent, or
    /// none when `previous` names the same one.
    ///
    /// A link named as its own parent is refused as a loop; the other loops,
    /// depth and counts are checked under the menu's lock
    /// ([`crate::content::menu_tree`]).
    pub(super) async fn check_menu_link(
        &self,
        link: LinkIn<'_>,
        title: &str,
        fields: Option<&Value>,
        previous: Option<&Value>,
    ) -> Result<()> {
        if title.trim().is_empty() {
            return Err(InvalidFieldValues(vec![FieldValueError::coded(
                super::rules::TITLE,
                super::constraints::REQUIRED,
                "Link text is required.",
            )])
            .into());
        }
        let Some(fields) = fields else {
            return Ok(());
        };
        let Some(parent) = parent_of(fields)? else {
            return Ok(());
        };
        if previous.is_some_and(|p| parent_of(p).is_ok_and(|was| was == Some(parent))) {
            return Ok(());
        }
        let (menu, id) = match link {
            LinkIn::New(menu) => (Some(menu), None),
            LinkIn::Stored(id) if id == parent => return Err(super::menu_tree::cycle()),
            LinkIn::Stored(id) => (None, Some(id)),
        };
        let found: bool = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT EXISTS (SELECT 1 FROM item WHERE id = $1 AND kind = $2 \
             AND menu_name = COALESCE($3, (SELECT l.menu_name FROM item l WHERE l.id = $4)) \
             AND tenant_id = COALESCE((SELECT l.tenant_id FROM item l WHERE l.id = $4), $5){})",
            crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(parent)
        .bind(MENU_LINK_CODE)
        .bind(menu)
        .bind(id)
        .bind(crate::tenant_scope::write_tenant())
        .fetch_one(self.pool())
        .await
        .context("failed to look up a link's parent")?;
        if found { Ok(()) } else { Err(bad_parent()) }
    }

    /// The facts the menu link rule reads about `item` for `user`
    /// ([`crate::access::menu_link::step_link`]): the permission that changes its
    /// site's menus, when the request is on that site, and, for a view that
    /// permission does not decide, whether the link may be followed. One
    /// statement for the link, and what the check of its target costs.
    ///
    /// A link that cannot be read leaves the facts as they are, which denies.
    pub(super) async fn menu_link_facts(
        &self,
        item: &Item,
        user: &UserContext,
        facts: &mut crate::access::AccessFacts,
    ) {
        // Read, not taken from `item`, which a listing rebuilds without fields.
        let stored: Option<(Uuid, Option<Value>)> =
            match sqlx::query_as("SELECT tenant_id, fields -> $2 FROM item WHERE id = $1")
                .bind(item.id)
                .bind(LINK)
                .fetch_optional(self.pool())
                .await
            {
                Ok(stored) => stored,
                Err(e) => {
                    warn!(item_id = %item.id, error = %e, "a menu link could not be read; denying");
                    None
                }
            };
        let Some((tenant, link)) = stored else {
            return;
        };
        if !crate::tenant_scope::admits(tenant) {
            return;
        }
        facts.item.menu_permission = Some(permission_here().to_string());
        if facts.operation == "view"
            && facts.item.published
            && !crate::access::menu_link::step_link(facts).allowed
            && let Some(link) = link
        {
            facts.item.target_viewable = self.may_follow_link(&link, user).await;
        }
    }

    /// Whether `user` may follow a stored `Link` value: they may view the item it
    /// names, or neither its path nor what the path is the alias of is known to
    /// be closed to them. A link that cannot be judged is not followed.
    async fn may_follow_link(&self, link: &Value, user: &UserContext) -> bool {
        if let Some(id) = field_value::link_target(link) {
            return match self.load(id).await {
                // Neither has a page to lead to, and a link to a link would be
                // decided by this very check.
                Ok(Some(target)) if stands_alone(target.kind) => {
                    Box::pin(self.check_access(&target, "view", user))
                        .await
                        .unwrap_or(false)
                }
                Ok(_) => false,
                Err(e) => {
                    warn!(item_id = %id, error = %e, "a link's item could not be read; denying");
                    false
                }
            };
        }
        let Some(uri) = link.get("uri").and_then(Value::as_str) else {
            return false;
        };
        let path = crate::menu::navigation::strip_query(uri);
        let default = match crate::models::Language::get_default(self.pool()).await {
            Ok(language) => language.map_or_else(|| "en".to_string(), |l| l.id),
            Err(e) => {
                warn!(error = %e, "the default language could not be read; denying a link");
                return false;
            }
        };
        let sources = match crate::models::UrlAlias::sources_for_aliases(
            self.pool(),
            &[path.to_string()],
            &[LIVE_STAGE_ID],
            &default,
        )
        .await
        {
            Ok(sources) => sources,
            Err(e) => {
                warn!(error = %e, "a link's address could not be read; denying");
                return false;
            }
        };
        self.path_is_open(path, user)
            && sources
                .get(path)
                .is_none_or(|source| self.path_is_open(source, user))
    }
}
