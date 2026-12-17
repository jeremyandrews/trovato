//! Membership flows (B298c): join, leave, request, invite and manage, under
//! each group type's join policy.
//!
//! Every flow runs in one transaction that holds the group's row, so two
//! answers to one request or invitation have exactly one winner: each flow
//! reads the membership's state under that lock and changes it only from the
//! state it expects. The loser gets a typed [`GroupError`] and changed
//! nothing. `max_members` is checked under the same lock on every path that
//! makes a member active. The mail a flow sends is queued in the flow's own
//! transaction, through the kernel mail queue, so a flow that rolls back
//! sends nothing.
//!
//! The `as` methods act as a user: they check the group permission
//! `administer members` (or the one the action needs) first. Site
//! administrators and the background principal bypass group rules.

use anyhow::{Context, Result};
use serde::Serialize;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use super::service::{
    GroupError, GroupSeed, GroupService, bump_stats, insert_member, lock_member_user, now,
};
use super::types::{GroupType, JoinPolicy, MemberState};
use crate::access::decide::{self as rule, GroupTypeFacts, Membership, Standing, ViewerFacts};
use crate::models::{CreateItem, Item};
use crate::services::email::NewMail;
use crate::tap::UserContext;

/// The most invitations one sweep deletes.
pub const EXPIRY_BATCH: i64 = 500;

/// The permission that adds, approves, invites and removes members.
pub const ADMINISTER_MEMBERS: &str = "administer members";
/// The permission that puts content in a group and takes it out.
pub const CREATE_CONTENT: &str = "create content";

/// One membership as a list shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, sqlx::FromRow)]
pub struct MemberRow {
    /// The member's user id.
    pub user_id: Uuid,
    /// The member's user name.
    pub name: String,
    /// `active`, `pending` or `invited`.
    pub state: String,
    /// Their individual roles in the group.
    pub roles: Vec<String>,
    /// When the membership was made, Unix seconds.
    pub created: i64,
    /// For an invitation, when it expires, Unix seconds.
    pub expires: Option<i64>,
}

/// One group a user belongs to, as "My groups" shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, sqlx::FromRow)]
pub struct UserGroup {
    /// The group item.
    pub group_id: Uuid,
    /// Its title.
    pub title: String,
    /// Its group type.
    pub group_type: String,
    /// The user's membership state there.
    pub state: String,
    /// Active members of the group.
    pub member_count: i32,
}

/// Why a membership could not be listed or changed: the typed reasons a
/// flow refuses, for a plugin to show.
impl GroupError {
    /// A short machine name for the refusal, for forms and host calls.
    pub fn code(&self) -> &'static str {
        match self {
            GroupError::NotAllowed => "not_allowed",
            GroupError::JoinPolicy { .. } => "join_policy",
            GroupError::AlreadyMember => "already_member",
            GroupError::AlreadyPending => "already_pending",
            GroupError::AlreadyInvited => "already_invited",
            GroupError::NotPending => "not_pending",
            GroupError::NotInvited => "not_invited",
            GroupError::InviteExpired => "invite_expired",
            GroupError::UnknownUserName(_) => "unknown_user",
            GroupError::MemberLimit(_) => "member_limit",
            GroupError::NotMember(_) => "not_member",
            GroupError::NotAGroup(_) => "not_a_group",
            _ => "refused",
        }
    }
}

/// Write the content relationship of a new item and the group's count, in the
/// transaction that creates the item.
pub(super) async fn write_content(
    tx: &mut Transaction<'_, Postgres>,
    group_id: Uuid,
    item_id: Uuid,
) -> Result<()> {
    // The new item and the group are on one site (hosted tenancy part 7):
    // a group on another site is refused as a missing one is.
    let group: Option<Uuid> = sqlx::query_scalar(
        "SELECT g.tenant_id FROM item g JOIN item i ON i.id = $2 AND i.tenant_id = g.tenant_id \
         WHERE g.id = $1 FOR SHARE OF g",
    )
    .bind(group_id)
    .bind(item_id)
    .fetch_optional(&mut **tx)
    .await
    .context("lock group")?;
    let Some(tenant) = group else {
        return Err(GroupError::NotAGroup(group_id).into());
    };
    sqlx::query(
        "INSERT INTO group_relationship \
         (id, group_id, kind, target_type, target_id, owner_id, state, created, tenant_id) \
         VALUES ($1, $2, 'content', 'item', $3, NULL, 'active', $4, $5)",
    )
    .bind(Uuid::now_v7())
    .bind(group_id)
    .bind(item_id)
    .bind(now())
    .bind(tenant)
    .execute(&mut **tx)
    .await
    .context("add group content")?;
    bump_stats(tx, group_id, 0, 1).await
}

impl GroupSeed {
    /// The seed of a new item that is content of `group`.
    pub(super) fn content_of(group: Uuid) -> Self {
        Self {
            member: None,
            roles: Vec::new(),
            into_group: Some(group),
        }
    }
}

/// A mail to queue once the flow's transaction commits.
struct Outgoing {
    to: String,
    subject: String,
    text: String,
}

impl GroupService {
    // -----------------------------------------------------------------------
    // Reads
    // -----------------------------------------------------------------------

    async fn group_and_type(&self, group_id: Uuid) -> Result<(Item, GroupType)> {
        // Another site's group is not a group here, as a missing one is not;
        // its type is the one its own site sees.
        let (item, tenant) = Item::find_by_id_with_tenant(&self.pool, group_id)
            .await?
            .filter(|(_, tenant)| crate::tenant_scope::admits(*tenant))
            .ok_or(GroupError::NotAGroup(group_id))?;
        let t = self
            .rules()
            .types_for(tenant)
            .await?
            .get(&item.item_type)
            .cloned()
            .ok_or(GroupError::NotAGroup(group_id))?;
        Ok((item, t))
    }

    /// The group type of the group `group_id`.
    pub async fn type_of_group(&self, group_id: Uuid) -> Result<GroupType> {
        Ok(self.group_and_type(group_id).await?.1)
    }

    /// The viewer's standing in a group: their membership and individual
    /// roles.
    pub async fn standing(&self, group_id: Uuid, user_id: Uuid) -> Result<Standing> {
        let row: Option<(Uuid, String)> =
            sqlx::query_as(sqlx::AssertSqlSafe(crate::tenant_scope::scoped_sql(
                "SELECT id, state FROM group_relationship WHERE group_id = $1 \
             AND kind = 'member' AND target_type = 'user' AND target_id = $2 \
             AND (state <> 'invited' OR COALESCE((data->>'expires')::bigint, \
                  9223372036854775807) > $3) /*TENANT*/",
            )))
            .bind(group_id)
            .bind(user_id)
            .bind(now())
            .fetch_optional(&self.pool)
            .await?;
        let Some((rel, state)) = row else {
            return Ok(Standing::default());
        };
        let membership = match state.as_str() {
            "active" => Membership::Active,
            "pending" => Membership::Pending,
            _ => Membership::Invited,
        };
        let roles: Vec<String> = sqlx::query_scalar(
            "SELECT role FROM group_membership_role WHERE relationship_id = $1 ORDER BY role",
        )
        .bind(rel)
        .fetch_all(&self.pool)
        .await?;
        Ok(Standing { membership, roles })
    }

    /// Whether `user` holds the group permission `permission` in `group_id`:
    /// the access rule's scope check, read for one group.
    pub async fn can(&self, group_id: Uuid, user: &UserContext, permission: &str) -> Result<bool> {
        if super::rules::bypasses(user) {
            return Ok(true);
        }
        let Ok((_, t)) = self.group_and_type(group_id).await else {
            return Ok(false);
        };
        let standing = self.standing(group_id, user.id).await?;
        Ok(rule::scope_has(
            &GroupTypeFacts::from(&t),
            &ViewerFacts::of(user),
            &standing,
            permission,
        ))
    }

    /// Whether `user` may view the group `group_id`: the access rule's own
    /// view clauses, `view group` for a published group and
    /// `view unpublished group` for any other.
    pub async fn can_view(&self, group_id: Uuid, user: &UserContext) -> Result<bool> {
        if super::rules::bypasses(user) {
            return Ok(true);
        }
        let Ok((item, _)) = self.group_and_type(group_id).await else {
            return Ok(false);
        };
        // The item check's group step decides first: a group listed in a
        // private group is hidden from that group's outsiders (B480).
        match self.rules().decide(&item, "view", user).await? {
            super::GroupDecision::Allow => return Ok(true),
            super::GroupDecision::Deny => return Ok(false),
            super::GroupDecision::Ungoverned => {}
        }
        let permission = if item.is_published() {
            "view group"
        } else {
            "view unpublished group"
        };
        self.can(group_id, user, permission).await
    }

    /// A group's memberships, oldest first: `state` narrows to one state
    /// (an invitation past its expiry is not listed), `limit` and `offset`
    /// page. Returns the page and the total.
    pub async fn members(
        &self,
        group_id: Uuid,
        state: Option<MemberState>,
        limit: i64,
        offset: i64,
    ) -> Result<(Vec<MemberRow>, i64)> {
        let tenant = crate::tenant_scope::sql_filter("gm.tenant_id");
        let rows: Vec<MemberRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT gm.target_id AS user_id, u.name, gm.state, gm.created, \
                    NULLIF(gm.data->>'expires', '')::bigint AS expires, \
                    COALESCE((SELECT array_agg(r.role ORDER BY r.role) \
                              FROM group_membership_role r WHERE r.relationship_id = gm.id), \
                             ARRAY[]::varchar[]) AS roles \
             FROM group_relationship gm JOIN users u ON u.id = gm.target_id \
             WHERE gm.group_id = $1 AND gm.kind = 'member' AND gm.target_type = 'user' \
               AND ($2::text IS NULL OR gm.state = $2) \
               AND (gm.state <> 'invited' OR COALESCE((gm.data->>'expires')::bigint, \
                    9223372036854775807) > $4){tenant} \
             ORDER BY gm.created, u.name LIMIT $3 OFFSET $5",
        )))
        .bind(group_id)
        .bind(state.map(MemberState::as_str))
        .bind(limit.clamp(1, 200))
        .bind(now())
        .bind(offset.max(0))
        .fetch_all(&self.pool)
        .await
        .context("list members")?;
        let total: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM group_relationship gm \
             WHERE gm.group_id = $1 AND gm.kind = 'member' AND gm.target_type = 'user' \
               AND ($2::text IS NULL OR gm.state = $2) \
               AND (gm.state <> 'invited' OR COALESCE((gm.data->>'expires')::bigint, \
                    9223372036854775807) > $3){tenant}",
        )))
        .bind(group_id)
        .bind(state.map(MemberState::as_str))
        .bind(now())
        .fetch_one(&self.pool)
        .await?;
        Ok((rows, total))
    }

    /// The groups `user_id` belongs to (any state but an expired
    /// invitation), by title, paged. Returns the page and the total.
    pub async fn groups_of_user(
        &self,
        user_id: Uuid,
        state: Option<MemberState>,
        limit: i64,
        offset: i64,
    ) -> Result<(Vec<UserGroup>, i64)> {
        // The user's groups on the current request's site only.
        let tenant = crate::tenant_scope::sql_filter("gm.tenant_id");
        let rows: Vec<UserGroup> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT g.id AS group_id, g.title, g.type AS group_type, gm.state, \
                    COALESCE(s.member_count, 0) AS member_count \
             FROM group_relationship gm JOIN item g ON g.id = gm.group_id \
             LEFT JOIN group_stats s ON s.group_id = g.id \
             WHERE gm.kind = 'member' AND gm.target_type = 'user' AND gm.target_id = $1 \
               AND ($2::text IS NULL OR gm.state = $2) \
               AND (gm.state <> 'invited' OR COALESCE((gm.data->>'expires')::bigint, \
                    9223372036854775807) > $4){tenant} \
             ORDER BY g.title, g.id LIMIT $3 OFFSET $5",
        )))
        .bind(user_id)
        .bind(state.map(MemberState::as_str))
        .bind(limit.clamp(1, 200))
        .bind(now())
        .bind(offset.max(0))
        .fetch_all(&self.pool)
        .await
        .context("list a user's groups")?;
        let total: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM group_relationship gm \
             WHERE gm.kind = 'member' AND gm.target_type = 'user' AND gm.target_id = $1 \
               AND ($2::text IS NULL OR gm.state = $2) \
               AND (gm.state <> 'invited' OR COALESCE((gm.data->>'expires')::bigint, \
                    9223372036854775807) > $3){tenant}",
        )))
        .bind(user_id)
        .bind(state.map(MemberState::as_str))
        .bind(now())
        .fetch_one(&self.pool)
        .await?;
        Ok((rows, total))
    }

    // -----------------------------------------------------------------------
    // Mail
    // -----------------------------------------------------------------------

    /// Queue `mails` in `tx`. Returns whether any was queued, so the caller
    /// wakes the mail workers after the commit. Without a mail service
    /// (SMTP not configured) nothing is queued.
    async fn queue_mails(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        mails: Vec<Outgoing>,
    ) -> Result<bool> {
        let Some(email) = self.email.get() else {
            return Ok(false);
        };
        let mut queued = false;
        for m in mails {
            let mail = NewMail::notification("group", &m.to, &m.subject, &m.text);
            if mail.validate().is_err() {
                tracing::warn!(recipient = %m.to, "group mail skipped: not a valid message");
                continue;
            }
            email.queue(&mut **tx, mail).await?;
            queued = true;
        }
        Ok(queued)
    }

    fn wake(&self, queued: bool) {
        if queued && let Some(email) = self.email.get() {
            email.wake();
        }
    }

    fn group_url(&self, group: &Item) -> String {
        let base = self
            .email
            .get()
            .map(|e| e.site_url().trim_end_matches('/').to_string())
            .unwrap_or_default();
        format!("{base}/group/{}", group.id)
    }

    /// Where a signed in user answers an invitation, whatever the group's
    /// visibility: the group page of a private group is hidden from them.
    fn my_groups_url(&self) -> String {
        let base = self
            .email
            .get()
            .map(|e| e.site_url().trim_end_matches('/').to_string())
            .unwrap_or_default();
        format!("{base}/my-groups")
    }

    async fn mail_of(tx: &mut Transaction<'_, Postgres>, user_id: Uuid) -> Result<Option<String>> {
        Ok(sqlx::query_scalar("SELECT mail FROM users WHERE id = $1")
            .bind(user_id)
            .fetch_optional(&mut **tx)
            .await?)
    }

    /// The addresses of the active members holding an individual role that
    /// grants `administer members`, at most 20.
    async fn admin_mails(
        tx: &mut Transaction<'_, Postgres>,
        group_id: Uuid,
        t: &GroupType,
    ) -> Result<Vec<String>> {
        let roles: Vec<String> = t
            .roles
            .iter()
            .filter(|r| {
                r.scope == super::types::RoleScope::Individual && r.grants(ADMINISTER_MEMBERS)
            })
            .map(|r| r.name.clone())
            .collect();
        if roles.is_empty() {
            return Ok(Vec::new());
        }
        Ok(sqlx::query_scalar(
            "SELECT DISTINCT u.mail FROM group_relationship gm \
             JOIN group_membership_role r ON r.relationship_id = gm.id \
             JOIN users u ON u.id = gm.target_id \
             WHERE gm.group_id = $1 AND gm.kind = 'member' AND gm.state = 'active' \
               AND r.role = ANY($2) LIMIT 20",
        )
        .bind(group_id)
        .bind(&roles)
        .fetch_all(&mut **tx)
        .await?)
    }

    // -----------------------------------------------------------------------
    // Shared steps
    // -----------------------------------------------------------------------

    /// The membership row of `user_id` locked for this transaction: its
    /// state and `data`.
    async fn locked_membership(
        tx: &mut Transaction<'_, Postgres>,
        group_id: Uuid,
        user_id: Uuid,
    ) -> Result<Option<(String, serde_json::Value)>> {
        Ok(sqlx::query_as(
            "SELECT state, data FROM group_relationship WHERE group_id = $1 \
             AND kind = 'member' AND target_type = 'user' AND target_id = $2 FOR UPDATE",
        )
        .bind(group_id)
        .bind(user_id)
        .fetch_optional(&mut **tx)
        .await?)
    }

    /// Refuse when the group is at `max_members`. The group row is locked by
    /// the caller, so the count cannot move meanwhile.
    async fn check_room(
        tx: &mut Transaction<'_, Postgres>,
        group_id: Uuid,
        t: &GroupType,
    ) -> Result<()> {
        if let Some(max) = t.max_members {
            let active: i32 = sqlx::query_scalar(
                "SELECT COALESCE((SELECT member_count FROM group_stats WHERE group_id = $1), 0)",
            )
            .bind(group_id)
            .fetch_one(&mut **tx)
            .await?;
            if i64::from(active) >= i64::from(max) {
                return Err(GroupError::MemberLimit(max).into());
            }
        }
        Ok(())
    }

    /// Make the membership active: update it from `from`, or insert it.
    async fn activate(
        tx: &mut Transaction<'_, Postgres>,
        group_id: Uuid,
        t: &GroupType,
        user_id: Uuid,
        from: Option<&str>,
        owner: Option<Uuid>,
    ) -> Result<()> {
        Self::check_room(tx, group_id, t).await?;
        if from.is_some() {
            sqlx::query(
                "UPDATE group_relationship SET state = 'active', data = '{}'::jsonb \
                 WHERE group_id = $1 AND kind = 'member' AND target_type = 'user' \
                   AND target_id = $2",
            )
            .bind(group_id)
            .bind(user_id)
            .execute(&mut **tx)
            .await
            .context("activate membership")?;
        } else {
            insert_member(tx, group_id, user_id, owner, MemberState::Active).await?;
        }
        bump_stats(tx, group_id, 1, 0).await
    }

    fn authenticated(user: &UserContext) -> Result<()> {
        if matches!(user.actor(), crate::tap::Actor::User(_)) {
            Ok(())
        } else {
            Err(GroupError::AnonymousMember.into())
        }
    }

    /// A private group is joined by invitation or by an administrator, never
    /// by a visitor who cannot see it.
    fn visible_to_join(t: &GroupType) -> Result<()> {
        if t.is_private() {
            return Err(GroupError::NotAllowed.into());
        }
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Flows: the member's own
    // -----------------------------------------------------------------------

    /// Join an `open` group. A pending or invited membership becomes active.
    pub async fn join(&self, group_id: Uuid, user: &UserContext) -> Result<()> {
        Self::authenticated(user)?;
        let mut tx = self.pool.begin().await?;
        let (group, t) = self.lock_group(&mut tx, group_id).await?;
        if t.join_policy != JoinPolicy::Open {
            return Err(GroupError::JoinPolicy {
                policy: policy_name(t.join_policy),
            }
            .into());
        }
        Self::visible_to_join(&t)?;
        lock_member_user(&mut tx, user.id).await?;
        let current = Self::locked_membership(&mut tx, group_id, user.id).await?;
        if matches!(&current, Some((s, _)) if s == "active") {
            return Err(GroupError::AlreadyMember.into());
        }
        Self::activate(
            &mut tx,
            group_id,
            &t,
            user.id,
            current.as_ref().map(|(s, _)| s.as_str()),
            Some(user.id),
        )
        .await?;
        tx.commit().await?;
        self.rules().forget_user(user.id).await;
        self.member_event("insert", "join", &group, user.id, Some("active"), None)
            .await;
        Ok(())
    }

    /// Leave a group: end an active membership, withdraw a request or
    /// decline nothing else. Whatever its state, the membership goes.
    pub async fn leave(&self, group_id: Uuid, user: &UserContext) -> Result<()> {
        self.leave_in(group_id, user, None).await
    }

    /// End the user's membership only while it is in `state`: a leave that
    /// a stale form cannot turn into the removal of a membership an
    /// administrator approved meanwhile.
    pub async fn leave_in(
        &self,
        group_id: Uuid,
        user: &UserContext,
        state: Option<MemberState>,
    ) -> Result<()> {
        Self::authenticated(user)?;
        let only = state.map(MemberState::as_str);
        let mut tx = self.pool.begin().await?;
        let (group, _) = self.lock_group(&mut tx, group_id).await?;
        let gone: Option<String> = sqlx::query_scalar(
            "DELETE FROM group_relationship WHERE group_id = $1 \
             AND kind = 'member' AND target_type = 'user' AND target_id = $2 \
             AND ($3::text IS NULL OR state = $3) \
             RETURNING state",
        )
        .bind(group_id)
        .bind(user.id)
        .bind(only)
        .fetch_optional(&mut *tx)
        .await
        .context("leave group")?;
        let Some(state) = gone else {
            return Err(GroupError::NotMember(user.id).into());
        };
        bump_stats(&mut tx, group_id, -i32::from(state == "active"), 0).await?;
        tx.commit().await?;
        self.rules().forget_user(user.id).await;
        self.member_event("delete", "leave", &group, user.id, None, None)
            .await;
        Ok(())
    }

    /// Ask to join a `request` group. The group's administrators are mailed.
    pub async fn request(&self, group_id: Uuid, user: &UserContext) -> Result<()> {
        Self::authenticated(user)?;
        let mut tx = self.pool.begin().await?;
        let (group, t) = self.lock_group(&mut tx, group_id).await?;
        if t.join_policy != JoinPolicy::Request {
            return Err(GroupError::JoinPolicy {
                policy: policy_name(t.join_policy),
            }
            .into());
        }
        Self::visible_to_join(&t)?;
        lock_member_user(&mut tx, user.id).await?;
        let existing = Self::locked_membership(&mut tx, group_id, user.id).await?;
        match existing.as_ref().map(|(s, _)| s.as_str()) {
            Some("active") => return Err(GroupError::AlreadyMember.into()),
            Some("pending") => return Err(GroupError::AlreadyPending.into()),
            // An invitation that lapsed is no invitation: the request replaces it.
            Some(_) => {
                let lapsed = existing
                    .as_ref()
                    .and_then(|(_, d)| d.get("expires")?.as_i64())
                    .is_some_and(|e| e <= now());
                if !lapsed {
                    return Err(GroupError::AlreadyInvited.into());
                }
                sqlx::query(
                    "DELETE FROM group_relationship WHERE group_id = $1 AND kind = 'member' \
                     AND target_type = 'user' AND target_id = $2",
                )
                .bind(group_id)
                .bind(user.id)
                .execute(&mut *tx)
                .await?;
            }
            None => {}
        }
        insert_member(
            &mut tx,
            group_id,
            user.id,
            Some(user.id),
            MemberState::Pending,
        )
        .await?;
        let name: String = sqlx::query_scalar("SELECT name FROM users WHERE id = $1")
            .bind(user.id)
            .fetch_one(&mut *tx)
            .await?;
        let url = format!("{}/members", self.group_url(&group));
        let mails = Self::admin_mails(&mut tx, group_id, &t)
            .await?
            .into_iter()
            .map(|to| Outgoing {
                to,
                subject: format!("{name} asked to join {}", group.title),
                text: format!(
                    "{name} asked to join the group \"{}\".\n\nApprove or reject the request \
                     on the members page:\n{url}\n",
                    group.title
                ),
            })
            .collect();
        let queued = self.queue_mails(&mut tx, mails).await?;
        tx.commit().await?;
        self.wake(queued);
        self.rules().forget_user(user.id).await;
        self.member_event("insert", "request", &group, user.id, Some("pending"), None)
            .await;
        Ok(())
    }

    /// Accept an invitation. One winner against a decline, a second accept
    /// and the expiry; an expired invitation is removed and refused.
    pub async fn accept(&self, group_id: Uuid, user: &UserContext) -> Result<()> {
        Self::authenticated(user)?;
        let mut tx = self.pool.begin().await?;
        let (group, t) = self.lock_group(&mut tx, group_id).await?;
        lock_member_user(&mut tx, user.id).await?;
        let current = Self::locked_membership(&mut tx, group_id, user.id).await?;
        let Some((state, data)) = current else {
            return Err(GroupError::NotInvited.into());
        };
        if state != "invited" {
            return Err(GroupError::NotInvited.into());
        }
        let expires = data.get("expires").and_then(serde_json::Value::as_i64);
        if expires.is_some_and(|e| e <= now()) {
            sqlx::query(
                "DELETE FROM group_relationship WHERE group_id = $1 AND kind = 'member' \
                 AND target_type = 'user' AND target_id = $2",
            )
            .bind(group_id)
            .bind(user.id)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            self.rules().forget_user(user.id).await;
            return Err(GroupError::InviteExpired.into());
        }
        Self::activate(&mut tx, group_id, &t, user.id, Some("invited"), None).await?;
        tx.commit().await?;
        self.rules().forget_user(user.id).await;
        self.member_event("update", "accept", &group, user.id, Some("active"), None)
            .await;
        Ok(())
    }

    /// Decline an invitation: it is removed.
    pub async fn decline(&self, group_id: Uuid, user: &UserContext) -> Result<()> {
        Self::authenticated(user)?;
        let mut tx = self.pool.begin().await?;
        let (group, _) = self.lock_group(&mut tx, group_id).await?;
        let gone = sqlx::query(
            "DELETE FROM group_relationship WHERE group_id = $1 AND kind = 'member' \
             AND target_type = 'user' AND target_id = $2 AND state = 'invited'",
        )
        .bind(group_id)
        .bind(user.id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if gone == 0 {
            return Err(GroupError::NotInvited.into());
        }
        tx.commit().await?;
        self.rules().forget_user(user.id).await;
        self.member_event("delete", "decline", &group, user.id, None, None)
            .await;
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Flows: a group administrator's
    // -----------------------------------------------------------------------

    async fn require(&self, group_id: Uuid, actor: &UserContext, permission: &str) -> Result<()> {
        if self.can(group_id, actor, permission).await? {
            Ok(())
        } else {
            Err(GroupError::NotAllowed.into())
        }
    }

    /// Check `permission` again once the group row is locked: a revocation
    /// of the actor's role locks the group too, so after this the answer
    /// holds for the rest of the transaction.
    async fn require_locked(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        group_id: Uuid,
        t: &GroupType,
        actor: &UserContext,
        permission: &str,
    ) -> Result<()> {
        if super::rules::bypasses(actor) {
            return Ok(());
        }
        let row: Option<(Uuid, String)> = sqlx::query_as(
            "SELECT id, state FROM group_relationship WHERE group_id = $1 \
             AND kind = 'member' AND target_type = 'user' AND target_id = $2",
        )
        .bind(group_id)
        .bind(actor.id)
        .fetch_optional(&mut **tx)
        .await?;
        let standing = match row {
            None => Standing::default(),
            Some((rel, state)) => {
                let roles: Vec<String> = sqlx::query_scalar(
                    "SELECT role FROM group_membership_role WHERE relationship_id = $1 \
                     ORDER BY role",
                )
                .bind(rel)
                .fetch_all(&mut **tx)
                .await?;
                let membership = match state.as_str() {
                    "active" => Membership::Active,
                    "pending" => Membership::Pending,
                    _ => Membership::Invited,
                };
                Standing { membership, roles }
            }
        };
        if rule::scope_has(
            &GroupTypeFacts::from(t),
            &ViewerFacts::of(actor),
            &standing,
            permission,
        ) {
            Ok(())
        } else {
            Err(GroupError::NotAllowed.into())
        }
    }

    /// Approve a pending request. One winner against a second approval, a
    /// rejection and the member withdrawing.
    pub async fn approve(&self, group_id: Uuid, user_id: Uuid, actor: &UserContext) -> Result<()> {
        self.require(group_id, actor, ADMINISTER_MEMBERS).await?;
        let mut tx = self.pool.begin().await?;
        let (group, t) = self.lock_group(&mut tx, group_id).await?;

        self.require_locked(&mut tx, group_id, &t, actor, ADMINISTER_MEMBERS)
            .await?;
        let current = Self::locked_membership(&mut tx, group_id, user_id).await?;
        if !matches!(&current, Some((s, _)) if s == "pending") {
            return Err(GroupError::NotPending.into());
        }
        Self::activate(&mut tx, group_id, &t, user_id, Some("pending"), None).await?;
        let mails = match Self::mail_of(&mut tx, user_id).await? {
            Some(to) => vec![Outgoing {
                to,
                subject: format!("You joined {}", group.title),
                text: format!(
                    "Your request to join \"{}\" was approved.\n\n{}\n",
                    group.title,
                    self.group_url(&group)
                ),
            }],
            None => Vec::new(),
        };
        let queued = self.queue_mails(&mut tx, mails).await?;
        tx.commit().await?;
        self.wake(queued);
        self.rules().forget_user(user_id).await;
        self.member_event("update", "approve", &group, user_id, Some("active"), None)
            .await;
        Ok(())
    }

    /// Reject a pending request: it is removed.
    pub async fn reject(&self, group_id: Uuid, user_id: Uuid, actor: &UserContext) -> Result<()> {
        self.require(group_id, actor, ADMINISTER_MEMBERS).await?;
        let mut tx = self.pool.begin().await?;
        let (group, t) = self.lock_group(&mut tx, group_id).await?;

        self.require_locked(&mut tx, group_id, &t, actor, ADMINISTER_MEMBERS)
            .await?;
        let gone = sqlx::query(
            "DELETE FROM group_relationship WHERE group_id = $1 AND kind = 'member' \
             AND target_type = 'user' AND target_id = $2 AND state = 'pending'",
        )
        .bind(group_id)
        .bind(user_id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if gone == 0 {
            return Err(GroupError::NotPending.into());
        }
        let mails = match Self::mail_of(&mut tx, user_id).await? {
            Some(to) => vec![Outgoing {
                to,
                subject: format!("Your request to join {}", group.title),
                text: format!(
                    "Your request to join \"{}\" was not approved.\n",
                    group.title
                ),
            }],
            None => Vec::new(),
        };
        let queued = self.queue_mails(&mut tx, mails).await?;
        tx.commit().await?;
        self.wake(queued);
        self.rules().forget_user(user_id).await;
        self.member_event("delete", "reject", &group, user_id, None, None)
            .await;
        Ok(())
    }

    /// Invite `user_id` to an `invite` group. The invitation expires after
    /// the type's `invite_expiry_days`; inviting again renews it.
    pub async fn invite(&self, group_id: Uuid, user_id: Uuid, actor: &UserContext) -> Result<()> {
        self.require(group_id, actor, ADMINISTER_MEMBERS).await?;
        let mut tx = self.pool.begin().await?;
        let (group, t) = self.lock_group(&mut tx, group_id).await?;

        self.require_locked(&mut tx, group_id, &t, actor, ADMINISTER_MEMBERS)
            .await?;
        if t.join_policy != JoinPolicy::Invite {
            return Err(GroupError::JoinPolicy {
                policy: policy_name(t.join_policy),
            }
            .into());
        }
        lock_member_user(&mut tx, user_id).await?;
        let current = Self::locked_membership(&mut tx, group_id, user_id).await?;
        let expires = now() + i64::from(t.invite_expiry_days) * 86_400;
        let data = serde_json::json!({"expires": expires, "invited_by": actor.id});
        match current.as_ref().map(|(s, _)| s.as_str()) {
            Some("active") => return Err(GroupError::AlreadyMember.into()),
            Some("pending") => return Err(GroupError::AlreadyPending.into()),
            Some(_) => {
                sqlx::query(
                    "UPDATE group_relationship SET data = $3 WHERE group_id = $1 \
                     AND kind = 'member' AND target_type = 'user' AND target_id = $2",
                )
                .bind(group_id)
                .bind(user_id)
                .bind(&data)
                .execute(&mut *tx)
                .await?;
            }
            None => {
                let owner = matches!(actor.actor(), crate::tap::Actor::User(_)).then_some(actor.id);
                insert_member(&mut tx, group_id, user_id, owner, MemberState::Invited).await?;
                sqlx::query(
                    "UPDATE group_relationship SET data = $3 WHERE group_id = $1 \
                     AND kind = 'member' AND target_type = 'user' AND target_id = $2",
                )
                .bind(group_id)
                .bind(user_id)
                .bind(&data)
                .execute(&mut *tx)
                .await?;
            }
        }
        let mails = match Self::mail_of(&mut tx, user_id).await? {
            Some(to) => vec![Outgoing {
                to,
                subject: format!("You are invited to join {}", group.title),
                text: format!(
                    "You were invited to join the group \"{}\". The invitation is open for {} \
                     days.\n\nAccept or decline it here:\n{}\n",
                    group.title,
                    t.invite_expiry_days,
                    self.my_groups_url()
                ),
            }],
            None => Vec::new(),
        };
        let queued = self.queue_mails(&mut tx, mails).await?;
        tx.commit().await?;
        self.wake(queued);
        self.rules().forget_user(user_id).await;
        self.member_event("insert", "invite", &group, user_id, Some("invited"), None)
            .await;
        Ok(())
    }

    /// The one active user named or addressed `name_or_email`, matched case
    /// insensitively.
    async fn find_user(&self, name_or_email: &str) -> Result<Uuid> {
        let needle = name_or_email.trim();
        let ids: Vec<Uuid> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT id FROM users WHERE status = 1 \
             AND (lower(name) = lower($1) OR lower(mail) = lower($1)){} LIMIT 2",
            crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(needle)
        .fetch_all(&self.pool)
        .await?;
        match ids.as_slice() {
            [id] => Ok(*id),
            _ => Err(GroupError::UnknownUserName(needle.to_string()).into()),
        }
    }

    /// Add the user named `name_or_email` as an active member, as
    /// [`add_as`](Self::add_as) does.
    pub async fn add_by_name_or_email(
        &self,
        group_id: Uuid,
        name_or_email: &str,
        roles: &[String],
        actor: &UserContext,
    ) -> Result<()> {
        self.require(group_id, actor, ADMINISTER_MEMBERS).await?;
        let id = self.find_user(name_or_email).await?;
        self.add_as(group_id, id, roles, actor).await
    }

    /// Invite the user named `name_or_email`, matched on user name or on
    /// email address, case insensitively.
    pub async fn invite_by_name_or_email(
        &self,
        group_id: Uuid,
        name_or_email: &str,
        actor: &UserContext,
    ) -> Result<()> {
        self.require(group_id, actor, ADMINISTER_MEMBERS).await?;
        let id = self.find_user(name_or_email).await?;
        self.invite(group_id, id, actor).await
    }

    /// Add `user_id` as an active member, whatever the join policy, with
    /// `roles`: how a `closed` group gets its members.
    pub async fn add_as(
        &self,
        group_id: Uuid,
        user_id: Uuid,
        roles: &[String],
        actor: &UserContext,
    ) -> Result<()> {
        self.require(group_id, actor, ADMINISTER_MEMBERS).await?;
        let mut tx = self.pool.begin().await?;
        let (group, t) = self.lock_group(&mut tx, group_id).await?;

        self.require_locked(&mut tx, group_id, &t, actor, ADMINISTER_MEMBERS)
            .await?;
        for name in roles {
            if t.role(name)
                .is_none_or(|r| r.scope != super::types::RoleScope::Individual)
            {
                return Err(GroupError::UnknownRole(name.clone()).into());
            }
        }
        lock_member_user(&mut tx, user_id).await?;
        let current = Self::locked_membership(&mut tx, group_id, user_id).await?;
        if matches!(&current, Some((s, _)) if s == "active") {
            return Err(GroupError::AlreadyMember.into());
        }
        let owner = matches!(actor.actor(), crate::tap::Actor::User(_)).then_some(actor.id);
        Self::activate(
            &mut tx,
            group_id,
            &t,
            user_id,
            current.as_ref().map(|(s, _)| s.as_str()),
            owner,
        )
        .await?;
        if !roles.is_empty() {
            let rel: Uuid = sqlx::query_scalar(
                "SELECT id FROM group_relationship WHERE group_id = $1 \
                 AND kind = 'member' AND target_type = 'user' AND target_id = $2",
            )
            .bind(group_id)
            .bind(user_id)
            .fetch_one(&mut *tx)
            .await?;
            for role in roles {
                sqlx::query(
                    "INSERT INTO group_membership_role (relationship_id, role) \
                     VALUES ($1, $2) ON CONFLICT DO NOTHING",
                )
                .bind(rel)
                .bind(role)
                .execute(&mut *tx)
                .await?;
            }
        }
        tx.commit().await?;
        self.rules().forget_user(user_id).await;
        self.member_event(
            "insert",
            "add",
            &group,
            user_id,
            Some("active"),
            (!roles.is_empty()).then_some(roles),
        )
        .await;
        Ok(())
    }

    /// Remove a member, whatever their state.
    pub async fn remove_as(
        &self,
        group_id: Uuid,
        user_id: Uuid,
        actor: &UserContext,
    ) -> Result<bool> {
        self.require(group_id, actor, ADMINISTER_MEMBERS).await?;
        self.remove_member(group_id, user_id).await
    }

    /// Replace a member's individual roles.
    pub async fn set_roles_as(
        &self,
        group_id: Uuid,
        user_id: Uuid,
        roles: &[String],
        actor: &UserContext,
    ) -> Result<()> {
        self.require(group_id, actor, ADMINISTER_MEMBERS).await?;
        self.set_individual_roles(group_id, user_id, roles).await
    }

    /// Delete the invitations past their expiry, with a `delete` event each.
    /// Returns how many, at most [`EXPIRY_BATCH`] a call (a backlog is cleared
    /// by calling again, or by [`sweep_invitations`](Self::sweep_invitations)).
    /// Safe to run from any server at any time.
    ///
    /// An invitation names an existing account and stores no address of its
    /// own, so deleting the relationship removes the membership record. Its
    /// notification mail is a mail outbox row, under the mail retention windows.
    pub async fn expire_invitations(&self) -> Result<u64> {
        self.expire_invitations_in(None).await
    }

    /// Call [`expire_invitations`](Self::expire_invitations) until a call
    /// returns fewer than [`EXPIRY_BATCH`] rows, or `budget` has passed (a
    /// call under way finishes first). What the cron run does each tick.
    pub async fn sweep_invitations(&self, budget: std::time::Duration) -> Result<u64> {
        let deadline = std::time::Instant::now() + budget;
        let mut total = 0;
        loop {
            let n = self.expire_invitations().await?;
            total += n;
            if n < EXPIRY_BATCH as u64 || std::time::Instant::now() >= deadline {
                return Ok(total);
            }
        }
    }

    /// [`expire_invitations`](Self::expire_invitations), narrowed to one group
    /// when `group` is given.
    ///
    /// One statement takes the batch across every site. Each deleted row then
    /// has its events run in its own site's scope (the row's `tenant_id`, the
    /// group's), as a job enqueued on that site would: the network's rows run
    /// unscoped, as network jobs do.
    pub async fn expire_invitations_in(&self, group: Option<Uuid>) -> Result<u64> {
        let gone: Vec<(Uuid, Uuid, Uuid)> = sqlx::query_as(
            "DELETE FROM group_relationship WHERE id IN (\
                 SELECT id FROM group_relationship WHERE kind = 'member' AND state = 'invited' \
                 AND COALESCE((data->>'expires')::bigint, 9223372036854775807) <= $1 \
                 AND ($3::uuid IS NULL OR group_id = $3) \
                 ORDER BY id LIMIT $2 FOR UPDATE SKIP LOCKED) \
             RETURNING group_id, target_id, tenant_id",
        )
        .bind(now())
        .bind(EXPIRY_BATCH)
        .bind(group)
        .fetch_all(&self.pool)
        .await
        .context("expire invitations")?;
        // A batch is often one group's: load each group once.
        let mut groups: std::collections::HashMap<Uuid, Option<Item>> =
            std::collections::HashMap::new();
        for (group_id, user_id, tenant) in &gone {
            let site = Some(*tenant).filter(|t| *t != crate::models::tenant::DEFAULT_TENANT_ID);
            crate::tenant_scope::for_job(site, async {
                self.rules().forget_user(*user_id).await;
                if !groups.contains_key(group_id) {
                    let found = Item::find_by_id(&self.pool, *group_id).await.ok().flatten();
                    groups.insert(*group_id, found);
                }
                if let Some(Some(group)) = groups.get(group_id) {
                    self.member_event("delete", "expire", group, *user_id, None, None)
                        .await;
                }
            })
            .await;
        }
        Ok(gone.len() as u64)
    }

    // -----------------------------------------------------------------------
    // Content as a user
    // -----------------------------------------------------------------------

    /// Create an item of `item_type` in `group_id`, authored by `actor` (a draft
    /// when they may not publish): the
    /// item and its relationship are written in one transaction, so a save
    /// that fails leaves no relationship, and a relationship that fails
    /// leaves no item.
    pub async fn create_content_as(
        &self,
        group_id: Uuid,
        item_type: &str,
        title: &str,
        fields: serde_json::Value,
        status: i16,
        actor: &UserContext,
    ) -> Result<Item> {
        Self::authenticated(actor)?;
        self.require(group_id, actor, CREATE_CONTENT).await?;
        let (group, t) = self.group_and_type(group_id).await?;
        if t.content_type(item_type).is_none() {
            return Err(GroupError::ContentTypeNotAllowed {
                group_type: t.machine_name.clone(),
                item_type: item_type.to_string(),
            }
            .into());
        }
        // An author who may not publish creates a draft, rather than being
        // refused for asking: the group page asks for a published item.
        let status = if status == 1 && !actor.can("publish content") {
            0
        } else {
            status
        };
        let item = self
            .items
            .create_seeded(
                CreateItem {
                    item_type: item_type.to_string(),
                    title: title.to_string(),
                    author_id: actor.id,
                    status: Some(status),
                    promote: Some(0),
                    sticky: Some(0),
                    fields: Some(fields),
                    stage_id: Some(crate::models::stage::LIVE_STAGE_ID),
                    language: None,
                    log: Some("Created in a group".to_string()),
                },
                actor,
                &GroupSeed::content_of(group_id),
            )
            .await?;
        self.content_changed("insert", "content_add", &group, item.id)
            .await;
        Ok(item)
    }

    /// Put an existing item in the group. The actor must hold `create
    /// content` in the group and be allowed to update the item.
    pub async fn add_content_as(
        &self,
        group_id: Uuid,
        item_id: Uuid,
        actor: &UserContext,
    ) -> Result<()> {
        self.require(group_id, actor, CREATE_CONTENT).await?;
        let item = self
            .items
            .load(item_id)
            .await?
            .ok_or(GroupError::NoItem(item_id))?;
        if !self.items.check_access(&item, "update", actor).await? {
            return Err(GroupError::NotAllowed.into());
        }
        self.add_content(group_id, item_id).await
    }

    /// Take an item out of the group, as someone who may update the group
    /// or the item.
    pub async fn remove_content_as(
        &self,
        group_id: Uuid,
        item_id: Uuid,
        actor: &UserContext,
    ) -> Result<bool> {
        if !self.can(group_id, actor, "update group").await? {
            let item = self
                .items
                .load(item_id)
                .await?
                .ok_or(GroupError::NoItem(item_id))?;
            if !self.items.check_access(&item, "update", actor).await? {
                return Err(GroupError::NotAllowed.into());
            }
        }
        self.remove_content(group_id, item_id).await
    }
}

fn policy_name(p: JoinPolicy) -> &'static str {
    match p {
        JoinPolicy::Open => "open",
        JoinPolicy::Request => "request",
        JoinPolicy::Invite => "invite",
        JoinPolicy::Closed => "closed",
    }
}
