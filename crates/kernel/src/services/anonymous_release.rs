//! Releasing a deleted account's content as anonymous, and who may forbid it.
//!
//! A person deleting their account may keep their posts and comments on the
//! site without their name. Whether one item may be released is decided in one
//! place, [`anonymous_release_allowed`], from two kinds of source:
//!
//! - the content type's `allow_anonymous_release` setting (default `true`),
//!   edited on the content type form and carried by config export and import;
//! - every registered [`AnonymousReleasePolicy`], a list that is empty today.
//!
//! Any [`Decision::Forbidden`] wins over any [`Decision::Allowed`]: a single
//! forbidding source deletes the item even when the person opted in.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use crate::models::Item;

/// The `item_type.settings` key holding the per type setting.
pub const SETTING: &str = "allow_anonymous_release";

/// What forbade a release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicySource {
    /// The item's content type, by machine name.
    ContentType(String),
    /// A registered [`AnonymousReleasePolicy`], by its [`name`](AnonymousReleasePolicy::name).
    Provider(String),
}

/// The answer for one item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Nothing forbids releasing the item.
    Allowed,
    /// Something forbids it; the item is deleted instead.
    Forbidden {
        /// The source that forbade it.
        by: PolicySource,
        /// A sentence a person can read, naming what forbids it.
        reason: String,
    },
}

impl Decision {
    /// Whether the item may be released.
    pub fn is_allowed(&self) -> bool {
        matches!(self, Self::Allowed)
    }
}

/// An extension point that can forbid releasing an item as anonymous.
///
/// The kernel registers none. The group feature (B298) registers a provider
/// that answers for items inside a group: it returns [`Decision::Forbidden`]
/// when the group says its content may not be released, and
/// [`Decision::Allowed`] for every other item (an allowing provider never
/// overrides a forbidding source). It is registered with
/// [`AnonymousReleasePolicies::register`], reached through
/// `UserService::release_policies`.
///
/// A provider is consulted for every item the person wrote and for every item
/// they commented on, so it should be cheap. The providers registered when a
/// deletion starts are the ones consulted for all of it. A provider may be
/// asked while the deletion's transaction holds locks and has already written
/// other rows, so it must not call back into account deletion or wait on
/// those rows.
///
/// This is a kernel side seam; plugins do not see it as a tap yet.
#[async_trait::async_trait]
pub trait AnonymousReleasePolicy: Send + Sync {
    /// A stable name, shown as the source of a refusal.
    fn name(&self) -> &str;

    /// Whether `item` may be released as anonymous.
    async fn assess(&self, item: &Item) -> Decision;
}

/// The registered providers.
#[derive(Default)]
pub struct AnonymousReleasePolicies {
    providers: RwLock<Vec<Arc<dyn AnonymousReleasePolicy>>>,
}

impl AnonymousReleasePolicies {
    /// Add a provider. Consulted from the next deletion on.
    pub fn register(&self, provider: Arc<dyn AnonymousReleasePolicy>) {
        self.providers
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(provider);
    }

    fn snapshot(&self) -> Vec<Arc<dyn AnonymousReleasePolicy>> {
        self.providers
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

/// What the content types say, loaded once per deletion.
#[derive(Debug, Default)]
pub struct TypeSettings {
    by_type: HashMap<String, (bool, String)>,
}

impl TypeSettings {
    /// Read every content type's setting.
    pub async fn load(conn: &mut sqlx::PgConnection) -> anyhow::Result<Self> {
        // `settings` may be SQL NULL; such a type has no setting, so allows.
        let rows: Vec<(String, String, Option<serde_json::Value>)> =
            sqlx::query_as("SELECT type, label, settings FROM item_type")
                .fetch_all(conn)
                .await?;
        Ok(Self {
            by_type: rows
                .into_iter()
                .map(|(name, label, settings)| {
                    (name, (settings.as_ref().is_none_or(type_allows), label))
                })
                .collect(),
        })
    }

    /// The label to show for `type_name`.
    pub fn label<'a>(&'a self, type_name: &'a str) -> &'a str {
        self.by_type
            .get(type_name)
            .map_or(type_name, |(_, label)| label.as_str())
    }
}

/// Whether a content type's `settings` allow release. Absent means allowed.
pub fn type_allows(settings: &serde_json::Value) -> bool {
    settings
        .get(SETTING)
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(true)
}

/// Whether `item` may be released as anonymous. The one source of truth:
/// the content type first, then every provider, and the first
/// [`Decision::Forbidden`] is the answer.
pub async fn anonymous_release_allowed(
    item: &Item,
    types: &TypeSettings,
    policies: &AnonymousReleasePolicies,
) -> Decision {
    decide(item, types, &policies.snapshot()).await
}

/// [`anonymous_release_allowed`] against a provider list taken once, so a
/// whole preview or deletion is decided by the same providers.
async fn decide(
    item: &Item,
    types: &TypeSettings,
    providers: &[Arc<dyn AnonymousReleasePolicy>],
) -> Decision {
    if let Some((false, label)) = types.by_type.get(&item.item_type) {
        return Decision::Forbidden {
            by: PolicySource::ContentType(item.item_type.clone()),
            reason: format!("The {label} content type does not allow release as anonymous."),
        };
    }
    for provider in providers {
        if let Decision::Forbidden { by, reason } = provider.assess(item).await {
            return Decision::Forbidden { by, reason };
        }
    }
    Decision::Allowed
}

/// What a deletion released and what it kept deleting.
#[derive(Debug, Default, Clone, serde::Serialize)]
pub struct ReleaseCounts {
    /// Items now owned by the anonymous author.
    pub items: u64,
    /// Comments now owned by the anonymous author.
    pub comments: u64,
    /// Items still deleted because something forbids their release.
    pub items_refused: u64,
    /// Comments still deleted for the same reason.
    pub comments_refused: u64,
    /// Content types that refused, with the label and how many items and
    /// comments each holds.
    pub refusals: Vec<Refusal>,
}

/// One forbidding type, for the confirmation screen.
#[derive(Debug, Default, Clone, serde::Serialize)]
pub struct Refusal {
    /// Content type label, or the provider's name.
    pub label: String,
    /// Whether a registered policy provider, not the content type, refused.
    pub provider: bool,
    /// Items deleted because of it.
    pub items: u64,
    /// Comments deleted because of it.
    pub comments: u64,
}

impl ReleaseCounts {
    fn refuse(&mut self, label: &str, provider: bool, items: u64, comments: u64) {
        self.items_refused += items;
        self.comments_refused += comments;
        match self
            .refusals
            .iter_mut()
            .find(|r| r.label == label && r.provider == provider)
        {
            Some(r) => {
                r.items += items;
                r.comments += comments;
            }
            None => self.refusals.push(Refusal {
                label: label.to_string(),
                provider,
                items,
                comments,
            }),
        }
    }
}

/// The media items of `user`, once it is known which content items are
/// `released`: one a released item uses stays with it, with its file, owned by
/// `deleted`, whatever its own type says, or the post would lose its picture;
/// it is part of the post and not counted beside it. Any other is decided by
/// its type and the providers, as content is.
#[allow(clippy::too_many_arguments)] // The state of one release; a struct would only rename it.
async fn release_media(
    conn: &mut sqlx::PgConnection,
    user: uuid::Uuid,
    deleted: uuid::Uuid,
    types: &TypeSettings,
    providers: &[Arc<dyn AnonymousReleasePolicy>],
    media: Vec<Item>,
    mut released: Vec<uuid::Uuid>,
    apply: bool,
    counts: &mut ReleaseCounts,
) -> anyhow::Result<()> {
    let ids: Vec<uuid::Uuid> = media.iter().map(|m| m.id).collect();
    let used: std::collections::HashSet<uuid::Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT r.target_id FROM item_reference r
         WHERE r.target_id = ANY($1) AND r.source_id = ANY($2)",
    )
    .bind(&ids)
    .bind(&released)
    .fetch_all(&mut *conn)
    .await?
    .into_iter()
    .collect();
    let mut kept = Vec::new();
    for item in &media {
        if used.contains(&item.id) {
            kept.push(item.id);
            continue;
        }
        match decide(item, types, providers).await {
            Decision::Allowed => {
                counts.items += 1;
                kept.push(item.id);
            }
            Decision::Forbidden { by, .. } => {
                let (label, provider) = match by {
                    PolicySource::ContentType(t) => (types.label(&t).to_string(), false),
                    PolicySource::Provider(name) => (name, true),
                };
                counts.refuse(&label, provider, 1, 0);
            }
        }
    }
    released.extend(&kept);
    if !apply || released.is_empty() {
        return Ok(());
    }
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE file_managed SET owner_id = $2 WHERE owner_id = $1 AND id IN
           (SELECT used.id FROM item i CROSS JOIN LATERAL (SELECT f.id {}) used
            WHERE i.id = ANY($3))",
        crate::content::references::files_of("i")
    )))
    .bind(user)
    .bind(deleted)
    .bind(&released)
    .execute(&mut *conn)
    .await?;
    sqlx::query("UPDATE item SET author_id = $2 WHERE id = ANY($1)")
        .bind(&kept)
        .bind(deleted)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// Decide, and when `apply` write, the release of `user`'s items, comments
/// and the files attached to released items. With `apply` false nothing is
/// written: the confirmation screen's counts.
///
/// `None` when there is no account `user`, as for a confirmation screen
/// reached for an account deleted meanwhile; a database failure stays an
/// error. A deletion calls this with the account's row locked, so it always
/// finds one.
pub(crate) async fn release(
    conn: &mut sqlx::PgConnection,
    user: uuid::Uuid,
    policies: &AnonymousReleasePolicies,
    apply: bool,
) -> anyhow::Result<Option<ReleaseCounts>> {
    let tenant: Option<uuid::Uuid> =
        sqlx::query_scalar("SELECT tenant_id FROM users WHERE id = $1")
            .bind(user)
            .fetch_optional(&mut *conn)
            .await?;
    let Some(tenant) = tenant else {
        return Ok(None);
    };
    let deleted = crate::models::user::User::service_account_id(
        conn,
        tenant,
        crate::models::user::ServiceKind::Deleted,
    )
    .await?;
    let types = TypeSettings::load(conn).await?;
    let providers = policies.snapshot();
    let mut counts = ReleaseCounts::default();
    let mut last: Option<uuid::Uuid> = None;
    // Media items are decided after the content that uses them.
    let mut media: Vec<Item> = Vec::new();
    let mut released: Vec<uuid::Uuid> = Vec::new();
    loop {
        // A preview only reads; only a deletion locks the rows it rewrites.
        let items: Vec<Item> = sqlx::query_as(if apply {
            "SELECT * FROM item i WHERE ($2::uuid IS NULL OR i.id > $2)
               AND (i.author_id = $1 OR EXISTS
                    (SELECT 1 FROM comment c WHERE c.item_id = i.id AND c.author_id = $1))
             ORDER BY i.id LIMIT 128 FOR UPDATE"
        } else {
            "SELECT * FROM item i WHERE ($2::uuid IS NULL OR i.id > $2)
               AND (i.author_id = $1 OR EXISTS
                    (SELECT 1 FROM comment c WHERE c.item_id = i.id AND c.author_id = $1))
             ORDER BY i.id LIMIT 128"
        })
        .bind(user)
        .bind(last)
        .fetch_all(&mut *conn)
        .await?;
        let Some(tail) = items.last() else { break };
        last = Some(tail.id);
        let mut released_items = Vec::new();
        let mut released_comment_items = Vec::new();
        let page_ids: Vec<uuid::Uuid> = items.iter().map(|i| i.id).collect();
        let comment_counts: HashMap<uuid::Uuid, i64> = sqlx::query_as(
            "SELECT item_id, count(*) FROM comment
             WHERE author_id = $1 AND item_id = ANY($2) GROUP BY item_id",
        )
        .bind(user)
        .bind(&page_ids)
        .fetch_all(&mut *conn)
        .await?
        .into_iter()
        .collect();
        for item in &items {
            if item.kind == crate::content::kind::MEDIA_CODE {
                media.push(item.clone());
                continue;
            }
            let decision = decide(item, &types, &providers).await;
            let own = item.author_id == user;
            let comments =
                u64::try_from(comment_counts.get(&item.id).copied().unwrap_or(0)).unwrap_or(0);
            match decision {
                Decision::Allowed => {
                    if own {
                        counts.items += 1;
                        released_items.push(item.id);
                    }
                    if comments > 0 {
                        counts.comments += comments;
                        released_comment_items.push(item.id);
                    }
                }
                Decision::Forbidden { by, .. } => {
                    let (label, provider) = match by {
                        PolicySource::ContentType(t) => (types.label(&t).to_string(), false),
                        PolicySource::Provider(name) => (name, true),
                    };
                    counts.refuse(&label, provider, u64::from(own), comments);
                }
            }
        }
        released.extend(&released_items);
        if !apply {
            continue;
        }
        if !released_items.is_empty() {
            sqlx::query("UPDATE item SET author_id = $2 WHERE id = ANY($1)")
                .bind(&released_items)
                .bind(deleted)
                .execute(&mut *conn)
                .await?;
        }
        if !released_comment_items.is_empty() {
            sqlx::query(
                "UPDATE comment SET author_id = $2 WHERE author_id = $1 AND item_id = ANY($3)",
            )
            .bind(user)
            .bind(deleted)
            .bind(&released_comment_items)
            .execute(&mut *conn)
            .await?;
        }
    }
    release_media(
        conn,
        user,
        deleted,
        &types,
        &providers,
        media,
        released,
        apply,
        &mut counts,
    )
    .await?;
    Ok(Some(counts))
}
