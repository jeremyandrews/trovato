//! Vocabulary host functions: create and list owned vocabularies (B108), find
//! the tags of a vocabulary and add one (BG172).
//!
//! A plugin creates vocabularies only for the owner types it declares under
//! `[[vocabulary_owners]]` in its manifest, so one plugin cannot create or
//! read another's groups' vocabularies. See `content::owned_vocabulary`.
//!
//! The tags it finds and adds are those of the site's own vocabularies and of the
//! owners it declares, never the workflow stages. Finding needs no permission,
//! as a term's page needs none. Adding is decided as the add-term screen
//! decides it, for the user the plugin acts for.

use anyhow::Result;
use serde::Deserialize;
use serde_json::json;
use wasmtime::Linker;

use super::trace::TracedLinker;
use super::{read_string_from_memory, write_string_to_memory};
use crate::content::owned_vocabulary::{self, CreateOwned, CreateRefused};
use crate::models::category::{Category, CreateTag, Tag};
use crate::plugin::{PluginState, WasmtimeExt};
use trovato_sdk::host_errors;
use uuid::Uuid;

/// Whether `plugin` declares `owner_type`.
fn declares(services: &crate::tap::RequestServices, plugin: &str, owner_type: &str) -> bool {
    services
        .plugin_runtime
        .as_ref()
        .and_then(|runtime| runtime.get_plugin(plugin))
        .is_some_and(|p| {
            p.info
                .vocabulary_owners
                .iter()
                .any(|o| o.owner_type == owner_type)
        })
}

/// `create-owned` for `plugin`: the vocabulary as JSON, or an error code.
pub async fn create_for(
    services: &crate::tap::RequestServices,
    plugin: &str,
    request_json: &str,
) -> Result<String, i32> {
    let request: CreateOwned =
        serde_json::from_str(request_json).map_err(|_| host_errors::ERR_PARAM_DESERIALIZE)?;
    if !declares(services, plugin, &request.owner_type) {
        tracing::warn!(
            plugin,
            owner_type = ?request.owner_type,
            "refusing to create a vocabulary for an owner type the plugin does not declare"
        );
        return Err(host_errors::ERR_VOCABULARY_OWNER_UNDECLARED);
    }
    match owned_vocabulary::create(&services.db, request).await {
        Ok(category) => {
            tracing::info!(
                plugin,
                vocabulary = %category.id,
                owner_type = ?category.owner_type,
                owner_id = ?category.owner_id,
                "owned vocabulary created"
            );
            serde_json::to_string(&category).map_err(|_| host_errors::ERR_SERIALIZE_FAILED)
        }
        Err(e) => match e.downcast_ref::<CreateRefused>() {
            Some(CreateRefused::Exists) => Err(host_errors::ERR_VOCABULARY_EXISTS),
            Some(_) => Err(host_errors::ERR_VOCABULARY_INVALID),
            None => {
                tracing::warn!(plugin, error = %e, "failed to create an owned vocabulary");
                Err(host_errors::ERR_SQL_FAILED)
            }
        },
    }
}

/// `list-owned` for `plugin`: a JSON array, or an error code.
pub async fn list_for(
    services: &crate::tap::RequestServices,
    plugin: &str,
    owner_type: &str,
    owner_id: &str,
) -> Result<String, i32> {
    if !declares(services, plugin, owner_type) {
        return Err(host_errors::ERR_VOCABULARY_OWNER_UNDECLARED);
    }
    let list = crate::models::Category::list_owned(&services.db, owner_type, owner_id)
        .await
        .map_err(|_| host_errors::ERR_SQL_FAILED)?;
    serde_json::to_string(&list).map_err(|_| host_errors::ERR_SERIALIZE_FAILED)
}

/// The most names one `find-tags` takes, ids, slugs and labels together.
const MAX_TAG_NAMES: usize = 1000;

/// The longest tag label, the column's.
const MAX_TAG_LABEL: usize = 255;

/// What `find-tags` takes.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FindTags {
    vocabulary: String,
    #[serde(default)]
    ids: Vec<Uuid>,
    #[serde(default)]
    slugs: Vec<String>,
    #[serde(default)]
    labels: Vec<String>,
}

/// What `add-tag` takes.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AddTag {
    vocabulary: String,
    label: String,
    #[serde(default)]
    slug: Option<String>,
    #[serde(default)]
    description: Option<String>,
}

/// The vocabulary `id`, when `plugin` may reach its tags: one of the site's own,
/// or of an owner type the plugin declares. The workflow stages are the stage
/// screens', and are no vocabulary here.
async fn reach(
    services: &crate::tap::RequestServices,
    plugin: &str,
    id: &str,
) -> Result<Category, i32> {
    let found = Category::find_by_id(&services.db, id)
        .await
        .map_err(|_| host_errors::ERR_SQL_FAILED)?
        .filter(|c| c.id != "stages")
        .ok_or(host_errors::ERR_VOCABULARY_NOT_FOUND)?;
    match &found.owner_type {
        Some(owner) if !declares(services, plugin, owner) => {
            Err(host_errors::ERR_VOCABULARY_OWNER_UNDECLARED)
        }
        _ => Ok(found),
    }
}

/// A tag as a plugin reads it.
fn tag_json(tag: &Tag) -> serde_json::Value {
    json!({"id": tag.id, "label": tag.label, "slug": tag.slug, "description": tag.description})
}

/// `find-tags` for `plugin`: a JSON array, by label, or an error code.
pub async fn find_for(
    services: &crate::tap::RequestServices,
    plugin: &str,
    request_json: &str,
) -> Result<String, i32> {
    let request: FindTags =
        serde_json::from_str(request_json).map_err(|_| host_errors::ERR_PARAM_DESERIALIZE)?;
    if request.ids.len() + request.slugs.len() + request.labels.len() > MAX_TAG_NAMES {
        return Err(host_errors::ERR_VOCABULARY_INVALID);
    }
    let vocabulary = reach(services, plugin, &request.vocabulary).await?;
    let tags = Tag::find_named(
        &services.db,
        &vocabulary.id,
        &request.ids,
        &request.slugs,
        &request.labels,
    )
    .await
    .map_err(|e| {
        tracing::warn!(plugin, error = %e, "failed to find tags");
        host_errors::ERR_SQL_FAILED
    })?;
    let rows: Vec<serde_json::Value> = tags.iter().map(tag_json).collect();
    serde_json::to_string(&rows).map_err(|_| host_errors::ERR_SERIALIZE_FAILED)
}

/// `add-tag` for `plugin`, as `user`: the tag as JSON, with `created`, or an
/// error code. A tag the vocabulary has under this label, whatever its case, is
/// returned as it is.
pub async fn add_for(
    services: &crate::tap::RequestServices,
    plugin: &str,
    user: &crate::tap::UserContext,
    request_json: &str,
) -> Result<String, i32> {
    let request: AddTag =
        serde_json::from_str(request_json).map_err(|_| host_errors::ERR_PARAM_DESERIALIZE)?;
    let vocabulary = reach(services, plugin, &request.vocabulary).await?;
    // As `routes::admin_taxonomy` decides its add-term form: a term permission
    // reaches the site's own vocabularies, `administer categories` every one.
    let may = user.can("administer categories")
        || (vocabulary.owner_type.is_none() && user.can("create category terms"));
    if !may {
        tracing::warn!(plugin, user_id = %user.id, vocabulary = %vocabulary.id, "add-tag denied");
        return Err(host_errors::ERR_VOCABULARY_DENIED);
    }
    let label = request.label.trim().to_string();
    let slug = request.slug.filter(|s| !s.is_empty());
    if label.is_empty()
        || label.chars().count() > MAX_TAG_LABEL
        || slug
            .as_deref()
            .is_some_and(|s| !crate::routes::helpers::is_valid_slug(s))
    {
        return Err(host_errors::ERR_VOCABULARY_INVALID);
    }
    let failed = |e: anyhow::Error| {
        tracing::warn!(plugin, error = %e, "add-tag failed");
        host_errors::ERR_SQL_FAILED
    };
    let answer = |tag: &Tag, created: bool| {
        let mut row = tag_json(tag);
        row["created"] = json!(created);
        serde_json::to_string(&row).map_err(|_| host_errors::ERR_SERIALIZE_FAILED)
    };
    let labels = [label.clone()];
    let held = async || Tag::find_named(&services.db, &vocabulary.id, &[], &[], &labels).await;
    if let Some(tag) = held().await.map_err(failed)?.first() {
        return answer(tag, false);
    }
    let gathers = services
        .gather_service()
        .ok_or(host_errors::ERR_NO_SERVICES)?;
    let added = gathers
        .categories()
        .create_tag(CreateTag {
            category_id: vocabulary.id.clone(),
            label: label.clone(),
            description: request.description,
            slug,
            weight: None,
            parent_ids: None,
        })
        .await;
    match added {
        Ok(tag) => answer(&tag, true),
        Err(e) if is_unique_violation(&e) => match held().await.map_err(failed)?.first() {
            // Added by another request meanwhile.
            Some(tag) => answer(tag, false),
            None => Err(host_errors::ERR_VOCABULARY_TAG_EXISTS),
        },
        Err(e) => Err(failed(e)),
    }
}

/// Whether a statement met a row another one has: a unique index's refusal,
/// or the slug another tag of the category holds, which a tag item's write
/// refuses as the `unique` code of its `slug` field (BG11 part 13).
fn is_unique_violation(e: &anyhow::Error) -> bool {
    e.chain().any(|c| {
        c.downcast_ref::<sqlx::Error>()
            .and_then(sqlx::Error::as_database_error)
            .is_some_and(|d| d.is_unique_violation())
            || c.downcast_ref::<crate::content::InvalidFieldValues>()
                .is_some_and(|v| v.0.iter().any(|f| f.code == crate::content::unique::UNIQUE))
    })
}

/// Register the vocabulary host functions.
pub fn register_vocabulary_functions(linker: &mut Linker<PluginState>) -> Result<()> {
    linker
        .func_wrap_async_traced(
            "trovato:kernel/vocabulary",
            "create-owned",
            |mut caller: wasmtime::Caller<'_, PluginState>,
             (req_ptr, req_len, out_ptr, out_max_len): (i32, i32, i32, i32)| {
                Box::new(async move {
                    let Some(wasmtime::Extern::Memory(memory)) = caller.get_export("memory") else {
                        return host_errors::ERR_MEMORY_MISSING;
                    };
                    let Ok(request_json) =
                        read_string_from_memory(&memory, &caller, req_ptr, req_len)
                    else {
                        return host_errors::ERR_PARAM1_READ;
                    };
                    let Some(services) = caller.data().request.services() else {
                        return host_errors::ERR_NO_SERVICES;
                    };
                    let services = services.clone();
                    let plugin = caller.data().plugin_name.clone();
                    let json = match create_for(&services, &plugin, &request_json).await {
                        Ok(json) => json,
                        Err(code) => return code,
                    };
                    write_string_to_memory(&memory, &mut caller, out_ptr, out_max_len, &json)
                        .unwrap_or(host_errors::ERR_PARAM2_OR_OUTPUT)
                })
            },
        )
        .into_anyhow()?;

    linker
        .func_wrap_async_traced(
            "trovato:kernel/vocabulary",
            "list-owned",
            |mut caller: wasmtime::Caller<'_, PluginState>,
             (type_ptr, type_len, id_ptr, id_len, out_ptr, out_max_len): (
                i32,
                i32,
                i32,
                i32,
                i32,
                i32,
            )| {
                Box::new(async move {
                    let Some(wasmtime::Extern::Memory(memory)) = caller.get_export("memory") else {
                        return host_errors::ERR_MEMORY_MISSING;
                    };
                    let Ok(owner_type) =
                        read_string_from_memory(&memory, &caller, type_ptr, type_len)
                    else {
                        return host_errors::ERR_PARAM1_READ;
                    };
                    let Ok(owner_id) = read_string_from_memory(&memory, &caller, id_ptr, id_len)
                    else {
                        return host_errors::ERR_PARAM2_OR_OUTPUT;
                    };
                    let Some(services) = caller.data().request.services() else {
                        return host_errors::ERR_NO_SERVICES;
                    };
                    let services = services.clone();
                    let plugin = caller.data().plugin_name.clone();
                    let json = match list_for(&services, &plugin, &owner_type, &owner_id).await {
                        Ok(json) => json,
                        Err(code) => return code,
                    };
                    write_string_to_memory(&memory, &mut caller, out_ptr, out_max_len, &json)
                        .unwrap_or(host_errors::ERR_PARAM2_OR_OUTPUT)
                })
            },
        )
        .into_anyhow()?;

    linker
        .func_wrap_async_traced(
            "trovato:kernel/vocabulary",
            "find-tags",
            |mut caller: wasmtime::Caller<'_, PluginState>,
             (req_ptr, req_len, out_ptr, out_max_len): (i32, i32, i32, i32)| {
                Box::new(async move {
                    let Some(wasmtime::Extern::Memory(memory)) = caller.get_export("memory") else {
                        return host_errors::ERR_MEMORY_MISSING;
                    };
                    let Ok(request_json) =
                        read_string_from_memory(&memory, &caller, req_ptr, req_len)
                    else {
                        return host_errors::ERR_PARAM1_READ;
                    };
                    let Some(services) = caller.data().request.services() else {
                        return host_errors::ERR_NO_SERVICES;
                    };
                    let services = services.clone();
                    let plugin = caller.data().plugin_name.clone();
                    let json = match find_for(&services, &plugin, &request_json).await {
                        Ok(json) => json,
                        Err(code) => return code,
                    };
                    write_string_to_memory(&memory, &mut caller, out_ptr, out_max_len, &json)
                        .unwrap_or(host_errors::ERR_PARAM2_OR_OUTPUT)
                })
            },
        )
        .into_anyhow()?;

    linker
        .func_wrap_async_traced(
            "trovato:kernel/vocabulary",
            "add-tag",
            |mut caller: wasmtime::Caller<'_, PluginState>,
             (req_ptr, req_len, out_ptr, out_max_len): (i32, i32, i32, i32)| {
                Box::new(async move {
                    let Some(wasmtime::Extern::Memory(memory)) = caller.get_export("memory") else {
                        return host_errors::ERR_MEMORY_MISSING;
                    };
                    let Ok(request_json) =
                        read_string_from_memory(&memory, &caller, req_ptr, req_len)
                    else {
                        return host_errors::ERR_PARAM1_READ;
                    };
                    let Some(services) = caller.data().request.services() else {
                        return host_errors::ERR_NO_SERVICES;
                    };
                    let services = services.clone();
                    let plugin = caller.data().plugin_name.clone();
                    let user = caller.data().request.user.clone();
                    let json = match add_for(&services, &plugin, &user, &request_json).await {
                        Ok(json) => json,
                        Err(code) => return code,
                    };
                    write_string_to_memory(&memory, &mut caller, out_ptr, out_max_len, &json)
                        .unwrap_or(host_errors::ERR_PARAM2_OR_OUTPUT)
                })
            },
        )
        .into_anyhow()?;

    Ok(())
}
