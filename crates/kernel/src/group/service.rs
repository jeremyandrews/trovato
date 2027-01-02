//! The group service (B298a): group types, groups, content and members.
//!
//! Every membership or content change writes `group_relationship` and
//! `group_stats` in one transaction, then fires `tap_group_relationship`
//! and invalidates what it touched. Adding or removing an item never re-saves
//! it: its row, `changed` and revisions stay as they were.

use std::collections::HashSet;
use std::sync::Arc;

use anyhow::{Context, Result};
use serde::Serialize;
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use super::rules::{GroupDecision, GroupRules, load_types, parse_type, scope_site};
use super::types::{GroupType, GroupTypeError, MemberState, RoleScope};
use crate::cache::generation::{CacheKind, bump};
use crate::content::{ContentTypeRegistry, ItemService};
use crate::models::{CreateItem, Item};
use crate::tap::UserContext;

/// Why a group write was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum GroupError {
    #[error("group type '{0}' does not exist")]
    UnknownType(String),
    #[error(transparent)]
    InvalidType(#[from] GroupTypeError),
    #[error("'{0}' is listed as content by group type '{1}', so it cannot be a group type")]
    ListedAsContent(String, String),
    #[error("items of type '{0}' are still in groups of this type")]
    ContentTypeInUse(String),
    #[error("{0} is not a group")]
    NotAGroup(Uuid),
    #[error("item {0} does not exist")]
    NoItem(Uuid),
    #[error("a group cannot hold another group")]
    Nested,
    #[error("a profile belongs to its account, not to a group")]
    Profile,
    #[error("groups of type '{group_type}' cannot hold items of type '{item_type}'")]
    ContentTypeNotAllowed {
        group_type: String,
        item_type: String,
    },
    #[error("the item is already in {0} groups of this type, its limit")]
    Cardinality(u32),
    #[error("the group has {0} members, its limit")]
    MemberLimit(u32),
    #[error("the anonymous user cannot be a member")]
    AnonymousMember,
    #[error("user {0} does not exist")]
    NoUser(Uuid),
    #[error("you may not do that in this group")]
    NotAllowed,
    #[error("the group's join policy is {policy}, which does not allow that")]
    JoinPolicy { policy: &'static str },
    #[error("you are already a member of the group")]
    AlreadyMember,
    #[error("a request to join is already waiting")]
    AlreadyPending,
    #[error("the user already has an invitation")]
    AlreadyInvited,
    #[error("there is no pending request from this user")]
    NotPending,
    #[error("there is no invitation to answer")]
    NotInvited,
    #[error("the invitation has expired")]
    InviteExpired,
    #[error("no user matches '{0}'")]
    UnknownUserName(String),
    #[error("group type '{0}' is the network's, so a site cannot save or delete it")]
    NetworkType(String),
    #[error("group type '{0}' is owned by a site, so the network cannot take its name")]
    SiteType(String),
    /// A site's new group type named like an item type the site does not own
    /// (the network's): the words item types give for a taken name
    /// (`CreateContentTypeError::AlreadyExists`).
    #[error("A content type with machine name '{0}' already exists.")]
    ItemTypeTaken(String),
    #[error("user {0} is not a member of the group")]
    NotMember(Uuid),
    #[error("'{0}' is not an individual role of this group type")]
    UnknownRole(String),
}

/// A group's counts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, sqlx::FromRow)]
pub struct GroupStats {
    pub group_id: Uuid,
    /// Active members.
    pub member_count: i32,
    /// Items in the group.
    pub content_count: i32,
    /// Unix seconds of the last membership or content change.
    pub last_activity: i64,
}

/// The most groups of one type the directory lists
/// ([`GroupService::directory`]).
pub const DIRECTORY_GROUPS_PER_TYPE: i64 = 100;

/// One group type of the directory, with the groups of it the viewer may see.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DirectoryType {
    /// The type's machine name.
    pub machine_name: String,
    /// The type's label.
    pub label: String,
    /// How a user becomes a member of its groups.
    pub join_policy: super::types::JoinPolicy,
    /// Whether outsiders are shut out of its groups.
    pub visibility: super::types::GroupVisibility,
    /// Its published groups the viewer may view, most recently changed first.
    pub groups: Vec<DirectoryGroup>,
}

/// One group of the directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DirectoryGroup {
    /// The group item.
    pub group_id: Uuid,
    /// Its title.
    pub title: String,
    /// Its active members.
    pub member_count: i32,
    /// The items in it.
    pub content_count: i32,
}

/// What `tap_group_relationship` receives.
#[derive(Debug, Serialize)]
struct RelationshipEvent<'a> {
    /// `insert`, `update` or `delete`.
    event: &'a str,
    /// `member` or `content`.
    kind: &'a str,
    /// What the user did: `create`, `add`, `remove`, `join`, `leave`, `request`,
    /// `approve`, `reject`, `invite`, `accept`, `decline`, `role_change`,
    /// `content_add` or `content_remove`.
    action: &'a str,
    group_id: Uuid,
    group_type: &'a str,
    target_type: &'a str,
    target_id: Uuid,
    #[serde(skip_serializing_if = "Option::is_none")]
    state: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    roles: Option<&'a [String]>,
}

pub(super) fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// Groups: types, groups, their content and their members.
pub struct GroupService {
    pub(super) pool: PgPool,
    pub(super) items: Arc<ItemService>,
    content_types: Arc<ContentTypeRegistry>,
    pub(super) email: std::sync::OnceLock<Arc<crate::services::email::EmailService>>,
}

/// What a test watches membership events with: the event's JSON and the
/// tenant the event ran in (`None` outside a scope).
pub type EventProbe = Arc<dyn Fn(&str, Option<Uuid>) + Send + Sync>;

impl GroupService {
    /// A service over `items`, whose rule source it shares.
    pub fn new(
        pool: PgPool,
        items: Arc<ItemService>,
        content_types: Arc<ContentTypeRegistry>,
    ) -> Self {
        // The conversation gathers (B298d) read these two tables.
        super::conversation::register_gather_tables();
        Self {
            pool,
            items,
            content_types,
            email: std::sync::OnceLock::new(),
        }
    }

    /// Watch every membership event, with the tenant it ran in. A test seam:
    /// nothing in the kernel sets it.
    #[doc(hidden)]
    pub fn set_event_probe(&self, probe: EventProbe) {
        self.rules().set_event_probe(probe);
    }

    /// Give the service the mail queue its flows notify through.
    pub fn set_email(&self, email: Arc<crate::services::email::EmailService>) {
        let _ = self.email.set(email);
    }

    pub(super) fn rules(&self) -> &GroupRules {
        self.items.group_rules()
    }

    /// Reload this server's copy of the group types, and tell every other
    /// server to.
    async fn types_changed(&self, name: &str, owner: Option<Uuid>, items: &[Uuid]) {
        // Every viewer's grants computed with this type (B298b): its roles
        // and their mappings are what they were computed from.
        self.rules().forget_type(name, owner).await;
        if let Err(e) = self.rules().reload().await {
            tracing::warn!(error = %e, "failed to reload group types after a write");
            self.rules().clear();
        }
        bump(CacheKind::GroupTypes);
        // Any page may hold a menu, which shows the title of a page in a group or not.
        crate::edge_cache::purge([
            crate::edge_cache::tags::ITEMS,
            crate::edge_cache::tags::SITE,
        ]);
        // The static search index is built as the anonymous visitor, and the
        // change can show or hide the type's groups and content to them:
        // queue those items, after the reload, so the drain renders them
        // under the new rules.
        let queued: Vec<crate::search::index_queue::Queued> = items
            .iter()
            .copied()
            .map(crate::search::index_queue::Queued::upsert)
            .collect();
        for chunk in queued.chunks(crate::search::index_queue::MAX_ENQUEUE) {
            if let Err(e) =
                crate::search::index_queue::enqueue(&self.pool, chunk, "group_type").await
            {
                tracing::warn!(error = %e, group_type = %name, "failed to queue a group type's items for the search index");
            }
        }
    }

    // -----------------------------------------------------------------------
    // Group types
    // -----------------------------------------------------------------------

    /// Every group type the current request's site sees: the network's
    /// and, on a site, its own (hosted tenancy part 7).
    pub async fn list_types(&self) -> Result<Vec<GroupType>> {
        let mut types = visible_types(load_types(&self.pool).await?, scope_site());
        types.sort_by(|a, b| a.machine_name.cmp(&b.machine_name));
        Ok(types)
    }

    /// The group types the current request's site owns: on a site, its own
    /// types and never the network's (BG65); elsewhere the network's.
    pub async fn list_own_types(&self) -> Result<Vec<GroupType>> {
        let owner = scope_site();
        let mut types: Vec<GroupType> = load_types(&self.pool)
            .await?
            .into_iter()
            .filter(|(o, _)| *o == owner)
            .map(|(_, t)| t)
            .collect();
        types.sort_by(|a, b| a.machine_name.cmp(&b.machine_name));
        Ok(types)
    }

    /// The group type named `name`.
    pub async fn get_type(&self, name: &str) -> Result<Option<GroupType>> {
        Ok(self.rules().types().await?.get(name).cloned())
    }

    /// Create or replace a group type, creating its item type when the site
    /// has none of that name.
    ///
    /// Refused when it is invalid, when another type lists it as content, or
    /// when it drops a content type whose items are still in its groups (they
    /// would leave group rules silently).
    ///
    /// Saved on a site's own host, the type is that site's: refused when the
    /// network has a type of that name, and a new one is refused when the
    /// network has an item type of that name, which the site's type would
    /// otherwise share (BG65). Its item type is the site's own. Saved
    /// anywhere else, it is a network type every site sees: refused when a
    /// site owns a type of that name.
    pub async fn save_type(&self, group_type: &GroupType) -> Result<()> {
        // Site roles are stored by machine name, whatever the caller named
        // them by (a plugin or a file from before machine names).
        let canonical = group_type.with_site_role_machine_names();
        let group_type = &canonical;
        let owner = scope_site();
        let stored = load_types(&self.pool).await?;
        match owner {
            Some(_)
                if stored
                    .iter()
                    .any(|(o, t)| o.is_none() && t.machine_name == group_type.machine_name) =>
            {
                return Err(GroupError::NetworkType(group_type.machine_name.clone()).into());
            }
            None if stored
                .iter()
                .any(|(o, t)| o.is_some() && t.machine_name == group_type.machine_name) =>
            {
                return Err(GroupError::SiteType(group_type.machine_name.clone()).into());
            }
            _ => {}
        }
        // A site's new type must end up with the site's own item type: checked
        // once the item type below exists, so a network item type created
        // meanwhile is caught too.
        let new_site_type = owner.is_some()
            && !stored
                .iter()
                .any(|(o, t)| *o == owner && t.machine_name == group_type.machine_name);
        // A network type is seen by every site, so it is checked against
        // every site's types: it must not nest with any of them. A site's
        // own type is checked against what that site sees.
        let existing: Vec<GroupType> = if owner.is_none() {
            stored.into_iter().map(|(_, t)| t).collect()
        } else {
            visible_types(stored, owner)
        };
        let others: HashSet<String> = existing
            .iter()
            .filter(|t| t.machine_name != group_type.machine_name)
            .map(|t| t.machine_name.clone())
            .collect();
        group_type
            .validate(&others)
            .map_err(GroupError::InvalidType)?;
        if let Some(lister) = existing.iter().find(|t| {
            t.machine_name != group_type.machine_name
                && t.content_type(&group_type.machine_name).is_some()
        }) {
            return Err(GroupError::ListedAsContent(
                group_type.machine_name.clone(),
                lister.machine_name.clone(),
            )
            .into());
        }
        if self
            .content_types
            .get_or_load(&group_type.machine_name)
            .await?
            .is_none()
        {
            match self
                .content_types
                .create(
                    &group_type.machine_name,
                    &group_type.label,
                    None,
                    serde_json::json!({ "fields": [] }),
                )
                .await
            {
                Ok(()) => {}
                // Created meanwhile by another writer: it exists, as wanted.
                Err(crate::content::CreateContentTypeError::AlreadyExists { .. }) => {}
                Err(e) => return Err(anyhow::anyhow!("create the group item type: {e}")),
            }
        }
        // On a site, a new type's item type is the site's own or the name is
        // taken, by a type the kernel or a plugin ships, whose items on this
        // site would otherwise become groups. Once the site owns it, it stays the
        // site's whatever is shipped later.
        if let Some(site) = owner.filter(|_| new_site_type)
            && crate::models::ItemType::find_own(&self.pool, site, &group_type.machine_name)
                .await?
                .is_none()
        {
            return Err(GroupError::ItemTypeTaken(group_type.machine_name.clone()).into());
        }
        // Every site sees a network type, and each has item types of its own, so
        // each needs the ones this type is made of. A site that wrote a type of
        // the new group type's name keeps it, and its items must not become
        // groups: the name is taken.
        if owner.is_none() {
            let new = !existing
                .iter()
                .any(|t| t.machine_name == group_type.machine_name);
            if new
                && crate::services::site_templates::written_by_a_site(
                    &self.pool,
                    &group_type.machine_name,
                )
                .await?
            {
                return Err(GroupError::SiteType(group_type.machine_name.clone()).into());
            }
            let mut made_of = vec![group_type.machine_name.clone()];
            made_of.extend(group_type.content_types.iter().map(|c| c.item_type.clone()));
            if crate::services::site_templates::give_item_types(&self.pool, &made_of).await? > 0 {
                self.content_types.reload_from_db().await?;
                crate::cache::generation::bump(crate::cache::generation::CacheKind::ContentTypes);
            }
        }

        let mut config = serde_json::to_value(group_type).context("serialize group type")?;
        if let Some(obj) = config.as_object_mut() {
            obj.remove("machine_name");
            obj.remove("label");
        }

        // The stored type is locked while its content is checked and it is
        // replaced: `add_content` holds the same row in share mode while it
        // checks an item against it, so an item cannot be added under the
        // old config after the check below and stay in a group whose type
        // no longer lists it.
        let mut tx = self.pool.begin().await?;
        let stored: Option<(String, String, serde_json::Value)> = sqlx::query_as(
            "SELECT machine_name, label, config FROM group_type \
             WHERE machine_name = $1 AND tenant_id IS NOT DISTINCT FROM $2 FOR UPDATE",
        )
        .bind(&group_type.machine_name)
        .bind(owner)
        .fetch_optional(&mut *tx)
        .await
        .context("lock group type")?;
        let new = stored.is_none();
        if let Some((machine_name, label, stored)) = stored {
            let old = parse_type(machine_name, label, stored)?;
            let dropped: Vec<String> = old
                .content_types
                .iter()
                .filter(|c| group_type.content_type(&c.item_type).is_none())
                .map(|c| c.item_type.clone())
                .collect();
            if !dropped.is_empty() {
                let in_use: Option<String> = sqlx::query_scalar(
                    "SELECT i.type FROM group_relationship gc \
                     JOIN item g ON g.id = gc.group_id \
                     JOIN item i ON i.id = gc.target_id \
                     WHERE gc.kind = 'content' AND gc.target_type = 'item' \
                       AND g.type = $1 AND i.type = ANY($2) \
                       AND ($3::uuid IS NULL OR g.tenant_id = $3) LIMIT 1",
                )
                .bind(&group_type.machine_name)
                .bind(&dropped)
                .bind(owner)
                .fetch_optional(&mut *tx)
                .await
                .context("check content types in use")?;
                if let Some(t) = in_use {
                    return Err(GroupError::ContentTypeInUse(t).into());
                }
            }
        }
        let at = now();
        // One arbiter per owner: the network's names, or the site's.
        let upsert = if owner.is_some() {
            "INSERT INTO group_type (machine_name, label, config, created, changed, tenant_id) \
             VALUES ($1, $2, $3, $4, $4, $5) \
             ON CONFLICT (tenant_id, machine_name) WHERE tenant_id IS NOT NULL DO UPDATE \
             SET label = EXCLUDED.label, config = EXCLUDED.config, changed = EXCLUDED.changed"
        } else {
            "INSERT INTO group_type (machine_name, label, config, created, changed, tenant_id) \
             VALUES ($1, $2, $3, $4, $4, $5) \
             ON CONFLICT (machine_name) WHERE tenant_id IS NULL DO UPDATE \
             SET label = EXCLUDED.label, config = EXCLUDED.config, changed = EXCLUDED.changed"
        };
        sqlx::query(upsert)
            .bind(&group_type.machine_name)
            .bind(&group_type.label)
            .bind(&config)
            .bind(at)
            .bind(owner)
            .execute(&mut *tx)
            .await
            .context("save group type")?;
        if new {
            // An item of this type is a group from here on: what one shows is
            // no longer public by its use.
            crate::aggregate::media_uses::close_type(&mut tx, &group_type.machine_name, owner)
                .await?;
        }
        tx.commit().await?;
        let items = crate::search::index_queue::group_type_items(
            &self.pool,
            &group_type.machine_name,
            owner,
        )
        .await
        .unwrap_or_else(|e| {
            tracing::warn!(error = %e, "failed to find a group type's items for the search index");
            Vec::new()
        });
        self.types_changed(&group_type.machine_name, owner, &items)
            .await;
        Ok(())
    }

    /// Delete a group type. Its groups stay as items of their item type, but
    /// their memberships, content and counts go with the type, in one
    /// transaction: their items fall back to site access. The item type is
    /// left for the administrator to delete.
    ///
    /// On a site's own host only the site's own type of that name is
    /// deleted, with its groups' relationships on that site; a network type
    /// is refused there. Elsewhere the network's type is deleted.
    pub async fn delete_type(&self, name: &str) -> Result<bool> {
        let owner = scope_site();
        let stored = load_types(&self.pool).await?;
        if owner.is_some()
            && stored
                .iter()
                .any(|(o, t)| o.is_none() && t.machine_name == name)
        {
            return Err(GroupError::NetworkType(name.to_string()).into());
        }
        // No type of this name is ours: nothing to delete, and above all not
        // the groups of another owner's type of the same name.
        if !stored
            .iter()
            .any(|(o, t)| *o == owner && t.machine_name == name)
        {
            return Ok(false);
        }
        let mut tx = self.pool.begin().await?;
        // Its items leave group rules: found before their relationships go.
        let items = crate::search::index_queue::group_type_items(&mut *tx, name, owner).await?;
        sqlx::query(
            "DELETE FROM group_relationship gr USING item g \
             WHERE g.id = gr.group_id AND g.type = $1 \
               AND ($2::uuid IS NULL OR g.tenant_id = $2)",
        )
        .bind(name)
        .bind(owner)
        .execute(&mut *tx)
        .await
        .context("delete the type's relationships")?;
        sqlx::query(
            "DELETE FROM group_stats s USING item g WHERE g.id = s.group_id AND g.type = $1 \
               AND ($2::uuid IS NULL OR g.tenant_id = $2)",
        )
        .bind(name)
        .bind(owner)
        .execute(&mut *tx)
        .await
        .context("delete the type's stats")?;
        let deleted = sqlx::query(
            "DELETE FROM group_type WHERE machine_name = $1 AND tenant_id IS NOT DISTINCT FROM $2",
        )
        .bind(name)
        .bind(owner)
        .execute(&mut *tx)
        .await
        .context("delete group type")?
        .rows_affected()
            > 0;
        crate::aggregate::media_uses::lock_and_sync(&mut tx, &items).await?;
        tx.commit().await?;
        self.types_changed(name, owner, &items).await;
        Ok(deleted)
    }

    // -----------------------------------------------------------------------
    // Groups
    // -----------------------------------------------------------------------

    /// Create a group of `group_type` titled `title`, authored by `creator`,
    /// with its counts and, when the type says so, the creator as its first
    /// active member holding the type's creator roles.
    ///
    /// The item is written by [`ItemService`] (its taps, alias and revision
    /// included), and the counts and the creator membership are written in
    /// the item's own transaction: no reader ever sees the group without
    /// them, and a failure leaves nothing behind. Every other create of an
    /// item of a group type gives its group the same.
    pub async fn create_group(
        &self,
        group_type: &str,
        title: &str,
        status: i16,
        creator: &UserContext,
    ) -> Result<Item> {
        let set = self.rules().types().await?;
        let t = set
            .get(group_type)
            .cloned()
            .ok_or_else(|| GroupError::UnknownType(group_type.to_string()))?;
        let seed = GroupSeed::for_new_group(&self.pool, &t, creator).await?;
        self.items
            .create_seeded(
                CreateItem {
                    item_type: group_type.to_string(),
                    title: title.to_string(),
                    author_id: creator.id,
                    status: Some(status),
                    promote: Some(0),
                    sticky: Some(0),
                    fields: Some(serde_json::json!({})),
                    stage_id: Some(crate::models::stage::LIVE_STAGE_ID),
                    language: None,
                    log: Some("Group created".to_string()),
                },
                creator,
                &seed,
            )
            .await
    }

    /// The group `group_id` and its type, locked for this transaction.
    pub(super) async fn lock_group(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        group_id: Uuid,
    ) -> Result<(Item, GroupType)> {
        let (item, t, _) = self.lock_group_on_site(tx, group_id).await?;
        Ok((item, t))
    }

    /// [`Self::lock_group`] with the group's site: the one check every group
    /// write makes (hosted tenancy part 7). Another site's group is not a
    /// group here, exactly as a missing one is not, and its type is the one
    /// the group's own site sees, whatever the current scope. Everything the
    /// write then adds (an item, a member's relationship) is held to this
    /// site.
    pub(super) async fn lock_group_on_site(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        group_id: Uuid,
    ) -> Result<(Item, GroupType, Uuid)> {
        #[derive(sqlx::FromRow)]
        struct Locked {
            #[sqlx(flatten)]
            item: Item,
            tenant_id: Uuid,
        }
        let locked: Option<Locked> =
            sqlx::query_as(sqlx::AssertSqlSafe(crate::tenant_scope::scoped_sql(
                "SELECT id, current_revision_id, type, title, author_id, status, created, changed, \
             promote, sticky, fields, stage_id, language, item_group_id, retention_days, \
             comment_mode, kind, tenant_id FROM item WHERE id = $1 /*TENANT*/ FOR UPDATE",
            )))
            .bind(group_id)
            .fetch_optional(&mut **tx)
            .await
            .context("lock group")?;
        let Locked { item, tenant_id } = locked.ok_or(GroupError::NotAGroup(group_id))?;
        let t = self
            .rules()
            .types_for(tenant_id)
            .await?
            .get(&item.item_type)
            .cloned()
            .ok_or(GroupError::NotAGroup(group_id))?;
        Ok((item, t, tenant_id))
    }

    /// A group's counts.
    /// Another site's group has none here.
    pub async fn stats(&self, group_id: Uuid) -> Result<Option<GroupStats>> {
        Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT s.group_id, s.member_count, s.content_count, s.last_activity \
             FROM group_stats s JOIN item g ON g.id = s.group_id WHERE s.group_id = $1{}",
            crate::tenant_scope::sql_filter("g.tenant_id")
        )))
        .bind(group_id)
        .fetch_optional(&self.pool)
        .await?)
    }

    /// The group directory as `user` sees it here, by type label: every
    /// group type the current request's site sees (the network's and, on a
    /// site, its own) and, for the type named `only` (every type when it is
    /// `None`), its published groups on `stages` that `user` may view, with
    /// their counts. A type not asked for, and a name of no type, gets no
    /// groups, so a caller filtered to one type pays for that type alone.
    ///
    /// A type's groups are those `user` may view among its first
    /// [`DIRECTORY_GROUPS_PER_TYPE`] published groups, most recently changed
    /// first: the limit is on the candidates, so a viewer may be shown fewer
    /// than the limit while viewable groups lie past it.
    ///
    /// The groups are decided by the item check
    /// ([`ItemService::access_batch`]), the one rule every listing uses,
    /// and every read is filtered to the request's site, so another site's
    /// group, type or count never appears. A type costs the same statements
    /// whatever its number of groups: its candidates, the batch access
    /// decision and its counts are read once each.
    pub async fn directory(
        &self,
        user: &UserContext,
        stages: &[Uuid],
        only: Option<&str>,
    ) -> Result<Vec<DirectoryType>> {
        let set = self.rules().types().await?;
        let mut types: Vec<&GroupType> = set.iter().collect();
        types.sort_by(|a, b| {
            a.label
                .cmp(&b.label)
                .then_with(|| a.machine_name.cmp(&b.machine_name))
        });
        let mut out = Vec::with_capacity(types.len());
        for t in types {
            let groups = if only.is_none_or(|name| name == t.machine_name) {
                self.directory_groups(&t.machine_name, user, stages).await?
            } else {
                Vec::new()
            };
            out.push(DirectoryType {
                machine_name: t.machine_name.clone(),
                label: t.label.clone(),
                join_policy: t.join_policy,
                visibility: t.visibility,
                groups,
            });
        }
        Ok(out)
    }

    /// One type's groups of [`Self::directory`]: its candidates, the access
    /// decision on them and their counts, a statement each.
    async fn directory_groups(
        &self,
        machine_name: &str,
        user: &UserContext,
        stages: &[Uuid],
    ) -> Result<Vec<DirectoryGroup>> {
        let candidates = Item::list_filtered_on_stages(
            &self.pool,
            Some(machine_name),
            Some(1),
            stages,
            DIRECTORY_GROUPS_PER_TYPE,
            0,
        )
        .await
        .context("list a type's groups")?;
        // The decisions alone: the directory shows a group's id and title,
        // never its fields, so field access has nothing to decide.
        let allowed = self.items.access_batch(&candidates, "view", user).await;
        let visible: Vec<Item> = candidates
            .into_iter()
            .zip(allowed)
            .filter_map(|(item, allowed)| allowed.then_some(item))
            .collect();
        if visible.is_empty() {
            return Ok(Vec::new());
        }
        let ids: Vec<Uuid> = visible.iter().map(|g| g.id).collect();
        let counts: std::collections::HashMap<Uuid, (i32, i32)> =
            sqlx::query_as::<_, (Uuid, i32, i32)>(sqlx::AssertSqlSafe(
                crate::tenant_scope::scoped_sql(
                    "SELECT group_id, member_count, content_count FROM group_stats \
                     WHERE group_id = ANY($1) \
                     AND group_id IN (SELECT id FROM item WHERE id = ANY($1) /*TENANT*/)",
                ),
            ))
            .bind(&ids)
            .fetch_all(&self.pool)
            .await
            .context("read a type's group counts")?
            .into_iter()
            .map(|(id, members, content)| (id, (members, content)))
            .collect();
        Ok(visible
            .into_iter()
            .map(|g| {
                let (member_count, content_count) = counts.get(&g.id).copied().unwrap_or((0, 0));
                DirectoryGroup {
                    group_id: g.id,
                    title: g.title,
                    member_count,
                    content_count,
                }
            })
            .collect())
    }

    // -----------------------------------------------------------------------
    // Content
    // -----------------------------------------------------------------------

    /// Put `item_id` in the group `group_id`. Adding an item already there
    /// does nothing. Refused for a type the group's type does not list, for
    /// a group item, for an account's profile or a translation of one, and past the content type's cardinality.
    pub async fn add_content(&self, group_id: Uuid, item_id: Uuid) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        let (group, _, tenant) = self.lock_group_on_site(&mut tx, group_id).await?;
        // Locking the item serializes two additions of it, so cardinality
        // holds under concurrency. Only an item on the group's own site can
        // join it: another site's is refused as a missing one is.
        let item: Option<(String, bool)> = sqlx::query_as(
            "SELECT type, kind = 4 OR EXISTS (SELECT 1 FROM item original \
                 WHERE original.id = item.host_id AND original.kind = 4) \
             FROM item WHERE id = $1 AND tenant_id = $2 FOR UPDATE",
        )
        .bind(item_id)
        .bind(tenant)
        .fetch_optional(&mut *tx)
        .await
        .context("lock item")?;
        let (item_type, profile) = item.ok_or(GroupError::NoItem(item_id))?;
        if profile {
            return Err(GroupError::Profile.into());
        }
        // The group's type as stored, held in share mode until this commits,
        // so `save_type` cannot drop the item's type from it meanwhile; and
        // whether the item is itself a group, from the same table.
        let stored: Option<(String, String, serde_json::Value)> = sqlx::query_as(
            "SELECT machine_name, label, config FROM group_type \
             WHERE machine_name = $1 AND (tenant_id IS NULL OR tenant_id = $2) FOR SHARE",
        )
        .bind(&group.item_type)
        .bind(tenant)
        .fetch_optional(&mut *tx)
        .await
        .context("lock group type")?;
        let Some((machine_name, label, stored)) = stored else {
            return Err(GroupError::NotAGroup(group_id).into());
        };
        let t = parse_type(machine_name, label, stored)?;
        let nested: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM group_type WHERE machine_name = $1 \
             AND (tenant_id IS NULL OR tenant_id = $2))",
        )
        .bind(&item_type)
        .bind(tenant)
        .fetch_one(&mut *tx)
        .await?;
        if nested {
            return Err(GroupError::Nested.into());
        }
        let Some(allowed) = t.content_type(&item_type) else {
            return Err(GroupError::ContentTypeNotAllowed {
                group_type: t.machine_name.clone(),
                item_type,
            }
            .into());
        };
        let already: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM group_relationship WHERE group_id = $1 \
             AND kind = 'content' AND target_type = 'item' AND target_id = $2)",
        )
        .bind(group_id)
        .bind(item_id)
        .fetch_one(&mut *tx)
        .await?;
        if already {
            return Ok(());
        }
        let in_type: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM group_relationship gc JOIN item g ON g.id = gc.group_id \
             WHERE gc.kind = 'content' AND gc.target_type = 'item' AND gc.target_id = $1 \
               AND g.type = $2 AND g.tenant_id = $3",
        )
        .bind(item_id)
        .bind(&t.machine_name)
        .bind(tenant)
        .fetch_one(&mut *tx)
        .await?;
        if in_type >= i64::from(allowed.cardinality) {
            return Err(GroupError::Cardinality(allowed.cardinality).into());
        }
        sqlx::query(
            "INSERT INTO group_relationship \
             (id, group_id, kind, target_type, target_id, state, created, tenant_id) \
             VALUES ($1, $2, 'content', 'item', $3, 'active', $4, $5)",
        )
        .bind(Uuid::now_v7())
        .bind(group_id)
        .bind(item_id)
        .bind(now())
        .bind(tenant)
        .execute(&mut *tx)
        .await
        .context("add group content")?;
        // Its members' alone from here on, and so is what it shows.
        crate::aggregate::media_uses::sync(&mut tx, &[item_id]).await?;
        bump_stats(&mut tx, group_id, 0, 1).await?;
        tx.commit().await?;

        self.content_changed("insert", "content_add", &group, item_id)
            .await;
        Ok(())
    }

    /// Take `item_id` out of the group `group_id`. Whether it was there.
    pub async fn remove_content(&self, group_id: Uuid, item_id: Uuid) -> Result<bool> {
        let mut tx = self.pool.begin().await?;
        let (group, _) = self.lock_group(&mut tx, group_id).await?;
        let removed = sqlx::query(
            "DELETE FROM group_relationship WHERE group_id = $1 \
             AND kind = 'content' AND target_type = 'item' AND target_id = $2",
        )
        .bind(group_id)
        .bind(item_id)
        .execute(&mut *tx)
        .await
        .context("remove group content")?
        .rows_affected()
            > 0;
        if removed {
            crate::aggregate::media_uses::lock_and_sync(&mut tx, &[item_id]).await?;
            bump_stats(&mut tx, group_id, 0, -1).await?;
        }
        tx.commit().await?;
        if removed {
            self.content_changed("delete", "content_remove", &group, item_id)
                .await;
        }
        Ok(removed)
    }

    /// The groups `item_id` is in.
    pub async fn groups_of_item(&self, item_id: Uuid) -> Result<Vec<Uuid>> {
        Ok(
            sqlx::query_scalar(sqlx::AssertSqlSafe(crate::tenant_scope::scoped_sql(
                "SELECT group_id FROM group_relationship \
             WHERE target_type = 'item' AND target_id = $1 AND kind = 'content' /*TENANT*/ \
             ORDER BY created",
            )))
            .bind(item_id)
            .fetch_all(&self.pool)
            .await?,
        )
    }

    pub(super) async fn content_changed(
        &self,
        event: &str,
        action: &str,
        group: &Item,
        item_id: Uuid,
    ) {
        let payload = RelationshipEvent {
            event,
            kind: "content",
            action,
            group_id: group.id,
            group_type: &group.item_type,
            target_type: "item",
            target_id: item_id,
            state: None,
            roles: None,
        };
        let json = serde_json::to_string(&payload).unwrap_or_default();
        self.items.grouping_changed(item_id, &json).await;
    }

    // -----------------------------------------------------------------------
    // Members
    // -----------------------------------------------------------------------

    /// Make `user_id` a member of `group_id` in `state`, or change the state
    /// of their membership. Refused for the anonymous user, for an id that is
    /// not a user, and when it would take the group's active members past the
    /// type's `max_members`.
    pub async fn add_member(
        &self,
        group_id: Uuid,
        user_id: Uuid,
        state: MemberState,
    ) -> Result<()> {
        if user_id.is_nil() {
            return Err(GroupError::AnonymousMember.into());
        }
        let mut tx = self.pool.begin().await?;
        let (group, t) = self.lock_group(&mut tx, group_id).await?;
        // Before anything else: a membership row left for an id that is not
        // a user is neither confirmed nor promoted, and a full group does not
        // answer for an unknown user.
        lock_member_user(&mut tx, user_id).await?;
        let current: Option<String> = sqlx::query_scalar(
            "SELECT state FROM group_relationship WHERE group_id = $1 \
             AND kind = 'member' AND target_type = 'user' AND target_id = $2",
        )
        .bind(group_id)
        .bind(user_id)
        .fetch_optional(&mut *tx)
        .await?;
        if current.as_deref() == Some(state.as_str()) {
            return Ok(());
        }
        if state == MemberState::Active
            && let Some(max) = t.max_members
        {
            // The group row is locked, so this count cannot race another
            // join of the same group. A user deletion lowering it meanwhile
            // only makes it higher than the truth, which refuses, never
            // overfills.
            let active: i32 = sqlx::query_scalar(
                "SELECT COALESCE((SELECT member_count FROM group_stats WHERE group_id = $1), 0)",
            )
            .bind(group_id)
            .fetch_one(&mut *tx)
            .await?;
            if i64::from(active) >= i64::from(max) {
                return Err(GroupError::MemberLimit(max).into());
            }
        }
        let event = if current.is_some() {
            sqlx::query(
                "UPDATE group_relationship SET state = $3 WHERE group_id = $1 \
                 AND kind = 'member' AND target_type = 'user' AND target_id = $2",
            )
            .bind(group_id)
            .bind(user_id)
            .bind(state.as_str())
            .execute(&mut *tx)
            .await
            .context("change membership state")?;
            "update"
        } else {
            insert_member(&mut tx, group_id, user_id, None, state).await?;
            "insert"
        };
        let was_active = current.as_deref() == Some(MemberState::Active.as_str());
        let is_active = state == MemberState::Active;
        bump_stats(
            &mut tx,
            group_id,
            i32::from(is_active) - i32::from(was_active),
            0,
        )
        .await?;
        tx.commit().await?;
        self.rules().forget_user(user_id).await;
        self.member_event(event, "add", &group, user_id, Some(state.as_str()), None)
            .await;
        Ok(())
    }

    /// End `user_id`'s membership of `group_id`, whatever its state, with its
    /// individual roles. Whether there was one.
    pub async fn remove_member(&self, group_id: Uuid, user_id: Uuid) -> Result<bool> {
        let mut tx = self.pool.begin().await?;
        let (group, _) = self.lock_group(&mut tx, group_id).await?;
        let gone: Option<String> = sqlx::query_scalar(
            "DELETE FROM group_relationship WHERE group_id = $1 \
             AND kind = 'member' AND target_type = 'user' AND target_id = $2 \
             RETURNING state",
        )
        .bind(group_id)
        .bind(user_id)
        .fetch_optional(&mut *tx)
        .await
        .context("remove member")?;
        let removed = gone.is_some();
        if let Some(state) = gone {
            let was_active = state == MemberState::Active.as_str();
            bump_stats(&mut tx, group_id, -i32::from(was_active), 0).await?;
        }
        tx.commit().await?;
        if removed {
            self.rules().forget_user(user_id).await;
            self.member_event("delete", "remove", &group, user_id, None, None)
                .await;
        }
        Ok(removed)
    }

    /// Replace `user_id`'s individual roles in `group_id` with `roles`, each
    /// an individual role of the group's type. The user must be a member (in
    /// any state; the roles apply once the membership is active).
    pub async fn set_individual_roles(
        &self,
        group_id: Uuid,
        user_id: Uuid,
        roles: &[String],
    ) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        let (group, t) = self.lock_group(&mut tx, group_id).await?;
        for name in roles {
            if t.role(name)
                .is_none_or(|r| r.scope != RoleScope::Individual)
            {
                return Err(GroupError::UnknownRole(name.clone()).into());
            }
        }
        let rel: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM group_relationship WHERE group_id = $1 \
             AND kind = 'member' AND target_type = 'user' AND target_id = $2",
        )
        .bind(group_id)
        .bind(user_id)
        .fetch_optional(&mut *tx)
        .await?;
        let rel = rel.ok_or(GroupError::NotMember(user_id))?;
        sqlx::query("DELETE FROM group_membership_role WHERE relationship_id = $1")
            .bind(rel)
            .execute(&mut *tx)
            .await?;
        let unique: Vec<&String> = roles
            .iter()
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        for role in unique {
            sqlx::query(
                "INSERT INTO group_membership_role (relationship_id, role) VALUES ($1, $2)",
            )
            .bind(rel)
            .bind(role)
            .execute(&mut *tx)
            .await
            .context("assign individual role")?;
        }
        sqlx::query("UPDATE group_stats SET last_activity = $2 WHERE group_id = $1")
            .bind(group_id)
            .bind(now())
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        self.rules().forget_user(user_id).await;
        self.member_event("update", "role_change", &group, user_id, None, Some(roles))
            .await;
        Ok(())
    }

    /// The individual roles `user_id` holds in `group_id`.
    pub async fn individual_roles(&self, group_id: Uuid, user_id: Uuid) -> Result<Vec<String>> {
        Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT r.role FROM group_membership_role r \
             JOIN group_relationship gm ON gm.id = r.relationship_id \
             WHERE gm.group_id = $1 AND gm.kind = 'member' AND gm.target_id = $2{} \
             ORDER BY r.role",
            crate::tenant_scope::sql_filter("gm.tenant_id")
        )))
        .bind(group_id)
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?)
    }

    /// The state of `user_id`'s membership of `group_id`, if any.
    pub async fn membership(&self, group_id: Uuid, user_id: Uuid) -> Result<Option<MemberState>> {
        let state: Option<String> =
            sqlx::query_scalar(sqlx::AssertSqlSafe(crate::tenant_scope::scoped_sql(
                "SELECT state FROM group_relationship WHERE group_id = $1 \
             AND kind = 'member' AND target_type = 'user' AND target_id = $2 /*TENANT*/",
            )))
            .bind(group_id)
            .bind(user_id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(state.and_then(|s| match s.as_str() {
            "active" => Some(MemberState::Active),
            "pending" => Some(MemberState::Pending),
            "invited" => Some(MemberState::Invited),
            _ => None,
        }))
    }

    pub(super) async fn member_event(
        &self,
        event: &str,
        action: &str,
        group: &Item,
        user_id: Uuid,
        state: Option<&str>,
        roles: Option<&[String]>,
    ) {
        member_event(&self.items, event, action, group, user_id, state, roles).await;
    }

    // -----------------------------------------------------------------------
    // Access: the rule source's two outputs
    // -----------------------------------------------------------------------

    /// What group rules say about `op` on `item` for `user`: the item check.
    pub async fn decide(&self, item: &Item, op: &str, user: &UserContext) -> Result<GroupDecision> {
        self.rules().decide(item, op, user).await
    }

    /// The same rule as a SQL predicate over the `item` row, or `None` when
    /// group rules cannot affect the result. See [`GroupRules::predicate`].
    pub async fn access_predicate(
        &self,
        op: &str,
        user: &UserContext,
        item_types: Option<&[String]>,
    ) -> Result<Option<String>> {
        self.rules().predicate(op, user, item_types).await
    }
}

/// What a new group gets in the transaction that writes its item: its
/// counts and, when its type says so, the creator's active membership with
/// the type's creator roles.
pub(crate) struct GroupSeed {
    pub(super) member: Option<Uuid>,
    pub(super) roles: Vec<String>,
    /// Set when the new item is not a group but content of this group: the
    /// item and its relationship are one transaction (B298c).
    pub(super) into_group: Option<Uuid>,
}

impl GroupSeed {
    /// The seed of a new group of type `t` that `creator` creates: the one
    /// rule for who starts as its member, whatever route creates it.
    ///
    /// Only a person is made a member: a context that is not a signed in
    /// person, or that acts as a service account (a hand built context that
    /// names the legacy anonymous row, say), has no membership to give, and
    /// the group starts with its counts alone. An id that names no account at
    /// all is refused when the membership is written, so the group is not
    /// created.
    pub(crate) async fn for_new_group(
        pool: &PgPool,
        t: &GroupType,
        creator: &UserContext,
    ) -> Result<Self> {
        // The account is read only when the type would make the creator a
        // member at all.
        let person = t.creator_membership
            && matches!(creator.actor(), crate::tap::Actor::User(_))
            && !sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS (SELECT 1 FROM users WHERE id = $1 AND service_kind IS NOT NULL)",
            )
            .bind(creator.id)
            .fetch_one(pool)
            .await
            .context("read the group creator's account")?;
        let mut roles = if person {
            t.creator_roles.clone()
        } else {
            Vec::new()
        };
        roles.sort();
        roles.dedup();
        Ok(Self {
            member: person.then_some(creator.id),
            roles,
            into_group: None,
        })
    }

    /// Drop the creator's cached grants. Call it as soon as the group is
    /// committed, before anything that reads it as them.
    pub(crate) async fn forget_creator(&self, rules: &GroupRules) {
        if let Some(user) = self.member {
            rules.forget_user(user).await;
        }
    }

    /// Tell plugins of the creator's membership of the new group `group`.
    pub(crate) async fn announce(&self, items: &ItemService, group: &Item) {
        if let Some(user) = self.member {
            member_event(
                items,
                "insert",
                "create",
                group,
                user,
                Some(MemberState::Active.as_str()),
                Some(&self.roles),
            )
            .await;
        }
    }

    /// The group the new item is content of, when it is not itself a group.
    pub(crate) fn content_group(&self) -> Option<Uuid> {
        self.into_group
    }

    /// Write the counts and the membership of the new group `group_id`.
    pub(crate) async fn write(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        group_id: Uuid,
    ) -> Result<()> {
        if let Some(group) = self.into_group {
            return super::flows::write_content(tx, group, group_id).await;
        }
        sqlx::query(
            "INSERT INTO group_stats (group_id, member_count, content_count, last_activity) \
             VALUES ($1, $2, 0, $3)",
        )
        .bind(group_id)
        .bind(i32::from(self.member.is_some()))
        .bind(now())
        .execute(&mut **tx)
        .await
        .context("create group stats")?;
        if let Some(user) = self.member {
            lock_member_user(tx, user).await?;
            let id = insert_member(tx, group_id, user, Some(user), MemberState::Active).await?;
            for role in &self.roles {
                sqlx::query(
                    "INSERT INTO group_membership_role (relationship_id, role) VALUES ($1, $2)",
                )
                .bind(id)
                .bind(role)
                .execute(&mut **tx)
                .await
                .context("assign creator role")?;
            }
        }
        Ok(())
    }
}

/// Send one membership event of `group` to `tap_group_relationship`.
async fn member_event(
    items: &ItemService,
    event: &str,
    action: &str,
    group: &Item,
    user_id: Uuid,
    state: Option<&str>,
    roles: Option<&[String]>,
) {
    let payload = RelationshipEvent {
        event,
        kind: "member",
        action,
        group_id: group.id,
        group_type: &group.item_type,
        target_type: "user",
        target_id: user_id,
        state,
        roles,
    };
    let json = serde_json::to_string(&payload).unwrap_or_default();
    items.group_rules().probe_event(&json);
    // What the member may see changed; the group's page is one of those
    // things for every cache keyed on it.
    crate::edge_cache::purge([crate::edge_cache::tags::item_tag(group.id)]);
    items.group_event(&json).await;
}

/// Refuse `user_id` as a member unless it is a user, and hold its row until
/// the transaction commits. Every write of a member relationship calls this
/// first, in its own transaction.
pub(super) async fn lock_member_user(
    tx: &mut Transaction<'_, Postgres>,
    user_id: Uuid,
) -> Result<()> {
    // A member is a user: `target_id` has no foreign key, and a membership
    // naming no user would count toward `max_members` with no user deletion
    // ever to remove it. Hold the user's row until this commits, so deleting the user
    // waits for the membership and its trigger then removes it with the user.
    let user: Option<i32> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT 1 FROM users WHERE id = $1{} FOR KEY SHARE",
        crate::tenant_scope::sql_filter_account("")
    )))
    .bind(user_id)
    .fetch_optional(&mut **tx)
    .await
    .context("lock member user")?;
    if user.is_none() {
        return Err(GroupError::NoUser(user_id).into());
    }
    Ok(())
}

/// Write a member relationship. The caller has called [`lock_member_user`].
pub(super) async fn insert_member(
    tx: &mut Transaction<'_, Postgres>,
    group_id: Uuid,
    user_id: Uuid,
    owner: Option<Uuid>,
    state: MemberState,
) -> Result<Uuid> {
    let id = Uuid::now_v7();
    // The membership is the group's site's, whatever site the member uses
    // (readers join groups): its `tenant_id` is the group item's.
    sqlx::query(
        "INSERT INTO group_relationship \
         (id, group_id, kind, target_type, target_id, owner_id, state, created, tenant_id) \
         SELECT $1, $2, 'member', 'user', $3, $4, $5, $6, g.tenant_id FROM item g WHERE g.id = $2",
    )
    .bind(id)
    .bind(group_id)
    .bind(user_id)
    .bind(owner)
    .bind(state.as_str())
    .bind(now())
    .execute(&mut **tx)
    .await
    .context("add member")?;
    Ok(id)
}

/// Move a group's counts by `members` and `content`, in the transaction that
/// changed its relationships. An increment, not a recount: it costs the same
/// in a group of any size, and it composes with the delete triggers, which
/// decrement the same row, whichever commits first.
pub(super) async fn bump_stats(
    tx: &mut Transaction<'_, Postgres>,
    group_id: Uuid,
    members: i32,
    content: i32,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO group_stats (group_id, member_count, content_count, last_activity) \
         VALUES ($1, GREATEST($2, 0), GREATEST($3, 0), $4) \
         ON CONFLICT (group_id) DO UPDATE SET \
           member_count = GREATEST(group_stats.member_count + $2, 0), \
           content_count = GREATEST(group_stats.content_count + $3, 0), \
           last_activity = EXCLUDED.last_activity",
    )
    .bind(group_id)
    .bind(members)
    .bind(content)
    .bind(now())
    .execute(&mut **tx)
    .await
    .context("update group stats")?;
    Ok(())
}

/// The types among `stored` that `site` sees: the network's and, on a site,
/// the site's own.
fn visible_types(stored: Vec<(Option<Uuid>, GroupType)>, site: Option<Uuid>) -> Vec<GroupType> {
    stored
        .into_iter()
        .filter(|(owner, _)| super::rules::visible_to(*owner, site))
        .map(|(_, t)| t)
        .collect()
}
