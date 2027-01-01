//! Upload size limits: the sizes a process and a site accept.
//!
//! Three layers, each only able to lower what the one above allows:
//!
//! 1. The ceiling: `UPLOAD_MAX_FILE_SIZE`, set by the operator, 10 MiB unless
//!    set, never above [`MAX_UPLOAD_CEILING`]. The largest upload the process
//!    reads at all; an upload is held in memory.
//! 2. The site's limits, the `upload_limits` setting an administrator edits on
//!    `/admin/config/media`: a site wide limit, one per file type group and one
//!    per role.
//! 3. The one rule that combines them, [`UploadLimits::limit_for`], which
//!    [`super::FileService::upload_limit`] applies to an uploader and a type.
//!
//! Sizes are written and read as bytes or with a `KiB`, `MiB` or `GiB` suffix
//! ([`parse_size`], [`format_size`]).

use std::collections::BTreeMap;

use serde_json::{Value, json};

/// The ceiling when `UPLOAD_MAX_FILE_SIZE` is not set: 10 MiB.
pub const DEFAULT_UPLOAD_MAX_FILE_SIZE: u64 = 10 * 1024 * 1024;

/// The largest ceiling the process starts with: 1 GiB. An upload is held in
/// memory, so a larger ceiling is refused at startup rather than trusted.
pub const MAX_UPLOAD_CEILING: u64 = 1024 * 1024 * 1024;

/// What a multipart body may hold beyond the file itself: boundaries, part
/// headers and the small fields of a form.
pub const UPLOAD_BODY_OVERHEAD: u64 = 64 * 1024;

/// The environment variable that sets the ceiling.
pub const UPLOAD_CEILING_VARIABLE: &str = "UPLOAD_MAX_FILE_SIZE";

/// The `site_config` key holding the site's limits.
pub const UPLOAD_LIMITS_KEY: &str = "upload_limits";

/// The file type groups a limit can be set for, and their names on the admin
/// page. Every allowed type belongs to one ([`super::MIME_TYPE_GROUPS`]).
pub const TYPE_GROUPS: [(&str, &str); 4] = [
    ("image", "Images"),
    ("document", "Documents"),
    ("archive", "Archives"),
    ("text", "Text files"),
];

/// The request body limit for a ceiling: the ceiling plus the multipart
/// overhead, so a file at the ceiling reaches the size check that answers.
pub fn body_limit_for(ceiling: u64) -> usize {
    usize::try_from(ceiling.saturating_add(UPLOAD_BODY_OVERHEAD)).unwrap_or(usize::MAX)
}

/// Parse a size: a whole number of bytes, or a number with a `KiB`, `MiB` or
/// `GiB` suffix (any case, a space allowed before it). Zero is refused.
pub fn parse_size(text: &str) -> Result<u64, String> {
    let text = text.trim();
    let split = text
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(text.len());
    let (digits, suffix) = text.split_at(split);
    let number: u64 = digits.parse().map_err(|_| {
        format!(
            "'{text}' is not a size: use bytes, or a number with KiB, MiB or GiB, such as 25 MiB"
        )
    })?;
    let unit: u64 = match suffix.trim().to_ascii_lowercase().as_str() {
        "" | "b" | "bytes" => 1,
        "kib" => 1024,
        "mib" => 1024 * 1024,
        "gib" => 1024 * 1024 * 1024,
        _ => {
            return Err(format!(
                "'{text}' is not a size: the unit must be KiB, MiB or GiB, such as 25 MiB"
            ));
        }
    };
    let bytes = number
        .checked_mul(unit)
        .ok_or_else(|| format!("'{text}' is too large"))?;
    if bytes == 0 {
        return Err("a size must be more than zero".to_string());
    }
    Ok(bytes)
}

/// A size as people write it: `25 MiB` when it is a whole number of
/// mebibytes (or gibibytes, kibibytes), otherwise bytes (`2000 bytes`).
pub fn format_size(bytes: u64) -> String {
    for (unit, name) in [
        (1024 * 1024 * 1024, "GiB"),
        (1024 * 1024, "MiB"),
        (1024, "KiB"),
    ] {
        if bytes >= unit && bytes.is_multiple_of(unit) {
            return format!("{} {name}", bytes / unit);
        }
    }
    format!("{bytes} bytes")
}

/// The limits an administrator set. An absent or null entry sets no limit
/// lower than the ceiling.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UploadLimits {
    /// The site wide limit.
    pub default: Option<u64>,
    /// By type group (`image`, `document`, `archive`, `text`).
    pub types: BTreeMap<String, Option<u64>>,
    /// By role machine name.
    pub roles: BTreeMap<String, Option<u64>>,
}

impl UploadLimits {
    /// Read the `upload_limits` setting. Anything that is not a positive whole
    /// number counts as no limit, so a hand edited row never fails an upload.
    pub fn from_value(value: &Value) -> Self {
        let size = |v: &Value| v.as_u64().filter(|n| *n > 0);
        let map = |key: &str| -> BTreeMap<String, Option<u64>> {
            value
                .get(key)
                .and_then(Value::as_object)
                .map(|o| o.iter().map(|(k, v)| (k.clone(), size(v))).collect())
                .unwrap_or_default()
        };
        Self {
            default: value.get("default").and_then(size),
            types: map("types"),
            roles: map("roles"),
        }
    }

    /// Whether no entry sets a limit, so a lookup needs no role.
    pub fn sets_nothing(&self) -> bool {
        self.default.is_none()
            && self.types.values().all(Option::is_none)
            && self.roles.values().all(Option::is_none)
    }

    /// The setting as stored.
    pub fn to_value(&self) -> Value {
        json!({ "default": self.default, "types": self.types, "roles": self.roles })
    }

    /// The largest upload `role_names` may make of a file in `group`, under
    /// `ceiling`: the largest limit among the roles that have one, or the site
    /// wide limit when none does, capped by the group's limit and the ceiling.
    pub fn limit_for(&self, role_names: &[String], group: Option<&str>, ceiling: u64) -> u64 {
        let by_role = role_names
            .iter()
            .filter_map(|name| self.roles.get(name).copied().flatten())
            .max();
        let mut limit = by_role.or(self.default).unwrap_or(ceiling);
        if let Some(type_limit) = group.and_then(|g| self.types.get(g).copied().flatten()) {
            limit = limit.min(type_limit);
        }
        limit.min(ceiling)
    }
}

/// What one uploader may upload, as a form shows it
/// ([`super::FileService::upload_limit_summary`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadLimitSummary {
    /// The limit for a file of a type no type limit caps.
    pub max: u64,
    /// The lower limit of each MIME type a type group limit caps below `max`.
    pub by_mime: BTreeMap<String, u64>,
}

impl UploadLimitSummary {
    /// `max` as people read it (`25 MiB`).
    pub fn max_text(&self) -> String {
        format_size(self.max)
    }

    /// The largest file of a type `takes` answers for, of those that may be
    /// uploaded; `max` when it answers for none.
    pub fn largest_of(&self, takes: impl Fn(&str) -> bool) -> u64 {
        super::MIME_TYPE_GROUPS
            .iter()
            .filter(|(mime, _)| takes(mime))
            .map(|(mime, _)| self.by_mime.get(*mime).copied().unwrap_or(self.max))
            .max()
            .unwrap_or(self.max)
    }

    /// `by_mime` as the JSON object a form script reads.
    pub fn by_mime_json(&self) -> String {
        serde_json::to_string(&self.by_mime).unwrap_or_else(|_| "{}".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(n: &[&str]) -> Vec<String> {
        n.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn the_largest_file_is_that_of_the_types_taken() {
        let limits = UploadLimitSummary {
            max: 100,
            by_mime: [("image/png", 5), ("image/jpeg", 7), ("application/pdf", 9)]
                .map(|(mime, limit)| (mime.to_string(), limit))
                .into(),
        };
        let pictures = |mime: &str| mime == "image/png" || mime == "image/jpeg";
        assert_eq!(limits.largest_of(pictures), 7);
        assert_eq!(limits.largest_of(|mime| mime.starts_with("image/")), 100);
        assert_eq!(limits.largest_of(|_| true), 100);
        assert_eq!(limits.largest_of(|_| false), 100);
    }

    #[test]
    fn sizes_parse_and_print_in_human_units() {
        assert_eq!(parse_size("25 MiB"), Ok(25 * 1024 * 1024));
        assert_eq!(parse_size("25mib"), Ok(25 * 1024 * 1024));
        assert_eq!(parse_size("1GiB"), Ok(1024 * 1024 * 1024));
        assert_eq!(parse_size("512 KiB"), Ok(512 * 1024));
        assert_eq!(parse_size("2000"), Ok(2000));
        for bad in [
            "",
            "lots",
            "-1",
            "1.5 MiB",
            "5 MB",
            "0",
            "0 MiB",
            "99999999999999 GiB",
        ] {
            assert!(parse_size(bad).is_err(), "{bad}");
        }
        assert_eq!(format_size(25 * 1024 * 1024), "25 MiB");
        assert_eq!(format_size(2000), "2000 bytes");
        assert_eq!(format_size(1536 * 1024), "1536 KiB");
        assert_eq!(format_size(1024 * 1024 * 1024), "1 GiB");
        for n in [1, 2000, 1536 * 1024, 7 * 1024 * 1024] {
            assert_eq!(parse_size(&format_size(n)), Ok(n));
        }
    }

    #[test]
    fn nothing_set_is_the_ceiling() {
        let limits = UploadLimits::default();
        assert_eq!(
            limits.limit_for(&names(&["editor"]), Some("image"), 100),
            100
        );
        assert_eq!(UploadLimits::from_value(&json!(null)), limits);
    }

    #[test]
    fn a_role_replaces_the_default_and_the_largest_role_wins() {
        let limits = UploadLimits::from_value(
            &json!({ "default": 50, "roles": { "editor": 80, "small": 10, "unset": null } }),
        );
        assert_eq!(
            limits.limit_for(&names(&["editor", "small"]), None, 100),
            80
        );
        assert_eq!(limits.limit_for(&names(&["small"]), None, 100), 10);
        assert_eq!(limits.limit_for(&names(&["unset"]), None, 100), 50);
        assert_eq!(limits.limit_for(&names(&[]), None, 100), 50);
    }

    #[test]
    fn the_type_caps_the_role_and_the_ceiling_caps_everything() {
        let limits = UploadLimits::from_value(
            &json!({ "default": 50, "types": { "text": 30 }, "roles": { "editor": 80 } }),
        );
        assert_eq!(limits.limit_for(&names(&["editor"]), Some("text"), 100), 30);
        assert_eq!(
            limits.limit_for(&names(&["editor"]), Some("image"), 100),
            80
        );
        assert_eq!(limits.limit_for(&names(&["editor"]), Some("image"), 60), 60);
        assert_eq!(limits.limit_for(&names(&["editor"]), Some("text"), 20), 20);
    }

    #[test]
    fn the_stored_form_round_trips() {
        let limits = UploadLimits::from_value(
            &json!({ "default": 5, "types": { "image": 3 }, "roles": { "a": null } }),
        );
        assert_eq!(UploadLimits::from_value(&limits.to_value()), limits);
    }
}
