//! A small pull parser over `quick-xml` that yields owned, namespace-prefix
//! free events, so the format readers match on local names and never touch
//! the borrowed event types.

use quick_xml::XmlVersion;
use quick_xml::events::Event;
use quick_xml::reader::Reader;

use crate::ConvertError;

/// Most events kept for one part. The events are held in memory, about 80
/// bytes each, so this bounds what a part inflated to the size limit can ask
/// for with a flood of tiny elements.
const MAX_EVENTS: usize = 8_000_000;

/// One simplified XML event.
#[derive(Debug)]
pub(crate) enum Ev {
    /// An opening tag (an empty element yields a `Start` then an `End`).
    Start {
        /// Local name, without the namespace prefix.
        name: String,
        /// Attributes keyed by local name.
        attrs: Vec<(String, String)>,
    },
    /// A closing tag.
    End(String),
    /// Character data, entity and character references resolved.
    Text(String),
}

impl Ev {
    /// The value of the attribute with this local name, in a `Start`.
    pub(crate) fn attr(&self, key: &str) -> Option<&str> {
        match self {
            Ev::Start { attrs, .. } => attrs
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.as_str()),
            _ => None,
        }
    }
}

/// Parse a whole XML part into events.
///
/// The event count is bounded by the part's size, which the caller has
/// already limited.
pub(crate) fn events(bytes: &[u8], part: &str) -> Result<Vec<Ev>, ConvertError> {
    let mut reader = Reader::from_reader(bytes);
    let cfg = reader.config_mut();
    cfg.expand_empty_elements = true;
    cfg.check_end_names = true;
    let mut out = Vec::new();
    let bad = |e: &dyn std::fmt::Display| ConvertError::Malformed(format!("{part}: {e}"));
    loop {
        match reader.read_event().map_err(|e| bad(&e))? {
            Event::Start(e) => {
                let name = e.local_name().as_ref().to_string();
                let mut attrs = Vec::new();
                for a in e.attributes() {
                    let a = a.map_err(|e| bad(&e))?;
                    let key = a.key.local_name().as_ref().to_string();
                    let val = a
                        .normalized_value(XmlVersion::Implicit1_0)
                        .map_err(|e| bad(&e))?
                        .into_owned();
                    attrs.push((key, val));
                }
                out.push(Ev::Start { name, attrs });
            }
            Event::End(e) => {
                out.push(Ev::End(e.local_name().as_ref().to_string()));
            }
            Event::Text(t) => {
                let s = t.xml_content(XmlVersion::Implicit1_0);
                push_text(&mut out, &s);
            }
            Event::CData(t) => {
                let s = t.xml_content(XmlVersion::Implicit1_0);
                push_text(&mut out, &s);
            }
            Event::GeneralRef(r) => {
                let name = r.xml_content(XmlVersion::Implicit1_0);
                let s: String = match name.as_ref() {
                    "lt" => "<".into(),
                    "gt" => ">".into(),
                    "amp" => "&".into(),
                    "apos" => "'".into(),
                    "quot" => "\"".into(),
                    _ => match r.resolve_char_ref() {
                        Ok(Some(c)) => c.to_string(),
                        // An unknown entity or a bad character reference is
                        // dropped rather than failing the whole document.
                        _ => String::new(),
                    },
                };
                push_text(&mut out, &s);
            }
            Event::Eof => break,
            _ => {}
        }
        if out.len() > MAX_EVENTS {
            return Err(ConvertError::Malformed(format!(
                "{part}: too many elements"
            )));
        }
    }
    Ok(out)
}

/// Append text, merging with a preceding text event.
fn push_text(out: &mut Vec<Ev>, s: &str) {
    if s.is_empty() {
        return;
    }
    if let Some(Ev::Text(prev)) = out.last_mut() {
        prev.push_str(s);
    } else {
        out.push(Ev::Text(s.to_string()));
    }
}
