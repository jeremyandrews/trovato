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

use super::rules::{GroupDecision, GroupRules, load_types};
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

/// What `tap_group_relationship` receives.
#[derive(Debug, Serialize)]
struct RelationshipEvent<'a> {
    /// `insert`, `update` or `delete`.
    event: &'a str,
    /// `member` or `content`.
    kind: &'a str,
    group_id: Uuid,
    group_type: &'a str,
    target_type: &'a str,
    target_id: Uuid,
    #[serde(skip_serializing_if = "Option::is_none")]
    state: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    roles: Option<&'a [String]>,
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// Groups: types, groups, their content and their members.
pub struct GroupService {
    pool: PgPool,
    items: Arc<ItemService>,
    content_types: Arc<ContentTypeRegistry>,
}

impl GroupService {
    /// A service over `items`, whose rule source it shares.
    pub fn new(
        pool: PgPool,
        items: Arc<ItemService>,
        content_types: Arc<ContentTypeRegistry>,
    ) -> Self {
        Self {
            pool,
            items,
            content_types,
        }
    }

    fn rules(&self) -> &GroupRules {
        self.items.group_rules()
    }

    /// Reload this server's copy of the group types, and tell every other
    /// server to.
    async fn types_changed(&self) {
        if let Err(e) = self.rules().reload().await {
            tracing::warn!(error = %e, "failed to reload group types after a write");
            self.rules().clear();
        }
        bump(CacheKind::GroupTypes);
        crate::edge_cache::purge([crate::edge_cache::tags::ITEMS.to_string()]);
    }

    // -----------------------------------------------------------------------
    // Group types
    // -----------------------------------------------------------------------

    /// Every group type.
    pub async fn list_types(&self) -> Result<Vec<GroupType>> {
        let mut types = load_types(&self.pool).await?;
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
    pub async fn save_type(&self, group_type: &GroupType) -> Result<()> {
        let existing = load_types(&self.pool).await?;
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
        if let Some(old) = existing
            .iter()
            .find(|t| t.machine_name == group_type.machine_name)
        {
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
                       AND g.type = $1 AND i.type = ANY($2) LIMIT 1",
                )
                .bind(&group_type.machine_name)
                .bind(&dropped)
                .fetch_optional(&self.pool)
                .await
                .context("check content types in use")?;
                if let Some(t) = in_use {
                    return Err(GroupError::ContentTypeInUse(t).into());
                }
            }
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

        let mut config = serde_json::to_value(group_type).context("serialize group type")?;
        if let Some(obj) = config.as_object_mut() {
            obj.remove("machine_name");
            obj.remove("label");
        }
        let at = now();
        sqlx::query(
            "INSERT INTO group_type (machine_name, label, config, created, changed) \
             VALUES ($1, $2, $3, $4, $4) \
             ON CONFLICT (machine_name) DO UPDATE \
             SET label = EXCLUDED.label, config = EXCLUDED.config, changed = EXCLUDED.changed",
        )
        .bind(&group_type.machine_name)
        .bind(&group_type.label)
        .bind(&config)
        .bind(at)
        .execute(&self.pool)
        .await
        .context("save group type")?;
        self.types_changed().await;
        Ok(())
    }

    /// Delete a group type. Its groups stay as items of their item type, but
    /// their memberships, content and counts go with the type, in one
    /// transaction: their items fall back to site access. The item type is
    /// left for the administrator to delete.
    pub async fn delete_type(&self, name: &str) -> Result<bool> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "DELETE FROM group_relationship gr USING item g \
             WHERE g.id = gr.group_id AND g.type = $1",
        )
        .bind(name)
        .execute(&mut *tx)
        .await
        .context("delete the type's relationships")?;
        sqlx::query(
            "DELETE FROM group_stats s USING item g WHERE g.id = s.group_id AND g.type = $1",
        )
        .bind(name)
        .execute(&mut *tx)
        .await
        .context("delete the type's stats")?;
        let deleted = sqlx::query("DELETE FROM group_type WHERE machine_name = $1")
            .bind(name)
            .execute(&mut *tx)
            .await
            .context("delete group type")?
            .rows_affected()
            > 0;
        tx.commit().await?;
        self.types_changed().await;
        Ok(deleted)
    }

    // -----------------------------------------------------------------------
    // Groups
    // -----------------------------------------------------------------------

    /// Create a group of `group_type` titled `title`, authored by `creator`,
    /// with its counts and, when the type says so, the creator as its first
    /// active member holding the type's creator roles.
    ///
    /// The item is written by [`ItemService::create`] (its taps, alias and
    /// revision included), then the counts and the creator membership in
    /// one transaction; if that transaction fails, the item is deleted
    /// again, so no group is left without its counts.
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
        let item = self
            .items
            .create(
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
            )
            .await?;

        let member = (t.creator_membership && creator.authenticated && !creator.id.is_nil())
            .then_some(creator.id);
        let written: Result<Option<Uuid>> = async {
            let mut tx = self.pool.begin().await?;
            sqlx::query(
                "INSERT INTO group_stats (group_id, member_count, content_count, last_activity) \
                 VALUES ($1, 0, 0, $2)",
            )
            .bind(item.id)
            .bind(now())
            .execute(&mut *tx)
            .await
            .context("create group stats")?;
            let mut rel = None;
            if let Some(user) = member {
                let id =
                    insert_member(&mut tx, item.id, user, Some(user), MemberState::Active).await?;
                for role in &t.creator_roles {
                    sqlx::query(
                        "INSERT INTO group_membership_role (relationship_id, role) VALUES ($1, $2)",
                    )
                    .bind(id)
                    .bind(role)
                    .execute(&mut *tx)
                    .await
                    .context("assign creator role")?;
                }
                refresh_stats(&mut tx, item.id).await?;
                rel = Some(id);
            }
            tx.commit().await?;
            Ok(rel)
        }
        .await;

        match written {
            Ok(rel) => {
                if let Some(user) = member
                    && rel.is_some()
                {
                    self.member_event(
                        "insert",
                        &item,
                        user,
                        Some("active"),
                        Some(&t.creator_roles),
                    )
                    .await;
                }
                Ok(item)
            }
            Err(e) => {
                let _ = self.items.delete(item.id, &UserContext::background()).await;
                Err(e)
            }
        }
    }

    /// The group `group_id` and its type, locked for this transaction.
    async fn lock_group(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        group_id: Uuid,
    ) -> Result<(Item, GroupType)> {
        let item: Option<Item> = sqlx::query_as(
            "SELECT id, current_revision_id, type, title, author_id, status, created, changed, \
             promote, sticky, fields, stage_id, language, item_group_id, retention_days, \
             comment_mode FROM item WHERE id = $1 FOR UPDATE",
        )
        .bind(group_id)
        .fetch_optional(&mut **tx)
        .await
        .context("lock group")?;
        let item = item.ok_or(GroupError::NotAGroup(group_id))?;
        let t = self
            .rules()
            .types()
            .await?
            .get(&item.item_type)
            .cloned()
            .ok_or(GroupError::NotAGroup(group_id))?;
        Ok((item, t))
    }

    /// A group's counts.
    pub async fn stats(&self, group_id: Uuid) -> Result<Option<GroupStats>> {
        Ok(sqlx::query_as(
            "SELECT group_id, member_count, content_count, last_activity \
             FROM group_stats WHERE group_id = $1",
        )
        .bind(group_id)
        .fetch_optional(&self.pool)
        .await?)
    }

    // -----------------------------------------------------------------------
    // Content
    // -----------------------------------------------------------------------

    /// Put `item_id` in the group `group_id`. Adding an item already there
    /// does nothing. Refused for a type the group's type does not list, for
    /// a group item, and past the content type's cardinality.
    pub async fn add_content(&self, group_id: Uuid, item_id: Uuid) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        let (group, t) = self.lock_group(&mut tx, group_id).await?;
        // Locking the item serializes two additions of it, so cardinality
        // holds under concurrency.
        let item_type: Option<String> =
            sqlx::query_scalar("SELECT type FROM item WHERE id = $1 FOR UPDATE")
                .bind(item_id)
                .fetch_optional(&mut *tx)
                .await
                .context("lock item")?;
        let item_type = item_type.ok_or(GroupError::NoItem(item_id))?;
        if self.rules().types().await?.get(&item_type).is_some() {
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
               AND g.type = $2",
        )
        .bind(item_id)
        .bind(&t.machine_name)
        .fetch_one(&mut *tx)
        .await?;
        if in_type >= i64::from(allowed.cardinality) {
            return Err(GroupError::Cardinality(allowed.cardinality).into());
        }
        sqlx::query(
            "INSERT INTO group_relationship \
             (id, group_id, kind, target_type, target_id, state, created) \
             VALUES ($1, $2, 'content', 'item', $3, 'active', $4)",
        )
        .bind(Uuid::now_v7())
        .bind(group_id)
        .bind(item_id)
        .bind(now())
        .execute(&mut *tx)
        .await
        .context("add group content")?;
        refresh_stats(&mut tx, group_id).await?;
        tx.commit().await?;

        self.content_changed("insert", &group, item_id).await;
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
            refresh_stats(&mut tx, group_id).await?;
        }
        tx.commit().await?;
        if removed {
            self.content_changed("delete", &group, item_id).await;
        }
        Ok(removed)
    }

    /// The groups `item_id` is in.
    pub async fn groups_of_item(&self, item_id: Uuid) -> Result<Vec<Uuid>> {
        Ok(sqlx::query_scalar(
            "SELECT group_id FROM group_relationship \
             WHERE target_type = 'item' AND target_id = $1 AND kind = 'content' \
             ORDER BY created",
        )
        .bind(item_id)
        .fetch_all(&self.pool)
        .await?)
    }

    async fn content_changed(&self, event: &str, group: &Item, item_id: Uuid) {
        let payload = RelationshipEvent {
            event,
            kind: "content",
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
    /// of their membership. Refused for the anonymous user, and when it would
    /// take the group's active members past the type's `max_members`.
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
            // join of the same group.
            let active: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM group_relationship WHERE group_id = $1 \
                 AND kind = 'member' AND state = 'active'",
            )
            .bind(group_id)
            .fetch_one(&mut *tx)
            .await?;
            if active >= i64::from(max) {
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
        refresh_stats(&mut tx, group_id).await?;
        tx.commit().await?;
        self.member_event(event, &group, user_id, Some(state.as_str()), None)
            .await;
        Ok(())
    }

    /// End `user_id`'s membership of `group_id`, whatever its state, with its
    /// individual roles. Whether there was one.
    pub async fn remove_member(&self, group_id: Uuid, user_id: Uuid) -> Result<bool> {
        let mut tx = self.pool.begin().await?;
        let (group, _) = self.lock_group(&mut tx, group_id).await?;
        let removed = sqlx::query(
            "DELETE FROM group_relationship WHERE group_id = $1 \
             AND kind = 'member' AND target_type = 'user' AND target_id = $2",
        )
        .bind(group_id)
        .bind(user_id)
        .execute(&mut *tx)
        .await
        .context("remove member")?
        .rows_affected()
            > 0;
        if removed {
            refresh_stats(&mut tx, group_id).await?;
        }
        tx.commit().await?;
        if removed {
            self.member_event("delete", &group, user_id, None, None)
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
        self.member_event("update", &group, user_id, None, Some(roles))
            .await;
        Ok(())
    }

    /// The individual roles `user_id` holds in `group_id`.
    pub async fn individual_roles(&self, group_id: Uuid, user_id: Uuid) -> Result<Vec<String>> {
        Ok(sqlx::query_scalar(
            "SELECT r.role FROM group_membership_role r \
             JOIN group_relationship gm ON gm.id = r.relationship_id \
             WHERE gm.group_id = $1 AND gm.kind = 'member' AND gm.target_id = $2 \
             ORDER BY r.role",
        )
        .bind(group_id)
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?)
    }

    /// The state of `user_id`'s membership of `group_id`, if any.
    pub async fn membership(&self, group_id: Uuid, user_id: Uuid) -> Result<Option<MemberState>> {
        let state: Option<String> = sqlx::query_scalar(
            "SELECT state FROM group_relationship WHERE group_id = $1 \
             AND kind = 'member' AND target_type = 'user' AND target_id = $2",
        )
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

    async fn member_event(
        &self,
        event: &str,
        group: &Item,
        user_id: Uuid,
        state: Option<&str>,
        roles: Option<&[String]>,
    ) {
        let payload = RelationshipEvent {
            event,
            kind: "member",
            group_id: group.id,
            group_type: &group.item_type,
            target_type: "user",
            target_id: user_id,
            state,
            roles,
        };
        let json = serde_json::to_string(&payload).unwrap_or_default();
        // What the member may see changed; the group's page is one of those
        // things for every cache keyed on it.
        crate::edge_cache::purge([crate::edge_cache::tags::item_tag(group.id)]);
        self.items.group_event(&json).await;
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

async fn insert_member(
    tx: &mut Transaction<'_, Postgres>,
    group_id: Uuid,
    user_id: Uuid,
    owner: Option<Uuid>,
    state: MemberState,
) -> Result<Uuid> {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO group_relationship \
         (id, group_id, kind, target_type, target_id, owner_id, state, created) \
         VALUES ($1, $2, 'member', 'user', $3, $4, $5, $6)",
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

/// Recount a group's members and content, in the transaction that changed
/// them.
async fn refresh_stats(tx: &mut Transaction<'_, Postgres>, group_id: Uuid) -> Result<()> {
    sqlx::query(
        "INSERT INTO group_stats (group_id, member_count, content_count, last_activity) \
         SELECT $1, \
           (SELECT COUNT(*) FROM group_relationship \
             WHERE group_id = $1 AND kind = 'member' AND state = 'active')::int, \
           (SELECT COUNT(*) FROM group_relationship \
             WHERE group_id = $1 AND kind = 'content')::int, \
           $2 \
         ON CONFLICT (group_id) DO UPDATE SET member_count = EXCLUDED.member_count, \
           content_count = EXCLUDED.content_count, last_activity = EXCLUDED.last_activity",
    )
    .bind(group_id)
    .bind(now())
    .execute(&mut **tx)
    .await
    .context("refresh group stats")?;
    Ok(())
}
