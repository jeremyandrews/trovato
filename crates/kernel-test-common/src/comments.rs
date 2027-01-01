//! Comments for tests that need them stored and not posted: with an id, an
//! author, a status and a date of their own.
//!
//! A comment is an item (`trovato_kernel::content::comment_kind`), so one is
//! stored by the function an import stores it by: placed in its thread, and
//! counted. `comment` is a view, which tests may read and nobody can write.

use sqlx::PgPool;
use trovato_kernel::content::comment_kind::{ImportedComment, order_thread, place_import};
use trovato_kernel::models::comment::CommentStatus;
use uuid::Uuid;

/// Removes the comments on item `$1`, and what counts them.
pub const REMOVE_ON: &str = "WITH gone AS (DELETE FROM item WHERE host_id = $1) \
     DELETE FROM item_aggregate WHERE name = 'comments' AND key = $1::text";

/// [`REMOVE_ON`] for the items of the array `$1`.
pub const REMOVE_ON_ANY: &str = "WITH gone AS (DELETE FROM item WHERE host_id = ANY($1)) \
     DELETE FROM item_aggregate WHERE name = 'comments' AND key = ANY($1::text[])";

/// Removes the comments of account `$1`. The counts of the items they are on
/// stay, for the test to remove with the items.
pub const REMOVE_BY: &str = "DELETE FROM item WHERE author_id = $1 AND kind = 1";

/// Removes the comments of site `$1`, and what counts them.
pub const REMOVE_OF_SITE: &str = "WITH gone AS (DELETE FROM item WHERE tenant_id = $1 AND kind = 1) \
     DELETE FROM item_aggregate WHERE name = 'comments' \
     AND key IN (SELECT id::text FROM item WHERE tenant_id = $1)";

/// A comment to store.
#[derive(Debug, Clone)]
pub struct Seed<'a> {
    pub id: Uuid,
    pub item: Uuid,
    pub parent: Option<Uuid>,
    pub author: Uuid,
    pub subject: &'a str,
    pub body: &'a str,
    pub format: &'a str,
    pub status: i16,
    /// When it was written and last changed.
    pub created: i64,
}

impl<'a> Seed<'a> {
    /// A published plain text comment on `item` that answers nothing, written
    /// now.
    pub fn new(item: Uuid, author: Uuid, body: &'a str) -> Self {
        Self {
            id: Uuid::now_v7(),
            item,
            parent: None,
            author,
            subject: "",
            body,
            format: "plain_text",
            status: CommentStatus::Published.as_i16(),
            created: chrono::Utc::now().timestamp(),
        }
    }

    /// Store it, on the site its item is on, and return its id.
    ///
    /// # Panics
    ///
    /// When it cannot be stored: its item is gone, or its parent is not on it.
    pub async fn store(&self, db: &PgPool) -> Uuid {
        let mut fields =
            serde_json::json!({ "body": { "value": self.body, "format": self.format } });
        if let Some(parent) = self.parent {
            fields["parent"] = parent.to_string().into();
        }
        let mut tx = db.begin().await.expect("begin a comment");
        let late = place_import(
            &mut tx,
            &ImportedComment {
                id: self.id,
                host_id: self.item,
                item_type: trovato_kernel::content::comment_kind::COMMENT_TYPE,
                parent_id: self.parent,
                author_id: self.author,
                title: self.subject,
                fields: &fields,
                status: self.status,
                created: self.created,
                changed: self.created,
            },
        )
        .await
        .expect("store a comment");
        if late {
            order_thread(&mut tx, self.item)
                .await
                .expect("put the thread in order");
        }
        tx.commit().await.expect("commit a comment");
        self.id
    }
}
