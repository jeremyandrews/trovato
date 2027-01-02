//! Content management module.
//!
//! This module provides:
//! - ContentTypeRegistry: Manages content type definitions from plugins
//! - ItemService: CRUD operations with tap invocations
//! - FilterPipeline: Text format filtering for security
//! - FormBuilder: Auto-generated admin forms
//! - BlockTypeRegistry: Block type definitions and validation for block editor
//! - BlockRenderer: Server-side block rendering for Editor.js content

/// The longest item title any write path accepts, in bytes: the item form,
/// the JSON API and the MCP tools refuse a longer one alike.
pub const MAX_TITLE_LENGTH: usize = 1000;

pub mod accessibility_scan;
pub mod block_render;
pub mod block_types;
pub mod body_field;
pub mod comment_fields;
pub mod comment_kind;
pub mod comment_settings;
pub mod compound;
pub mod constraints;
pub mod datetime;
pub mod declared;
pub(crate) mod field_kind_taps;
pub mod field_kinds;
pub mod field_limits;
pub mod field_value;
pub mod field_values;
pub(crate) mod file_refs;
mod filter;
mod form;
pub mod headings;
pub mod item_alias;
pub mod item_checks;
pub(crate) mod item_service;
pub mod item_taps;
pub mod item_write;
pub mod kind;
pub(crate) mod link_pages;
pub mod media;
pub(crate) mod media_choices;
pub mod media_field;
pub mod media_library;
pub(crate) mod media_load;
pub mod media_uploads;
pub mod menu_link_kind;
pub mod menu_tree;
pub mod moderation;
pub mod owned_vocabulary;
pub mod page_builder;
pub mod page_builder_components;
pub mod page_meta;
pub mod preview;
pub mod profile_kind;
mod readable;
mod record_type;
pub mod reentry;
pub mod references;
pub mod revision_compare;
pub mod rich_text;
pub mod rules;
pub mod submission;
pub mod tag_kind;
pub mod text_format;
pub mod tile_kind;
pub mod translation;
pub mod translation_drafts;
pub mod translation_history;
pub mod type_import;
pub mod type_permissions;
pub(crate) mod type_registry;
pub mod unique;
pub mod view_counter;

pub use block_render::render_blocks;
pub use block_types::{BlockTypeDefinition, BlockTypeRegistry};
pub use field_values::{FieldValueError, InvalidFieldValues};
pub use filter::{
    FilterPipeline, MarkdownFilter, PAGE_BUILDER_SLOT_MARK, Policy, SPREAD_SLOT_MARK, TextFilter,
    TrustedHtmlFilter, set_site_origin, strip_html,
};
pub use form::{
    FieldMode, FormBuilder, LOG_WEIGHT, MediaUploadInput, MediaWidget, STATUS_WEIGHT,
    SUBMIT_WEIGHT, extract_reference_id, media_parts,
};
pub use item_service::{
    ACCESS_CONTENT, ADMINISTER_CONTENT, AddressRefused, DELETE_REVISIONS, FileAccess,
    ItemRevisions, ItemService, ItemTranslation, MAX_RETENTION_DAYS, PUBLISH_CONTENT,
    PUBLISH_STAGES, PageBuilderInvalid, ProfileRows, RetentionOutcome, RevisionAccess,
    RevisionDeleted, RevisionSelection, RowFile, SET_ITEM_COMMENT_STATUS, SET_ITEM_RETENTION,
    TRANSLATE_CONTENT, TranslationRefused, TranslationSave, USE_STAGES, VIEW_OWN_UNPUBLISHED,
    VIEW_REVISIONS, WriteDenied, decode_view_output,
};
pub use page_meta::PageMeta;
pub use record_type::{
    CATEGORY_TERM_RECORD_TYPE, RecordTypeDef, RecordTypeLoadError, RecordTypeRegistry,
    category_term_record_type,
};
pub(crate) use type_registry::definitions_of;
pub(crate) use type_registry::normalize_label;
pub use type_registry::{AddFieldError, ContentTypeRegistry, CreateContentTypeError, FieldEdit};
