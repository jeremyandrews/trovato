//! Canonical JSON and its SHA-256: one value, one text, one hash, whatever
//! order its objects' keys were built or stored in.
//!
//! A stage publish's review fingerprints what it reviewed with it
//! ([`crate::stage::review::fingerprint`]), and the catalogue of what the
//! code ships records each definition's hash with it ([`crate::catalogue`]),
//! so a definition read back from the database hashes as the code wrote it.

use std::collections::BTreeMap;

use sha2::{Digest, Sha256};

/// `value` as JSON text with every object's keys sorted, recursively, and no
/// whitespace.
pub fn canonical_json(value: &serde_json::Value) -> String {
    fn sorted(value: &serde_json::Value) -> serde_json::Value {
        match value {
            serde_json::Value::Object(map) => {
                let ordered: BTreeMap<&String, serde_json::Value> =
                    map.iter().map(|(k, v)| (k, sorted(v))).collect();
                serde_json::to_value(ordered).unwrap_or(serde_json::Value::Null)
            }
            serde_json::Value::Array(items) => {
                serde_json::Value::Array(items.iter().map(sorted).collect())
            }
            other => other.clone(),
        }
    }
    sorted(value).to_string()
}

/// The SHA-256 of `value`'s [`canonical_json`], in lowercase hex.
pub fn sha256_hex(value: &serde_json::Value) -> String {
    hex::encode(Sha256::digest(canonical_json(value).as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn key_order_never_changes_the_text_or_the_hash() {
        let a = json!({ "b": 1, "a": { "y": [1, { "q": 1, "p": 2 }], "x": null } });
        let b = json!({ "a": { "x": null, "y": [1, { "p": 2, "q": 1 }] }, "b": 1 });
        assert_eq!(
            canonical_json(&a),
            r#"{"a":{"x":null,"y":[1,{"p":2,"q":1}]},"b":1}"#
        );
        assert_eq!(canonical_json(&a), canonical_json(&b));
        assert_eq!(sha256_hex(&a), sha256_hex(&b));
        assert_eq!(sha256_hex(&a).len(), 64);
        // Array order is the value's own.
        assert_ne!(sha256_hex(&json!([1, 2])), sha256_hex(&json!([2, 1])));
    }
}
