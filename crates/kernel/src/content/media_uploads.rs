//! Media items made in the save of the item that uses them (BG15 part 11).
//!
//! A form uploads a file with the item it is for. The file is stored first, as
//! any upload is, and the save is handed a [`MediaUpload`]: which `Media` field
//! names it, the id its media item gets, its type and what its picture shows.
//! `ItemService` takes the media item through its own create (the media rule's
//! gate, the presave tap, the type's rules, the source's metadata), so it is
//! published, or refused for want of an alternative text, as one made in the
//! library is and whatever the item's own status, and `NewMedia::write`
//! writes it as the first thing in the item's transaction. An item that is not
//! saved leaves no media item.

use anyhow::Result;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use super::field_values::{FieldValueError, InvalidFieldValues};
use super::file_refs::FileReferences;
use super::item_alias::AliasWrite;
use super::media::{ALT_FIELDS, Adoption, MediaTypeSettings};
use crate::file::FileStorage;
use crate::models::{CreateItem, Item};

/// The form element a file for the `Media` field `field` is chosen with, and
/// where its refusals are shown.
pub fn upload_element(field: &str) -> String {
    format!("{field}--upload")
}

/// The form element holding the alternative text of that file.
pub fn alt_element(field: &str) -> String {
    format!("{field}--alt")
}

/// A media item to make with the item that uses it, from a file that is
/// uploaded already.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MediaUpload {
    /// The item's Media field that names the new media item.
    pub field: String,
    /// The new media item's id, a UUID not used yet, which `fields` names.
    pub id: Uuid,
    /// The uploaded file's id.
    pub file: Uuid,
    /// The media type to make, one the field takes.
    pub media_type: String,
    /// The new media item's name.
    pub name: String,
    /// What the picture shows, for people who cannot see it.
    #[serde(default)]
    pub alt: Option<String>,
    /// The picture is decoration alone and needs no alternative text.
    #[serde(default)]
    pub decorative: bool,
}

/// One media item that has passed its create's checks.
pub(super) struct ReadyMedia {
    pub id: Uuid,
    pub input: CreateItem,
    pub alias: AliasWrite,
    pub refs: FileReferences,
    pub moderation_state: Option<String>,
    pub settings: Option<MediaTypeSettings>,
}

/// The media items a save makes, ready to be written with it.
#[derive(Default)]
pub(crate) struct NewMedia<'a> {
    pub(super) storage: Option<&'a dyn FileStorage>,
    pub(super) items: Vec<ReadyMedia>,
}

impl NewMedia<'_> {
    /// The media type of each, by its id.
    pub(super) fn types(&self) -> std::collections::HashMap<Uuid, String> {
        self.items
            .iter()
            .map(|media| (media.id, media.input.item_type.clone()))
            .collect()
    }

    /// Whether there are none.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Write them in the transaction of the item that uses them, before it.
    ///
    /// # Errors
    ///
    /// As [`Item::create_in`]; the caller rolls back.
    pub(crate) async fn write(&self, tx: &mut Transaction<'_, Postgres>) -> Result<()> {
        for media in &self.items {
            Item::create_in(
                tx,
                media.id,
                media.input.clone(),
                &media.alias,
                Some(&media.refs),
                None,
                media.moderation_state.as_deref(),
                None,
                None,
                Some(Adoption {
                    storage: self.storage,
                    media: media.settings.as_ref(),
                }),
                None,
            )
            .await?;
        }
        Ok(())
    }
}

/// `error`, the refusal of the media item made for `field`, as the item's form
/// shows it: a refused alternative text beside its input, anything else beside
/// the file.
pub(super) fn beside_the_upload(error: anyhow::Error, field: &str) -> anyhow::Error {
    match error.downcast::<InvalidFieldValues>() {
        Ok(refused) => InvalidFieldValues(
            refused
                .0
                .into_iter()
                .map(|v| {
                    let element = if ALT_FIELDS.contains(&v.field.as_str()) {
                        alt_element(field)
                    } else {
                        upload_element(field)
                    };
                    // A code that is about a whole item is shown above a form;
                    // here it is about the file.
                    let code = if super::constraints::is_form_level(v.code) {
                        super::constraints::SHAPE
                    } else {
                        v.code
                    };
                    FieldValueError::coded(&element, code, v.message)
                })
                .collect(),
        )
        .into(),
        Err(error) => error,
    }
}
