//! B411 test fixture: a plugin that decides item access from the item itself.
//!
//! It answers `tap_item_access` only about items of its own test types, so
//! loading it changes nothing for any other type:
//!
//! - [`PLAIN_TYPE`]: a plain `Grant` for every operation, to everyone asked.
//! - [`UNPUBLISHED_TYPE`]: the explicit unpublished grant for every
//!   operation, to everyone asked, unless the input carries a field: none is
//!   declared for this type, so one arriving means the kernel sent a field
//!   the plugin did not ask for, and the fixture denies.
//! - [`DENY_TYPE`]: `Deny` on `view`, published or not.
//! - [`FIELDS_TYPE`]: decided from `status` and the declared
//!   `field_audience`. Any other field in the input denies. Unpublished with
//!   audience `open`: the explicit unpublished grant. Published with audience
//!   `draft_only`: `Deny`. Anything else, or no status at all: no opinion.
//!
//! Its input and answer are its own types, written to the wire format the
//! kernel uses, so the fixture builds against an SDK that does not yet name
//! the fields or the variant it reads and returns.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use trovato_sdk::prelude::*;

/// Plain `Grant` for everything.
pub const PLAIN_TYPE: &str = "test_b411_plain";

/// The explicit unpublished grant for everything.
pub const UNPUBLISHED_TYPE: &str = "test_b411_unpub";

/// `Deny` on view.
pub const DENY_TYPE: &str = "test_b411_deny";

/// Decided from the status and the declared field.
pub const FIELDS_TYPE: &str = "test_b411_fields";

/// The part of the kernel's access input this fixture reads.
#[derive(Debug, Deserialize)]
pub struct Input {
    /// The item's type.
    pub item_type: String,
    /// The operation asked for.
    pub operation: String,
    /// The item's status, `1` published.
    #[serde(default)]
    pub status: Option<i16>,
    /// The declared fields with their stored values.
    #[serde(default)]
    pub fields: BTreeMap<String, serde_json::Value>,
}

/// The fixture's answer, serialized as the kernel reads an access result.
#[derive(Debug, Serialize)]
pub enum Answer {
    /// Grant, counting only for a published item.
    Grant,
    /// Grant, published or not.
    GrantUnpublished,
    /// Deny.
    Deny,
    /// No opinion.
    Neutral,
}

/// The fixture's rule, as documented on the module.
pub fn decide(input: &Input) -> Answer {
    match input.item_type.as_str() {
        PLAIN_TYPE => Answer::Grant,
        UNPUBLISHED_TYPE if input.fields.is_empty() => Answer::GrantUnpublished,
        UNPUBLISHED_TYPE => Answer::Deny,
        DENY_TYPE if input.operation == "view" => Answer::Deny,
        FIELDS_TYPE => {
            if input.fields.keys().any(|k| k != "field_audience") {
                return Answer::Deny;
            }
            let audience = input.fields.get("field_audience").and_then(|v| v.as_str());
            match (input.status, audience) {
                (Some(1), Some("draft_only")) => Answer::Deny,
                (Some(status), Some("open")) if status != 1 => Answer::GrantUnpublished,
                _ => Answer::Neutral,
            }
        }
        _ => Answer::Neutral,
    }
}

#[plugin_tap]
pub fn tap_item_access(input: Input) -> Answer {
    decide(&input)
}
