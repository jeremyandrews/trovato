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
//! the write (the site whose tag it is), with the services every tap gets and
//! no user.
//!
//! The dispatcher is the running process's, connected once its plugins are
//! loaded ([`connect`], from `AppState`): the models write through a pool and
//! hold no state, so the connection is process wide, as the cache generation
//! bump is. With none connected (a command that loaded no plugins) nothing is
//! called. A write when no loaded plugin implements the tap costs no query.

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

/// The payload of an insert or update of `tag`.
async fn payload(pool: &PgPool, tag: &Tag) -> TermEventData {
    let parent_ids = match Tag::get_parents(pool, tag.id).await {
        Ok(parents) => parents.into_iter().map(|p| p.id.to_string()).collect(),
        Err(e) => {
            tracing::warn!(tag = %tag.id, error = %e, "failed to read a tag's parents for its tap");
            Vec::new()
        }
    };
    TermEventData {
        id: tag.id.to_string(),
        category: tag.category_id.clone(),
        label: tag.label.clone(),
        description: tag.description.clone(),
        slug: tag.slug.clone(),
        parent_ids,
        weight: tag.weight,
        tenant: crate::tenant_scope::write_tenant().to_string(),
    }
}

async fn dispatch(sink: &Sink, tap: &str, input: &str) {
    let state = RequestState::new(UserContext::anonymous(), sink.services.clone());
    for outcome in sink
        .dispatcher
        .dispatch_each(tap, |_| std::borrow::Cow::Borrowed(input), state)
        .await
    {
        if outcome.output.is_none() {
            tracing::warn!(plugin = %outcome.plugin_name, tap, "category tag tap failed; the write stands");
        }
    }
}

async fn announce(tap: &str, pool: &PgPool, tag: &Tag) {
    let Some(sink) = sink_for(tap) else {
        return;
    };
    let payload = payload(pool, tag).await;
    match serde_json::to_string(&payload) {
        Ok(input) => dispatch(&sink, tap, &input).await,
        Err(e) => tracing::error!(error = %e, "failed to serialize a tag for its tap"),
    }
}

/// `tag` was created and the write committed: `tap_categories_term_insert`.
pub async fn inserted(pool: &PgPool, tag: &Tag) {
    announce("tap_categories_term_insert", pool, tag).await;
}

/// `tag` was changed (its fields or its parents) and the write committed:
/// `tap_categories_term_update`.
pub async fn updated(pool: &PgPool, tag: &Tag) {
    announce("tap_categories_term_update", pool, tag).await;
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

/// [`inserted`] for the tag `id`, read again first; nothing when it is gone.
pub async fn inserted_id(pool: &PgPool, id: Uuid) {
    if sink_for("tap_categories_term_insert").is_none() {
        return;
    }
    match Tag::find_by_id(pool, id).await {
        Ok(Some(tag)) => inserted(pool, &tag).await,
        Ok(None) => {}
        Err(e) => tracing::warn!(tag = %id, error = %e, "failed to read a tag for its tap"),
    }
}

/// [`updated`] for the tag `id`, read again first; nothing when it is gone.
pub async fn updated_id(pool: &PgPool, id: Uuid) {
    if sink_for("tap_categories_term_update").is_none() {
        return;
    }
    match Tag::find_by_id(pool, id).await {
        Ok(Some(tag)) => updated(pool, &tag).await,
        Ok(None) => {}
        Err(e) => tracing::warn!(tag = %id, error = %e, "failed to read a tag for its tap"),
    }
}
