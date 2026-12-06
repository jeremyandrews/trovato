//! What the extractor did not carry over, with counts.
//!
//! Nothing is dropped silently: every field, permission, filter or config
//! object the extractor does not map lands here, grouped by kind and reason,
//! each group with the exact things it concerns. The report holds no
//! timestamps and sorts everything, so a rerun writes identical bytes.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use serde::Serialize;

/// One group of things the extractor left out or changed.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Entry {
    /// A stable slug for what kind of thing it is, e.g. `field_type_unmapped`.
    pub kind: String,
    /// Why, in words.
    pub reason: String,
    /// How many things (`subjects.len()`).
    pub count: usize,
    /// The things, sorted: `node.article.field_x`, a role id, a format id.
    pub subjects: Vec<String>,
}

/// The report, as written to `report.json`.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Report {
    /// The site key the ids were derived from.
    pub site_key: String,
    /// What was written, by kind: `item_types`, `fields`, `categories`, `roles`,
    /// `text_formats`.
    pub mapped: BTreeMap<String, usize>,
    /// Things not mapped.
    pub unmapped: Vec<Entry>,
    /// Things mapped with a caveat, e.g. a decimal field stored as float.
    pub notes: Vec<Entry>,
}

/// Collects entries while the extractor runs.
#[derive(Debug, Default)]
pub struct ReportBuilder {
    mapped: BTreeMap<String, usize>,
    unmapped: BTreeMap<(String, String), BTreeSet<String>>,
    notes: BTreeMap<(String, String), BTreeSet<String>>,
}

impl ReportBuilder {
    /// Count one more thing written under `kind`.
    pub fn mapped(&mut self, kind: &str) {
        *self.mapped.entry(kind.to_string()).or_default() += 1;
    }

    /// Record something left out.
    pub fn unmapped(&mut self, kind: &str, reason: &str, subject: &str) {
        self.unmapped
            .entry((kind.to_string(), reason.to_string()))
            .or_default()
            .insert(subject.to_string());
    }

    /// Record something mapped with a caveat.
    pub fn note(&mut self, kind: &str, reason: &str, subject: &str) {
        self.notes
            .entry((kind.to_string(), reason.to_string()))
            .or_default()
            .insert(subject.to_string());
    }

    /// Finish into a [`Report`].
    pub fn build(self, site_key: &str) -> Report {
        let entries = |map: BTreeMap<(String, String), BTreeSet<String>>| {
            map.into_iter()
                .map(|((kind, reason), subjects)| Entry {
                    kind,
                    reason,
                    count: subjects.len(),
                    subjects: subjects.into_iter().collect(),
                })
                .collect::<Vec<_>>()
        };
        let mut mapped = self.mapped;
        for kind in [
            "item_types",
            "fields",
            "categories",
            "roles",
            "text_formats",
        ] {
            mapped.entry(kind.to_string()).or_insert(0);
        }
        Report {
            site_key: site_key.to_string(),
            mapped,
            unmapped: entries(self.unmapped),
            notes: entries(self.notes),
        }
    }
}

impl Report {
    /// The report as pretty JSON, ending in a newline.
    pub fn to_json(&self) -> String {
        let mut text = serde_json::to_string_pretty(self).unwrap_or_default();
        text.push('\n');
        text
    }

    /// The report as Markdown.
    pub fn to_markdown(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "# Drupal extract report\n");
        let _ = writeln!(out, "Site key: `{}`\n", self.site_key);
        let _ = writeln!(out, "## Written\n");
        for (kind, count) in &self.mapped {
            let _ = writeln!(out, "- {kind}: {count}");
        }
        for (title, entries) in [("Not mapped", &self.unmapped), ("Notes", &self.notes)] {
            let _ = writeln!(out, "\n## {title}\n");
            if entries.is_empty() {
                let _ = writeln!(out, "Nothing.");
            }
            for entry in entries {
                let _ = writeln!(
                    out,
                    "### {}: {} ({})\n",
                    entry.kind, entry.reason, entry.count
                );
                for subject in &entry.subjects {
                    let _ = writeln!(out, "- `{subject}`");
                }
                let _ = writeln!(out);
            }
        }
        out
    }
}
