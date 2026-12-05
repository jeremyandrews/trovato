//! A `text.translate` provider for tests only.
//!
//! Each text comes back as `[<target>] <text>`, so a test can tell the
//! translation from the original and see that markup is carried through. A
//! text that contains `FAIL` makes the whole request an error, `SHORT` makes
//! the answer one text short, `GARBAGE` answers something that is not a
//! response, and `SCRIPTME` gets a script element appended to its translation,
//! as a hostile provider would.

use trovato_sdk::prelude::*;

/// The slot tap.
#[plugin_tap]
pub fn tap_slot_text_translate(request: TextTranslateRequest) -> serde_json::Value {
    let response = |r: TextTranslateResponse| serde_json::to_value(r).unwrap_or_default();
    let any = |needle: &str| request.texts.iter().any(|t| t.text.contains(needle));
    if any("GARBAGE") {
        return serde_json::json!("not a response");
    }
    if any("FAIL") {
        return response(TextTranslateResponse::Error {
            message: "fixture says no".to_string(),
        });
    }
    let mut texts: Vec<String> = request
        .texts
        .iter()
        .map(|t| {
            let script = if t.text.contains("SCRIPTME") {
                "<script>steal()</script>"
            } else {
                ""
            };
            format!("[{}] {}{script}", request.target, t.text)
        })
        .collect();
    if any("SHORT") {
        texts.pop();
    }
    response(TextTranslateResponse::Translated { texts })
}
