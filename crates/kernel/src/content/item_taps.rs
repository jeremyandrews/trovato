//! Which plugin hears an item tap, and what it is sent (BG11 part 5b).
//!
//! An item tap (`tap_item_presave`, `insert`, `update`, `update_index`,
//! `delete`, `view`, `access`) is about content: a plugin written before
//! kinds took every item for a page of the site. A plugin that wants the items
//! of another kind names it in its manifest's `item_tap_kinds`; it then hears
//! of that kind as well as of content, and every item payload it gets says
//! `"kind": "<name>"`. Every other plugin hears of content alone, and its
//! payload is the text it always was.
//!
//! The rule is [`payload_for`], and every item tap is sent through it.

use std::borrow::Cow;

use super::kind::CONTENT_KIND;
use crate::plugin::PluginInfo;

/// Whether `plugin` hears an item tap about an item of the kind named `kind`.
pub fn hears(plugin: &PluginInfo, kind: &str) -> bool {
    kind == CONTENT_KIND || plugin.item_tap_kinds.iter().any(|k| k == kind)
}

/// What `plugin` is sent of an item tap about an item of the kind named
/// `kind`, given the payload `json`: `None` when it does not hear of that
/// kind.
///
/// A plugin that names no kind gets `json` itself. One that names any gets the
/// same text with the kind in front, so nothing else in it is written anew.
pub fn payload_for<'a>(plugin: &PluginInfo, kind: &str, json: &'a str) -> Option<Cow<'a, str>> {
    if !hears(plugin, kind) {
        return None;
    }
    Some(if plugin.item_tap_kinds.is_empty() {
        Cow::Borrowed(json)
    } else {
        Cow::Owned(with_kind(json, kind))
    })
}

/// The JSON object `json` with `"kind"` as its first key. A kind name is
/// letters, digits and underscores ([`super::kind::is_kind_name`]), so it
/// needs no escaping.
fn with_kind(json: &str, kind: &str) -> String {
    let rest = json.strip_prefix('{').unwrap_or(json);
    let comma = if rest.trim_start().starts_with('}') {
        ""
    } else {
        ","
    };
    format!("{{\"kind\":\"{kind}\"{comma}{rest}")
}

#[cfg(test)]
// Test code: an expect that fails is the failure report.
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    fn plugin(kinds: &str) -> PluginInfo {
        toml::from_str(&format!(
            "name = \"p\"\ndescription = \"\"\nversion = \"1.0.0\"\n{kinds}"
        ))
        .expect("a manifest")
    }

    const JSON: &str = r#"{"id":"1","type":"page","fields":{"b":1.0,"a":"\u00e9"}}"#;

    #[test]
    fn a_plugin_without_the_key_gets_the_same_bytes_of_content_and_nothing_else() {
        let old = plugin("");
        let sent = payload_for(&old, "content", JSON).expect("content is heard");
        assert!(matches!(sent, Cow::Borrowed(_)));
        assert_eq!(sent, JSON);
        for kind in ["media", "comment", "tag"] {
            assert!(payload_for(&old, kind, JSON).is_none(), "{kind}");
        }
    }

    #[test]
    fn a_plugin_with_the_key_hears_its_kinds_and_content_with_the_kind_said() {
        let asked = plugin("item_tap_kinds = [\"media\"]");
        for kind in ["media", "content"] {
            let sent = payload_for(&asked, kind, JSON).expect("heard");
            assert_eq!(sent, format!("{{\"kind\":\"{kind}\",{}", &JSON[1..]));
        }
        assert!(payload_for(&asked, "comment", JSON).is_none());
    }

    #[test]
    fn an_empty_object_stays_an_object() {
        let sent: serde_json::Value =
            serde_json::from_str(&with_kind("{}", "media")).expect("valid JSON");
        assert_eq!(sent, serde_json::json!({ "kind": "media" }));
    }
}
