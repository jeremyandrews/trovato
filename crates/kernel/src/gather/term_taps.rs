//! The category tag taps: `tap_categories_term_insert`, `_update` and
//! `_delete` (B611a).
//!
//! Tags are rows of `category_tag`, not items, and more than one writer
//! stores them: the category service (the categories admin and
//! `/api/v1/tag`), config import, and the workflow stages (tags of the
//! `stages` category). Each calls [`inserted`], [`updated`] or [`deleted`]
//! once per tag it wrote, after the write committed and never inside its
//! transaction, so a plugin keeping a derived index of tags reads what was
//! stored, and a write that rolled back calls nothing.
//!
//! The taps are notifications: an `Err` from a plugin is logged and changes
//! nothing, since the write has already happened. Each runs in the scope of
//! the write, with the services every tap gets and no user. The payload is
//! the tag as stored once the write committed, read with its parents in one
//! statement; its `tenant` is the site whose tag it is.
//!
//! A tag stored as an item (BG11 part 12, [`crate::content::tag_kind`]) is
//! announced the same way, with the same payload built from the item
//! ([`item_inserted`], [`item_updated`], and [`deleted`] for both).
//!
//! A delete that takes other tags with it announces each: deleting a
//! category announces every tag it held, and deleting a parent announces an
//! update of each child it leaves.
//!
//! The dispatcher is the running process's, connected once its plugins are
//! loaded ([`connect`], from `AppState`): the models write through a pool and
//! hold no state, so the connection is process wide, as the cache generation
//! bump is: a process runs one set of loaded plugins, and the last state
//! built connects it. With none connected (a command that loaded no plugins)
//! nothing is called. A write when no loaded plugin implements the tap costs
//! no query.

use std::sync::Arc;

use parking_lot::RwLock;
use sqlx::PgPool;
use trovato_sdk::types::TermEventData;
use uuid::Uuid;

use crate::models::Tag;
use crate::tap::{RequestServices, RequestState, TapDispatcher, UserContext};

/// What the taps are dispatched with.
struct Sink {
    dispatcher: Arc<TapDispatcher>,
    services: RequestServices,
}

static SINK: RwLock<Option<Arc<Sink>>> = parking_lot::const_rwlock(None);

/// Dispatch the category tag taps through `dispatcher`, with `services`,
/// from now on in this process. The last connection wins: a process holds
/// one set of loaded plugins.
pub fn connect(dispatcher: Arc<TapDispatcher>, services: RequestServices) {
    *SINK.write() = Some(Arc::new(Sink {
        dispatcher,
        services,
    }));
}

/// The sink, when some loaded plugin implements `tap`.
fn sink_for(tap: &str) -> Option<Arc<Sink>> {
    let sink = SINK.read().clone()?;
    sink.dispatcher.registry().has_tap(tap).then_some(sink)
}

/// The payload of an insert or update of the tag `id`, as stored now: its
/// fields and its parents read in one statement, so the two agree. `None`
/// for a tag that is gone (deleted since its write, whose delete is
/// announced in turn). A failed read is an error, never a payload with no
/// parents.
async fn payload(pool: &PgPool, id: Uuid) -> anyhow::Result<Option<TermEventData>> {
    type Row = (
        Uuid,
        String,
        String,
        Option<String>,
        Option<String>,
        i16,
        Uuid,
        Vec<Uuid>,
    );
    let row: Option<Row> = sqlx::query_as(
        "SELECT t.id, t.category_id, t.label, t.description, t.slug, t.weight, t.tenant_id, \
         ARRAY(SELECT h.parent_id FROM category_tag_hierarchy h \
               WHERE h.tag_id = t.id AND h.parent_id IS NOT NULL ORDER BY h.parent_id) \
         FROM category_tag t WHERE t.id = $1",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(
        |(id, category, label, description, slug, weight, tenant, parents)| TermEventData {
            id: id.to_string(),
            category,
            label,
            description,
            slug,
            parent_ids: parents.iter().map(Uuid::to_string).collect(),
            weight,
            tenant: tenant.to_string(),
        },
    ))
}

async fn dispatch(sink: &Sink, tap: &str, input: &str) {
    let state = RequestState::new(UserContext::anonymous(), sink.services.clone());
    for outcome in sink
        .dispatcher
        .dispatch_each(tap, |_| Some(std::borrow::Cow::Borrowed(input)), state)
        .await
    {
        if outcome.output.is_none() {
            tracing::warn!(plugin = %outcome.plugin_name, tap, "category tag tap failed; the write stands");
        }
    }
}

/// The payload of an insert or update of the tag item `id` (BG11 part 12),
/// as stored now: the same `TermEventData` a tag of `category_tag` sends, its
/// label the item's title and its values the `tag` type's fields, read with
/// its parents in one statement. `None` for an item that is no tag, or gone.
async fn item_payload(pool: &PgPool, id: Uuid) -> anyhow::Result<Option<TermEventData>> {
    type Row = (
        Uuid,
        String,
        String,
        Option<String>,
        Option<String>,
        i16,
        Uuid,
        Vec<Uuid>,
    );
    let row: Option<Row> = sqlx::query_as(
        "SELECT i.id, i.category_id, i.title, \
         COALESCE(i.fields->'description'->>'value', i.fields->>'description'), \
         COALESCE(i.fields->'slug'->>'value', i.fields->>'slug'), \
         LEAST(GREATEST(ROUND(COALESCE(trovato_field_numeric(\
             COALESCE(i.fields->'weight'->'value', i.fields->'weight')), 0)), -32768), 32767)::smallint, \
         i.tenant_id, \
         ARRAY(SELECT e.parent_id FROM item_tag_parent e WHERE e.tag_id = i.id ORDER BY e.parent_id) \
         FROM item i WHERE i.id = $1 AND i.kind = 2 AND i.category_id IS NOT NULL",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(
        |(id, category, label, description, slug, weight, tenant, parents)| TermEventData {
            id: id.to_string(),
            category,
            label,
            description,
            slug,
            parent_ids: parents.iter().map(Uuid::to_string).collect(),
            weight,
            tenant: tenant.to_string(),
        },
    ))
}

/// Where a tag announced is stored.
#[derive(Clone, Copy)]
enum Stored {
    /// A row of `category_tag`.
    Table,
    /// A tag item (BG11 part 12).
    Item,
}

async fn announce(tap: &str, pool: &PgPool, id: Uuid) {
    announce_stored(tap, pool, id, Stored::Table).await;
}

async fn announce_stored(tap: &str, pool: &PgPool, id: Uuid, stored: Stored) {
    let Some(sink) = sink_for(tap) else {
        return;
    };
    let read = match stored {
        Stored::Table => payload(pool, id).await,
        Stored::Item => item_payload(pool, id).await,
    };
    let payload = match read {
        Ok(Some(payload)) => payload,
        Ok(None) => return,
        Err(e) => {
            tracing::error!(tag = %id, tap, error = %e, "failed to read a tag for its tap; the tap was not called");
            return;
        }
    };
    match serde_json::to_string(&payload) {
        Ok(input) => dispatch(&sink, tap, &input).await,
        Err(e) => tracing::error!(error = %e, "failed to serialize a tag for its tap"),
    }
}

/// The tag item `id` was made and the write committed:
/// `tap_categories_term_insert`, with the tag as stored now; nothing when it
/// is gone. A tag item's delete is [`deleted`], as a tag's.
pub async fn item_inserted(pool: &PgPool, id: Uuid) {
    announce_stored("tap_categories_term_insert", pool, id, Stored::Item).await;
}

/// The tag item `id` was changed (its fields or its parents) and the write
/// committed: `tap_categories_term_update`, with the tag as stored now.
pub async fn item_updated(pool: &PgPool, id: Uuid) {
    announce_stored("tap_categories_term_update", pool, id, Stored::Item).await;
}

/// `tag` was created and the write committed: `tap_categories_term_insert`.
pub async fn inserted(pool: &PgPool, tag: &Tag) {
    inserted_id(pool, tag.id).await;
}

/// `tag` was changed (its fields or its parents) and the write committed:
/// `tap_categories_term_update`.
pub async fn updated(pool: &PgPool, tag: &Tag) {
    updated_id(pool, tag.id).await;
}

/// The tag `id` was deleted and the write committed:
/// `tap_categories_term_delete`, with the id as a JSON string.
pub async fn deleted(id: Uuid) {
    const TAP: &str = "tap_categories_term_delete";
    let Some(sink) = sink_for(TAP) else {
        return;
    };
    let input = serde_json::Value::String(id.to_string()).to_string();
    dispatch(&sink, TAP, &input).await;
}

/// Whether a loaded plugin implements the insert or the update tap: a
/// writer that must read something to announce a write asks first.
pub fn wanted() -> bool {
    sink_for("tap_categories_term_insert").is_some()
        || sink_for("tap_categories_term_update").is_some()
}

/// Whether a loaded plugin implements the delete tap: a writer that must
/// read something to announce a cascade of deletes asks first.
pub fn delete_wanted() -> bool {
    sink_for("tap_categories_term_delete").is_some()
}

/// Whether a loaded plugin implements the update tap.
pub fn update_wanted() -> bool {
    sink_for("tap_categories_term_update").is_some()
}

/// [`inserted`] for the tag `id`, as stored now; nothing when it is gone.
pub async fn inserted_id(pool: &PgPool, id: Uuid) {
    announce("tap_categories_term_insert", pool, id).await;
}

/// [`updated`] for the tag `id`, as stored now; nothing when it is gone.
pub async fn updated_id(pool: &PgPool, id: Uuid) {
    announce("tap_categories_term_update", pool, id).await;
}
