//! What a browser posts of a form nobody typed in, to tell a value that was changed from
//! one that came back as it was shown.
//!
//! A browser posts every input, so a form that was left open posts what was stored when it
//! was drawn. Compared with what is stored now that is a change; compared with what the
//! form showed it is none.

use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{ElementType, FormElement};

/// The names and values a browser posts of `elements` as they are, in their order.
pub(crate) fn untouched(elements: &[(String, FormElement)]) -> Vec<(String, String)> {
    let mut posted = Vec::new();
    for (name, element) in elements {
        add(name, element, &mut posted);
    }
    posted
}

fn add(name: &str, element: &FormElement, posted: &mut Vec<(String, String)>) {
    if !element.disabled {
        let default = element.default_value.as_ref();
        let is = |option: &str| default.and_then(Value::as_str) == Some(option);
        let holds = |option: &str| {
            let all = default.and_then(Value::as_array);
            all.is_some_and(|all| all.iter().any(|v| v.as_str() == Some(option)))
        };
        let text = || match default {
            Some(Value::String(text)) => text.clone(),
            None | Some(Value::Null) => String::new(),
            Some(other) => other.to_string(),
        };
        let mut one = |value: String| posted.push((name.to_string(), value));
        match &element.element_type {
            ElementType::Checkbox => {
                let empty = [None, Some(false.into()), Some(Value::Null), Some("".into())];
                if !empty.contains(&default.cloned()) {
                    one("1".to_string());
                }
            }
            ElementType::Checkboxes { options }
            | ElementType::Select {
                options,
                multiple: true,
            } => {
                let chosen = options.iter().filter(|(value, _)| holds(value));
                posted.extend(chosen.map(|(value, _)| (format!("{name}[]"), value.clone())));
            }
            ElementType::Select { options, .. } => {
                let grouped = element.option_groups.iter().flat_map(|(_, all)| all);
                let mut all = options.iter().chain(grouped).map(|(value, _)| value);
                // A select shows its first option when none is chosen, a blank one unless
                // it is required or says it has none (`form/select.html`).
                let blank = !element.required && element.placeholder.as_deref() != Some("");
                let first = || match blank {
                    true => String::new(),
                    false => all.clone().next().cloned().unwrap_or_default(),
                };
                let first = first();
                one(all.find(|v| is(v)).cloned().unwrap_or(first));
            }
            ElementType::Radio { options } => {
                if let Some((value, _)) = options.iter().find(|(value, _)| is(value)) {
                    one(value.clone());
                }
            }
            // A browser drops the first line's end of a text area, and every one of a
            // box of one line.
            ElementType::Textarea { .. } => {
                let text = text().replace("\r\n", "\n");
                one(text.strip_prefix('\n').unwrap_or(&text).to_string());
            }
            ElementType::Textfield { .. } | ElementType::Input { .. } => {
                one(text().replace(['\r', '\n'], ""));
            }
            ElementType::Hidden | ElementType::Widget { .. } => one(text()),
            ElementType::Password
            | ElementType::File
            | ElementType::Submit { .. }
            | ElementType::Fieldset { .. }
            | ElementType::Markup { .. }
            | ElementType::Container
            | ElementType::HumanCheck { .. } => {}
        }
    }
    for (name, child) in &element.children {
        add(name, child, posted);
    }
}

/// One digest of the values `posted` of a field, the same for two posts that say the same:
/// an input left empty is as one that is not there, a line ends as it does, and the value
/// of a widget (`json`), for which `is_empty` says that it holds nothing, is read as what
/// it says.
pub(crate) fn digest<'a>(
    posted: impl Iterator<Item = &'a (String, String)>,
    json: bool,
    is_empty: impl Fn(&Value) -> bool,
) -> String {
    let mut said: Vec<(&str, String)> = posted
        .map(|(name, value)| {
            let value = match serde_json::from_str::<Value>(value) {
                Ok(held) if json && is_empty(&held) => String::new(),
                // Its keys are in order, whichever a script wrote first.
                Ok(held) if json => held.to_string(),
                _ => value.replace("\r\n", "\n").replace('\r', "\n"),
            };
            (name.as_str(), value)
        })
        .filter(|(_, value)| !value.is_empty())
        .collect();
    // The order of the values of one name says something, that of the names nothing.
    said.sort_by_key(|(name, _)| *name);
    hex::encode(Sha256::digest(Value::from_iter(said).to_string()))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::*;

    fn of(element: FormElement) -> Vec<(String, String)> {
        untouched(&[("x".to_string(), element)])
    }

    fn pairs(all: &[(&str, &str)]) -> Vec<(String, String)> {
        let own = |(n, v): &(&str, &str)| ((*n).to_string(), (*v).to_string());
        all.iter().map(own).collect()
    }

    #[test]
    fn a_form_posts_what_it_shows() {
        let options = || {
            let of = |v: &str| (v.to_string(), v.to_uppercase());
            vec![of("a"), of("b")]
        };
        let box_of = |ticked: bool| FormElement::checkbox().default_value(ticked);
        assert_eq!(of(box_of(true)), pairs(&[("x", "1")]));
        assert_eq!(of(box_of(false)), []);
        assert_eq!(of(box_of(true).disabled()), []);
        let boxes = FormElement::checkboxes(options()).default_value(json!(["b", "z", "a"]));
        assert_eq!(of(boxes), pairs(&[("x[]", "a"), ("x[]", "b")]));
        let select = || FormElement::select(options());
        assert_eq!(of(select().default_value("b")), pairs(&[("x", "b")]));
        assert_eq!(of(select().default_value("gone")), pairs(&[("x", "")]));
        assert_eq!(of(select().required()), pairs(&[("x", "a")]));
        let grouped =
            select().option_groups(vec![("More".to_string(), vec![options()[1].clone()])]);
        assert_eq!(of(grouped.default_value("b")), pairs(&[("x", "b")]));
        let lines = "\r\none\r\ntwo";
        assert_eq!(
            of(FormElement::textfield().default_value(lines)),
            pairs(&[("x", "onetwo")])
        );
        let area = FormElement::textarea(3).default_value(lines);
        assert_eq!(of(area), pairs(&[("x", "one\ntwo")]));
        let parent = FormElement::container().child("y", FormElement::hidden().default_value("1"));
        assert_eq!(of(parent), pairs(&[("y", "1")]));
    }

    #[test]
    fn a_digest_tells_what_was_changed_and_nothing_else() {
        let of = |all: &[(&str, &str)], json: bool| {
            digest(pairs(all).iter(), json, |v| *v == json!({ "sections": [] }))
        };
        let same = |a: &[(&str, &str)], b: &[(&str, &str)]| of(a, false) == of(b, false);
        assert!(same(&[("x", "1\r\n2"), ("y", "")], &[("x", "1\n2")]));
        assert!(same(&[("x", "1"), ("y", "2")], &[("y", "2"), ("x", "1")]));
        assert!(!same(
            &[("x[]", "1"), ("x[]", "2")],
            &[("x[]", "2"), ("x[]", "1")]
        ));
        assert!(!same(&[("x", "1")], &[("x", "")]));
        assert!(!same(&[("x", "12")], &[("x1", "2")]));
        // Text that looks like the value of a widget is text.
        let (a, b) = (r#"{"b":1,"a":[2]}"#, r#"{ "a": [2], "b": 1 }"#);
        assert!(!same(&[("x", a)], &[("x", b)]));
        assert_eq!(of(&[("x", a)], true), of(&[("x", b)], true));
        assert_eq!(of(&[("x", r#"{"sections":[]}"#)], true), of(&[], true));
    }
}
