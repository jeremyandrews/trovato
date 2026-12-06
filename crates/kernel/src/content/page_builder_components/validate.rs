//! Validation of a saved page's component props against their definitions.
//!
//! Every check here is server side and runs on every write path that goes
//! through `ItemService`, so an editor that skips the browser's checks, or a
//! client that posts JSON directly, meets the same rules.

use serde::Serialize;

use super::schema::FieldDefinition;

/// One refused value, located well enough for an editor to point at it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FieldError {
    /// Where the component is in the page: `content[2]`, or
    /// `content[1].zones.zone-0[0]` for a child; `root` for a page root field.
    pub location: String,
    /// The component's type name; empty for a page root field.
    pub component: String,
    /// The field, with list positions: `title`, `cards[1].link`.
    pub field: String,
    /// What is wrong, in a sentence.
    pub message: String,
}

impl std::fmt::Display for FieldError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // A page root error names no component: `root: footer_mode: ...`.
        if self.component.is_empty() {
            let mut parts: Vec<&str> = Vec::new();
            for part in [&self.location, &self.field] {
                if !part.is_empty() {
                    parts.push(part);
                }
            }
            parts.push(&self.message);
            return write!(f, "{}", parts.join(": "));
        }
        if self.field.is_empty() {
            write!(
                f,
                "{} ({}): {}",
                self.location, self.component, self.message
            )
        } else {
            write!(
                f,
                "{} ({}): {}: {}",
                self.location, self.component, self.field, self.message
            )
        }
    }
}

pub use crate::settings_schema::validate::{is_gather_id, is_safe_url};
use crate::settings_schema::validate::{Issues, ValidationContext};

/// Accumulates errors for one component.
pub(super) struct Checker<'a> {
    /// Where the component is.
    pub location: &'a str,
    /// Its type name.
    pub component: &'a str,
    /// Errors so far, for the whole page.
    pub errors: &'a mut Vec<FieldError>,
}

impl Checker<'_> {
    fn push(&mut self, field: &str, message: impl Into<String>) {
        self.errors.push(FieldError {
            location: self.location.to_string(),
            component: self.component.to_string(),
            field: field.to_string(),
            message: message.into(),
        });
    }

    /// Check every declared field of `props` (an object, or `null`), with
    /// the settings schema's value checks (`settings_schema::validate`).
    ///
    /// Props the definition does not declare are left alone: the editor adds
    /// `id`, and a page saved by an older editor may carry keys no field
    /// declares any more. Neither reaches the template, which receives
    /// declared fields only.
    pub fn check_props(
        &mut self,
        fields: &[FieldDefinition],
        props: &serde_json::Value,
        prefix: &str,
    ) {
        let mut issues = Issues::new();
        crate::settings_schema::validate::check_props(
            fields,
            props,
            prefix,
            &ValidationContext::default(),
            &mut issues,
        );
        for (field, message) in issues {
            self.push(&field, message);
        }
    }
}
