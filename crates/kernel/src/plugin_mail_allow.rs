//! The operator grant that lets named plugins mail an address they supply
//! (`PLUGIN_MAIL_ADDRESS_ALLOW`), the second half of the double opt in for
//! `mail.send-to-address`.
//!
//! The first half is the plugin's own `mail_addresses = true` manifest
//! capability. A plugin's call is allowed only when it holds both: the manifest
//! says what the plugin wants, and this list says what the operator permits.
//! Granting a plugin here lets it mail any address, within the per plugin and
//! per recipient buckets, so the list is empty by default and an entry that is
//! not a plugin machine name stops startup rather than being dropped.

use std::collections::BTreeSet;

/// The set of plugin machine names the operator allows to mail addresses.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PluginMailAddressAllow {
    plugins: BTreeSet<String>,
}

impl PluginMailAddressAllow {
    /// Parse the raw comma separated setting value. A blank value grants
    /// nothing; in a list, an empty entry or one that is not a valid plugin
    /// machine name is an error.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let mut plugins = BTreeSet::new();
        if raw.trim().is_empty() {
            return Ok(Self { plugins });
        }
        for entry in raw.split(',') {
            let entry = entry.trim();
            if entry.is_empty() {
                return Err("the list has an empty entry".to_string());
            }
            if !crate::routes::helpers::is_valid_machine_name(entry) {
                return Err(format!(
                    "`{entry}` is not a valid plugin machine name \
                     (lowercase letters, digits and underscores, starting with a letter)"
                ));
            }
            plugins.insert(entry.to_string());
        }
        Ok(Self { plugins })
    }

    /// Whether the operator named `plugin`.
    pub fn allows(&self, plugin: &str) -> bool {
        self.plugins.contains(plugin)
    }

    /// Whether nothing is granted.
    pub fn is_empty(&self) -> bool {
        self.plugins.is_empty()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)] // tests assert on known inputs
mod tests {
    use super::*;

    #[test]
    fn empty_and_blank_grant_nothing() {
        assert!(PluginMailAddressAllow::parse("").unwrap().is_empty());
        assert!(PluginMailAddressAllow::parse("  ").unwrap().is_empty());
    }

    #[test]
    fn names_are_trimmed_and_matched_exactly() {
        let allow = PluginMailAddressAllow::parse("booking, contact_form").unwrap();
        assert!(allow.allows("booking"));
        assert!(allow.allows("contact_form"));
        assert!(!allow.allows("book"));
    }

    #[test]
    fn a_bad_name_is_an_error() {
        for bad in [
            "booking,,contact_form",
            "booking,",
            " , ,",
            "Booking",
            "a-b",
            "1abc",
            "ok,bad name",
            "x@y",
        ] {
            let err = PluginMailAddressAllow::parse(bad).unwrap_err();
            assert!(!err.is_empty(), "{bad}: {err}");
        }
    }
}
