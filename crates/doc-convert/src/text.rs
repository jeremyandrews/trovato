//! Plain text: normalised line endings and valid UTF-8.

use crate::model::Doc;

/// Read plain text. Invalid UTF-8 is replaced, with a warning.
pub(crate) fn read(bytes: &[u8]) -> Doc {
    let mut doc = Doc::default();
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let s = match std::str::from_utf8(bytes) {
        Ok(s) => std::borrow::Cow::Borrowed(s),
        Err(_) => {
            doc.warn("input was not valid UTF-8; invalid bytes were replaced");
            String::from_utf8_lossy(bytes)
        }
    };
    let s = s.replace("\r\n", "\n").replace('\r', "\n");
    // CommonMark reads a NUL as U+FFFD, so it is replaced here.
    let s = s.replace('\0', "\u{fffd}");
    // Text is passed through as written: no trimming, no Markdown escaping.
    doc.verbatim = Some(s);
    doc
}
