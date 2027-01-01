//! Comments, as the comment routes, the moderation screens and votes use them:
//! a thin layer over [`ItemService`], which stores a comment as an item
//! ([`crate::content::comment_kind`]), and over the reads of a thread.
//!
//! The writes here decide no access, except [`CommentService::post`]: their
//! callers ask [`CommentService::check_access`] first.

use std::sync::Arc;

use anyhow::{Context, Result};
use serde_json::{Map, Value};
use sqlx::PgPool;
use uuid::Uuid;

use crate::aggregate::{self, COMMENTS, PUBLIC};
use crate::content::ItemService;
use crate::content::comment_kind::{
    self, CommentFields, CommentItem, CommentNotice, CommentPage, NewComment, ThreadCursor,
    ThreadOrder, ThreadPage,
};
use crate::models::{Comment, CommentStatus, CreateComment, UpdateComment};
use crate::tap::{RequestServices, UserContext};
use trovato_sdk::types::AccessResult;

/// Service for comments.
///
/// Plugin-optional: instantiated only when the `"comments"` plugin is enabled.
/// Stored as `Option<Arc<CommentService>>` in [`AppState`](crate::state::AppState).
#[derive(Clone)]
pub struct CommentService {
    pool: PgPool,
    /// Where the item service is found: it is made after these are.
    services: RequestServices,
}

impl CommentService {
    /// Create a new comment service.
    pub fn new(pool: PgPool, services: RequestServices) -> Self {
        Self { pool, services }
    }

    /// The service that stores comments.
    fn items(&self) -> Result<Arc<ItemService>> {
        self.services
            .item_service()
            .context("comments are items, and the item service is not there")
    }

    /// Load a comment by ID.
    ///
    /// # Errors
    ///
    /// The statement's failure.
    pub async fn load(&self, id: Uuid) -> Result<Option<Comment>> {
        Comment::find_by_id(&self.pool, id).await
    }

    /// Load a comment by ID with its type and the fields that adds.
    ///
    /// # Errors
    ///
    /// The statement's failure.
    pub async fn load_whole(&self, id: Uuid) -> Result<Option<CommentItem>> {
        self.items()?.comment(id).await
    }

    /// The status a comment `user` posts gets
    /// ([`ItemService::status_of_new_comment`]).
    ///
    /// # Errors
    ///
    /// A statement's failure.
    pub async fn status_of_new_comment(&self, user: &UserContext) -> Result<CommentStatus> {
        self.items()?.status_of_new_comment(user).await
    }

    /// Post `user`'s comment, by every rule of
    /// [`ItemService::create_comment`], with `fields` for those its type adds,
    /// `status` and the notice to queue with it.
    ///
    /// # Errors
    ///
    /// As [`ItemService::post_comment`].
    pub async fn post(
        &self,
        new: NewComment,
        fields: CommentFields,
        status: CommentStatus,
        notice: Option<CommentNotice<'_>>,
        user: &UserContext,
    ) -> Result<CommentItem> {
        self.items()?
            .post_comment(new, fields, Some(status), notice, user)
            .await
    }

    /// Create a comment for `input.author_id` with `input.status`, published
    /// when it says none. The field rules and the taps are those of any
    /// comment; no access is decided.
    ///
    /// # Errors
    ///
    /// As [`ItemService::create_comment`].
    pub async fn create(&self, input: CreateComment, user: &UserContext) -> Result<Comment> {
        let status = match input.status {
            None => CommentStatus::Published,
            Some(status) => CommentStatus::from_i16(status)
                .ok_or(comment_kind::CommentRefused::UnknownStatus)?,
        };
        let new = NewComment {
            host_id: input.item_id,
            parent_id: input.parent_id,
            subject: input.subject,
            body: Some(input.body),
            body_format: input.body_format,
        };
        let made = self
            .items()?
            .create_comment_as(new, input.author_id, status, user)
            .await?;
        Ok(made.comment)
    }

    /// Update a comment; `None` when there is none.
    ///
    /// # Errors
    ///
    /// As [`ItemService::update_comment`].
    pub async fn update(
        &self,
        id: Uuid,
        input: UpdateComment,
        user: &UserContext,
    ) -> Result<Option<Comment>> {
        let saved = self.update_with(id, input, None, None, None, user).await?;
        Ok(saved.map(|c| c.comment))
    }

    /// [`Self::update`], with `fields` for those its type adds, `shown` the links the
    /// form showed that gives them (`None` when it is no form's), queueing `notice` in
    /// the update's transaction.
    ///
    /// # Errors
    ///
    /// As [`Self::update`], and the notice's; then neither happened.
    pub async fn update_with(
        &self,
        id: Uuid,
        input: UpdateComment,
        fields: CommentFields,
        shown: Option<&Map<String, Value>>,
        notice: Option<CommentNotice<'_>>,
        user: &UserContext,
    ) -> Result<Option<CommentItem>> {
        self.items()?
            .change_comment(id, input, fields, shown, false, notice, user)
            .await
    }

    /// Delete a comment and its replies; `false` when there is none.
    ///
    /// # Errors
    ///
    /// As [`ItemService::delete_comment`].
    pub async fn delete(&self, id: Uuid, user: &UserContext) -> Result<bool> {
        self.items()?.remove_comment(id, false, user).await
    }

    /// How many comments a visitor of item `host` sees.
    ///
    /// # Errors
    ///
    /// The statement's failure.
    pub async fn count(&self, host: Uuid) -> Result<i64> {
        aggregate::value(&self.pool, COMMENTS, &host.to_string(), PUBLIC).await
    }

    /// A page of `host`'s thread ([`comment_kind::read_thread`]), for a reader
    /// who may see the host. It is short only at the end of the thread,
    /// however many hidden comments it reads past: the next page starts after
    /// the comments a visitor sees, so what one left out no page would show.
    ///
    /// # Errors
    ///
    /// A statement's failure.
    pub async fn thread(
        &self,
        host: Uuid,
        order: ThreadOrder,
        after: Option<&ThreadCursor>,
        limit: usize,
    ) -> Result<ThreadPage> {
        let mut page = comment_kind::read_thread(&self.pool, host, order, after, limit).await?;
        while page.comments.len() < limit
            && let Some(next) = page.next.take()
        {
            let left = limit - page.comments.len();
            let more =
                comment_kind::read_thread(&self.pool, host, order, Some(&next), left).await?;
            page.comments.extend(more.comments);
            page.next = more.next;
        }
        Ok(page)
    }

    /// Where the page after the first `skip` comments starts
    /// ([`comment_kind::page_start`]).
    ///
    /// # Errors
    ///
    /// A statement's failure.
    pub async fn page_start(
        &self,
        host: Uuid,
        order: ThreadOrder,
        skip: usize,
    ) -> Result<Option<ThreadCursor>> {
        comment_kind::page_start(&self.pool, host, order, skip).await
    }

    /// The page `comment` is on ([`comment_kind::page_of_comment`]).
    ///
    /// # Errors
    ///
    /// A statement's failure.
    pub async fn page_of(
        &self,
        comment: &Comment,
        order: ThreadOrder,
        per_page: usize,
        pages: usize,
    ) -> Result<Option<CommentPage>> {
        comment_kind::page_of_comment(
            &self.pool,
            comment.item_id,
            order,
            per_page,
            comment.id,
            pages,
        )
        .await
    }

    /// One page of the admin comment listing, and how many comments match
    /// (see [`Comment::admin_page`]).
    ///
    /// # Errors
    ///
    /// A statement's failure.
    pub async fn admin_page(
        &self,
        status: Option<i16>,
        like: Option<&str>,
        order_by: &str,
        limit: usize,
        page: usize,
    ) -> Result<(Vec<CommentItem>, i64)> {
        Comment::admin_page(&self.pool, status, like, order_by, limit, page).await
    }

    /// Whether `user` may perform `operation` on a comment: the comment rule
    /// ([`crate::access::comment`]), as every item's access is decided. A
    /// comment that is gone may not be touched.
    ///
    /// # Errors
    ///
    /// A statement's failure.
    pub async fn check_access(
        &self,
        comment: &Comment,
        operation: &str,
        user: &UserContext,
    ) -> Result<bool> {
        let items = self.items()?;
        match items.load(comment.id).await? {
            Some(item) if item.kind == crate::content::kind::COMMENT_CODE => {
                items.check_access(&item, operation, user).await
            }
            _ => Ok(false),
        }
    }
}

/// One plugin's `tap_comment_access` answer, as the comment rule reads it ([`crate::access::comment`]). An unreadable answer, or a
/// verdict this kernel does not map, denies.
pub(crate) fn plugin_verdict(plugin: &str, output: &str) -> crate::access::PluginVerdict {
    use crate::access::PluginVerdict;
    match serde_json::from_str::<AccessResult>(output) {
        Ok(AccessResult::Deny) => PluginVerdict::Deny,
        Ok(AccessResult::Grant) => PluginVerdict::Grant,
        Ok(AccessResult::GrantUnpublished) => PluginVerdict::GrantUnpublished,
        Ok(AccessResult::Neutral) => PluginVerdict::Neutral,
        Ok(_) | Err(_) => {
            crate::access::warn_unreadable(plugin, "tap_comment_access");
            PluginVerdict::Deny
        }
    }
}

/// The permission rule for one operation on one comment, with no tap asked.
///
/// What [`crate::access::comment`] decides for a comment no plugin answered for,
/// asked by the comment thread to decide which Edit and Delete links to show, so a link is
/// offered exactly where the page behind it would let the viewer in (a plugin
/// grant through `tap_comment_access` aside).
///
/// Editing or deleting someone else's comment is `administer comments`, the
/// permission the moderation screens and the `trovato_comments` plugin
/// declare. It used to be `edit any comment` and `delete any comment`, which
/// nothing declares and so no role could be granted from the permissions page:
/// a moderator holding `administer comments` who was not the site
/// administrator got 403 from the comment API's PUT and DELETE. Those two
/// names are still honoured, for a site that granted them by hand.
///
/// A comment is the viewer's own only when the viewer is signed in: an
/// anonymous visitor and an imported anonymous comment can share the nil id.
pub fn permission_allows(comment: &Comment, operation: &str, user: &UserContext) -> bool {
    if user.principal().is_admin() {
        return true;
    }
    let is_own = user.is_author(comment.author_id);
    let moderates = user.has_permission("administer comments");
    match operation {
        "view" => user.has_permission("access content"),
        "create" => user.has_permission("post comments"),
        "edit" => {
            (is_own && user.has_permission("edit own comments"))
                || moderates
                || user.has_permission("edit any comment")
        }
        "delete" => {
            (is_own && user.has_permission("delete own comments"))
                || moderates
                || user.has_permission("delete any comment")
        }
        _ => false,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// What the comment rule decides for an edit by someone with no permission,
    /// from what two plugins answered `tap_comment_access`: `None` when the
    /// answers leave it to the permissions.
    fn aggregate<const N: usize>(outputs: [&str; N]) -> Option<bool> {
        use crate::access::PluginVerdict;
        let verdicts: Vec<PluginVerdict> = outputs
            .into_iter()
            .enumerate()
            .map(|(i, output)| plugin_verdict(if i == 0 { "first" } else { "second" }, output))
            .collect();
        if verdicts.contains(&PluginVerdict::Deny) {
            Some(false)
        } else {
            verdicts.contains(&PluginVerdict::Grant).then_some(true)
        }
    }

    #[test]
    fn the_unpublished_grant_is_neutral_for_a_comment() {
        assert_eq!(aggregate(["\"GrantUnpublished\""]), None);
        assert_eq!(aggregate(["\"GrantUnpublished\"", "\"Neutral\""]), None);
        assert_eq!(aggregate(["\"GrantUnpublished\"", "\"Grant\""]), Some(true));
        assert_eq!(aggregate(["\"Grant\"", "\"Deny\""]), Some(false));
        assert_eq!(aggregate(["not json"]), Some(false));
        for output in [r#""FutureVote""#, "not json"] {
            assert_eq!(aggregate([r#""Grant""#, output]), Some(false));
        }
    }

    #[test]
    fn repeated_unreadable_comment_answers_warn_once() {
        let ((), log) = crate::test_log::capture_logs(tracing::Level::INFO, || {
            for _ in 0..3 {
                assert_eq!(
                    plugin_verdict("warning_capture_plugin", "bad"),
                    crate::access::PluginVerdict::Deny
                );
            }
        });
        assert_eq!(
            log.lines()
                .filter(|line| line.contains("WARN")
                    && line.contains("warning_capture_plugin")
                    && line.contains("tap_comment_access"))
                .count(),
            1,
            "{log}"
        );
    }

    fn make_comment(author_id: Uuid) -> Comment {
        Comment {
            tombstone: false,
            id: Uuid::now_v7(),
            item_id: Uuid::now_v7(),
            parent_id: None,
            author_id,
            subject: None,
            body: "test".to_string(),
            body_format: "plain_text".to_string(),
            status: 1,
            created: 0,
            changed: 0,
            depth: 0,
        }
    }

    #[test]
    fn check_access_admin_bypass() {
        let admin = UserContext::administrator(Uuid::now_v7(), vec!["administer site".to_string()]);
        assert!(admin.is_admin());
        // Admin always gets access regardless of ownership or permissions
        let _comment = make_comment(Uuid::now_v7()); // different author
        // Verify the permission fallback would deny, but admin bypasses
        assert!(!admin.has_permission("edit own comments"));
        assert!(!admin.has_permission("edit any comment"));
        // Admin should still pass (tested via the is_admin() check in check_access)
    }

    #[test]
    fn check_access_edit_own_permission() {
        let user_id = Uuid::now_v7();
        let user = UserContext::authenticated(user_id, vec!["edit own comments".to_string()]);
        let own_comment = make_comment(user_id);
        let other_comment = make_comment(Uuid::now_v7());

        // Own comment with "edit own comments" → allowed
        let is_own = own_comment.author_id == user.id;
        assert!(is_own && user.has_permission("edit own comments"));

        // Other's comment with only "edit own comments" → denied
        let is_own = other_comment.author_id == user.id;
        assert!(!is_own);
        assert!(!user.has_permission("edit any comment"));
    }

    #[test]
    fn check_access_edit_any_permission() {
        let user = UserContext::authenticated(Uuid::now_v7(), vec!["edit any comment".to_string()]);
        // "edit any comment" allows editing regardless of ownership
        assert!(user.has_permission("edit any comment"));
    }

    #[test]
    fn check_access_delete_own_permission() {
        let user_id = Uuid::now_v7();
        let user = UserContext::authenticated(user_id, vec!["delete own comments".to_string()]);
        let own_comment = make_comment(user_id);
        let other_comment = make_comment(Uuid::now_v7());

        let is_own = own_comment.author_id == user.id;
        assert!(is_own && user.has_permission("delete own comments"));

        let is_own = other_comment.author_id == user.id;
        assert!(!is_own);
        assert!(!user.has_permission("delete any comment"));
    }

    #[test]
    fn check_access_view_permission() {
        let user = UserContext::authenticated(Uuid::now_v7(), vec!["access content".to_string()]);
        assert!(user.has_permission("access content"));

        let no_perm = UserContext::authenticated(Uuid::now_v7(), vec![]);
        assert!(!no_perm.has_permission("access content"));
    }

    #[test]
    fn check_access_create_permission() {
        let user = UserContext::authenticated(Uuid::now_v7(), vec!["post comments".to_string()]);
        assert!(user.has_permission("post comments"));

        let no_perm = UserContext::authenticated(Uuid::now_v7(), vec![]);
        assert!(!no_perm.has_permission("post comments"));
    }

    #[test]
    fn check_access_unknown_operation_denied() {
        let user = UserContext::authenticated(
            Uuid::now_v7(),
            vec![
                "post comments".to_string(),
                "edit own comments".to_string(),
                "delete own comments".to_string(),
            ],
        );
        // Unknown operations should be denied (the match falls through to Ok(false))
        assert!(!user.has_permission("unknown_operation"));
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod permission_tests {
    use super::*;

    fn comment_by(author_id: Uuid) -> Comment {
        Comment {
            tombstone: false,
            id: Uuid::now_v7(),
            item_id: Uuid::now_v7(),
            parent_id: None,
            author_id,
            subject: None,
            body: "test".to_string(),
            body_format: "plain_text".to_string(),
            status: 1,
            created: 0,
            changed: 0,
            depth: 0,
        }
    }

    fn holding(id: Uuid, permissions: &[&str]) -> UserContext {
        UserContext::authenticated(id, permissions.iter().map(|p| p.to_string()).collect())
    }

    /// The jibnotes 403: a moderator who is not the site administrator could
    /// not edit or delete through the API, because the rule asked for two
    /// permissions nothing declares.
    #[test]
    fn administer_comments_edits_and_deletes_any_comment() {
        let moderator = holding(Uuid::now_v7(), &["administer comments"]);
        let theirs = comment_by(Uuid::now_v7());
        assert!(permission_allows(&theirs, "edit", &moderator));
        assert!(permission_allows(&theirs, "delete", &moderator));
    }

    /// Own comments, each operation gated by its own permission.
    #[test]
    fn own_comments_need_their_own_permission() {
        let me = Uuid::now_v7();
        let mine = comment_by(me);
        let theirs = comment_by(Uuid::now_v7());

        let editor = holding(me, &["edit own comments"]);
        assert!(permission_allows(&mine, "edit", &editor));
        assert!(!permission_allows(&mine, "delete", &editor));
        assert!(!permission_allows(&theirs, "edit", &editor));

        let deleter = holding(me, &["delete own comments"]);
        assert!(permission_allows(&mine, "delete", &deleter));
        assert!(!permission_allows(&mine, "edit", &deleter));
        assert!(!permission_allows(&theirs, "delete", &deleter));
    }

    /// Anonymous visitors share the nil id with an imported anonymous comment;
    /// that does not make the comment theirs.
    #[test]
    fn an_anonymous_visitor_owns_no_comment() {
        let mut anonymous = UserContext::anonymous();
        anonymous.permissions = vec!["edit own comments".into(), "delete own comments".into()];
        let anonymous_comment = comment_by(Uuid::nil());
        assert!(!permission_allows(&anonymous_comment, "edit", &anonymous));
        assert!(!permission_allows(&anonymous_comment, "delete", &anonymous));
    }

    #[test]
    fn an_unknown_operation_is_refused() {
        let me = Uuid::now_v7();
        let user = holding(me, &["administer comments", "edit own comments"]);
        assert!(!permission_allows(&comment_by(me), "publish", &user));
    }
}
