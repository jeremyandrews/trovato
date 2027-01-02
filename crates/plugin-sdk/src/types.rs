//! Core types for Trovato plugins.
//!
//! These types are used for communication between plugins and the kernel.
//! All tap functions use full-serialization (JSON in, JSON out).

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Live stage UUID string, matching `LIVE_STAGE_ID` in the kernel.
///
/// Use this constant instead of hardcoding the UUID string in plugins
/// to stay in sync with the kernel's canonical definition.
pub const LIVE_STAGE_UUID: &str = "0193a5a0-0000-7000-8000-000000000001";

/// Returns the live stage UUID as a parsed `Uuid`.
///
/// # Panics
///
/// Panics if `LIVE_STAGE_UUID` is not a valid UUID (infallible with the hardcoded constant).
#[allow(clippy::expect_used)] // Infallible: parsing a hardcoded valid UUID constant
pub fn live_stage_id() -> Uuid {
    Uuid::parse_str(LIVE_STAGE_UUID).expect("LIVE_STAGE_UUID is a valid UUID")
}

/// A complete item (content record) for full-serialization taps.
///
/// Plugins receive this struct serialized as JSON for view/alter/insert/update taps.
///
/// SYNC: field names and types must match `crates/kernel/src/models/item.rs`.
/// The kernel serializes its `Item` via `serde_json::to_string()` and plugins
/// deserialize into this struct. Extra kernel fields (promote, sticky,
/// item_group_id) are ignored by serde. SDK-only helpers are fine as long as
/// they have `#[serde(default)]`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Item {
    /// Unique identifier (UUIDv7, time-sortable).
    pub id: Uuid,

    /// Content type machine name (e.g., "blog", "page").
    #[serde(rename = "type")]
    pub item_type: String,

    /// Item title.
    pub title: String,

    /// Dynamic fields as key-value pairs.
    /// Values are JSON (can be TextValue, RecordRef, arrays, etc.).
    #[serde(default)]
    pub fields: HashMap<String, serde_json::Value>,

    /// Publication status (0 = unpublished, 1 = published).
    pub status: i32,

    /// Author user ID.
    pub author_id: Uuid,

    /// Current revision ID (null for items without revisions).
    #[serde(default)]
    pub current_revision_id: Option<Uuid>,

    /// Stage UUID referencing a stage category tag.
    #[serde(default = "live_stage_id")]
    pub stage_id: Uuid,

    /// Unix timestamp when created.
    pub created: i64,

    /// Unix timestamp when last changed.
    pub changed: i64,

    /// Language code (ISO 639-1, e.g., "en", "de", "ar").
    ///
    /// `None` for items created before language support or for
    /// language-neutral content. Plugins can read this to implement
    /// language-specific behavior.
    #[serde(default)]
    pub language: Option<String>,

    /// This item's own override of its content type's comment setting
    /// (B239): `None` for `inherit` (use the type's own setting, what every
    /// item holds before this), `Some("open" | "closed" | "hidden")` to win
    /// over it for this item alone. Read from `get-item`; a `save-item` that
    /// sets `"comment_mode"` applies it the same way the item routes do,
    /// through `ItemService::set_comment_mode`, gated the same way.
    #[serde(default)]
    pub comment_mode: Option<String>,
}

impl Item {
    /// Get a field value as a specific type.
    pub fn get_field<T: for<'de> Deserialize<'de>>(&self, name: &str) -> Option<T> {
        self.fields
            .get(name)
            .and_then(|v| serde_json::from_value(v.clone()).ok())
    }

    /// Set a field value.
    pub fn set_field<T: Serialize>(&mut self, name: &str, value: T) {
        if let Ok(v) = serde_json::to_value(value) {
            self.fields.insert(name.to_string(), v);
        }
    }

    /// Get a text field's value string.
    pub fn get_text(&self, name: &str) -> Option<String> {
        self.get_field::<TextValue>(name).map(|tv| tv.value)
    }

    /// Get a text field with format info.
    pub fn get_text_value(&self, name: &str) -> Option<TextValue> {
        self.get_field(name)
    }
}

/// One page of a `query::run` result ([`crate::host::query`]): the rows the
/// viewer may see, in the definition's order, and where the page sits.
///
/// An item row carries `url`, its alias or `/item/{id}`. `access_capped` is
/// true when the kernel stopped scanning for visible rows at the site's scan
/// cap before the page filled, so `total` counts what was scanned.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct QueryResult {
    /// The rows, as JSON objects.
    pub items: Vec<serde_json::Value>,
    /// Rows the viewer may see in the whole result.
    pub total: u64,
    /// This page, from 1.
    pub page: u32,
    /// Rows per page.
    pub per_page: u32,
    /// Pages in the whole result.
    pub total_pages: u32,
    /// Whether a later page exists.
    pub has_next: bool,
    /// Whether an earlier page exists.
    pub has_prev: bool,
    /// Whether the access scan stopped at its cap.
    pub access_capped: bool,
}

/// One language's translation of an item, as `item-api` returns it.
///
/// `fields` holds the translated values only; the item supplies the rest. A
/// list has the field tier applied, so it holds the fields the user may view.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ItemTranslation {
    /// The item translated.
    pub item_id: Uuid,
    /// The language code.
    pub language: String,
    /// The translated title.
    pub title: String,
    /// The translated field values.
    #[serde(default)]
    pub fields: serde_json::Value,
    /// Unix seconds, when the translation was first saved.
    pub created: i64,
    /// Unix seconds, when it was last saved.
    pub changed: i64,
}

/// A text field value with its format (e.g., "filtered_html", "plain_text").
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TextValue {
    pub value: String,
    pub format: String,
}

impl TextValue {
    pub fn new(value: impl Into<String>, format: impl Into<String>) -> Self {
        Self {
            value: value.into(),
            format: format.into(),
        }
    }

    /// Create plain text value.
    pub fn plain(value: impl Into<String>) -> Self {
        Self::new(value, "plain_text")
    }

    /// Create filtered HTML value.
    pub fn html(value: impl Into<String>) -> Self {
        Self::new(value, "filtered_html")
    }
}

/// A reference to another record (item, user, category term, etc.).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordRef {
    pub target_id: Uuid,
    pub target_type: String,
}

impl RecordRef {
    pub fn new(target_id: Uuid, target_type: impl Into<String>) -> Self {
        Self {
            target_id,
            target_type: target_type.into(),
        }
    }
}

/// Schema for a section type within a compound field.
/// Defined in FieldDefinition.settings.section_types.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SectionTypeSchema {
    pub machine_name: String,
    pub label: String,
    pub fields: Vec<SectionFieldSchema>,
}

/// A field within a section type schema.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SectionFieldSchema {
    pub field_name: String,
    pub field_type: FieldType,
    pub label: String,
    #[serde(default)]
    pub required: bool,
}

/// A single section instance stored in JSONB.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompoundSection {
    #[serde(rename = "type")]
    pub section_type: String,
    pub weight: i32,
    pub data: serde_json::Value,
}

/// Field type definitions for content type registration.
///
/// `#[non_exhaustive]`: the kernel adds field kinds (`CategoryReference` was
/// one), and a new kind must be an additive change, not one that breaks every
/// plugin with an exhaustive `match`. Match it with a `_` arm for the kinds a
/// plugin does not handle. Construct it as before.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[non_exhaustive]
pub enum FieldType {
    Text {
        max_length: Option<usize>,
    },
    TextLong,
    Integer,
    Float,
    Boolean,
    RecordReference(String),
    /// A file, named by its id.
    ///
    /// Use [`FieldType::Media`] for a new field: it names a media item, which
    /// has the file, its alternative text and its own access rule. A `File`
    /// value keeps working, and keeps its shape, for all of 1.x.
    #[deprecated(
        note = "use `FieldType::Media` for new fields; `File` values keep working for all of 1.x, \
                and the variant is removed in 2.0"
    )]
    File,
    Date,
    Email,
    Compound {
        allowed_types: Vec<String>,
        min_items: Option<usize>,
        max_items: Option<usize>,
    },
    /// An ordered array of content blocks rendered as HTML via `render_blocks()`.
    ///
    /// Storage format: JSON array of `{type, weight, data}` in JSONB `fields`.
    /// Block validation is handled by `BlockTypeRegistry`.
    Blocks,
    /// A Puck-format JSON component tree rendered via `render_puck_page()`.
    ///
    /// Storage format: `{"root": {...}, "content": [{type, props, zones}, ...]}`.
    /// Supports 12 component types with nested zones for visual page composition.
    PageBuilder,
    /// Tags of one category, named by the category's machine name.
    ///
    /// Storage format: a JSON array of tag uuid strings (`["<uuid>", …]`), the
    /// shape gather's `has_tag` and `has_tag_or_descendants` filters read. Every
    /// write is checked: each value must name a tag of this category, and there
    /// may be no more values than the field's `cardinality` allows. The item
    /// page resolves the tags into `referenced_tags`.
    ///
    /// Added in 0.105 (B72). Additive: a plugin that matches on `FieldType`
    /// needs a `_` arm or this one.
    CategoryReference(String),
    /// A hyperlink: a URI with an optional title and an optional "open in a
    /// new tab" flag.
    ///
    /// Storage format: `{"uri": "<url>", "title": "<text>", "new_tab": true}`,
    /// `title` omitted when empty and `new_tab` omitted when false. `uri` is
    /// either an absolute `http`/`https` URL with a host, or a local path
    /// (`/item/<uuid>` included).
    ///
    /// Since 0.108 a value may name an item in place of an address:
    /// `{"target_item": "<uuid>"}`, with the same `title` and `new_tab`. The
    /// kernel prints that item's address as it is now, in the language of the
    /// page, and prints nothing to a viewer who may not see the item. A value
    /// with both, or that names no item of the site, is refused.
    ///
    /// Added in the next release. Additive: a plugin that matches on
    /// `FieldType` needs a `_` arm or this one.
    Link,
    /// A single choice from a fixed list of values, named by its key.
    ///
    /// Storage format: the chosen key as a JSON string. The allowed choices
    /// live in `FieldDefinition::settings.allowed_values`, an ordered array of
    /// `{"key": "...", "label": "..."}` (see
    /// [`FieldDefinition::allowed_values`]). Single or multiple values is the
    /// field's ordinary `cardinality`.
    ///
    /// Added in the next release. Additive: a plugin that matches on
    /// `FieldType` needs a `_` arm or this one.
    List,
    /// A telephone number, as entered, with an E.164 form when one could be
    /// derived from it.
    ///
    /// Storage format: `{"value": "<as entered, trimmed>", "e164":
    /// "+<digits>"}`, `e164` omitted when the number has no recognisable
    /// country prefix.
    ///
    /// Added in the next release. Additive: a plugin that matches on
    /// `FieldType` needs a `_` arm or this one.
    Telephone,
    /// A wall clock date and time in an IANA time zone, with the UTC instant
    /// it names.
    ///
    /// Storage format: `{"value": "YYYY-MM-DDTHH:MM[:SS]", "zone": "<IANA
    /// name>", "utc": "<RFC 3339 instant>"}`, for example `{"value":
    /// "2026-12-01T22:00", "zone": "America/New_York", "utc":
    /// "2026-12-02T03:00:00Z"}`. A writer sends `value` and `zone`; the kernel
    /// computes `utc` (always in UTC, written with a `Z`) on every write and
    /// ignores one the client sent. A zone the time zone database does not
    /// know, an unparseable `value`, a missing zone and a local time that does
    /// not exist in the zone (inside a spring forward gap) are refused. A
    /// local time that happens twice (a fall back overlap) is the earlier
    /// instant. Gather sorts and compares the field by `utc`. The field is
    /// single valued and is not indexed by search. A field's optional
    /// `settings.default_zone` names the zone its form selects first.
    ///
    /// Added in the next release. Additive: a plugin that matches on
    /// `FieldType` needs a `_` arm or this one.
    DateTime,
    /// Media items (an image, a document, a video, audio, a remote video), each
    /// named by its id.
    ///
    /// Storage format: a media item's id as a JSON string, or an array of them
    /// when the field's cardinality is not 1, exactly as a `RecordReference`,
    /// so the JSON API, gathers and plugins read it like any reference. Every
    /// write is checked: a value the write adds must be a media item of the
    /// site, of a type the field allows, that the writer may view.
    ///
    /// Two settings (`FieldDefinition::settings`), both optional: `media_types`,
    /// the machine names of the media types the field takes (none or an empty
    /// array: every type), and `image_style`, the image style its images are
    /// drawn through.
    ///
    /// Added in the next release. Additive: a plugin that matches on
    /// `FieldType` needs a `_` arm or this one.
    Media,
    /// A kind of field a plugin declares (an address, a geographic point, a
    /// rating scale): `kind` is `<plugin machine name>:<name>`, and the
    /// kernel looks up its parts in the declaring plugin's [`FieldKind`]
    /// (see `tap_field_kinds`).
    ///
    /// Storage format: one JSON object mapping part names to values, strings
    /// for every input but `number` (a JSON number) and `checkbox` (a
    /// boolean); an empty optional part is omitted. A multi value field
    /// stores an array of such objects.
    ///
    /// Added in the next release. Additive: a plugin that matches on
    /// `FieldType` needs a `_` arm or this one.
    Plugin {
        /// The kind's full name, `<plugin>:<name>`.
        kind: String,
    },
}

/// A kind of field a plugin declares through `tap_field_kinds`: a short
/// ordered list of named parts, each one of the kernel's existing inputs.
///
/// The kernel builds the form, stores and checks the value, and renders a
/// safe default display from this declaration alone. Added in the next
/// release.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FieldKind {
    /// `<plugin machine name>:<name>`; the prefix must be the declaring
    /// plugin's own name.
    pub name: String,
    /// What the add field form lists.
    pub label: String,
    /// One to sixteen parts, in form order.
    pub parts: Vec<FieldKindPart>,
}

/// One named part of a [`FieldKind`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FieldKindPart {
    /// `[a-z][a-z0-9_]{0,31}`, unique in the kind.
    pub name: String,
    /// The label of the part's input and of its display.
    pub label: String,
    /// Whether a value must hold the part (default false).
    #[serde(default)]
    pub required: bool,
    /// The input the part is edited with, and so the type it is stored as.
    pub input: PartInput,
}

/// A selectable key and its label, for [`PartInput::Select`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartOption {
    /// The stored key.
    pub key: String,
    /// What is shown.
    pub label: String,
}

/// The input a [`FieldKindPart`] is edited with.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PartInput {
    /// A single line of text, stored as a string.
    Text {
        /// Longest value in characters; 4096 when absent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_length: Option<usize>,
    },
    /// Several lines of text, stored as a string.
    Textarea {
        /// Longest value in characters; 4096 when absent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_length: Option<usize>,
    },
    /// A number, stored as a JSON number.
    Number {
        /// Smallest allowed value.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        min: Option<f64>,
        /// Largest allowed value.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max: Option<f64>,
        /// The input's step.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        step: Option<f64>,
    },
    /// A `YYYY-MM-DD` date, stored as a string.
    Date,
    /// A checkbox, stored as a boolean.
    Checkbox,
    /// An email address, stored as a string.
    Email,
    /// A telephone input, stored as a string.
    Tel,
    /// One choice from one to 256 options, stored as the option's key.
    Select {
        /// The allowed choices, in order.
        options: Vec<PartOption>,
    },
}

impl FieldKind {
    /// A kind named `name` (`<plugin>:<name>`) with no parts yet.
    pub fn new(name: &str, label: &str) -> Self {
        Self {
            name: name.into(),
            label: label.into(),
            parts: Vec::new(),
        }
    }

    /// Append a part.
    pub fn part(mut self, part: FieldKindPart) -> Self {
        self.parts.push(part);
        self
    }
}

impl FieldKindPart {
    /// An optional part `name`, labelled `label`, edited with `input`.
    pub fn new(name: &str, label: &str, input: PartInput) -> Self {
        Self {
            name: name.into(),
            label: label.into(),
            required: false,
            input,
        }
    }

    /// Make the part required.
    pub fn required(mut self) -> Self {
        self.required = true;
        self
    }
}

impl PartInput {
    /// A text input with the default length cap.
    pub fn text() -> Self {
        Self::Text { max_length: None }
    }

    /// A number input with no bounds.
    pub fn number() -> Self {
        Self::Number {
            min: None,
            max: None,
            step: None,
        }
    }

    /// A select over `(key, label)` options.
    pub fn select(options: &[(&str, &str)]) -> Self {
        Self::Select {
            options: options
                .iter()
                .map(|(key, label)| PartOption {
                    key: (*key).into(),
                    label: (*label).into(),
                })
                .collect(),
        }
    }
}

/// One stored value of a plugin kind, as `tap_field_validate` and
/// `tap_field_render` receive it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FieldKindValue {
    /// The field's machine name.
    pub field: String,
    /// The value's position in a multi value field, 0 for a single value.
    pub delta: usize,
    /// The kind's full name.
    pub kind: String,
    /// The field's `settings`, as stored.
    #[serde(default)]
    pub settings: serde_json::Value,
    /// The value: one object of part values.
    pub value: serde_json::Value,
}

/// The request of `tap_field_validate` and `tap_field_render`: every value of
/// the plugin's kinds in one item, in field then delta order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FieldKindRequest {
    /// The values.
    pub values: Vec<FieldKindValue>,
}

/// One refusal in a [`FieldValidateResponse`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldValueRefusal {
    /// The field's machine name.
    pub field: String,
    /// The value's delta.
    #[serde(default)]
    pub delta: usize,
    /// The part the message belongs beside; absent for the whole value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub part: Option<String>,
    /// What is wrong, for the person who wrote it.
    pub message: String,
}

/// The answer of `tap_field_validate`: `values` (the normalised values, in
/// the request's order) or `errors`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FieldValidateResponse {
    /// The normalised values, one per request value, in the same order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub values: Option<Vec<serde_json::Value>>,
    /// The refusals; when any, the write is refused.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<FieldValueRefusal>,
}

impl FieldValidateResponse {
    /// Accept, answering the (normalised) `values`.
    pub fn accept(values: Vec<serde_json::Value>) -> Self {
        Self {
            values: Some(values),
            errors: Vec::new(),
        }
    }

    /// Refuse with `errors`.
    pub fn refuse(errors: Vec<FieldValueRefusal>) -> Self {
        Self {
            values: None,
            errors,
        }
    }
}

/// The answer of `tap_field_render`: one HTML fragment per request value, in
/// the same order. The kernel sanitises every fragment.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FieldRenderResponse {
    /// The fragments.
    pub html: Vec<String>,
}

/// A content type definition returned by `tap_item_info`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContentTypeDefinition {
    pub machine_name: String,
    pub label: String,
    pub description: String,
    /// Custom label for the title field (e.g., "Conference Name" instead of "Title").
    #[serde(default)]
    pub title_label: Option<String>,
    pub fields: Vec<FieldDefinition>,
}

/// A single field definition within a content type.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FieldDefinition {
    pub field_name: String,
    pub field_type: FieldType,
    pub label: String,
    #[serde(default)]
    pub required: bool,
    #[serde(default = "default_cardinality")]
    pub cardinality: i32,
    #[serde(default)]
    pub settings: serde_json::Value,

    /// Whether this field contains personally identifiable information (PII).
    ///
    /// When `true`, the field is included in GDPR data exports and flagged
    /// for deletion/anonymization. Default `false` for backward compatibility.
    #[serde(default)]
    pub personal_data: bool,
}

/// A condition on another field's value, under `settings.visible_when`: see
/// [`FieldDefinition::visible_when`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VisibleWhen {
    /// The controlling field's machine name, in the same content type.
    pub field: String,
    /// The value that shows the field, compared as the form posts it: the
    /// option key of a select, the text of a text field, `"1"` for a checked
    /// Boolean and `""` for an unchecked one.
    pub equals: String,
}

/// A rule across the fields of one item type, stored in the type's
/// `settings.rules` or anchored on a field's `settings.rules` through
/// [`FieldDefinition::rule`], which the kernel lifts into the type's rules.
///
/// A rule names fields by machine name; `"title"` names the item title. The
/// kernel judges every rule on every write path, and on an update only a rule
/// naming a field the write changes, so an item saved before a rule existed
/// stays editable.
///
/// Serialized as one of
/// `{"at_least_one": ["title", "body"]}`,
/// `{"compare": {"left": "cfp_closes", "op": "lt", "right": "event_ends"}}`,
/// `{"required_when": {"field": "other_detail", "when": {"field": "topic", "equals": "other"}}}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rule {
    /// At least one of the named fields is not empty (code `at_least_one`).
    AtLeastOne(Vec<String>),
    /// Two fields of one comparable kind stand in an order (code `compare`);
    /// skipped while either is empty.
    Compare(CompareRule),
    /// A field is required while a condition on another holds (code
    /// `required_when`).
    RequiredWhen(RequiredWhenRule),
}

/// The fields and order of a [`Rule::Compare`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompareRule {
    /// The field on the left of `op`.
    pub left: String,
    /// How `left` must stand against `right`.
    pub op: CompareOp,
    /// The field on the right of `op`.
    pub right: String,
}

/// The order a [`CompareRule`] asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompareOp {
    /// Less than.
    Lt,
    /// Less than or equal.
    Le,
    /// Greater than.
    Gt,
    /// Greater than or equal.
    Ge,
    /// Equal.
    Eq,
    /// Not equal.
    Ne,
}

/// The field and condition of a [`Rule::RequiredWhen`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequiredWhenRule {
    /// The field that is required while `when` holds.
    pub field: String,
    /// The condition on another field.
    pub when: RuleCondition,
}

/// A condition on one field's value: it `equals` a value (compared as the
/// form posts it, as [`VisibleWhen`] is), or it is `not_empty`. Exactly one
/// of the two is given.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleCondition {
    /// The field the condition reads.
    pub field: String,
    /// The value that makes the condition hold.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub equals: Option<String>,
    /// Whether any value makes the condition hold.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub not_empty: bool,
}

impl RuleCondition {
    /// The condition that `field` has the value `equals`.
    pub fn equals(field: &str, equals: &str) -> Self {
        Self {
            field: field.into(),
            equals: Some(equals.into()),
            not_empty: false,
        }
    }

    /// The condition that `field` has any value.
    pub fn not_empty(field: &str) -> Self {
        Self {
            field: field.into(),
            equals: None,
            not_empty: true,
        }
    }
}

fn default_cardinality() -> i32 {
    1
}

impl FieldDefinition {
    pub fn new(name: &str, field_type: FieldType) -> Self {
        Self {
            field_name: name.into(),
            field_type,
            label: name.into(),
            required: false,
            cardinality: 1,
            settings: serde_json::Value::Object(Default::default()),
            personal_data: false,
        }
    }

    pub fn required(mut self) -> Self {
        self.required = true;
        self
    }

    pub fn label(mut self, label: &str) -> Self {
        self.label = label.into();
        self
    }

    /// Show this field only while `field` (in the same content type) has the
    /// value `equals`, stored as `settings.visible_when`.
    ///
    /// While the condition is false the form hides the field, a save keeps its
    /// stored value whatever was posted for it, and `required` is not checked.
    pub fn visible_when(mut self, field: &str, equals: &str) -> Self {
        if !self.settings.is_object() {
            self.settings = serde_json::Value::Object(Default::default());
        }
        if let Some(settings) = self.settings.as_object_mut() {
            settings.insert(
                "visible_when".into(),
                serde_json::json!({ "field": field, "equals": equals }),
            );
        }
        self
    }

    /// The `settings.visible_when` condition, if the field has a well formed one.
    pub fn visible_when_condition(&self) -> Option<VisibleWhen> {
        self.settings
            .get("visible_when")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
    }

    pub fn cardinality(mut self, n: i32) -> Self {
        self.cardinality = n;
        self
    }

    /// Anchor a rule of the content type on this field, stored in
    /// `settings.rules`; the kernel lifts it into the type's rules. The rule
    /// may name any field of the type, `"title"` for the item title.
    pub fn rule(self, rule: Rule) -> Self {
        let rule = serde_json::to_value(&rule).unwrap_or(serde_json::Value::Null);
        self.push_rule(rule)
    }

    /// Append `rule` to `settings.rules`, making `settings` an object and
    /// `rules` a list when they are not.
    fn push_rule(mut self, rule: serde_json::Value) -> Self {
        if !self.settings.is_object() {
            self.settings = serde_json::Value::Object(Default::default());
        }
        if let Some(settings) = self.settings.as_object_mut() {
            match settings.get_mut("rules") {
                Some(serde_json::Value::Array(rules)) => rules.push(rule),
                _ => {
                    settings.insert("rules".into(), serde_json::Value::Array(vec![rule]));
                }
            }
        }
        self
    }

    /// Anchor a `required_when` rule whose `when` is a list on this field:
    /// `field` is required while every condition of `when` holds. A
    /// condition may read `"status"`, the item's status, compared as the form
    /// posts it (`"1"` published, `"0"` not).
    ///
    /// Stored in `settings.rules` as
    /// `{"required_when": {"field": "alt", "when": [{"field": "decorative", "equals": ""}, {"field": "status", "equals": "1"}]}}`,
    /// which the kernel reads. [`RequiredWhenRule`] holds one condition, so
    /// a [`Rule`] cannot carry the list: it is stored as written here, and a
    /// [`Rule`] read back from it does not parse.
    ///
    /// Added by BG15cb in 0.107.0.
    pub fn required_when_all(self, field: &str, when: &[RuleCondition]) -> Self {
        self.push_rule(serde_json::json!({
            "required_when": { "field": field, "when": when }
        }))
    }

    /// The choices a `List` field offers, stored as `settings.allowed_values`:
    /// an ordered array of `{"key": "...", "label": "..."}`, in the order
    /// given.
    pub fn allowed_values(mut self, values: &[(&str, &str)]) -> Self {
        if !self.settings.is_object() {
            self.settings = serde_json::Value::Object(Default::default());
        }
        if let Some(settings) = self.settings.as_object_mut() {
            let values: Vec<serde_json::Value> = values
                .iter()
                .map(|(key, label)| serde_json::json!({ "key": key, "label": label }))
                .collect();
            settings.insert("allowed_values".into(), serde_json::Value::Array(values));
        }
        self
    }
}

/// Input for `tap_item_access`.
///
/// Sent by the kernel when checking item access permissions. Contains the item
/// metadata, user context, and stage information needed for access decisions.
///
/// The anonymous user is never an item's author. Its `user_id` is the nil
/// UUID, which is also the `author_id` of every item written by config import,
/// so a rule such as "an author may edit their own item" should check
/// `user_authenticated` as well as `author_id == user_id`. The kernel enforces
/// it anyway: a [`AccessResult::Grant`] of any operation but `view` to a user
/// whose `user_authenticated` is false is ignored.
///
/// SYNC: An identical struct exists in `crates/kernel/src/content/item_service.rs`.
/// The kernel serializes its copy; plugins deserialize this one. Both must have
/// the same fields and serde attributes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ItemAccessInput {
    pub item_id: Uuid,
    pub item_type: String,
    pub author_id: Uuid,
    pub operation: String,
    pub user_id: Uuid,

    /// Whether the user is authenticated (false = anonymous).
    #[serde(default)]
    pub user_authenticated: bool,

    /// The user's granted permissions (empty for anonymous).
    #[serde(default)]
    pub user_permissions: Vec<String>,

    /// Stage UUID (None if item has no explicit stage).
    #[serde(default)]
    pub stage_id: Option<Uuid>,

    /// Stage machine name (e.g., "incoming", "curated", "live").
    #[serde(default)]
    pub stage_machine_name: Option<String>,

    /// The item's status: `1` published, anything else not (added by B411).
    /// The kernel always fills it; `None` only from a kernel older than the
    /// field. See [`Self::is_published`].
    #[serde(default)]
    pub status: Option<i16>,

    /// The fields this plugin declared for the item's type in the `[access]`
    /// table of its manifest, with their stored values (added by B411). A
    /// field the plugin did not declare is never sent, and a declared field
    /// the item does not have is absent from the map.
    ///
    /// ```toml
    /// [access]
    /// fields = { trip = ["field_audience"], event = ["field_audience", "field_venue"] }
    /// ```
    #[serde(default)]
    pub fields: std::collections::BTreeMap<String, serde_json::Value>,
}

impl ItemAccessInput {
    /// Whether the item is published (`status == 1`).
    pub fn is_published(&self) -> bool {
        self.status == Some(1)
    }
}

/// Access control result from `tap_item_access`.
///
/// The plugins are asked only when nothing earlier in the access rule has
/// decided: not for the site administrator or the kernel's background work,
/// not for an item a group type governs for the operation, and not for
/// viewing a published item a viewer holding `access content` may see (the
/// published fast path). When they are asked, Deny from any plugin wins;
/// otherwise a grant allows and all Neutral falls through to the role
/// permissions.
///
/// A plain [`Self::Grant`] counts only on a published item: on an item whose
/// status is not published it counts as Neutral, so a rule written about a
/// type or an audience never opens drafts by accident. To open an
/// unpublished item, return [`Self::GrantUnpublished`], which grants
/// published and unpublished items alike.
///
/// A grant of anything but `view` to an unauthenticated user
/// (`user_authenticated == false`) is ignored: the kernel counts it as
/// Neutral and logs a warning naming the plugin. The anonymous user is
/// never an item's author.
///
/// `#[non_exhaustive]`: a future minor release may add a verdict, so a plugin
/// returns these variants as now and matches them with a wildcard arm. The
/// kernel fails closed on a verdict it does not map: it counts as Deny, never
/// as a grant. Applied at the 1.0 freeze boundary so post-1.0 additions stay
/// minor under cargo-semver-checks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum AccessResult {
    /// Grant access to a published item. On an unpublished item it counts as
    /// Neutral. To a user who is not signed in, only a grant of `view`
    /// counts.
    Grant,
    /// Explicitly deny access.
    Deny,
    /// No opinion (let other plugins decide).
    Neutral,
    /// Grant access whatever the item's status, unpublished included (added
    /// by B411). To a user who is not signed in, only a grant of `view`
    /// counts. From `tap_comment_access` it counts as Neutral: a comment
    /// carries no status for it to reach past, and an older kernel would not
    /// read it as a grant either.
    GrantUnpublished,
}

/// Field-level access control result from `tap_field_access`.
///
/// Plugins return this to control per-field visibility. `Deny` wins
/// across all plugins (same aggregation as `AccessResult` for items).
///
/// `#[non_exhaustive]`: a future minor release may add a verdict, so a plugin
/// returns these variants as now and matches them with a wildcard arm. The
/// kernel fails closed on a verdict it does not map: it hides the field, as
/// for Deny. Applied at the 1.0 freeze boundary so post-1.0 additions stay
/// minor under cargo-semver-checks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum FieldAccessResult {
    /// Allow access to this field.
    Allow,
    /// Deny access to this field.
    Deny,
    /// No opinion — let other plugins decide (default: allow).
    NoOpinion,
}

/// Field access operation type.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum FieldAccessOperation {
    /// Viewing the field value.
    View,
    /// Editing the field value.
    Edit,
}

/// The viewer context carried in a [`FieldAccessBatchInput`].
///
/// Mirrors the user fields the kernel already exposes to `tap_item_access`
/// (`user_id` / `authenticated` / `permissions`), nested here so the batch
/// payload reads as `{ "user": { … }, … }`.
///
/// `permissions` is what a type-level rule should decide from. `user_id` and
/// `authenticated` are here because `tap_item_access` carries them, and a
/// decision that reads them is per user rather than per permission set — which
/// the kernel's decision cache accounts for, keying on all three.
///
/// SYNC: An identical struct exists in
/// `crates/kernel/src/content/item_service.rs`. The kernel serializes its copy;
/// plugins deserialize this one. Both must have the same fields and serde
/// attributes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FieldAccessUser {
    /// The viewer's user id (nil for anonymous).
    pub user_id: Uuid,
    /// Whether the viewer is authenticated (false = anonymous).
    #[serde(default)]
    pub authenticated: bool,
    /// The viewer's granted permissions (empty for anonymous).
    #[serde(default)]
    pub permissions: Vec<String>,
}

/// Batch input for `tap_field_access` (the frozen 1.0 field-access payload).
///
/// A single dispatch carries the viewer, exactly **one** `item_type`, one
/// `operation` (`"view"` / `"edit"`, mirroring `ItemAccessInput.operation`), and
/// a **batch of field names**. The plugin returns a [`FieldAccessBatchResult`]
/// deciding every field in one call. Both operations are live: the kernel asks
/// for `"view"` on every read path and for `"edit"` before it persists a field
/// on every write path, so a rule that only makes sense for one of them has to
/// test `operation`.
///
/// A decision is a pure function of the viewer, the type, the field, the
/// operation and the optional [`FieldAccessItem`] block, and of nothing else:
/// no item id and no field value is ever sent. That is the contract. It is
/// what lets the kernel batch one dispatch per type and per distinct block,
/// and cache each answer under a key that holds the viewer's id and
/// authenticated flag, their permissions, the type, the field, the operation
/// and a hash of the block, so a plugin that decides from
/// [`FieldAccessUser::user_id`] gets a per user answer rather than having one
/// user's decision served to the next. See design
/// `fr-8-field-access-and-retrieval-layer.md` §2.
///
/// `item` is present when the decision is about a real item: the groups
/// holding it and the viewer's roles in each. It is `None` for a decision
/// about a type alone. It is optional with a serde default, so a plugin built
/// before it existed still parses the input.
///
/// SYNC: An identical struct exists in
/// `crates/kernel/src/content/item_service.rs`. The kernel serializes its copy;
/// plugins deserialize this one. Both must have the same fields and serde
/// attributes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FieldAccessBatchInput {
    /// The viewer context.
    pub user: FieldAccessUser,
    /// The single item type all `fields` belong to.
    pub item_type: String,
    /// The operation being gated: `"view"` or `"edit"`.
    pub operation: String,
    /// The batch of field names to decide — one dispatch decides all of them.
    pub fields: Vec<String>,
    /// The item's group context, when the decision is about a real item.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<FieldAccessItem>,
}

/// The groups holding an item and the viewer's roles in each, carried in a
/// [`FieldAccessBatchInput`]. The whole of what a field decision may know
/// about the item: no id, no field values.
///
/// SYNC: An identical struct exists in
/// `crates/kernel/src/content/item_service.rs`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FieldAccessItem {
    /// Every group the item is in, and the item itself when it is a group,
    /// ordered by group id and then relation. Empty when the item is in none, or when the group
    /// facts could not be read: a rule that needs a group role then denies.
    #[serde(default)]
    pub groups: Vec<FieldAccessGroup>,
}

/// One group holding the item, with the viewer's standing there.
///
/// SYNC: An identical struct exists in
/// `crates/kernel/src/content/item_service.rs`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FieldAccessGroup {
    /// The group's id.
    pub group_id: uuid::Uuid,
    /// The group's type (its machine name).
    pub group_type: String,
    /// `"group"` when the item is the group itself, `"content"` when it is
    /// content in the group.
    pub relation: String,
    /// The viewer is an active member of the group.
    pub member: bool,
    /// Every role name of the group's type the viewer holds in this group:
    /// the type's anonymous floor, the outsider roles mapped from their site
    /// roles (none in a private type), and as an active member the insider
    /// roles mapped from their site roles and the individual roles assigned to
    /// them. An administrator role is listed by name like any other.
    pub roles: Vec<String>,
}

/// Batch result for `tap_field_access` (the frozen 1.0 field-access result).
///
/// Maps each requested field name to a [`FieldAccessResult`]. A field **absent**
/// from `decisions` is treated as [`FieldAccessResult::NoOpinion`] — a plugin
/// need only speak to fields it has an opinion on. The kernel aggregates
/// deny-wins across plugins with a **fail-open** default (see design §2.3).
///
/// SYNC: An identical struct exists in
/// `crates/kernel/src/content/item_service.rs`. Plugins serialize this one; the
/// kernel deserializes its copy. Both must have the same fields and serde
/// attributes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct FieldAccessBatchResult {
    /// Per-field decision map. Absent field ⇒ `NoOpinion`.
    pub decisions: HashMap<String, FieldAccessResult>,
}

// ---- Account recovery (`tap_account_recovery`, FR-7c freeze gate) ------------
//
// The frozen 1.0 recovery contract. A plugin provides one or more recovery
// *methods*; the kernel owns the *flow* (account binding, flow nonce, expiry,
// single-use, rate limiting). One op-discriminated tap:
//
//   #[plugin_tap]
//   pub fn tap_account_recovery(input: RecoveryTapInput) -> RecoveryTapResult { … }
//
// **Op protocol** ([`RecoveryTapInput`], tagged by `op`):
//   - `describe` — what methods do you offer for this account?  → [`RecoveryTapResult::Methods`]
//   - `initiate` — the user chose method M; begin the challenge  → [`RecoveryTapResult::Initiated`]
//   - `verify`   — the user submitted response R; is it valid?   → [`RecoveryTapResult::Verdict`]
//
// **Verdict-only `verify` result.** [`RecoveryTapResult::Verdict`] carries a
// [`Verdict`] and NOTHING else — no `user_id`, no account, no session material —
// so a plugin cannot name a different account to escalate into, cannot mint a
// token, and cannot widen the flow. That structural absence is half the
// "cannot escalate" guarantee.
//
// **Namespaced `method_id`.** Every method id MUST be `<plugin_name>:<method>`.
// The kernel fold counts a `Verified` ONLY from the plugin owning the namespace
// (`method_id.starts_with("<plugin_name>:")`); any owner `Rejected` fails; no
// owner `Verified` denies; a trapped handler casts no vote. The fold is
// **fail-closed** (unlike field access, where an answer of no opinion is visible), because
// recovery is the primary auth boundary. That owner-scope is the other half of
// the guarantee: a rogue plugin cannot forge approval on a method it does not
// own.
//
// **Transport note (bind the typed param, not `String`).** The WIT
// `tap-account-recovery: func(recovery-json: string) -> string` is
// transport-opaque only. The `#[plugin_tap]` macro deserializes the raw JSON
// *object* directly into your parameter type, so you MUST bind
// [`RecoveryTapInput`] (which deserializes from the object), **never** a literal
// `String` — binding `String` tries to parse a JSON object as a JSON string and
// fails into an `{"error":…}` output that the kernel fold treats as no vote
// (silently skipped). This is exactly the `FieldAccessBatchInput` pattern.

/// The account context the kernel passes to a recovery plugin.
///
/// `email_present` is a hint on `describe`/`initiate`; it is `#[serde(default)]`
/// so the leaner `verify` account (`{ "user_id": … }`) deserializes without it.
///
/// SYNC: An identical struct exists in `crates/kernel/src/recovery.rs`
/// (`RecoveryAccount`). The kernel serializes this; plugins deserialize it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryAccount {
    /// The account being recovered.
    pub user_id: Uuid,
    /// Whether the account has a deliverable email (a `describe`/`initiate` hint).
    #[serde(default)]
    pub email_present: bool,
}

/// Input to `tap_account_recovery`, discriminated by `op`
/// (`describe` | `initiate` | `verify`). Bind THIS as your tap parameter — never
/// a literal `String` (see the module note above).
///
/// `flow_id` is a kernel-owned nonce opaque to the plugin; the plugin never
/// drives flow state.
///
/// SYNC: An identical enum exists in `crates/kernel/src/recovery.rs`
/// (`RecoveryTapInput`). The kernel serializes this; plugins deserialize it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum RecoveryTapInput {
    /// "What methods do you offer for this account?"
    Describe {
        /// Kernel-owned flow nonce (opaque to the plugin).
        flow_id: String,
        /// The account being recovered.
        account: RecoveryAccount,
        /// The user's locale hint (e.g. `"en"`), if any.
        #[serde(default)]
        locale: Option<String>,
    },
    /// "The user chose method `method_id`; begin the challenge."
    Initiate {
        /// Kernel-owned flow nonce (opaque to the plugin).
        flow_id: String,
        /// The account being recovered.
        account: RecoveryAccount,
        /// The chosen method, namespaced `<plugin_name>:<method>`.
        method_id: String,
    },
    /// "The user submitted `response`; is it valid for this flow?"
    Verify {
        /// Kernel-owned flow nonce (opaque to the plugin).
        flow_id: String,
        /// The account being recovered.
        account: RecoveryAccount,
        /// The method being verified, namespaced `<plugin_name>:<method>`.
        method_id: String,
        /// The user-submitted token/code, opaque to the kernel.
        response: String,
    },
}

/// One recovery method a plugin advertises for an account (a `describe` result).
///
/// SYNC: An identical struct exists in `crates/kernel/src/recovery.rs`
/// (`RecoveryMethod`). Plugins serialize this; the kernel deserializes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryMethod {
    /// Namespaced `<plugin_name>:<method>`.
    pub method_id: String,
    /// Human-readable name for the method chooser.
    pub display_name: String,
    /// Whether the method is currently available for this account.
    pub available: bool,
}

/// The `verify` verdict — PascalCase on the wire. This is the *entire* payload a
/// plugin may return from `verify`: no account identifier, no session material.
///
/// SYNC: An identical enum exists in `crates/kernel/src/recovery.rs`
/// (`Verdict`). Serialized verbatim (`"Verified"` / `"Rejected"` / `"Pending"` /
/// `"NoOpinion"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Verdict {
    /// The response is valid; the owning plugin approves recovery.
    Verified,
    /// The response is invalid; the owning plugin rejects recovery.
    Rejected,
    /// Not yet decided; keep the flow open until the kernel TTL.
    Pending,
    /// No opinion on this method (folds to fail-closed if the only owner vote).
    NoOpinion,
}

/// Output of `tap_account_recovery`, discriminated by `result`
/// (`methods` | `initiated` | `verdict`).
///
/// SYNC: An identical enum exists in `crates/kernel/src/recovery.rs`
/// (`RecoveryTapResult`). Plugins serialize this; the kernel deserializes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum RecoveryTapResult {
    /// Response to `describe`: the methods this plugin offers for the account.
    Methods {
        /// The advertised methods (namespaced ids).
        methods: Vec<RecoveryMethod>,
    },
    /// Response to `initiate`: the challenge has begun.
    Initiated {
        /// `"initiated"` or `"unavailable"`.
        status: String,
        /// A hint SAFE to display to the user — **no secrets**.
        challenge_hint: String,
        /// Advisory only; the kernel enforces its own TTL.
        expires_in_secs: u64,
    },
    /// Response to `verify`: a bare verdict and nothing else.
    Verdict {
        /// The verdict for the (flow, account, method) the kernel dispatched.
        verdict: Verdict,
    },
}

// ---- Provider slot `mail.transport` (`tap_slot_mail_transport`, B315) --------
//
// A plugin the operator chose for the `mail.transport` slot receives one
// message per call and answers with whether the far end took it.
//
//   #[plugin_tap]
//   pub fn tap_slot_mail_transport(request: MailTransportRequest) -> MailTransportResponse { … }
//
// The built in SMTP provider is held to the same contract.

/// Wire version of the `mail.transport` request.
pub const MAIL_TRANSPORT_REQUEST_VERSION: u32 = 1;

/// One attachment of a [`MailTransportRequest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MailTransportAttachment {
    /// File name shown to the recipient.
    pub filename: String,
    /// MIME type.
    pub content_type: String,
    /// The file's bytes, base64 (standard alphabet, padded).
    pub data: String,
}

/// Input to `tap_slot_mail_transport`: one fully resolved message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MailTransportRequest {
    /// Wire version, `1`.
    pub v: u32,
    /// `Message-ID` without angle brackets, stable across retries. Send it as
    /// the message's `Message-ID` so a bounce report can name the queued row.
    pub message_id: String,
    /// Display name for `From`.
    pub from_name: Option<String>,
    /// `From` address.
    pub from_address: String,
    /// `Reply-To`, when there is one.
    pub reply_to: Option<String>,
    /// The one recipient.
    pub to: String,
    /// Subject line.
    pub subject: String,
    /// Plain text body.
    pub text: String,
    /// HTML alternative, when there is one.
    pub html: Option<String>,
    /// Files attached.
    pub attachments: Vec<MailTransportAttachment>,
    /// `List-Unsubscribe` target; set on bulk mail only.
    pub unsubscribe_url: Option<String>,
}

/// Output of `tap_slot_mail_transport`, discriminated by `result`.
///
/// `temporary` means **the message was not accepted**: the kernel may offer it
/// to the next provider of a chain and will retry it later. A provider that
/// cannot be sure whether the far end took the message must not answer
/// `temporary`; it should fail (trap or return unreadable output), which the
/// kernel retries without trying another provider, so one attempt never reaches two
/// providers (delivery is at least once: a lost answer can mean a later retry
/// delivers the message again).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum MailTransportResponse {
    /// The far end accepted the message for delivery.
    Accepted,
    /// Not accepted, and trying again later may work.
    Temporary {
        /// What went wrong, kept on the queued row.
        message: String,
    },
    /// Not accepted, and trying again cannot help; the message is dropped.
    Permanent {
        /// What went wrong, kept on the queued row.
        message: String,
    },
}

// ---- Provider slot `message.send` (`tap_slot_message_send`, B318) -------------
//
// A plugin the operator chose for the `message.send` slot receives one text
// message per call and answers with whether the far end took it.
//
//   #[plugin_tap]
//   pub fn tap_slot_message_send(request: MessageSendRequest) -> MessageSendResponse { … }
//
// The built in provider refuses every send, so a site with no provider never
// pretends to deliver.

/// Wire version of the `message.send` request.
pub const MESSAGE_SEND_REQUEST_VERSION: u32 = 1;

/// The longest body a message may have, in characters (the common concatenated
/// SMS ceiling). The kernel refuses a longer one before it is queued.
pub const MESSAGE_BODY_MAX_CHARS: usize = 1600;

/// Input to `tap_slot_message_send`: one fully resolved text message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageSendRequest {
    /// Wire version, `1`.
    pub v: u32,
    /// An id for the message, stable across retries: a provider that can
    /// deduplicate should use it.
    pub message_id: String,
    /// The one recipient, in E.164 form (`+` and 7 to 15 digits).
    pub to: String,
    /// Plain text, at most [`MESSAGE_BODY_MAX_CHARS`] characters.
    pub body: String,
    /// The sender id the operator configured (`MESSAGE_SENDER`), when there is one.
    #[serde(default)]
    pub sender: Option<String>,
}

/// Output of `tap_slot_message_send`, discriminated by `result`.
///
/// `temporary` means **the message was not accepted**: the kernel may offer it
/// to the next provider of a chain and will retry it later. A provider that
/// cannot be sure whether the far end took the message must not answer
/// `temporary`; it should fail (trap or return unreadable output), which the
/// kernel retries without trying another provider, so one attempt never
/// reaches two providers (delivery is at least once).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum MessageSendResponse {
    /// The far end accepted the message for delivery.
    Accepted {
        /// The provider's own id for the message, kept on the queued row.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reference: Option<String>,
        /// An optional note from the provider, ignored by the kernel.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    /// Not accepted, and trying again later may work.
    Temporary {
        /// What went wrong, kept on the queued row.
        message: String,
    },
    /// Not accepted, and trying again cannot help; the message is dropped.
    Permanent {
        /// What went wrong, kept on the queued row.
        message: String,
    },
}

// ---- Provider slot `geo.geocode` (`tap_slot_geo_geocode`, B320) --------------
//
// A plugin the operator chose for the `geo.geocode` slot receives one address
// per call and answers with coordinates, "not found", or a failure. The same
// request and answer travel through the `geo` host interface
// (`host::geocode`), so a plugin that needs a point asks the kernel, which
// caches answers and keeps each provider to its declared call rate.
//
//   #[plugin_tap]
//   pub fn tap_slot_geo_geocode(request: GeocodeRequest) -> GeocodeResponse { … }

/// Wire version of the `geo.geocode` request.
pub const GEOCODE_REQUEST_VERSION: u32 = 1;

/// Most characters an address may have.
pub const GEOCODE_ADDRESS_MAX_CHARS: usize = 512;

/// Input to `tap_slot_geo_geocode` and to `host::geocode`: one address.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GeocodeRequest {
    /// Wire version, `1`.
    pub v: u32,
    /// The address as one string, at most 512 characters.
    pub address: String,
    /// A two letter country code (ISO 3166-1 alpha-2) the answer should favour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
    /// The site language, a code such as `en`, for the label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
}

impl GeocodeRequest {
    /// A version 1 request for `address`, with no country bias and no language.
    pub fn new(address: impl Into<String>) -> Self {
        Self {
            v: GEOCODE_REQUEST_VERSION,
            address: address.into(),
            country: None,
            language: None,
        }
    }
}

/// Output of `tap_slot_geo_geocode`, discriminated by `result`.
///
/// Geocoding is idempotent, so the kernel falls over to the next provider of
/// the chain on `temporary`, and stops on `found`, `not_found` and `permanent`.
/// `not_found` is an answer, not an error: the kernel caches it for a day.
/// `unavailable` is never answered by a provider: it is what `host::geocode`
/// returns when only the built in provider is chosen. When a plugin provider was
/// asked and every one failed temporarily, the answer is `temporary`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum GeocodeResponse {
    /// The address is a place.
    Found {
        /// Degrees north, -90 to 90.
        latitude: f64,
        /// Degrees east, -180 to 180.
        longitude: f64,
        /// The provider's normalised label for the place.
        label: String,
        /// The provider's own accuracy word (`house`, `street`, `city`, ...).
        accuracy: String,
    },
    /// The provider answered and knows no such place.
    NotFound,
    /// The provider could not answer now; another provider may.
    Temporary {
        /// What went wrong.
        message: String,
    },
    /// The request cannot be answered by retrying it.
    Permanent {
        /// What is wrong.
        message: String,
    },
    /// Host only: no provider could answer.
    Unavailable,
}

// ---- Ranked candidate provider (`tap_ranked_candidates`, B359d) --------------
//
// A Gather filter can name a plugin as its ranked candidate provider. The kernel
// embeds the filter's text and dispatches this tap to that one plugin, which
// answers the ids nearest the vector, best first. The ids only narrow the
// gather: item access still applies to every row.
//
//   #[plugin_tap]
//   pub fn tap_ranked_candidates(request: RankedCandidatesRequest) -> RankedCandidatesResponse { … }

/// Wire version of the ranked candidate request.
pub const RANKED_CANDIDATES_REQUEST_VERSION: u32 = 1;

/// Input to `tap_ranked_candidates`: one embedded filter.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RankedCandidatesRequest {
    /// Wire version, `1`.
    pub v: u32,
    /// The provider the filter named, the plugin's own machine name.
    pub provider: String,
    /// The embedding of the filter's text.
    pub vector: Vec<f32>,
    /// The model that made the vector; only that model's embeddings compare.
    pub model: String,
    /// The most candidates wanted.
    pub limit: u32,
    /// Whether the gather spans every site (honoured on the network host only).
    #[serde(default)]
    pub network_wide: bool,
}

/// Output of `tap_ranked_candidates`: item ids, best first.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RankedCandidatesResponse {
    /// Item ids as UUID strings.
    pub ids: Vec<String>,
}

// ---- Provider slot `file.scan` (`tap_slot_file_scan`, B321a) -----------------
//
// A plugin the operator chose for the `file.scan` slot is asked, once per file
// the file service is about to store, whether the file is malware. Its manifest
// says what it needs: `[slots.input] "file.scan" = "bytes"` or `"hash"`. A
// `hash` provider is handed the SHA-256, the size, the declared type and the
// name, never the bytes. A `bytes` provider also gets the bytes, base64 encoded,
// when the file is no larger than `FILE_SCAN_MAX_BYTES`. The kernel refuses a
// file when any provider answers `infected`.
//
//   #[plugin_tap]
//   pub fn tap_slot_file_scan(request: FileScanRequest) -> FileScanResponse { … }

/// Wire version of the `file.scan` request.
pub const FILE_SCAN_REQUEST_VERSION: u32 = 1;

/// Input to `tap_slot_file_scan`: one file about to be stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileScanRequest {
    /// Wire version, `1`.
    pub v: u32,
    /// The SHA-256 of the bytes that will be stored, lower case hex.
    pub sha256: String,
    /// The size of those bytes.
    pub size: u64,
    /// The declared content type.
    pub content_type: String,
    /// The file's name as users see it.
    pub filename: String,
    /// The bytes, base64 encoded. Present only for a provider whose manifest
    /// asks for `bytes`, and only when the file is within the byte limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes: Option<String>,
}

/// Output of `tap_slot_file_scan`, discriminated by `result`.
///
/// Any `infected` refuses the file. `error` is a scanner that could not say;
/// the operator's `FILE_SCAN_ON_ERROR` decides what that means (refuse by
/// default). Unreadable output, a trap and a timeout count as `error`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum FileScanResponse {
    /// Nothing found.
    Clean,
    /// Malware found.
    Infected {
        /// The scanner's name for what it found.
        signature: String,
    },
    /// The scanner could not decide.
    Error {
        /// What went wrong.
        message: String,
    },
}

/// Menu route definition returned by `tap_menu`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MenuDefinition {
    pub path: String,
    pub title: String,
    pub callback: String,
    pub permission: String,
    pub parent: Option<String>,
    /// Whether this is a local task (tab-style navigation on entity pages).
    #[serde(default)]
    pub local_task: bool,
}

impl MenuDefinition {
    pub fn new(path: impl Into<String>, title: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            title: title.into(),
            callback: String::new(),
            permission: "access content".into(),
            parent: None,
            local_task: false,
        }
    }

    pub fn callback(mut self, callback: impl Into<String>) -> Self {
        self.callback = callback.into();
        self
    }

    pub fn permission(mut self, permission: impl Into<String>) -> Self {
        self.permission = permission.into();
        self
    }

    pub fn parent(mut self, parent: impl Into<String>) -> Self {
        self.parent = Some(parent.into());
        self
    }

    pub fn local_task(mut self) -> Self {
        self.local_task = true;
        self
    }
}

/// One admin sidebar link, and optionally one dashboard card, returned by
/// `tap_admin_nav`.
///
/// A plugin's own admin page is reached the same way any kernel admin page
/// is — the kernel builds the same sidebar context for both (BL-162) — but
/// before this tap existed the sidebar itself was a fixed kernel list a
/// plugin could not add to, so a plugin's admin screen was invisible in
/// navigation however it gated its own route. This mirrors `tap_perm` and
/// `tap_menu`: a declaration collected once at boot, not queried per request.
///
/// `permission` is display filtering only — the kernel shows or hides the
/// link by it, exactly as it does for its own links, but never substitutes
/// for the route's own access check. A plugin whose route requires more than
/// this permission (or something else entirely) is still safe: the viewer who
/// sees the link because they hold it can still be refused by the route.
///
/// `href` must be the plugin's own path below `/admin/`, with no empty, `.` or
/// `..` segment. A disabled plugin's
/// declaration is dropped entirely — it contributes no link and no card,
/// exactly as its routes stop being reachable.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[non_exhaustive]
pub struct AdminNavDefinition {
    /// The sidebar section heading this link sits under (for example
    /// `"Structure"` or `"People"`). Joins an existing kernel section when
    /// one by that name exists, otherwise starts a new one.
    pub section: String,
    /// The link text, and the dashboard card's title when `card_description`
    /// is set.
    pub label: String,
    /// Where it goes: a path below `/admin/`.
    pub href: String,
    /// What the viewer must hold to see this link and card.
    pub permission: String,
    /// When set, this entry also becomes a dashboard card on `/admin`, titled
    /// `label`, with this one line of description, linking to `href`.
    #[serde(default)]
    pub card_description: Option<String>,
    /// Other words a person might search for this page by, matched the same
    /// way a kernel admin page's own keywords are: on `/admin/search` and in
    /// the quick search palette, in addition to `label`, `section` and
    /// `card_description`. Never widens who sees the link; `permission` still
    /// decides that.
    ///
    /// The kernel trims each keyword and keeps at most 20, each at most 255
    /// bytes. A blank or longer one, or any past the twentieth, is dropped on
    /// its own with a warning in the log; the link and card are kept.
    #[serde(default)]
    pub keywords: Vec<String>,
}

impl AdminNavDefinition {
    pub fn new(
        section: impl Into<String>,
        label: impl Into<String>,
        href: impl Into<String>,
        permission: impl Into<String>,
    ) -> Self {
        Self {
            section: section.into(),
            label: label.into(),
            href: href.into(),
            permission: permission.into(),
            card_description: None,
            keywords: Vec::new(),
        }
    }

    /// Also show this entry as a dashboard card on `/admin`.
    pub fn card(mut self, description: impl Into<String>) -> Self {
        self.card_description = Some(description.into());
        self
    }

    /// Other words a person might search for this page by. See
    /// [`AdminNavDefinition::keywords`] for the limits the kernel applies.
    pub fn with_keywords<I, S>(mut self, keywords: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.keywords = keywords.into_iter().map(Into::into).collect();
        self
    }
}

// =============================================================================
// Plugin-served requests (`tap_page`) — added in KERNEL_API_VERSION (0,99)
// =============================================================================

/// A `tap_menu` entry that can be a navigation link **or** a plugin-served
/// route (**G-NO-PLUGIN-HTTP**, added in `KERNEL_API_VERSION (0,99)`).
///
/// [`MenuDefinition`] predates the plugin-served surface and carries only the
/// navigation half — no `method`, `handler_type` or `visible` — so it cannot
/// describe an `api` route. Those fields could not be *added* to it: every one
/// of its fields is public, so a struct literal built outside the SDK would
/// stop compiling, which is a MAJOR break of a frozen type. `MenuRoute` is
/// therefore a new type rather than three new fields, and the freeze holds.
///
/// The two **serialize to the same shape** the kernel's registry reads, so a
/// plugin can return either; `MenuDefinition` is still the right thing for a
/// plain navigation entry, and a plugin needing both returns
/// `Vec<serde_json::Value>`.
///
/// To be routed, an entry needs `handler_type = "route"` and a non-empty
/// `callback`. `permission` is the gate the kernel checks before dispatching to
/// `tap_page`; empty means public.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[non_exhaustive]
pub struct MenuRoute {
    /// URL path pattern; `:name` marks a parameter (`/x/:id`).
    pub path: String,
    /// Human-readable title.
    pub title: String,
    /// Handler name passed to `tap_page` as [`ApiRequest::callback`].
    #[serde(default)]
    pub callback: String,
    /// Required permission; empty is public.
    #[serde(default)]
    pub permission: String,
    /// Parent path, for navigation hierarchy.
    #[serde(default)]
    pub parent: Option<String>,
    /// Sort weight (lower sorts first).
    #[serde(default)]
    pub weight: i32,
    /// Whether the entry appears in navigation. An api route usually does not.
    #[serde(default)]
    pub visible: bool,
    /// HTTP method: `GET`, `POST`, `PUT` or `DELETE`.
    #[serde(default)]
    pub method: String,
    /// `"page"`, `"route"` or `"form"`. Only `"route"` is routed to `tap_page`;
    /// `"api"` is refused (a JSON operation is a tool, declared in `tap_tools`).
    #[serde(default)]
    pub handler_type: String,
    /// Whether this is a local task (tab-style navigation).
    #[serde(default)]
    pub local_task: bool,
    /// Request headers an `api` route is handed in [`ApiRequest::headers`].
    ///
    /// The kernel lowercases them when it registers the route and refuses,
    /// with a warning, a name that is not a valid header name, one past the
    /// first 16, and `cookie`, `authorization` and `proxy-authorization`,
    /// which never reach a plugin.
    ///
    /// Added in 0.107.0 (B489); `#[serde(default)]`, so a route declared
    /// before it reads no headers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub request_headers: Vec<String>,
}

impl MenuRoute {
    /// A plugin-served route: `method` + `path` dispatched to `callback`.
    ///
    /// Defaults to invisible in navigation and public; call
    /// [`MenuRoute::permission`] to gate it, which any route that writes
    /// should.
    pub fn route(
        method: impl Into<String>,
        path: impl Into<String>,
        callback: impl Into<String>,
    ) -> Self {
        let path = path.into();
        Self {
            title: path.clone(),
            path,
            callback: callback.into(),
            permission: String::new(),
            parent: None,
            weight: 0,
            visible: false,
            method: method.into().to_uppercase(),
            handler_type: "route".into(),
            local_task: false,
            request_headers: Vec::new(),
        }
    }

    /// A plain navigation entry, equivalent to [`MenuDefinition::new`].
    pub fn page(path: impl Into<String>, title: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            title: title.into(),
            callback: String::new(),
            permission: "access content".into(),
            parent: None,
            weight: 0,
            visible: true,
            method: "GET".into(),
            handler_type: "page".into(),
            local_task: false,
            request_headers: Vec::new(),
        }
    }

    /// Set the human-readable title.
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = title.into();
        self
    }

    /// Gate the entry on a permission. Empty means public.
    pub fn permission(mut self, permission: impl Into<String>) -> Self {
        self.permission = permission.into();
        self
    }

    /// Set the parent path for navigation hierarchy.
    pub fn parent(mut self, parent: impl Into<String>) -> Self {
        self.parent = Some(parent.into());
        self
    }

    /// Set the sort weight.
    pub fn weight(mut self, weight: i32) -> Self {
        self.weight = weight;
        self
    }

    /// Show the entry in navigation.
    pub fn visible(mut self) -> Self {
        self.visible = true;
        self
    }

    /// Mark the entry as a local task (tab-style navigation).
    pub fn local_task(mut self) -> Self {
        self.local_task = true;
        self
    }

    /// Name the request headers this route reads; see the `request_headers`
    /// field.
    pub fn request_headers<S: Into<String>>(mut self, names: impl IntoIterator<Item = S>) -> Self {
        self.request_headers = names.into_iter().map(Into::into).collect();
        self
    }
}

impl From<MenuDefinition> for MenuRoute {
    fn from(menu: MenuDefinition) -> Self {
        Self {
            path: menu.path,
            title: menu.title,
            callback: menu.callback,
            permission: menu.permission,
            parent: menu.parent,
            weight: 0,
            visible: true,
            method: "GET".into(),
            handler_type: "page".into(),
            local_task: menu.local_task,
            request_headers: Vec::new(),
        }
    }
}

/// One file a plugin-served multipart request uploaded, handed to `tap_page` in
/// [`ApiRequest::files`] (**G-FILE-NO-HOST-API**, BL-107).
///
/// Before this existed, a plugin route's body was UTF-8 text capped at 256 KiB
/// for the trip across the WASM boundary, so a multipart upload was either
/// refused by that cap or arrived as bytes no plugin could make sense of —
/// there was no host call a plugin could store them through either. The file
/// named here is not that: it already exists in the kernel's file storage,
/// `Temporary`, by the time the plugin sees this.
///
/// `#[non_exhaustive]`: construct with [`UploadedFile::new`] (the kernel is the
/// only producer) and match with `..`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct UploadedFile {
    /// The multipart field name the file arrived under, e.g. `"attachment"`.
    pub field: String,
    /// The `file_managed` id, as a uuid string — the value a File field holds.
    /// Put this in one to attach the file to an item through `host::save_item`.
    pub id: String,
    /// The name the uploader's browser sent.
    pub filename: String,
    /// The validated MIME type: the multipart part's declared `Content-Type`
    /// when that was understood, otherwise the one the filename's extension
    /// gives.
    pub mime_type: String,
    /// Size in bytes.
    pub size: i64,
    /// The URL the file is served from once it is referenced.
    pub url: String,
}

impl UploadedFile {
    /// Construct one. The kernel is the only caller; a plugin only ever reads
    /// a value handed to it in [`ApiRequest::files`].
    pub fn new(
        field: impl Into<String>,
        id: impl Into<String>,
        filename: impl Into<String>,
        mime_type: impl Into<String>,
        size: i64,
        url: impl Into<String>,
    ) -> Self {
        Self {
            field: field.into(),
            id: id.into(),
            filename: filename.into(),
            mime_type: mime_type.into(),
            size,
            url: url.into(),
        }
    }
}

/// One HTTP request handed to a plugin's `tap_page` (**G-NO-PLUGIN-HTTP**).
///
/// Before `KERNEL_API_VERSION (0,99)` there was **no surface through which a
/// plugin served a request**, and therefore no way for an authenticated user to
/// write a plugin-owned table: [`MenuDefinition::callback`] was dropped on
/// deserialize, the form taps were never dispatched from any route, and
/// `tap_form_ajax` was admin-only and service-less. A `MenuDefinition` with
/// `handler_type = "route"` and a `callback` is now routed here.
///
/// The dispatch carries a live services handle and the authenticated
/// [`ApiRequest::user_id`], so the tap can write. The menu entry's `permission`
/// is the gate and is checked by the kernel before dispatch.
///
/// `#[non_exhaustive]`: additive fields may appear in a future minor release, so
/// construct with [`ApiRequest::new`] and match with `..`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ApiRequest {
    /// The `callback` name from the matched [`MenuDefinition`]. A plugin that
    /// registers several endpoints routes on this rather than on the path.
    pub callback: String,
    /// HTTP method, uppercase (`"GET"`, `"POST"`, …).
    pub method: String,
    /// The concrete request path, e.g. `/argus/story/<uuid>/react`.
    pub path: String,
    /// Path parameters extracted from the menu pattern: `/x/:id` over `/x/7`
    /// yields `{"id": "7"}`.
    #[serde(default)]
    pub params: HashMap<String, String>,
    /// Query-string parameters, last value winning on a repeated name.
    #[serde(default)]
    pub query: HashMap<String, String>,
    /// Request body, verbatim. Empty for a body-less method.
    #[serde(default)]
    pub body: String,
    /// The authenticated user's id as a uuid string, or the nil uuid for an
    /// anonymous caller — the same convention the gather layer's
    /// `ContextualValue::CurrentUser` uses.
    pub user_id: String,
    /// Whether the caller is authenticated. Distinguishes a real user from the
    /// anonymous account, which also holds the nil uuid.
    pub authenticated: bool,
    /// A single-use CSRF token for this caller's session, to render into a form
    /// the plugin serves.
    ///
    /// A plugin serving an HTML form has to put a valid token in it, and
    /// `tap_page` is one call with no way to ask the kernel for one. The kernel
    /// hands over a stand in here: write it into the page verbatim (escaping is
    /// fine, hashing or splitting is not) and the kernel replaces it with a real
    /// token when the page is served; a page that never writes it mints no
    /// token. Put it in a hidden `_token` input and the POST is accepted
    /// without any JavaScript:
    ///
    /// ```ignore
    /// format!(
    ///     r#"<form method="post" action="/contact">
    ///   <input type="hidden" name="_token" value="{token}">
    ///   <textarea name="message"></textarea>
    ///   <button type="submit">Send</button>
    /// </form>"#,
    ///     token = escape_html(&request.csrf_token),
    /// )
    /// ```
    ///
    /// Present on a POST as well as a GET: a token is single-use, so a submission
    /// that fails the plugin's own validation has already spent the one it
    /// arrived with, and re-rendering the form needs a fresh one.
    ///
    /// **Empty when the caller authenticated with an `Authorization: Bearer`
    /// token**, which needs no CSRF token and is not being served a form. Treat
    /// empty as "nothing to render a token into" rather than as an error.
    ///
    /// Added at `KERNEL_API_VERSION (0,101)`; `#[serde(default)]`, so a payload
    /// from a kernel that does not send it deserializes with it empty.
    #[serde(default)]
    pub csrf_token: String,
    /// Files the kernel stored on this request's behalf before dispatch
    /// (**G-FILE-NO-HOST-API**, BL-107).
    ///
    /// Populated only when the request's `Content-Type` was
    /// `multipart/form-data`; empty for every other request, JSON and
    /// form-urlencoded included. Each file was already validated and written
    /// through the kernel's `FileService` — the same size limit, MIME
    /// allowlist and magic-byte check a direct `/file/upload` gets — and
    /// stored `Temporary`, so its bytes never cross the WASM boundary and
    /// [`Self::body`] never holds them.
    ///
    /// To attach one: put [`UploadedFile::id`] (a string) in a File field's
    /// value when calling `host::save_item`. The kernel's existing item-write
    /// path indexes the reference and promotes the file out of `Temporary`,
    /// exactly as it does for a kernel form's own upload widget — a plugin
    /// does not promote a file itself.
    ///
    /// For a multipart request, [`Self::body`] carries the request's other
    /// (non-file) fields re-encoded as a JSON object — the same shape
    /// [`Self::json`] already expects from a JSON POST — so a handler reads
    /// one shape regardless of how the browser encoded the form. The `_token`
    /// field, if the form carried one, is consumed by the CSRF check and is
    /// not included.
    ///
    /// `#[serde(default)]`: a payload from a kernel built before this field
    /// existed deserializes with it empty.
    #[serde(default)]
    pub files: Vec<UploadedFile>,
    /// The values of a submitted form the kernel built for this plugin, once
    /// the submission has passed the kernel's checks.
    ///
    /// `Some` only on a request that posts a form an earlier response of this
    /// plugin carried in [`ApiResponse::form`], and only after the kernel has
    /// checked its CSRF token, that the form was served to this visitor by
    /// this plugin, that every `required` input has a value, and that no
    /// plugin refused it in `tap_form_validate`. A failed submission never
    /// reaches this callback: the kernel shows the form again with its errors.
    ///
    /// Holds the inputs the form rendered and nothing else, the same values
    /// `tap_form_validate` and `tap_form_submit` see: each name once, a string,
    /// or an array of strings for a repeated name. A checkbox left unticked is
    /// absent. Password inputs are never included. [`Self::form_value`] reads
    /// one as a string.
    ///
    /// `None` for every other request; [`Self::body`] still carries the raw
    /// body either way.
    ///
    /// Added in 0.106.0 (B83b); `#[serde(default)]`, so a payload from a
    /// kernel that does not send it deserializes with it `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub form_values: Option<serde_json::Map<String, serde_json::Value>>,
    /// The request headers the route declared in
    /// [`MenuRoute::request_headers`] that this request carried, keyed by
    /// lowercase name. A header sent more than once is one value joined with
    /// `, `; a value that is not UTF-8 is left out. Read one with
    /// [`Self::header`].
    ///
    /// Added in 0.107.0 (B489); `#[serde(default)]`, so a payload from a
    /// kernel that does not send it deserializes with it empty, and it is
    /// left out of the payload when empty.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub headers: HashMap<String, String>,
    /// The code of the language this request is served in (`"it"`), as the
    /// kernel chose it from the address, the visitor's session and the
    /// browser's languages: the page's `<html lang>`, except under `/admin`,
    /// whose pages are in the language the administrator chose for them. Never
    /// read it back out of [`Self::path`], which carries no language prefix. For the prefix a
    /// link takes and the site's other languages, call
    /// [`host::request_language`](crate::host::request_language).
    ///
    /// Added in 0.108.0 (B525); `#[serde(default)]`, so a payload from a
    /// kernel that does not send it deserializes with it `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
}

/// The language of the request in progress and the site's languages, from
/// [`host::request_language`](crate::host::request_language).
///
/// Added in 0.108.0 (B525). `#[non_exhaustive]`: a later release may add a
/// field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct RequestLanguage {
    /// The code of the language the page is rendered in (`"it"`): its
    /// `<html lang>`, except under `/admin`
    /// ([`ApiRequest::language`]). Outside a request (a timer, a queue worker, cron)
    /// the site's default.
    pub language: String,
    /// What a local link in that language starts with: `"/it"`, or `""` for a
    /// language served without a prefix and outside a request.
    pub prefix: String,
    /// The site's default language.
    pub default: String,
    /// The site's languages, in the order the site lists them.
    pub languages: Vec<String>,
}

impl Default for RequestLanguage {
    /// A site in English alone: what the kernel takes a site to be that names
    /// no default language.
    fn default() -> Self {
        Self {
            language: "en".to_string(),
            prefix: String::new(),
            default: "en".to_string(),
            languages: vec!["en".to_string()],
        }
    }
}

impl ApiRequest {
    /// One value of a submitted form ([`Self::form_values`]) as a string:
    /// `None` when the request carries no validated form or the form posted
    /// nothing under `name`, and the first value of a repeated name.
    pub fn form_value(&self, name: &str) -> Option<&str> {
        match self.form_values.as_ref()?.get(name)? {
            serde_json::Value::String(value) => Some(value),
            serde_json::Value::Array(values) => values.first()?.as_str(),
            _ => None,
        }
    }

    /// A declared request header, whatever the case of `name`; see
    /// [`Self::headers`].
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }

    /// Construct a request. Optional fields default to empty.
    pub fn new(
        callback: impl Into<String>,
        method: impl Into<String>,
        path: impl Into<String>,
        user_id: impl Into<String>,
        authenticated: bool,
    ) -> Self {
        Self {
            callback: callback.into(),
            method: method.into(),
            path: path.into(),
            params: HashMap::new(),
            query: HashMap::new(),
            body: String::new(),
            user_id: user_id.into(),
            authenticated,
            csrf_token: String::new(),
            files: Vec::new(),
            form_values: None,
            headers: HashMap::new(),
            language: None,
        }
    }

    /// Parse the body as JSON.
    ///
    /// # Errors
    /// Returns the serde error when the body is not valid JSON of the target
    /// shape.
    pub fn json<T: serde::de::DeserializeOwned>(&self) -> Result<T, serde_json::Error> {
        serde_json::from_str(&self.body)
    }
}

/// What a plugin's `tap_page` returns for one request.
///
/// The kernel serves `status`, `body` and `content_type` as given, the
/// [`Self::headers`] on its list, and a redirect to a [`Self::location`] it
/// accepts. A plugin is
/// responsible for escaping anything it puts in an HTML body; the kernel does
/// not sanitize a plugin's response, and `content_type` defaults to JSON for
/// that reason.
///
/// `#[non_exhaustive]`: construct with the helpers below and match with `..`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ApiResponse {
    /// HTTP status code. A value outside 100..=599 is served as 500.
    pub status: u16,
    /// Response body.
    pub body: String,
    /// `Content-Type`. Defaults to `application/json`.
    #[serde(default = "default_api_content_type")]
    pub content_type: String,
    /// Wrap [`Self::body`] in the site's page template instead of serving it
    /// as-is.
    ///
    /// **Off by default, and deliberately opt-in.** A plugin-served body is
    /// served verbatim, which is right for an admin screen or a JSON endpoint and
    /// wrong for a public page: unthemed HTML arrives with no site navigation, no
    /// header and no styling. Setting this asks the kernel to treat the body as
    /// page content and render it through the same path an item page uses, so the
    /// page comes back inside `page.html` with the site's navigation, tiles and
    /// language context.
    ///
    /// The body is still the plugin's own HTML and is still not sanitized by the
    /// kernel — the contract every view tap has. Theming changes what surrounds
    /// it, not what it is.
    ///
    /// [`Self::content_type`] is ignored when this is set: a themed page is
    /// HTML. Use [`ApiResponse::themed`] rather than setting the field directly.
    ///
    /// Added at `KERNEL_API_VERSION (0,101)`.
    #[serde(default)]
    pub theme: bool,
    /// Page title for a themed response: the `<title>` and the page heading.
    ///
    /// Interface text in English, which the kernel translates into the
    /// language the page is served in, through the site's catalog, as it
    /// does its own titles: the English string is the msgid, and a string
    /// with no translation shows as written. A title built from the site's
    /// data (an item's or a group's name) is not interface text: say so with
    /// [`Self::with_data_title`], and it is shown as it is. Translated for a
    /// plugin declaring `api_version = "0.108"` or later.
    ///
    /// Ignored unless [`Self::theme`] is set.
    #[serde(default)]
    pub title: String,
    /// [`Self::title`] is the site's data, never looked up in the catalog.
    /// Set it with [`Self::with_data_title`].
    ///
    /// Added in 0.108.0 (B397); `#[serde(default)]`, so a response from a
    /// plugin built before it deserializes with it `false`. The kernel
    /// translates titles only for a plugin declaring `api_version = "0.108"`
    /// or later, so such a plugin's titles are shown as written.
    #[serde(default, skip_serializing_if = "is_false")]
    pub title_is_data: bool,
    /// A form for the kernel to build, render and check, shown after
    /// [`Self::body`].
    ///
    /// The value has the shape a `tap_form_alter` implementation receives: a
    /// `form_id`, and `elements` keyed by input name, each with a `type`
    /// (`textfield`, `textarea`, `select`, `checkbox`, `hidden`, `input`,
    /// `submit`, `markup`, …) and optional `title`, `description`,
    /// `default_value`, `required`, `weight` and `attributes`. `title`,
    /// `description`, `action` and `attributes` may be set on the form itself.
    /// The `form_id` must start with the plugin's own name and an underscore.
    /// The kernel fills in what a plugin cannot: the build id, the CSRF token
    /// and, when `action` is empty, this request's path.
    ///
    /// ```ignore
    /// ApiResponse::themed("Contact", "<p>Write to us.</p>").with_form(json!({
    ///     "form_id": "my_plugin_contact",
    ///     "elements": {
    ///         "message": {"type": "textarea", "rows": 6, "title": "Message", "required": true},
    ///         "send": {"type": "submit", "value": "Send", "weight": 10}
    ///     }
    /// }))
    /// ```
    ///
    /// The kernel builds it with `FormService::build`, so `tap_form_alter`
    /// reaches it and its state is saved for this visitor, and renders it with
    /// the site's form templates. When it is posted, to this route or another
    /// `api` route of the same plugin, the kernel checks the token, that the
    /// form is this plugin's and was served to this visitor, that every
    /// `required` input has a value, and `tap_form_validate`. A submission
    /// that passes reaches the route's callback with
    /// [`ApiRequest::form_values`] set, and `tap_form_submit` is dispatched
    /// once that callback answers with a status below 400. A submission that
    /// fails is answered by the kernel: it asks this plugin again for the page
    /// the form was served on and shows the form there with the errors and
    /// what the visitor typed, under status 422.
    ///
    /// An unthemed response carrying a form is served as HTML.
    ///
    /// Added in 0.106.0 (B83b); `#[serde(default)]`, so a response from a
    /// plugin built before it deserializes with it `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub form: Option<serde_json::Value>,
    /// Status messages for the visitor, shown once on the next page the site
    /// renders for them: this response itself when it is themed, otherwise
    /// the page they go to next. The kernel shows them in the theme's
    /// `messages` block, the same place its own "Saved." messages go, and
    /// escapes them: they are plain text.
    ///
    /// ```ignore
    /// ApiResponse::themed("Subscribed", "<p>Thanks.</p>")
    ///     .with_message(StatusMessage::status("You are subscribed."))
    /// ```
    ///
    /// Boxed, read it with `messages()`. Since 0.107.0 the response is past
    /// clippy's `result_large_err` threshold whatever this is, so a plugin
    /// returning `Result<_, ApiResponse>` allows that lint or boxes the error.
    ///
    /// Added in 0.106.0 (B85b); `#[serde(default)]`, so a response from a
    /// plugin built before it deserializes with none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub messages: Option<Box<Vec<StatusMessage>>>,
    /// Response headers, by name. The kernel serves only `cache-control`,
    /// `content-disposition`, `content-language`, `etag`, `expires`,
    /// `last-modified`, `link`, `retry-after`, `vary` and `x-robots-tag`, and
    /// ignores any other name; a value holding a control character is
    /// dropped. A themed response ignores `content-disposition`.
    /// `cache-control` becomes `private, no-store` on a response a visitor's
    /// session cookie or credentials went into, or that sets a cookie. Set
    /// one with [`Self::with_header`].
    ///
    /// Added in 0.107.0 (B489); `#[serde(default)]`, so a response from a
    /// plugin built before it deserializes with none.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub headers: HashMap<String, String>,
    /// Where to redirect the visitor, under a [`Self::status`] of 301, 302,
    /// 303, 307 or 308: a path on this site starting with one `/`, or an
    /// absolute `https://` URL (`http://` only when the site's own URL is).
    /// The kernel serves any other location or status as 500. With a
    /// location the body, `theme`, `title` and `form` are ignored, and the
    /// status messages are kept for the page the visitor lands on. Build one
    /// with [`Self::redirect`].
    ///
    /// Added in 0.107.0 (B489); `#[serde(default)]`, so a response from a
    /// plugin built before it deserializes with none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
}

/// How a [`StatusMessage`] is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum MessageLevel {
    /// Done, with something to look at.
    Warning,
    /// Something failed or nothing was done.
    Error,
    /// Something was done. Also what a level this SDK does not know reads as
    /// (serde needs that variant last).
    #[serde(other)]
    Status,
}

/// One status message in [`ApiResponse::messages`].
///
/// `#[non_exhaustive]`: construct with [`Self::status`], [`Self::warning`] or
/// [`Self::error`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct StatusMessage {
    /// How it is shown.
    #[serde(default = "default_message_level")]
    pub level: MessageLevel,
    /// What it says, as plain text.
    pub text: String,
}

fn default_message_level() -> MessageLevel {
    MessageLevel::Status
}

impl StatusMessage {
    /// A message saying something was done.
    pub fn status(text: impl Into<String>) -> Self {
        Self {
            level: MessageLevel::Status,
            text: text.into(),
        }
    }

    /// A message saying something was done, with something to look at.
    pub fn warning(text: impl Into<String>) -> Self {
        Self {
            level: MessageLevel::Warning,
            text: text.into(),
        }
    }

    /// A message saying something failed.
    pub fn error(text: impl Into<String>) -> Self {
        Self {
            level: MessageLevel::Error,
            text: text.into(),
        }
    }
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn default_api_content_type() -> String {
    "application/json".to_string()
}

impl ApiResponse {
    /// A `200` carrying a JSON body.
    ///
    /// # Errors
    /// Returns the serde error when `value` cannot be serialized.
    pub fn json<T: Serialize>(value: &T) -> Result<Self, serde_json::Error> {
        Ok(Self::with_status(200, serde_json::to_string(value)?))
    }

    /// A response with an explicit status and JSON body.
    pub fn with_status(status: u16, body: impl Into<String>) -> Self {
        Self {
            status,
            body: body.into(),
            content_type: default_api_content_type(),
            theme: false,
            title: String::new(),
            title_is_data: false,
            form: None,
            messages: None,
            headers: HashMap::new(),
            location: None,
        }
    }

    /// A `{"error": "…"}` body under the given status.
    pub fn error(status: u16, message: &str) -> Self {
        Self::with_status(status, serde_json::json!({ "error": message }).to_string())
    }

    /// A `200` HTML page rendered into the site's theme.
    ///
    /// The body is page content: the kernel wraps it in `page.html` with the
    /// site's navigation, header and tiles, the same way an item page is
    /// rendered. This is what a public-facing plugin page wants; an admin screen
    /// or a JSON endpoint does not, which is why it is opt-in.
    ///
    /// The kernel does not sanitize the body. Escape anything that came from a
    /// visitor.
    pub fn themed(title: impl Into<String>, body: impl Into<String>) -> Self {
        Self {
            content_type: "text/html; charset=utf-8".to_string(),
            theme: true,
            title: title.into(),
            ..Self::with_status(200, body)
        }
    }

    /// A themed page under an explicit status, for a themed error or a redirect
    /// landing page.
    pub fn themed_with_status(
        status: u16,
        title: impl Into<String>,
        body: impl Into<String>,
    ) -> Self {
        Self {
            status,
            ..Self::themed(title, body)
        }
    }

    /// Mark [`Self::title`] as the site's data (an item's title, a group's
    /// name, a name a visitor typed), so the kernel shows it as it is rather
    /// than looking it up as interface text to translate.
    ///
    /// ```ignore
    /// ApiResponse::themed(group_name, body).with_data_title()
    /// ```
    #[must_use]
    pub fn with_data_title(mut self) -> Self {
        self.title_is_data = true;
        self
    }

    /// A `303 See Other` to `location`, the answer to a POST; see the
    /// `location` field.
    pub fn redirect(location: impl Into<String>) -> Self {
        Self::redirect_with_status(location, 303)
    }

    /// A redirect to `location` under 301, 302, 303, 307 or 308; the kernel
    /// serves any other status as 500.
    pub fn redirect_with_status(location: impl Into<String>, status: u16) -> Self {
        Self {
            location: Some(location.into()),
            ..Self::with_status(status, String::new())
        }
    }

    /// Set a response header; see the `headers` field for which are served.
    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers
            .insert(name.into().to_ascii_lowercase(), value.into());
        self
    }

    /// Override the content type.
    pub fn content_type(mut self, content_type: impl Into<String>) -> Self {
        self.content_type = content_type.into();
        self
    }

    /// Attach a form for the kernel to build and render after the body; see
    /// [`Self::form`].
    pub fn with_form(mut self, form: serde_json::Value) -> Self {
        self.form = Some(form);
        self
    }

    /// Add a status message for the visitor; see the `messages` field.
    pub fn with_message(mut self, message: StatusMessage) -> Self {
        self.messages.get_or_insert_default().push(message);
        self
    }

    /// The status messages this response carries; see the `messages` field.
    pub fn messages(&self) -> &[StatusMessage] {
        self.messages.as_deref().map_or(&[], Vec::as_slice)
    }
}

/// What `tap_component` is called with: every live page builder block of this
/// plugin on one page (B651).
///
/// A component whose file says `live = true` has no template. Each time a page
/// holding one is viewed the kernel calls its plugin, once however many blocks
/// it has there, and shows what it answers:
///
/// ```ignore
/// #[plugin_tap]
/// pub fn tap_component(request: LiveBlockRequest) -> LiveBlockAnswer {
///     let mut answer = LiveBlockAnswer::new();
///     for block in &request.blocks {
///         if block.component == "SeatsLeft" {
///             let body = format!("<p>{} seats left</p>", seats_left(block.text("event")));
///             answer.draw(&block.key, LiveBlockOutput::html(body));
///         }
///     }
///     answer
/// }
/// ```
///
/// The call runs as the viewer, under the limits and with the host interfaces
/// a `tap_page` call has.
///
/// `#[non_exhaustive]`: additive fields may appear in a later release.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub struct LiveBlockRequest {
    /// The address of the page as the visitor asked for it, its language
    /// prefix included and its query string not: what a redirect back to the
    /// page names. In the editor, the address of no page: `/`.
    pub path: String,
    /// The language the page is drawn in.
    #[serde(default)]
    pub language: String,
    /// The item the page shows, which the viewer may see. `None` in the
    /// editor and in the preview of an unsaved item.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_id: Option<String>,
    /// The viewer, as [`ApiRequest::user_id`].
    #[serde(default)]
    pub user_id: String,
    /// Whether the viewer is signed in, as [`ApiRequest::authenticated`].
    #[serde(default)]
    pub authenticated: bool,
    /// The blocks to draw, in page order.
    #[serde(default)]
    pub blocks: Vec<LiveBlock>,
}

/// One block of a [`LiveBlockRequest`].
///
/// `#[non_exhaustive]`: additive fields may appear in a later release.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub struct LiveBlock {
    /// Names the block on its page: what the answer is keyed by. The same
    /// from view to view until the page is edited.
    pub key: String,
    /// The component's `type`, as its file declares it.
    pub component: String,
    /// The values its editor set, by field name, checked as a template's are:
    /// a declared field only, and of its type. A field left alone is absent.
    /// A `rich_text` field adds `<name>_html`, its sanitized markup.
    #[serde(default)]
    pub fields: serde_json::Map<String, serde_json::Value>,
    /// The classes its chosen `select` options add, space separated. The
    /// kernel puts them on the element around the block.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub variant_classes: String,
}

impl LiveBlock {
    /// The text of field `name`, empty when it has none. It is what an editor
    /// typed: pass it through [`crate::escape_html`] before it goes in a body.
    pub fn text(&self, name: &str) -> &str {
        self.fields
            .get(name)
            .and_then(|v| v.as_str())
            .unwrap_or_default()
    }
}

/// What `tap_component` answers: what each block shows, by its key.
///
/// A block with no entry, or one the kernel cannot read, shows nothing to a
/// visitor and a note to a person who may edit layouts.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub struct LiveBlockAnswer {
    /// Each block's output, by [`LiveBlock::key`].
    #[serde(default)]
    pub blocks: HashMap<String, LiveBlockOutput>,
}

impl LiveBlockAnswer {
    /// An answer that draws nothing yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// Show `output` in the block `key`.
    pub fn draw(&mut self, key: impl Into<String>, output: LiveBlockOutput) {
        self.blocks.insert(key.into(), output);
    }
}

/// What one live block shows.
///
/// `#[non_exhaustive]`: construct with [`Self::html`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub struct LiveBlockOutput {
    /// The block's HTML. The kernel cleans it as it cleans what
    /// `tap_item_view` answers: no script that runs, no event handler, no
    /// `<form>`; a valid `application/ld+json` element is kept.
    /// Empty, with no form, the block takes no place on the page.
    #[serde(default)]
    pub body: String,
    /// A form the kernel builds, draws after [`Self::body`] and checks, in the
    /// shape [`ApiResponse::form`] takes. Its `action` is required and names
    /// one of this plugin's own `POST` routes: that route is called with
    /// [`ApiRequest::form_values`] once a submission has passed the kernel's
    /// checks. One that fails is shown again in the block, on the page it was
    /// sent from, under status 422.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub form: Option<serde_json::Value>,
}

impl LiveBlockOutput {
    /// A block showing `body`.
    pub fn html(body: impl Into<String>) -> Self {
        Self {
            body: body.into(),
            form: None,
        }
    }

    /// Put a form after the body; see the `form` field.
    pub fn with_form(mut self, form: serde_json::Value) -> Self {
        self.form = Some(form);
        self
    }
}

/// Permission definition returned by `tap_perm`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PermissionDefinition {
    pub name: String,
    pub description: String,
}

impl PermissionDefinition {
    pub fn new(name: &str, description: &str) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
        }
    }

    /// Generate standard view/create/edit/delete permissions for a content type.
    ///
    /// Produces 4 permissions matching the kernel's fallback format:
    /// - `"view {type} content"` — view unpublished items (published items use `"access content"`)
    /// - `"create {type} content"`
    /// - `"edit {type} content"`
    /// - `"delete {type} content"`
    pub fn crud_for_type(content_type: &str) -> Vec<Self> {
        vec![
            Self::new(
                &format!("view {content_type} content"),
                &format!("View unpublished {content_type} items"),
            ),
            Self::new(
                &format!("create {content_type} content"),
                &format!("Create new {content_type} items"),
            ),
            Self::new(
                &format!("edit {content_type} content"),
                &format!("Edit any {content_type} item"),
            ),
            Self::new(
                &format!("delete {content_type} content"),
                &format!("Delete any {content_type} item"),
            ),
        ]
    }
}

/// Input for `tap_cron`.
///
/// Sent by the kernel during each cron cycle to plugins that implement
/// the `tap_cron` hook. Plugins can use the timestamp to implement
/// interval-based scheduling (e.g., "run only every 5 minutes").
///
/// SYNC: The kernel serializes this as `{"timestamp": <unix_ts>}` in
/// `crates/kernel/src/cron/mod.rs`. Both sides must agree on the format.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CronInput {
    /// Unix timestamp (seconds) when the cron cycle started.
    pub timestamp: i64,
}

/// Options for the additive `enqueue` queue host function (P11d / D-48).
///
/// Serializes to the `opts` JSON the kernel parses. Both fields default to 0,
/// so [`QueueOptions::default`] makes [`crate::host::queue_enqueue`] behave like
/// [`crate::host::queue_push`] (priority 0, no delay).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct QueueOptions {
    /// Dispatch priority — higher values are drained first (default 0).
    #[serde(default)]
    pub priority: i32,
    /// Seconds to defer the first attempt (default 0 = eligible immediately).
    #[serde(default)]
    pub delay: i64,
}

/// A precise timer to set (B278), for [`crate::host::timer_set`].
///
/// Setting a name the plugin already holds replaces that timer. Added by
/// B278 in 0.106.0.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct TimerRequest {
    /// Unique among this plugin's timers.
    pub name: String,
    /// When it fires, Unix seconds (UTC). A time already past fires at once.
    pub run_at: i64,
    /// Fire again every this many seconds; `None` fires once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeat_secs: Option<i64>,
    /// Handed back to `tap_timer` when it fires.
    #[serde(default)]
    pub payload: serde_json::Value,
}

/// One of this plugin's timers, as [`crate::host::timer_get`] answers.
///
/// Added by B278 in 0.106.0.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TimerInfo {
    pub name: String,
    /// Next run, Unix seconds.
    pub run_at: i64,
    pub repeat_secs: Option<i64>,
    pub payload: serde_json::Value,
    /// `scheduled`, `paused`, `running` or `failed`.
    pub status: String,
    pub attempts: i32,
    /// Last fired, Unix seconds.
    pub last_fired_at: Option<i64>,
    pub last_error: Option<String>,
}

/// What `tap_timer` receives when one of the plugin's timers is due.
///
/// Return an object with an `error` string (or trap) to fail the attempt:
/// it is retried with backoff, then left `failed` for an administrator.
/// Added by B278 in 0.106.0.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TimerInput {
    /// The timer's name.
    pub name: String,
    /// The payload it was set with.
    #[serde(default)]
    pub payload: serde_json::Value,
    /// When this attempt was due, Unix seconds.
    pub run_at: i64,
    /// When it was claimed, Unix seconds.
    pub fired_at: i64,
    /// The repeat interval, for a repeating timer.
    #[serde(default)]
    pub repeat_secs: Option<i64>,
    /// This attempt, from 1.
    pub attempt: i32,
}

/// Public facts about one of the site's users, as `host::load_users` answers
/// them. Never an address, a password hash or the user's private `data`.
///
/// Added by B73.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UserSummary {
    /// The user's id (a UUID).
    pub id: String,
    /// The account's login name. Never changes meaning: use `display_name`
    /// to show a person's name to a reader.
    pub name: String,
    /// The name to show a reader in place of `name`, when the account set
    /// one. Empty when not set; a plugin that needs a shown name falls back
    /// to `name` itself, as the kernel's own reader-facing pages do.
    #[serde(default)]
    pub display_name: String,
    /// `"active"` or `"blocked"`.
    pub status: String,
    /// The user's timezone, if they set one.
    pub timezone: Option<String>,
    /// The user's language, if they set one.
    pub language: Option<String>,
    /// When the account was created, in unix seconds.
    pub created: i64,
}

/// One file attached to a message sent with
/// [`crate::host::mail_send_to_site_contacts`].
///
/// Added at `KERNEL_API_VERSION (0,101)`. The kernel caps a message at 5
/// attachments and 1 MB of bytes in total, and refuses a filename carrying a
/// control character, a quote, or a path separator — a filename is offered to
/// somebody's mail client, so it is a name and not a path.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MailAttachment {
    /// Filename offered to the recipient.
    pub filename: String,
    /// MIME type, e.g. `text/plain`. Refused if it does not parse as one, rather
    /// than guessed at.
    pub content_type: String,
    /// File contents. Base64-encoded by the SDK on the way across the boundary,
    /// because the payload is JSON; a plugin passes plain bytes.
    pub bytes: Vec<u8>,
}

impl MailAttachment {
    /// An attachment from a filename, MIME type and contents.
    pub fn new(
        filename: impl Into<String>,
        content_type: impl Into<String>,
        bytes: impl Into<Vec<u8>>,
    ) -> Self {
        Self {
            filename: filename.into(),
            content_type: content_type.into(),
            bytes: bytes.into(),
        }
    }

    /// A `text/plain` attachment from a string.
    pub fn text(filename: impl Into<String>, contents: impl Into<String>) -> Self {
        Self::new(filename, "text/plain", contents.into().into_bytes())
    }
}

/// An outbound HTTP request made through the kernel's HTTP host function.
///
/// Plugins cannot make direct network calls from WASM. Instead, they build
/// an `HttpRequest` and pass it to [`crate::host::http_request`], which the
/// kernel executes on the plugin's behalf with configurable timeouts and
/// security restrictions.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HttpRequest {
    /// Full URL to request (must be `https://` or `http://`).
    pub url: String,
    /// HTTP method (GET, POST, PUT, DELETE, etc.).
    #[serde(default = "default_http_method")]
    pub method: String,
    /// Request headers.
    #[serde(default)]
    pub headers: HashMap<String, String>,
    /// Optional request body.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    /// Request timeout in milliseconds (default: 30000, max: 60000).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u32>,
}

fn default_http_method() -> String {
    "GET".to_string()
}

impl HttpRequest {
    /// Create a GET request to the given URL.
    pub fn get(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            method: "GET".to_string(),
            headers: HashMap::new(),
            body: None,
            timeout_ms: None,
        }
    }

    /// Create a POST request to the given URL with a body.
    pub fn post(url: impl Into<String>, body: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            method: "POST".to_string(),
            headers: HashMap::new(),
            body: Some(body.into()),
            timeout_ms: None,
        }
    }

    /// Add a header to the request.
    pub fn header(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.insert(key.into(), value.into());
        self
    }

    /// Set the request timeout in milliseconds.
    pub fn timeout(mut self, ms: u32) -> Self {
        self.timeout_ms = Some(ms);
        self
    }
}

/// Response from an HTTP request made through the kernel.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HttpResponse {
    /// HTTP status code.
    pub status: u16,
    /// Response headers.
    pub headers: HashMap<String, String>,
    /// Response body as a string.
    pub body: String,
}

/// Response metadata returned when opening a streaming HTTP fetch through the
/// kernel (`http-open`, p11j / G-HTTP-META).
///
/// Carries the streaming handle plus the response `status` and `headers` in the
/// **same representation** as the one-shot [`HttpResponse`] (lowercased header
/// names, last value winning on a repeated name), so a streaming consumer can do
/// conditional GET — distinguish a `304 Not Modified` from an empty `200`, read
/// back a fresh `ETag`/`Last-Modified`, dispatch on `Content-Type`, preallocate
/// from `Content-Length` — on the streaming path. The body is streamed
/// separately via [`crate::host::http_read`], so it is absent here.
///
/// `#[non_exhaustive]`: additive fields may appear in a future minor release, so
/// construct with [`HttpOpenResponse::new`] and match with `..`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[non_exhaustive]
pub struct HttpOpenResponse {
    /// Opaque, `Store`-scoped streaming handle for [`crate::host::http_read`] and
    /// [`crate::host::http_close`].
    pub handle: u32,
    /// HTTP status code (identical representation to [`HttpResponse::status`]).
    pub status: u16,
    /// Response headers (identical representation to [`HttpResponse::headers`]).
    pub headers: HashMap<String, String>,
}

impl HttpOpenResponse {
    /// Construct an open-response from a handle and its captured response
    /// metadata.
    pub fn new(handle: u32, status: u16, headers: HashMap<String, String>) -> Self {
        Self {
            handle,
            status,
            headers,
        }
    }
}

/// Log levels for structured logging from plugins.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LogLevel {
    Debug,
    Info,
    Warning,
    Error,
}

// =============================================================================
// AI types — shared between kernel and plugins for `ai_request()` host function
// =============================================================================

/// The kind of AI operation to perform.
///
/// Must use the same `snake_case` serde representation as the kernel's
/// `AiOperationType` so JSON is wire-compatible.
///
/// `#[non_exhaustive]`: a future minor release may add an operation, so match
/// with a wildcard arm. A plugin that meets an operation it does not handle
/// should refuse it rather than treat it as one it knows. Applied at the 1.0
/// freeze boundary so post-1.0 additions stay minor under cargo-semver-checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum AiOperationType {
    /// Conversational / completion.
    Chat,
    /// Text embedding.
    Embedding,
    /// Image generation.
    ImageGeneration,
    /// Speech-to-text transcription.
    SpeechToText,
    /// Text-to-speech synthesis.
    TextToSpeech,
    /// Content moderation.
    Moderation,
}

/// A single message in a chat conversation.
///
/// `#[non_exhaustive]`: additive fields may appear in a future minor release,
/// so construct with [`AiMessage::new`], [`AiMessage::system`],
/// [`AiMessage::user`] or [`AiMessage::assistant`] and match with `..`.
/// Applied at the 1.0 freeze boundary so post-1.0 additions stay minor under
/// cargo-semver-checks.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[non_exhaustive]
pub struct AiMessage {
    /// Message role: `"system"`, `"user"`, or `"assistant"`.
    pub role: String,
    /// Message content.
    pub content: String,
}

impl AiMessage {
    /// Create a message with any role. The kernel accepts `"system"`,
    /// `"user"` and `"assistant"` and refuses a request carrying any other.
    pub fn new(role: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            role: role.into(),
            content: content.into(),
        }
    }

    /// Create a system message.
    pub fn system(content: impl Into<String>) -> Self {
        Self::new("system", content)
    }

    /// Create a user message.
    pub fn user(content: impl Into<String>) -> Self {
        Self::new("user", content)
    }

    /// Create an assistant message.
    pub fn assistant(content: impl Into<String>) -> Self {
        Self::new("assistant", content)
    }
}

/// Options for controlling AI request behavior.
///
/// `#[non_exhaustive]`: additive fields may appear in a future minor release,
/// so construct with [`AiRequestOptions::new`] (or `Default`) and the `with_`
/// setters, and match with `..`. Applied at the 1.0 freeze boundary so
/// post-1.0 additions stay minor under cargo-semver-checks.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub struct AiRequestOptions {
    /// Maximum tokens to generate.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    /// Sampling temperature (0.0 = deterministic, 2.0 = very random).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    /// Top-p nucleus sampling.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub top_p: Option<f32>,
    /// Stop sequences.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop: Option<Vec<String>>,
}

impl AiRequestOptions {
    /// No options set: the provider's defaults apply. The same as `Default`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the maximum tokens to generate.
    #[must_use]
    pub fn with_max_tokens(mut self, max_tokens: u32) -> Self {
        self.max_tokens = Some(max_tokens);
        self
    }

    /// Set the sampling temperature.
    #[must_use]
    pub fn with_temperature(mut self, temperature: f32) -> Self {
        self.temperature = Some(temperature);
        self
    }

    /// Set top-p nucleus sampling.
    #[must_use]
    pub fn with_top_p(mut self, top_p: f32) -> Self {
        self.top_p = Some(top_p);
        self
    }

    /// Set the stop sequences.
    #[must_use]
    pub fn with_stop(mut self, stop: Vec<String>) -> Self {
        self.stop = Some(stop);
        self
    }
}

/// A request to the AI provider, serialized as JSON for the `ai_request()` host function.
///
/// `#[non_exhaustive]`: additive fields may appear in a future minor release,
/// so construct with [`AiRequest::chat`], [`AiRequest::embedding`] or
/// [`AiRequest::new`] and the `with_` setters, and match with `..`. Applied at
/// the 1.0 freeze boundary so post-1.0 additions stay minor under
/// cargo-semver-checks.
///
/// ```
/// use trovato_sdk::types::{AiMessage, AiRequest, AiRequestOptions};
///
/// let request = AiRequest::chat(vec![
///     AiMessage::system("Answer in one word."),
///     AiMessage::user("Is the sky blue?"),
/// ])
/// .with_options(AiRequestOptions::new().with_max_tokens(8));
/// assert_eq!(request.messages.len(), 2);
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
#[non_exhaustive]
pub struct AiRequest {
    /// Operation type (determines which provider/model is used).
    pub operation: AiOperationType,
    /// Optional provider ID override (uses site default if `None`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_id: Option<String>,
    /// Optional model override (uses provider's configured model if `None`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Chat messages (for Chat operation).
    #[serde(default)]
    pub messages: Vec<AiMessage>,
    /// Input text (for Embedding, Moderation, etc.).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input: Option<String>,
    /// Request options.
    #[serde(default)]
    pub options: AiRequestOptions,
}

impl AiRequest {
    /// A request for `operation` with no messages, no input, the site's
    /// default provider and model, and no options.
    pub fn new(operation: AiOperationType) -> Self {
        Self {
            operation,
            provider_id: None,
            model: None,
            messages: Vec::new(),
            input: None,
            options: AiRequestOptions::default(),
        }
    }

    /// A chat request carrying `messages`.
    pub fn chat(messages: Vec<AiMessage>) -> Self {
        Self::new(AiOperationType::Chat).with_messages(messages)
    }

    /// An embedding request for `input`.
    pub fn embedding(input: impl Into<String>) -> Self {
        Self::new(AiOperationType::Embedding).with_input(input)
    }

    /// Use this provider instead of the site default.
    #[must_use]
    pub fn with_provider(mut self, provider_id: impl Into<String>) -> Self {
        self.provider_id = Some(provider_id.into());
        self
    }

    /// Use this model instead of the provider's configured one.
    #[must_use]
    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        self.model = Some(model.into());
        self
    }

    /// Replace the messages.
    #[must_use]
    pub fn with_messages(mut self, messages: Vec<AiMessage>) -> Self {
        self.messages = messages;
        self
    }

    /// Set the input text.
    #[must_use]
    pub fn with_input(mut self, input: impl Into<String>) -> Self {
        self.input = Some(input.into());
        self
    }

    /// Replace the options.
    #[must_use]
    pub fn with_options(mut self, options: AiRequestOptions) -> Self {
        self.options = options;
        self
    }
}

/// Token usage statistics from the provider.
///
/// `#[non_exhaustive]`: additive fields may appear in a future minor release,
/// so construct with [`AiUsage::new`] and match with `..`. Applied at the 1.0
/// freeze boundary so post-1.0 additions stay minor under cargo-semver-checks.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub struct AiUsage {
    /// Tokens used in the prompt/input.
    pub prompt_tokens: u32,
    /// Tokens generated in the response.
    pub completion_tokens: u32,
    /// Total tokens (prompt + completion).
    pub total_tokens: u32,
}

impl AiUsage {
    /// Usage of `prompt` input tokens and `completion` generated tokens; the
    /// total is their sum (saturating).
    pub fn new(prompt: u32, completion: u32) -> Self {
        Self {
            prompt_tokens: prompt,
            completion_tokens: completion,
            total_tokens: prompt.saturating_add(completion),
        }
    }

    /// Replace the computed total with the one a provider reported.
    #[must_use]
    pub fn with_total_tokens(mut self, total_tokens: u32) -> Self {
        self.total_tokens = total_tokens;
        self
    }
}

/// Normalized response from an AI provider.
///
/// `#[non_exhaustive]`: additive fields may appear in a future minor release
/// (`cost_estimate` was one, added pre-1.0), so construct with
/// [`AiResponse::new`] and match with `..`. Applied at the 1.0 freeze boundary
/// so post-1.0 additions stay minor under cargo-semver-checks.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[non_exhaustive]
pub struct AiResponse {
    /// Generated text content.
    pub content: String,
    /// Model that was actually used.
    pub model: String,
    /// Token usage statistics.
    pub usage: AiUsage,
    /// Round-trip latency in milliseconds.
    pub latency_ms: u64,
    /// Reason the generation stopped (e.g., `"stop"`, `"length"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finish_reason: Option<String>,
    /// Estimated dollar cost of this call (G-COST-OPAQUE, p11j): the same figure
    /// the kernel writes to `ai_usage_log.cost_estimate`, computed from the model
    /// and token counts. `None` when the model is unpriced or no pricing is
    /// configured — the honest "unknown", distinct from a genuine `Some(0.0)`.
    /// The kernel populates it; on native test builds it is `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_estimate: Option<f64>,
}

impl AiResponse {
    /// Construct a response from a provider parse, with no cost estimate. The
    /// kernel sets [`AiResponse::cost_estimate`] separately after its pricing
    /// lookup; other constructors (native test stub) leave it `None`.
    pub fn new(
        content: String,
        model: String,
        usage: AiUsage,
        latency_ms: u64,
        finish_reason: Option<String>,
    ) -> Self {
        Self {
            content,
            model,
            usage,
            latency_ms,
            finish_reason,
            cost_estimate: None,
        }
    }
}

/// A category tag as `tap_categories_term_insert` and
/// `tap_categories_term_update` receive it, after the write committed.
/// `tap_categories_term_delete` receives the deleted tag's id alone, as a
/// JSON string.
///
/// ```ignore
/// #[plugin_tap_result]
/// pub fn tap_categories_term_update(term: TermEventData) -> Result<(), String> {
///     reindex(&term.id, &term.label, &term.parent_ids)
/// }
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TermEventData {
    /// The tag's id (a UUID).
    pub id: String,
    /// The machine name of the category (vocabulary) the tag is in.
    pub category: String,
    /// The tag's label.
    pub label: String,
    /// The tag's description, if any.
    #[serde(default)]
    pub description: Option<String>,
    /// The tag's slug, if any.
    #[serde(default)]
    pub slug: Option<String>,
    /// The ids of the tag's parents; empty for a tag at the top level.
    #[serde(default)]
    pub parent_ids: Vec<String>,
    /// The tag's weight among its siblings.
    pub weight: i16,
    /// The site the write was made on (a UUID): the default tenant outside
    /// hosted tenancy.
    pub tenant: String,
}

/// Data contributed by a plugin to a user's GDPR data export.
///
/// Plugins implementing `tap_user_export` return this with their
/// plugin-specific data for the user.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserExportData {
    /// Name of the plugin contributing data.
    pub plugin_name: String,

    /// Human-readable label for this data category.
    pub data_type: String,

    /// The actual records (arbitrary JSON objects).
    pub records: Vec<serde_json::Value>,
}

/// Context passed to `tap_ai_request` for governance policy decisions.
///
/// Plugins implementing `tap_ai_request` use this to decide whether to
/// allow or deny an AI request.
///
/// `#[non_exhaustive]`: additive fields may appear in a future minor release,
/// so construct with [`AiRequestContext::new`] and the `with_` setters, and
/// match with `..`. Applied at the 1.0 freeze boundary so post-1.0 additions
/// stay minor under cargo-semver-checks.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[non_exhaustive]
pub struct AiRequestContext {
    /// User who initiated the request.
    pub user_id: Uuid,

    /// Plugin that called `ai_request()`.
    pub plugin_name: String,

    /// Type of AI operation (Chat, Embedding, etc.).
    pub operation_type: AiOperationType,

    /// Item ID if the request is content-related (e.g., field enrichment).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub item_id: Option<Uuid>,

    /// Field name if the request is a field rule.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub field_name: Option<String>,
}

impl AiRequestContext {
    /// Context for a request `plugin_name` makes on behalf of `user_id`, with
    /// no item and no field.
    pub fn new(
        user_id: Uuid,
        plugin_name: impl Into<String>,
        operation_type: AiOperationType,
    ) -> Self {
        Self {
            user_id,
            plugin_name: plugin_name.into(),
            operation_type,
            item_id: None,
            field_name: None,
        }
    }

    /// The item the request is about.
    #[must_use]
    pub fn with_item(mut self, item_id: Uuid) -> Self {
        self.item_id = Some(item_id);
        self
    }

    /// The field the request fills.
    #[must_use]
    pub fn with_field(mut self, field_name: impl Into<String>) -> Self {
        self.field_name = Some(field_name.into());
        self
    }
}

/// Decision from a `tap_ai_request` handler.
///
/// Uses deny-wins aggregation: if any plugin returns `Deny`, the request
/// is blocked regardless of other plugins' decisions.
///
/// `#[non_exhaustive]`: a future minor release may add a decision (one that
/// carries a modified request is planned), so match with a wildcard arm. The
/// kernel counts a decision it does not know as allow, with a warning, never as
/// deny. Applied at the 1.0 freeze boundary so post-1.0 additions stay minor
/// under cargo-semver-checks.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[non_exhaustive]
pub enum AiRequestDecision {
    /// Allow the request as-is.
    Allow,
    /// Reserved. Until `tap_ai_request` dispatches with a modified request the
    /// kernel treats this exactly as [`AiRequestDecision::Allow`]. A later
    /// minor release adds a separate variant that carries the modified
    /// request; this one stays a payloadless allow.
    AllowModified,
    /// Deny the request with a reason.
    Deny(String),
}

// =============================================================================
// AI Assistant (`tap_assistant_*`) — added in KERNEL_API_VERSION (0,102)
// =============================================================================

/// One thing a person can configure by conversation.
///
/// A plugin returns its scopes from `tap_assistant_scopes`, which the kernel
/// dispatches once at boot into its assistant registry. A scope names the
/// permission that opens it, the domain prompt the model is given, and the tools
/// the model may call; everything the assistant can see or change in that domain
/// is what the scope declares, and nothing else.
///
/// The registry validates every scope and **drops an invalid one with a warning
/// rather than failing boot**: `name` and every tool name must match
/// `[a-z0-9_]+`, `name` must be unique across all plugins, a scope carries at
/// most 32 tools and 6 suggestions, and `prompt` is at most 8 KiB.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[non_exhaustive]
pub struct AssistantScope {
    /// Machine name, `[a-z0-9_]+`, unique across every plugin. Appears in the
    /// conversation URL, so it is part of the plugin's public surface.
    pub name: String,
    /// Human-readable label, shown in the admin listing and the launcher.
    pub label: String,
    /// One sentence saying what this scope configures.
    pub description: String,
    /// Permission required to open a conversation. An administrator passes
    /// regardless; everyone else needs this **and** `use ai` **and**
    /// `use ai assistant`.
    pub permission: String,
    /// What the `{scope_id}` path segment means for this scope.
    pub id_kind: AssistantIdKind,
    /// For [`AssistantIdKind::Item`] scopes, the content types this scope
    /// applies to. The kernel renders the launcher on an item of one of these
    /// types, and refuses a `scope_id` naming an item of any other type.
    #[serde(default)]
    pub item_types: Vec<String>,
    /// The stock domain prompt, plain text. A site may override it per scope
    /// from the assistant admin page; this is what it starts as.
    pub prompt: String,
    /// Starter questions offered as chips on an empty conversation. At most 6.
    #[serde(default)]
    pub suggestions: Vec<String>,
    /// The tools the model may call inside this scope: names of tools in the
    /// kernel's registry, the kernel's own or any plugin's. A scope naming a
    /// tool that is not registered is dropped at boot with a reason. What a
    /// call does, who may make it and whether it becomes a proposal is the
    /// tool's own effect and permission, as on every other surface.
    #[serde(default)]
    pub tools: Vec<String>,
}

/// What the `{scope_id}` path segment of a conversation URL means.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssistantIdKind {
    /// A Trovato item id. The kernel checks the item exists and that its type is
    /// in [`AssistantScope::item_types`] before opening a conversation, and adds
    /// the launcher to that item's page.
    Item,
    /// Any non-empty opaque string, at most 128 bytes. The plugin decides what
    /// it means.
    String,
    /// The scope is site-wide and takes no id. A `scope_id` in the path is a 404.
    None,
}

/// Input to `tap_assistant_context`: the kernel asking a plugin to describe the
/// thing being configured, when a conversation opens or is reset.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[non_exhaustive]
pub struct AssistantContextRequest {
    /// The scope name.
    pub scope: String,
    /// The scope id, when the scope takes one.
    #[serde(default)]
    pub scope_id: Option<String>,
    /// The person the conversation belongs to.
    pub user_id: String,
}

/// A link shown in the conversation header, so a person can reach the thing
/// they are talking about.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[non_exhaustive]
pub struct AssistantLink {
    /// Link text.
    pub label: String,
    /// Destination, usually a site-relative path.
    pub url: String,
}

/// What a plugin says about the thing being configured.
///
/// The `snapshot` is the model's whole view of the domain at the time the
/// conversation opened: write it as plain labelled text, current and complete
/// enough that most questions need no tool call. The kernel truncates it at a
/// line boundary to the site's configured cap and appends `[snapshot truncated]`,
/// which is the second fence; the first is the 64 KiB tap output buffer, which
/// the plugin must stay under itself.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[non_exhaustive]
pub struct AssistantContext {
    /// Page title for the conversation.
    pub title: String,
    /// Plain-text description of the current state, for the model.
    pub snapshot: String,
    /// Links shown to the person in the header.
    #[serde(default)]
    pub links: Vec<AssistantLink>,
}

impl AssistantScope {
    /// A scope with no tools and no suggestions, to be filled in with the
    /// builders below.
    pub fn new(
        name: impl Into<String>,
        label: impl Into<String>,
        permission: impl Into<String>,
        id_kind: AssistantIdKind,
    ) -> Self {
        Self {
            name: name.into(),
            label: label.into(),
            description: String::new(),
            permission: permission.into(),
            id_kind,
            item_types: Vec::new(),
            prompt: String::new(),
            suggestions: Vec::new(),
            tools: Vec::new(),
        }
    }

    /// Set the one-sentence description.
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = description.into();
        self
    }

    /// Set the content types an [`AssistantIdKind::Item`] scope applies to.
    pub fn item_types<S: Into<String>>(mut self, types: impl IntoIterator<Item = S>) -> Self {
        self.item_types = types.into_iter().map(Into::into).collect();
        self
    }

    /// Set the stock domain prompt.
    pub fn prompt(mut self, prompt: impl Into<String>) -> Self {
        self.prompt = prompt.into();
        self
    }

    /// Set the starter questions. At most 6 survive registration.
    pub fn suggestions<S: Into<String>>(
        mut self,
        suggestions: impl IntoIterator<Item = S>,
    ) -> Self {
        self.suggestions = suggestions.into_iter().map(Into::into).collect();
        self
    }

    /// Add one tool, by its registered name.
    pub fn tool(mut self, tool: impl Into<String>) -> Self {
        self.tools.push(tool.into());
        self
    }

    /// Set every tool at once.
    pub fn tools<S: Into<String>>(mut self, tools: impl IntoIterator<Item = S>) -> Self {
        self.tools = tools.into_iter().map(Into::into).collect();
        self
    }
}

impl AssistantContextRequest {
    /// Build a context request. The kernel constructs these; a plugin receives
    /// them.
    pub fn new(
        scope: impl Into<String>,
        scope_id: Option<String>,
        user_id: impl Into<String>,
    ) -> Self {
        Self {
            scope: scope.into(),
            scope_id,
            user_id: user_id.into(),
        }
    }
}

impl AssistantLink {
    /// Build a link for the conversation header.
    pub fn new(label: impl Into<String>, url: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            url: url.into(),
        }
    }
}

impl AssistantContext {
    /// A context with a title and a snapshot and no links.
    pub fn new(title: impl Into<String>, snapshot: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            snapshot: snapshot.into(),
            links: Vec::new(),
        }
    }

    /// Add a link to the conversation header.
    pub fn link(mut self, label: impl Into<String>, url: impl Into<String>) -> Self {
        self.links.push(AssistantLink::new(label, url));
        self
    }
}

// =============================================================================
// Tools (`tap_tools`, `tap_tool`) — added in KERNEL_API_VERSION (0,107)
// =============================================================================

/// What a tool does to the site.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolEffect {
    /// Changes nothing.
    Read,
    /// Changes something a person can undo from the UI.
    Write,
    /// A delete, or anything a person cannot undo from the UI.
    Destructive,
}

/// One operation a plugin exposes to machines, returned from `tap_tools`.
///
/// This is the only way a plugin exposes an operation: the kernel puts the tool
/// in its registry, and the JSON API (`/api/v1/tools`), MCP and the AI
/// Assistant all call it through the one invoker, with the same input
/// validation, permission check, write policy and audit as a kernel tool.
///
/// The registry drops a declaration with a recorded reason (shown on the
/// plugins admin page), never failing a boot, when: `name` is not
/// `<plugin>_<action>` (`[a-z][a-z0-9_]*`, at most 64 characters, starting with
/// the plugin's own name and an underscore), `name` clashes with a kernel tool
/// or another declaration, a schema is not a JSON Schema object that compiles,
/// or `effect` is not `read` and `describe` is false.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ToolDeclaration {
    /// `<plugin>_<action>`.
    pub name: String,
    /// A short title for a person.
    pub title: String,
    /// What the tool does, written for a model to read.
    pub description: String,
    /// JSON Schema (2020-12) of the input object. A property the audit must not
    /// store carries `"x-sensitive": true`. Objects that list `properties` and
    /// say nothing about `additionalProperties` refuse unknown properties.
    pub input_schema: serde_json::Value,
    /// JSON Schema (2020-12) of the output object.
    pub output_schema: serde_json::Value,
    /// What the tool does to the site.
    pub effect: ToolEffect,
    /// Whether calling it twice with the same input leaves the site as calling
    /// it once does.
    #[serde(default)]
    pub idempotent: bool,
    /// The permission the caller must hold: one this plugin declares in
    /// `tap_perm`, or a kernel one.
    pub permission: String,
    /// Whether the plugin answers [`ToolMode::Describe`] for this tool without
    /// changing anything. Required for `write` and `destructive` tools.
    #[serde(default)]
    pub describe: bool,
}

impl ToolDeclaration {
    fn with_effect(
        effect: ToolEffect,
        name: impl Into<String>,
        title: impl Into<String>,
        description: impl Into<String>,
        permission: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            title: title.into(),
            description: description.into(),
            input_schema: serde_json::json!({"type": "object", "properties": {}}),
            output_schema: serde_json::json!({"type": "object"}),
            effect,
            idempotent: effect == ToolEffect::Read,
            permission: permission.into(),
            describe: effect != ToolEffect::Read,
        }
    }

    /// A read tool.
    pub fn read(
        name: impl Into<String>,
        title: impl Into<String>,
        description: impl Into<String>,
        permission: impl Into<String>,
    ) -> Self {
        Self::with_effect(ToolEffect::Read, name, title, description, permission)
    }

    /// A write tool. It answers `describe` (see [`ToolMode::Describe`]).
    pub fn write(
        name: impl Into<String>,
        title: impl Into<String>,
        description: impl Into<String>,
        permission: impl Into<String>,
    ) -> Self {
        Self::with_effect(ToolEffect::Write, name, title, description, permission)
    }

    /// A destructive tool. It answers `describe`.
    pub fn destructive(
        name: impl Into<String>,
        title: impl Into<String>,
        description: impl Into<String>,
        permission: impl Into<String>,
    ) -> Self {
        Self::with_effect(
            ToolEffect::Destructive,
            name,
            title,
            description,
            permission,
        )
    }

    /// Set the input schema.
    #[must_use]
    pub fn input_schema(mut self, schema: serde_json::Value) -> Self {
        self.input_schema = schema;
        self
    }

    /// Set the output schema.
    #[must_use]
    pub fn output_schema(mut self, schema: serde_json::Value) -> Self {
        self.output_schema = schema;
        self
    }

    /// Say whether calling twice with one input equals calling once.
    #[must_use]
    pub fn idempotent(mut self, idempotent: bool) -> Self {
        self.idempotent = idempotent;
        self
    }
}

/// Whether the kernel wants a description of a call or wants it carried out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolMode {
    /// Say what this call would do and **change nothing**. Sent before a
    /// `write` or `destructive` call is stored as a proposal; `summary` is the
    /// sentence the person reads.
    Describe,
    /// Carry the call out.
    Execute,
}

/// Input to `tap_tool`: one call, from the kernel's invoker only.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ToolRequest {
    /// The tool name, always one this plugin declared.
    pub tool: String,
    /// The input, already validated against the tool's input schema.
    pub input: serde_json::Value,
    /// Describe or execute.
    pub mode: ToolMode,
    /// The caller. The tap runs with the caller's real permissions, so
    /// `current_user_has_permission` is the check to make for anything finer
    /// than the tool's own permission.
    pub user_id: String,
    /// The surface the call came by: `api`, `mcp`, `assistant` or `form`.
    pub channel: String,
    /// The proposal this call belongs to, on the `describe` that stores it and
    /// the `execute` that applies it.
    #[serde(default)]
    pub proposal_id: Option<String>,
}

impl ToolRequest {
    /// Build a request, as the kernel does; a plugin's own tests use it too.
    pub fn new(
        tool: impl Into<String>,
        input: serde_json::Value,
        mode: ToolMode,
        user_id: impl Into<String>,
    ) -> Self {
        Self {
            tool: tool.into(),
            input,
            mode,
            user_id: user_id.into(),
            channel: "api".to_string(),
            proposal_id: None,
        }
    }
}

/// Why a tool call failed. `kind` is one of `not_found`, `invalid_input`,
/// `forbidden`, `conflict`; anything else is an internal error whose message
/// goes to the log, not the caller.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolFailure {
    /// The kind of failure.
    pub kind: String,
    /// What to tell the caller (not for `internal`).
    pub message: String,
}

/// What `tap_tool` answers.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolResponse {
    /// Whether the call succeeded.
    pub ok: bool,
    /// The output, matching the tool's output schema. `null` for a `describe`
    /// and for a failure.
    #[serde(default)]
    pub output: serde_json::Value,
    /// One sentence a person reads. A `describe` must set it.
    #[serde(default)]
    pub summary: Option<String>,
    /// Set when `ok` is false.
    #[serde(default)]
    pub error: Option<ToolFailure>,
}

impl ToolResponse {
    /// A successful `execute`.
    pub fn output(output: serde_json::Value) -> Self {
        Self {
            ok: true,
            output,
            summary: None,
            error: None,
        }
    }

    /// A successful `execute` with a sentence for the person.
    pub fn output_with_summary(output: serde_json::Value, summary: impl Into<String>) -> Self {
        Self {
            summary: Some(summary.into()),
            ..Self::output(output)
        }
    }

    /// The answer to `describe`: what the call would do, nothing done.
    pub fn described(summary: impl Into<String>) -> Self {
        Self {
            ok: true,
            output: serde_json::Value::Null,
            summary: Some(summary.into()),
            error: None,
        }
    }

    /// A failure of `kind` (see [`ToolFailure`]).
    pub fn failed(kind: &str, message: impl Into<String>) -> Self {
        Self {
            ok: false,
            output: serde_json::Value::Null,
            summary: None,
            error: Some(ToolFailure {
                kind: kind.to_string(),
                message: message.into(),
            }),
        }
    }

    /// An input the tool refuses.
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::failed("invalid_input", message)
    }

    /// A thing the tool could not find.
    pub fn not_found(message: impl Into<String>) -> Self {
        Self::failed("not_found", message)
    }

    /// A refusal for want of a permission the tool checks itself.
    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::failed("forbidden", message)
    }
}

/// The contract test every plugin with a `write` or `destructive` tool runs:
/// each answers [`ToolMode::Describe`] with a sentence and changes nothing.
///
/// `handler` is the plugin's `tap_tool` body. `sample` gives a valid input for
/// a tool. `observe` returns a snapshot of whatever the tool changes (a
/// plugin's tests on the native target usually hold it in a `thread_local`);
/// it is compared before and after each describe.
///
/// # Panics
///
/// When a write or destructive tool declares it does not describe, answers a
/// describe without `ok` and a non-empty `summary`, or the snapshot changed.
pub fn assert_tools_describe_without_changing_anything<S, H, O>(
    declarations: &[ToolDeclaration],
    handler: H,
    sample: S,
    observe: O,
) where
    H: Fn(ToolRequest) -> ToolResponse,
    S: Fn(&ToolDeclaration) -> serde_json::Value,
    O: Fn() -> String,
{
    for declaration in declarations.iter().filter(|d| d.effect != ToolEffect::Read) {
        assert!(
            declaration.describe,
            "{} is {:?} and must declare that it describes",
            declaration.name, declaration.effect
        );
        let before = observe();
        let answer = handler(ToolRequest::new(
            declaration.name.clone(),
            sample(declaration),
            ToolMode::Describe,
            "00000000-0000-0000-0000-000000000001",
        ));
        assert!(
            answer.ok,
            "{} refused describe: {:?}",
            declaration.name, answer.error
        );
        assert!(
            answer
                .summary
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty()),
            "{} answered describe without a summary",
            declaration.name
        );
        assert_eq!(
            before,
            observe(),
            "{} changed something while describing",
            declaration.name
        );
    }
}

// =============================================================================
// Votes (BG172): `vote` host interface
// =============================================================================

/// What a plugin sends `vote::cast` and `vote::retract`: the kind, the target
/// and, to cast, the ballot. The voter is always the acting user.
///
/// `#[non_exhaustive]`: build it with [`VoteRequest::item`] or
/// [`VoteRequest::comment`] and a setter.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct VoteRequest {
    /// The vote kind, `<name>` of `vote_kind.<name>`.
    pub kind: String,
    /// `item` or `comment`.
    pub target_type: String,
    pub target_id: String,
    /// Stars, or -1 or 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<f64>,
    /// The key of one of the kind's reactions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reaction: Option<String>,
}

impl VoteRequest {
    fn on(kind: impl Into<String>, target_type: &str, id: impl Into<String>) -> Self {
        Self {
            kind: kind.into(),
            target_type: target_type.to_string(),
            target_id: id.into(),
            value: None,
            reaction: None,
        }
    }

    /// A vote of `kind` on the item `id`.
    pub fn item(kind: impl Into<String>, id: impl Into<String>) -> Self {
        Self::on(kind, "item", id)
    }

    /// A vote of `kind` on the comment `id`.
    pub fn comment(kind: impl Into<String>, id: impl Into<String>) -> Self {
        Self::on(kind, "comment", id)
    }

    /// Cast this many stars, or -1 or 1.
    #[must_use]
    pub fn value(mut self, value: f64) -> Self {
        self.value = Some(value);
        self
    }

    /// Cast this reaction.
    #[must_use]
    pub fn reaction(mut self, reaction: impl Into<String>) -> Self {
        self.reaction = Some(reaction.into());
        self
    }
}

/// One vote.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct VoteBallot {
    /// Stars, -1 or 1, or 1 for a reaction.
    pub value: f64,
    #[serde(default)]
    pub reaction: Option<String>,
}

/// The totals of one target and kind.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct VoteTotals {
    pub count: i64,
    pub sum: f64,
    pub average: f64,
    pub bayesian: f64,
}

/// What `vote::cast` and `vote::retract` return.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct VoteAnswer {
    pub kind: String,
    pub target_type: String,
    pub target_id: String,
    /// `None` when nobody has voted, and for a user without `view <kind>
    /// results`.
    #[serde(default)]
    pub aggregate: Option<VoteTotals>,
    /// Votes per reaction, all zero for that user.
    #[serde(default)]
    pub reactions: std::collections::BTreeMap<String, i64>,
    /// The acting user's vote now.
    #[serde(default)]
    pub mine: Option<VoteBallot>,
}

// =============================================================================
// Owned vocabularies (B108): `vocabulary` host interface and
// `tap_vocabulary_owner_access`
// =============================================================================

/// What a plugin sends `vocabulary::create-owned`: a vocabulary for one owner
/// of a type the plugin declares under `[[vocabulary_owners]]`.
///
/// `#[non_exhaustive]`: build it with [`OwnedVocabularyRequest::new`] and the
/// setters.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct OwnedVocabularyRequest {
    /// The owner type, as declared in the manifest.
    pub owner_type: String,
    /// The plugin's id for the one owner.
    pub owner_id: String,
    /// The vocabulary's machine name, unique across the site.
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// 0 flat (the default), 1 single parent, 2 multiple parents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hierarchy: Option<i16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weight: Option<i16>,
}

impl OwnedVocabularyRequest {
    /// A flat vocabulary `id` labelled `label`, owned by `owner_type` /
    /// `owner_id`.
    pub fn new(
        owner_type: impl Into<String>,
        owner_id: impl Into<String>,
        id: impl Into<String>,
        label: impl Into<String>,
    ) -> Self {
        Self {
            owner_type: owner_type.into(),
            owner_id: owner_id.into(),
            id: id.into(),
            label: label.into(),
            description: None,
            hierarchy: None,
            weight: None,
        }
    }

    /// Set the description.
    #[must_use]
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// Set the hierarchy mode: 0 flat, 1 single parent, 2 multiple parents.
    #[must_use]
    pub fn hierarchy(mut self, hierarchy: i16) -> Self {
        self.hierarchy = Some(hierarchy);
        self
    }

    /// Set the sort weight.
    #[must_use]
    pub fn weight(mut self, weight: i16) -> Self {
        self.weight = Some(weight);
        self
    }
}

/// A vocabulary as `vocabulary::create-owned` and `list-owned` return it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Vocabulary {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub hierarchy: i16,
    #[serde(default)]
    pub weight: i16,
    /// `None` for a site-wide vocabulary.
    #[serde(default)]
    pub owner_type: Option<String>,
    #[serde(default)]
    pub owner_id: Option<String>,
}

/// What a plugin sends `vocabulary::find-tags`: which tags of one vocabulary.
/// A tag that has any of the ids, slugs or labels is found.
///
/// `#[non_exhaustive]`: build it with [`FindTagsRequest::new`] and the setters.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct FindTagsRequest {
    /// The vocabulary's machine name.
    pub vocabulary: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub slugs: Vec<String>,
    /// Matched whatever their case.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
}

impl FindTagsRequest {
    /// Nothing yet, of `vocabulary`.
    pub fn new(vocabulary: impl Into<String>) -> Self {
        Self {
            vocabulary: vocabulary.into(),
            ids: Vec::new(),
            slugs: Vec::new(),
            labels: Vec::new(),
        }
    }

    /// Find the tags with these ids.
    #[must_use]
    pub fn ids(mut self, ids: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.ids = ids.into_iter().map(Into::into).collect();
        self
    }

    /// Find the tags with these slugs.
    #[must_use]
    pub fn slugs(mut self, slugs: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.slugs = slugs.into_iter().map(Into::into).collect();
        self
    }

    /// Find the tags with these labels, whatever their case.
    #[must_use]
    pub fn labels(mut self, labels: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.labels = labels.into_iter().map(Into::into).collect();
        self
    }
}

/// What a plugin sends `vocabulary::add-tag`.
///
/// `#[non_exhaustive]`: build it with [`AddTagRequest::new`] and the setters.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct AddTagRequest {
    /// The vocabulary's machine name.
    pub vocabulary: String,
    pub label: String,
    /// Lowercase letters, digits and hyphens. The kernel makes one from the
    /// label when there is none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

impl AddTagRequest {
    /// A tag labelled `label` in `vocabulary`.
    pub fn new(vocabulary: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            vocabulary: vocabulary.into(),
            label: label.into(),
            slug: None,
            description: None,
        }
    }

    /// Choose the slug.
    #[must_use]
    pub fn slug(mut self, slug: impl Into<String>) -> Self {
        self.slug = Some(slug.into());
        self
    }

    /// Set the description.
    #[must_use]
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }
}

/// A tag as `vocabulary::find-tags` returns it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Tag {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub slug: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
}

/// What `vocabulary::add-tag` returns.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct AddedTag {
    #[serde(flatten)]
    pub tag: Tag,
    /// Whether this call added it: false when the vocabulary had one under the
    /// label.
    pub created: bool,
}

/// What the kernel sends `tap_vocabulary_owner_access` when a request reaches
/// an owner route the plugin declared, or a category read route reaches one of
/// its owners' vocabularies.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct VocabularyOwnerAccessRequest {
    /// The owner type the route serves.
    pub owner_type: String,
    /// The route's `{owner}` segment, as requested: a slug, an id, whatever
    /// the plugin puts in its links. For `"view"`, the owner id the
    /// vocabulary stores.
    pub owner_key: String,
    /// `"administer terms"` for the owner route, or `"view"` (B189) when a
    /// category read route asks whether this user may read the owner's
    /// vocabularies and terms. Only `grant` naming the same owner id admits a
    /// `"view"`; a plugin that does not answer it leaves them hidden from
    /// everyone but holders of the declared permission and of `administer
    /// categories`.
    pub operation: String,
    /// The user asking.
    pub user_id: String,
    pub authenticated: bool,
}

/// A plugin's answer to `tap_vocabulary_owner_access`.
///
/// `owner_id` is the owner `owner_key` names, `None` if there is none (the
/// kernel answers 404). `access`: `grant` admits the user; `deny` refuses
/// anyone but a superuser; `neutral` leaves it to the declared permission.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct VocabularyOwnerAccess {
    pub owner_id: Option<String>,
    pub access: String,
}

impl VocabularyOwnerAccess {
    /// The owner exists and this user administers its terms.
    pub fn grant(owner_id: impl Into<String>) -> Self {
        Self {
            owner_id: Some(owner_id.into()),
            access: "grant".to_string(),
        }
    }

    /// The owner exists and this user may not administer its terms.
    pub fn deny(owner_id: impl Into<String>) -> Self {
        Self {
            owner_id: Some(owner_id.into()),
            access: "deny".to_string(),
        }
    }

    /// The owner exists; the declared permission decides.
    pub fn neutral(owner_id: impl Into<String>) -> Self {
        Self {
            owner_id: Some(owner_id.into()),
            access: "neutral".to_string(),
        }
    }

    /// No owner by that key.
    pub fn not_found() -> Self {
        Self {
            owner_id: None,
            access: "neutral".to_string(),
        }
    }
}

/// The JWS header fields a plugin may set when calling
/// [`crate::host::crypto_sign_jwt_es256`] (B273).
///
/// `alg` is not here: the host always sets it to `ES256` and refuses to sign
/// if the raw header JSON names anything else.
#[derive(Debug, Clone, Default, Serialize)]
pub struct JwtHeader {
    /// The JWS type, e.g. `"JWT"`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub typ: Option<String>,
    /// Key id, naming which of the operator's keys signed this JWT to a
    /// verifier — APNs requires this.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kid: Option<String>,
    /// Content type.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cty: Option<String>,
}

impl JwtHeader {
    /// A header naming only `kid`, the common case (APNs and similar
    /// provider tokens).
    pub fn with_kid(kid: impl Into<String>) -> Self {
        Self {
            kid: Some(kid.into()),
            ..Self::default()
        }
    }
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn rules_serialize_in_the_shapes_the_kernel_stores() {
        let shapes = [
            (
                Rule::AtLeastOne(vec!["title".into(), "body".into()]),
                serde_json::json!({ "at_least_one": ["title", "body"] }),
            ),
            (
                Rule::Compare(CompareRule {
                    left: "cfp_closes".into(),
                    op: CompareOp::Lt,
                    right: "event_ends".into(),
                }),
                serde_json::json!({ "compare": { "left": "cfp_closes", "op": "lt", "right": "event_ends" } }),
            ),
            (
                Rule::RequiredWhen(RequiredWhenRule {
                    field: "other_detail".into(),
                    when: RuleCondition::equals("topic", "other"),
                }),
                serde_json::json!({ "required_when": { "field": "other_detail",
                    "when": { "field": "topic", "equals": "other" } } }),
            ),
            (
                Rule::RequiredWhen(RequiredWhenRule {
                    field: "vat".into(),
                    when: RuleCondition::not_empty("company"),
                }),
                serde_json::json!({ "required_when": { "field": "vat",
                    "when": { "field": "company", "not_empty": true } } }),
            ),
        ];
        for (rule, json) in shapes {
            assert_eq!(serde_json::to_value(&rule).unwrap(), json);
            assert_eq!(serde_json::from_value::<Rule>(json).unwrap(), rule);
        }
    }

    #[test]
    fn rule_anchors_rules_on_the_fields_settings() {
        let field = FieldDefinition::new("summary", FieldType::TextLong)
            .visible_when("kind", "long")
            .rule(Rule::AtLeastOne(vec!["summary".into(), "body".into()]))
            .rule(Rule::RequiredWhen(RequiredWhenRule {
                field: "summary".into(),
                when: RuleCondition::not_empty("teaser"),
            }));
        assert_eq!(
            field.settings["rules"],
            serde_json::json!([
                { "at_least_one": ["summary", "body"] },
                { "required_when": { "field": "summary", "when": { "field": "teaser", "not_empty": true } } }
            ])
        );
        assert!(
            field.visible_when_condition().is_some(),
            "other settings stay"
        );
    }

    #[test]
    fn required_when_all_anchors_a_list_of_conditions() {
        let field = FieldDefinition::new("alt", FieldType::Text { max_length: None })
            .rule(Rule::AtLeastOne(vec!["alt".into(), "title".into()]))
            .required_when_all(
                "alt",
                &[
                    RuleCondition::equals("decorative", ""),
                    RuleCondition::equals("status", "1"),
                ],
            );
        assert_eq!(
            field.settings["rules"],
            serde_json::json!([
                { "at_least_one": ["alt", "title"] },
                { "required_when": { "field": "alt", "when": [
                    { "field": "decorative", "equals": "" },
                    { "field": "status", "equals": "1" }
                ] } }
            ])
        );
    }

    #[test]
    fn a_request_without_headers_serializes_as_before() {
        let request = ApiRequest::new("cb", "GET", "/x", "u", false);
        let value = serde_json::to_value(&request).unwrap();
        assert!(value.get("headers").is_none(), "{value}");
    }

    /// Every `FieldType` kind, matched exhaustively. Inside this crate
    /// `#[non_exhaustive]` does not apply, so adding a variant stops this from
    /// compiling: the kernel matches `FieldType` with `_` arms (it has to, from
    /// another crate), and a new kind falls into them silently. Handle it in
    /// `trovato_kernel::content::field_value` (`form_text`, `parse`,
    /// `check_json`, `type_name`) and `content::form` (`widget`), then add it
    /// here.
    #[test]
    // `File` is deprecated and still a kind the kernel handles.
    #[allow(deprecated)]
    fn every_field_kind_is_handled_by_the_kernel() {
        fn handled(kind: &FieldType) {
            match kind {
                FieldType::Text { .. }
                | FieldType::TextLong
                | FieldType::Integer
                | FieldType::Float
                | FieldType::Boolean
                | FieldType::RecordReference(_)
                | FieldType::CategoryReference(_)
                | FieldType::File
                | FieldType::Date
                | FieldType::Email
                | FieldType::Compound { .. }
                | FieldType::Blocks
                | FieldType::PageBuilder
                | FieldType::Link
                | FieldType::List
                | FieldType::Telephone
                | FieldType::DateTime
                | FieldType::Media
                | FieldType::Plugin { .. } => {}
            }
        }
        handled(&FieldType::CategoryReference("topics".into()));
        handled(&FieldType::Link);
        handled(&FieldType::List);
        handled(&FieldType::Telephone);
        handled(&FieldType::DateTime);
        handled(&FieldType::Media);
        handled(&FieldType::Plugin {
            kind: "plugin:kind".into(),
        });
    }

    #[test]
    fn cron_input_round_trip() {
        let input = CronInput {
            timestamp: 1_700_000_000,
        };
        let json = serde_json::to_string(&input).unwrap();
        assert_eq!(json, r#"{"timestamp":1700000000}"#);

        let parsed: CronInput = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.timestamp, 1_700_000_000);
    }

    #[test]
    fn cron_input_deserializes_from_kernel_format() {
        // The kernel serializes CronInput directly; plugins must be able to parse it
        let kernel_json = r#"{"timestamp":1234567890}"#;
        let input: CronInput = serde_json::from_str(kernel_json).unwrap();
        assert_eq!(input.timestamp, 1_234_567_890);
    }

    // ---- HTTP types ----

    #[test]
    fn http_request_get_builder() {
        let req = HttpRequest::get("https://example.com/api")
            .header("Accept", "application/json")
            .timeout(5000);
        assert_eq!(req.method, "GET");
        assert_eq!(req.url, "https://example.com/api");
        assert_eq!(req.headers.get("Accept").unwrap(), "application/json");
        assert_eq!(req.timeout_ms, Some(5000));
        assert!(req.body.is_none());
    }

    #[test]
    fn http_request_post_builder() {
        let req = HttpRequest::post("https://example.com/api", r#"{"key":"value"}"#);
        assert_eq!(req.method, "POST");
        assert_eq!(req.body.as_deref(), Some(r#"{"key":"value"}"#));
    }

    #[test]
    fn http_request_serde_roundtrip() {
        let req = HttpRequest::get("https://example.com")
            .header("X-Custom", "test")
            .timeout(10000);
        let json = serde_json::to_string(&req).unwrap();
        let back: HttpRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(back.url, "https://example.com");
        assert_eq!(back.method, "GET");
        assert_eq!(back.headers.get("X-Custom").unwrap(), "test");
        assert_eq!(back.timeout_ms, Some(10000));
    }

    #[test]
    fn http_response_serde_roundtrip() {
        let resp = HttpResponse {
            status: 200,
            headers: HashMap::from([("content-type".to_string(), "application/json".to_string())]),
            body: r#"[{"id":1}]"#.to_string(),
        };
        let json = serde_json::to_string(&resp).unwrap();
        let back: HttpResponse = serde_json::from_str(&json).unwrap();
        assert_eq!(back.status, 200);
        assert_eq!(back.body, r#"[{"id":1}]"#);
    }

    #[test]
    fn http_request_default_method_is_get() {
        let json = r#"{"url":"https://example.com"}"#;
        let req: HttpRequest = serde_json::from_str(json).unwrap();
        assert_eq!(req.method, "GET");
    }

    // ---- AI types serde roundtrips ----

    #[test]
    fn ai_operation_type_serde_roundtrip() {
        let ops = [
            (AiOperationType::Chat, "\"chat\""),
            (AiOperationType::Embedding, "\"embedding\""),
            (AiOperationType::ImageGeneration, "\"image_generation\""),
            (AiOperationType::SpeechToText, "\"speech_to_text\""),
            (AiOperationType::TextToSpeech, "\"text_to_speech\""),
            (AiOperationType::Moderation, "\"moderation\""),
        ];
        for (op, expected_json) in ops {
            let json = serde_json::to_string(&op).unwrap();
            assert_eq!(json, expected_json, "serialize {op:?}");
            let back: AiOperationType = serde_json::from_str(&json).unwrap();
            assert_eq!(op, back);
        }
    }

    #[test]
    fn ai_request_serde_roundtrip() {
        let req = AiRequest::chat(vec![
            AiMessage::system("You are helpful."),
            AiMessage::user("Hello"),
        ])
        .with_model("gpt-4o")
        .with_options(
            AiRequestOptions::new()
                .with_max_tokens(200)
                .with_temperature(0.3),
        );
        let json = serde_json::to_string(&req).unwrap();
        let back: AiRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(back.operation, AiOperationType::Chat);
        assert_eq!(back.model.as_deref(), Some("gpt-4o"));
        assert_eq!(back.messages.len(), 2);
        assert_eq!(back.messages[0].role, "system");
        assert_eq!(back.options.max_tokens, Some(200));
    }

    #[test]
    fn ai_response_serde_roundtrip() {
        let mut resp = AiResponse::new(
            "Hello!".to_string(),
            "gpt-4o".to_string(),
            AiUsage::new(10, 5),
            234,
            Some("stop".to_string()),
        );
        // Default: no cost estimate (constructor leaves it None, and the field is
        // omitted from the JSON when None).
        assert_eq!(resp.cost_estimate, None);
        let json = serde_json::to_string(&resp).unwrap();
        assert!(
            !json.contains("cost_estimate"),
            "a None cost_estimate must be omitted from the JSON"
        );
        let back: AiResponse = serde_json::from_str(&json).unwrap();
        assert_eq!(back.content, "Hello!");
        assert_eq!(back.usage.total_tokens, 15);
        assert_eq!(back.finish_reason.as_deref(), Some("stop"));
        assert_eq!(back.cost_estimate, None);

        // A populated cost estimate (G-COST-OPAQUE) round-trips.
        resp.cost_estimate = Some(0.0125);
        let json = serde_json::to_string(&resp).unwrap();
        let back: AiResponse = serde_json::from_str(&json).unwrap();
        assert_eq!(back.cost_estimate, Some(0.0125));
    }

    #[test]
    fn ai_request_options_default_is_empty() {
        let opts = AiRequestOptions::default();
        let json = serde_json::to_string(&opts).unwrap();
        assert_eq!(json, "{}");
    }

    #[test]
    fn ai_message_constructors() {
        let sys = AiMessage::system("sys");
        assert_eq!(sys.role, "system");
        assert_eq!(sys.content, "sys");

        let user = AiMessage::user("usr");
        assert_eq!(user.role, "user");

        let asst = AiMessage::assistant("asst");
        assert_eq!(asst.role, "assistant");
    }

    // ---- Item language field ----

    #[test]
    fn item_language_round_trip() {
        // Kernel sends language as a string — SDK receives as Option<String>
        let kernel_json = r#"{
            "id": "01234567-89ab-cdef-0123-456789abcdef",
            "type": "blog",
            "title": "Test",
            "fields": {},
            "status": 1,
            "author_id": "01234567-89ab-cdef-0123-456789abcdef",
            "stage_id": "0193a5a0-0000-7000-8000-000000000001",
            "created": 1700000000,
            "changed": 1700000000,
            "language": "de"
        }"#;
        let item: Item = serde_json::from_str(kernel_json).unwrap();
        assert_eq!(item.language, Some("de".to_string()));

        // Round-trip back to JSON includes language
        let json = serde_json::to_string(&item).unwrap();
        assert!(json.contains(r#""language":"de""#));
    }

    #[test]
    fn item_missing_language_defaults_to_none() {
        // Old kernel data without language field — backward compatible
        let old_json = r#"{
            "id": "01234567-89ab-cdef-0123-456789abcdef",
            "type": "blog",
            "title": "Old Item",
            "fields": {},
            "status": 1,
            "author_id": "01234567-89ab-cdef-0123-456789abcdef",
            "stage_id": "0193a5a0-0000-7000-8000-000000000001",
            "created": 1700000000,
            "changed": 1700000000
        }"#;
        let item: Item = serde_json::from_str(old_json).unwrap();
        assert_eq!(item.language, None);
    }

    // ---- SDK Backward Compatibility (Story 48.5) ----
    //
    // These tests verify that JSON payloads serialized by an older version
    // of the SDK (without new fields) can still be deserialized by the
    // current SDK. This is the contract that lets compiled WASM plugins
    // continue working without recompilation.

    #[test]
    fn backward_compat_item_without_new_fields() {
        // Simulates an old plugin binary that doesn't know about
        // `language` — the field should default to None.
        let old_json = r#"{
            "id": "01234567-89ab-cdef-0123-456789abcdef",
            "type": "conference",
            "title": "RustConf",
            "fields": {"field_city": "Portland"},
            "status": 1,
            "author_id": "01234567-89ab-cdef-0123-456789abcdef",
            "stage_id": "0193a5a0-0000-7000-8000-000000000001",
            "created": 1700000000,
            "changed": 1700000000
        }"#;
        let item: Item = serde_json::from_str(old_json).unwrap();
        assert_eq!(
            item.language, None,
            "missing language should default to None"
        );
        assert_eq!(item.item_type, "conference");
        assert_eq!(item.title, "RustConf");
    }

    #[test]
    fn backward_compat_item_with_new_fields() {
        // Simulates the kernel sending an Item with all new fields to a
        // plugin. The plugin should be able to deserialize it even if
        // the plugin's struct doesn't have these fields (serde ignores
        // unknown fields by default).
        let new_json = r#"{
            "id": "01234567-89ab-cdef-0123-456789abcdef",
            "type": "blog",
            "title": "Test",
            "fields": {},
            "status": 1,
            "author_id": "01234567-89ab-cdef-0123-456789abcdef",
            "stage_id": "0193a5a0-0000-7000-8000-000000000001",
            "created": 1700000000,
            "changed": 1700000000,
            "language": "de",
            "unknown_future_field": "should be ignored"
        }"#;
        let item: Item = serde_json::from_str(new_json).unwrap();
        assert_eq!(item.language, Some("de".to_string()));
        // unknown_future_field is silently ignored — no deny_unknown_fields
    }

    #[test]
    fn backward_compat_field_definition_without_personal_data() {
        // Old FieldDefinition JSON without `personal_data` — defaults to false.
        let old_json = r#"{
            "field_name": "body",
            "field_type": "TextLong",
            "label": "Body",
            "required": true,
            "cardinality": 1,
            "settings": {}
        }"#;
        let def: FieldDefinition = serde_json::from_str(old_json).unwrap();
        assert!(
            !def.personal_data,
            "missing personal_data should default to false"
        );
        assert!(def.required);
    }

    #[test]
    fn backward_compat_field_definition_with_personal_data() {
        let new_json = r#"{
            "field_name": "email",
            "field_type": "Email",
            "label": "Email Address",
            "required": false,
            "cardinality": 1,
            "settings": {},
            "personal_data": true
        }"#;
        let def: FieldDefinition = serde_json::from_str(new_json).unwrap();
        assert!(def.personal_data);
    }

    #[test]
    fn backward_compat_admin_nav_definition_without_keywords() {
        // Old AdminNavDefinition JSON without `keywords` deserializes with an
        // empty list, so a plugin built against an older SDK still loads.
        let old_json = r#"{
            "section": "Structure",
            "label": "Groups",
            "href": "/admin/groups",
            "permission": "administer groups"
        }"#;
        let def: AdminNavDefinition = serde_json::from_str(old_json).unwrap();
        assert!(def.keywords.is_empty());
    }

    #[test]
    fn admin_nav_definition_with_keywords_round_trips() {
        let def =
            AdminNavDefinition::new("Structure", "Groups", "/admin/groups", "administer groups")
                .with_keywords(["teams", "cohorts"]);
        let json = serde_json::to_string(&def).unwrap();
        let back: AdminNavDefinition = serde_json::from_str(&json).unwrap();
        assert_eq!(
            back.keywords,
            vec!["teams".to_string(), "cohorts".to_string()]
        );
    }

    #[test]
    fn no_deny_unknown_fields_on_item() {
        // Verify Item does not use #[serde(deny_unknown_fields)] which
        // would break backward compatibility when the kernel adds fields.
        let json_with_extras = r#"{
            "id": "01234567-89ab-cdef-0123-456789abcdef",
            "type": "page",
            "title": "Test",
            "fields": {},
            "status": 1,
            "author_id": "01234567-89ab-cdef-0123-456789abcdef",
            "stage_id": "0193a5a0-0000-7000-8000-000000000001",
            "created": 0,
            "changed": 0,
            "completely_new_field_from_future": 42,
            "another_future_field": {"nested": true}
        }"#;
        // This must not panic — unknown fields are silently ignored.
        let result: Result<Item, _> = serde_json::from_str(json_with_extras);
        assert!(
            result.is_ok(),
            "Item must accept unknown fields: {result:?}"
        );
    }

    #[test]
    fn no_deny_unknown_fields_on_field_definition() {
        let json_with_extras = r#"{
            "field_name": "test",
            "field_type": "TextLong",
            "label": "Test",
            "required": false,
            "cardinality": 1,
            "settings": {},
            "future_retention_policy": "archive",
            "future_ai_enrichment": true
        }"#;
        let result: Result<FieldDefinition, _> = serde_json::from_str(json_with_extras);
        assert!(
            result.is_ok(),
            "FieldDefinition must accept unknown fields: {result:?}"
        );
    }

    // ---- Field-access batch contract (FR-8 Story 3.1, freeze-relevant) ----

    #[test]
    fn field_access_batch_input_matches_frozen_schema() {
        // The exact frozen wire shape from design §2.2 must round-trip.
        let input = FieldAccessBatchInput {
            user: FieldAccessUser {
                user_id: Uuid::nil(),
                authenticated: true,
                permissions: vec!["access content".to_string()],
            },
            item_type: "article".to_string(),
            operation: "view".to_string(),
            fields: vec!["ssn".to_string(), "salary".to_string()],
            item: None,
        };
        let json = serde_json::to_string(&input).unwrap();
        // Nested user object, top-level item_type/operation/fields.
        assert!(json.contains(r#""user":{"#), "user must nest: {json}");
        assert!(json.contains(r#""item_type":"article""#), "{json}");
        assert!(json.contains(r#""operation":"view""#), "{json}");
        assert!(json.contains(r#""fields":["ssn","salary"]"#), "{json}");
        let back: FieldAccessBatchInput = serde_json::from_str(&json).unwrap();
        assert_eq!(back, input);
    }

    #[test]
    fn the_item_block_is_additive() {
        // What a plugin built before the block parses: the input without it.
        #[derive(Deserialize)]
        #[allow(dead_code)]
        struct Old {
            user: FieldAccessUser,
            item_type: String,
            operation: String,
            fields: Vec<String>,
        }
        let mut input = FieldAccessBatchInput {
            user: FieldAccessUser {
                user_id: Uuid::nil(),
                authenticated: true,
                permissions: vec![],
            },
            item_type: "trip_day".to_string(),
            operation: "view".to_string(),
            fields: vec!["private_note".to_string()],
            item: None,
        };
        let without = serde_json::to_string(&input).unwrap();
        assert!(!without.contains("\"item\""), "{without}");
        let back: FieldAccessBatchInput = serde_json::from_str(&without).unwrap();
        assert_eq!(back.item, None);
        input.item = Some(FieldAccessItem {
            groups: vec![FieldAccessGroup {
                group_id: Uuid::nil(),
                group_type: "trip".to_string(),
                relation: "content".to_string(),
                member: true,
                roles: vec!["crew".to_string()],
            }],
        });
        let with = serde_json::to_string(&input).unwrap();
        let old: Old = serde_json::from_str(&with).unwrap();
        assert_eq!(old.item_type, "trip_day");
        let back: FieldAccessBatchInput = serde_json::from_str(&with).unwrap();
        assert_eq!(back, input);
    }

    #[test]
    fn field_access_batch_result_matches_frozen_schema() {
        let mut decisions = HashMap::new();
        decisions.insert("ssn".to_string(), FieldAccessResult::Deny);
        decisions.insert("salary".to_string(), FieldAccessResult::Allow);
        decisions.insert("notes".to_string(), FieldAccessResult::NoOpinion);
        let result = FieldAccessBatchResult { decisions };
        let json = serde_json::to_string(&result).unwrap();
        // Tri-state values serialize with their frozen names.
        assert!(json.contains(r#""ssn":"Deny""#), "{json}");
        assert!(json.contains(r#""salary":"Allow""#), "{json}");
        assert!(json.contains(r#""notes":"NoOpinion""#), "{json}");
        let back: FieldAccessBatchResult = serde_json::from_str(&json).unwrap();
        assert_eq!(back, result);
    }

    #[test]
    fn field_access_result_absent_field_is_noopinion_by_omission() {
        // A plugin need only speak to fields it has an opinion on; the kernel
        // treats an omitted field as NoOpinion. Prove a sparse map round-trips.
        let json = r#"{"decisions":{"ssn":"Deny"}}"#;
        let result: FieldAccessBatchResult = serde_json::from_str(json).unwrap();
        assert_eq!(result.decisions.get("ssn"), Some(&FieldAccessResult::Deny));
        assert!(!result.decisions.contains_key("salary"));
    }

    #[test]
    fn field_access_user_anonymous_defaults() {
        // Anonymous viewer: only user_id present; authenticated/permissions default.
        let json = r#"{"user_id":"00000000-0000-0000-0000-000000000000"}"#;
        let user: FieldAccessUser = serde_json::from_str(json).unwrap();
        assert!(!user.authenticated);
        assert!(user.permissions.is_empty());
    }

    // -------------------------------------------------------------------------
    // AI Assistant contract (0.102)
    // -------------------------------------------------------------------------

    #[test]
    fn assistant_scope_round_trips_with_its_frozen_field_names() {
        let scope = AssistantScope::new(
            "test_widget",
            "Test widget",
            "configure test widget",
            AssistantIdKind::String,
        )
        .description("Configure a widget")
        .prompt("You configure a test widget.")
        .suggestions(["What colour is it?"])
        .tool("widgets_read")
        .tool("widgets_set_color");

        let json = serde_json::to_string(&scope).unwrap();
        assert!(json.contains(r#""id_kind":"string""#), "{json}");
        assert!(
            json.contains(r#""tools":["widgets_read","widgets_set_color"]"#),
            "{json}"
        );
        let back: AssistantScope = serde_json::from_str(&json).unwrap();
        assert_eq!(back.name, "test_widget");
        assert_eq!(back.tools, ["widgets_read", "widgets_set_color"]);
    }

    #[test]
    fn assistant_scope_omitted_collections_default_to_empty() {
        // A plugin that declares only the required fields must deserialize: the
        // kernel parses whatever the tap returned, and a scope with no tools is
        // a legitimate read-only scope.
        let json = r#"{"name":"s","label":"S","description":"","permission":"p",
                       "id_kind":"none","prompt":"x"}"#;
        let scope: AssistantScope = serde_json::from_str(json).unwrap();
        assert!(scope.tools.is_empty());
        assert!(scope.suggestions.is_empty());
        assert!(scope.item_types.is_empty());
    }

    #[test]
    fn assistant_id_kind_and_mode_use_snake_case_on_the_wire() {
        assert_eq!(
            serde_json::to_string(&AssistantIdKind::Item).unwrap(),
            r#""item""#
        );
        assert_eq!(
            serde_json::to_string(&AssistantIdKind::None).unwrap(),
            r#""none""#
        );
    }

    #[test]
    fn assistant_context_builds_its_links() {
        let ctx = AssistantContext::new("Widget 7", "Widget 7 has color teal.")
            .link("View widget", "/widget/7");
        let json = serde_json::to_string(&ctx).unwrap();
        let back: AssistantContext = serde_json::from_str(&json).unwrap();
        assert_eq!(back.links.len(), 1);
        assert_eq!(back.links[0].url, "/widget/7");

        // Links are optional on the wire.
        let bare: AssistantContext =
            serde_json::from_str(r#"{"title":"t","snapshot":"s"}"#).unwrap();
        assert!(bare.links.is_empty());
    }
}

/// One result of [`crate::host::search_items`] (B257).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchHit {
    /// The item's id.
    pub id: String,
    /// The item's content type.
    #[serde(rename = "type")]
    pub item_type: String,
    /// The item's title.
    pub title: String,
    /// A highlighted excerpt: **HTML** in which the text is escaped and each
    /// match is wrapped in `<mark>`. `None` when the user may not see the
    /// item's body.
    pub excerpt: Option<String>,
}

/// A page of [`SearchHit`]s and the total, counted after access filtering.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SearchHits {
    /// This page, in the order asked for.
    pub items: Vec<SearchHit>,
    /// Every result the user may see, across all pages.
    pub total: i64,
}

// ---- Provider slot `text.translate` (`tap_slot_text_translate`, B319) --------
//
// A plugin the operator chose for the `text.translate` slot receives one batch
// of an editor's texts per call and answers with the same number of
// translations, in the same order.
//
//   #[plugin_tap]
//   pub fn tap_slot_text_translate(request: TextTranslateRequest) -> TextTranslateResponse { … }
//
// The built in provider (the site's AI provider) is held to the same contract.

/// Wire version of the `text.translate` request.
pub const TEXT_TRANSLATE_REQUEST_VERSION: u32 = 1;

/// The most texts one `text.translate` request holds.
pub const TEXT_TRANSLATE_MAX_TEXTS: usize = 50;

/// The most bytes of text one `text.translate` request holds, summed over its
/// texts. A larger item is sent in several requests.
pub const TEXT_TRANSLATE_MAX_BYTES: usize = 128 * 1024;

/// One text of a [`TextTranslateRequest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextTranslateText {
    /// The text to translate.
    pub text: String,
    /// `plain` or `html`. In `html` the tags and attributes stay exactly as
    /// given and only the text between them is translated.
    pub format: String,
}

/// Input to `tap_slot_text_translate`: a batch of texts, all from one item the
/// editor may see.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextTranslateRequest {
    /// Wire version, `1`.
    pub v: u32,
    /// Language code the texts are written in.
    pub source: String,
    /// Language code to translate into.
    pub target: String,
    /// The texts, in order; at most 50 and 128 KiB in all.
    pub texts: Vec<TextTranslateText>,
}

/// Output of `tap_slot_text_translate`, discriminated by `result`.
///
/// `translated` carries exactly one string per requested text, in the same
/// order. Any other length is treated as a failure: the kernel never fills a
/// form from part of an answer. Nothing is saved on a failure; the editor sees
/// an error and tries again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum TextTranslateResponse {
    /// The translated texts.
    Translated {
        /// One translation per requested text, in order.
        texts: Vec<String>,
    },
    /// The provider could not translate.
    Error {
        /// What went wrong, for the log; the editor sees a generic message.
        message: String,
    },
}

// ---- Provider slot `form.human_check` (`tap_slot_form_human_check`, B317a) ---
//
// A plugin the operator chose for the `form.human_check` slot describes the
// challenge a marked form shows an anonymous visitor, and verifies the token
// the challenge posts back. One tap, two operations:
//
//   #[plugin_tap]
//   pub fn tap_slot_form_human_check(request: HumanCheckRequest) -> serde_json::Value {
//       match request {
//           HumanCheckRequest::Describe { .. } => serde_json::to_value(description()),
//           HumanCheckRequest::Verify { token, .. } => serde_json::to_value(verdict(&token)),
//       }
//       .unwrap_or_default()
//   }
//
// The description is data the kernel validates; no markup of the plugin's
// reaches the page. A description the kernel refuses, and any answer to
// `verify` other than `pass`, refuses the submission.

/// Wire version of the `form.human_check` request.
pub const HUMAN_CHECK_REQUEST_VERSION: u32 = 1;

/// Input to `tap_slot_form_human_check`, discriminated by `op`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum HumanCheckRequest {
    /// Describe the widget: answer a [`HumanCheckDescription`].
    Describe {
        /// Wire version, `1`.
        v: u32,
    },
    /// Verify a token: answer a [`HumanCheckVerdict`].
    Verify {
        /// Wire version, `1`.
        v: u32,
        /// What the visitor's browser posted in the described `token_field`.
        token: String,
        /// The visitor's address, as the kernel resolved it.
        client_address: String,
        /// The form being submitted.
        form_id: String,
    },
}

/// The answer to `describe`: the widget a marked form shows.
///
/// The kernel refuses the whole description, and every marked form then
/// refuses its submissions, unless: `script` is one `https://` URL;
/// `element.tag` is `div` and its attributes are `class` and `data-*` only;
/// `token_field` is 1 to 64 of `[A-Za-z0-9_-]` and does not start with `_`;
/// and every CSP source is a bare `https://host[:port]` origin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HumanCheckDescription {
    /// The challenge script, loaded `async defer`, without an integrity hash.
    pub script: String,
    /// The element the script fills.
    pub element: HumanCheckElement,
    /// The posted field the script writes the token into.
    pub token_field: String,
    /// The sources the page's policy must allow.
    pub csp: HumanCheckCsp,
}

/// The element of a [`HumanCheckDescription`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HumanCheckElement {
    /// Always `div`.
    pub tag: String,
    /// `class` and `data-*` attributes only.
    #[serde(default)]
    pub attributes: std::collections::BTreeMap<String, String>,
}

/// The policy sources of a [`HumanCheckDescription`]: bare `https` origins.
/// They are added once, when the server starts; a provider whose sources
/// change needs a restart.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HumanCheckCsp {
    /// Added to `script-src`.
    #[serde(default)]
    pub script_src: Vec<String>,
    /// Added to `frame-src`.
    #[serde(default)]
    pub frame_src: Vec<String>,
    /// Added to `connect-src`.
    #[serde(default)]
    pub connect_src: Vec<String>,
}

/// The answer to `verify`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HumanCheckVerdict {
    /// What the provider decided.
    pub result: HumanCheckResult,
    /// For `fail`, the words shown beside the widget (shortened and escaped
    /// by the kernel); for `error`, a note for the log.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// What a provider decided about a token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HumanCheckResult {
    /// A human: the submission goes on.
    Pass,
    /// Not shown to be a human: refused with the provider's message.
    Fail,
    /// The provider could not tell: refused, and the visitor is asked to try
    /// again.
    Error,
}
