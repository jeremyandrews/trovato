//! What this plugin embeds, and how it tells that the text changed.
//!
//! Pure functions, with no host calls, so they run under a native test.

use serde_json::Value;

/// The `item_embeddings.field_name` an item's whole-item embedding is stored
/// under. One embedding per item keeps each item once in similarity results.
pub const INDEX_FIELD: &str = "_content";

/// The most characters sent to the embedding provider for one item. The kernel
/// caps what the provider is sent at this length too; stopping here keeps an
/// over long item from being sent at all.
pub const INPUT_MAX_CHARS: usize = 24_000;

/// The text of an item that is embedded: its title, then the text of each of
/// its fields in field name order, HTML removed, one per line.
///
/// A field value is `{"value": "..."}` or a plain string; anything else (a
/// reference, a number, a list) has no text and adds nothing. The order is the
/// field names', so the same item always gives the same text and hash.
pub fn embedding_text(title: &str, fields: &std::collections::HashMap<String, Value>) -> String {
    let mut names: Vec<&String> = fields.keys().collect();
    names.sort();
    let mut parts = vec![title.to_string()];
    for name in names {
        let value = &fields[name];
        let text = value
            .get("value")
            .and_then(Value::as_str)
            .or_else(|| value.as_str());
        if let Some(text) = text
            && !text.is_empty()
        {
            parts.push(strip_html(text));
        }
    }
    parts
        .into_iter()
        .map(|part| part.trim().to_string())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// `text` without its tags. Not a sanitiser: the result feeds an embedding,
/// never a page.
pub fn strip_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_tag = false;
    for c in text.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => {
                in_tag = false;
                out.push(' ');
            }
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out
}

/// `text` cut to [`INPUT_MAX_CHARS`] characters.
pub fn capped(text: &str) -> String {
    text.chars().take(INPUT_MAX_CHARS).collect()
}

/// A hash of `text` that is the same in every process: FNV-1a over the bytes,
/// as 16 hex digits. It tells a job that a newer save has superseded it; it is
/// not a security measure.
pub fn content_hash(text: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{hash:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::HashMap;

    #[test]
    fn the_text_is_the_title_then_the_fields_in_name_order() {
        let mut fields = HashMap::new();
        fields.insert("b".to_string(), json!({"value": "<p>second</p>"}));
        fields.insert("a".to_string(), json!("first"));
        fields.insert("n".to_string(), json!(7));
        fields.insert("e".to_string(), json!({"value": ""}));
        assert_eq!(embedding_text("Title", &fields), "Title\nfirst\nsecond");
    }

    #[test]
    fn html_is_stripped_and_plain_and_wrapped_values_both_count() {
        let mut fields = HashMap::new();
        fields.insert(
            "field_body".to_string(),
            json!({"value": "<p>Rust <b>rocks</b></p>"}),
        );
        fields.insert("field_summary".to_string(), json!("Plain summary"));
        fields.insert("field_empty".to_string(), json!({"value": ""}));
        let text = embedding_text("Hello World", &fields);
        assert!(text.contains("Hello World"), "{text}");
        assert!(!text.contains("<p>"), "{text}");
        assert!(text.contains("Plain summary"), "{text}");
        assert!(
            text.split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .contains("Rust rocks"),
            "{text}"
        );
    }

    #[test]
    fn a_title_alone_is_the_text() {
        assert_eq!(
            embedding_text("  Just a title ", &HashMap::new()),
            "Just a title"
        );
    }

    #[test]
    fn the_hash_is_stable_and_follows_the_text() {
        assert_eq!(content_hash("hello"), content_hash("hello"));
        assert_ne!(content_hash("hello"), content_hash("hello!"));
        assert_eq!(content_hash("x").len(), 16);
    }

    #[test]
    fn the_cap_counts_characters_not_bytes() {
        let long = "é".repeat(INPUT_MAX_CHARS + 5);
        assert_eq!(capped(&long).chars().count(), INPUT_MAX_CHARS);
    }
}
