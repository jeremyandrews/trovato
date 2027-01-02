//! What a browser posts of a form nobody typed in, to tell a value that was changed from
//! one that came back as it was shown.
//!
//! A browser posts every input, so a form that was left open posts what was stored when it
//! was drawn. Compared with what is stored now that is a change; compared with what the
//! form showed it is none.

use chrono::{NaiveDate, NaiveTime};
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
            ElementType::Textfield { .. } => one(text().replace(['\r', '\n'], "")),
            ElementType::Input { input_type } => one(held_by(input_type, &text())),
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

/// What an input of the type `kind` holds of `text`, as the HTML standard has it clean
/// its value: nothing of a number, a date or a time it cannot show.
fn held_by(kind: &str, text: &str) -> String {
    let text = text.replace(['\r', '\n'], "");
    let known = match kind {
        "email" | "url" => return text.trim().to_string(),
        "datetime-local" => return moment(&text).unwrap_or_default(),
        "color" => {
            let digits = text.strip_prefix('#').unwrap_or_default();
            let is_one = digits.len() == 6 && digits.bytes().all(|b| b.is_ascii_hexdigit());
            return if is_one {
                text.to_lowercase()
            } else {
                "#000000".to_string()
            };
        }
        "number" => is_number(&text),
        "date" => is_date(&text),
        "time" => time(&text).is_some(),
        _ => true,
    };
    if known { text } else { String::new() }
}

/// Whether `text` is a number as an input has one: digits on the right of a point and of
/// an exponent, no plus before it and nothing around it.
fn is_number(text: &str) -> bool {
    text.starts_with(|c: char| c == '-' || c == '.' || c.is_ascii_digit())
        && text.ends_with(|c: char| c.is_ascii_digit())
        && !text.contains(".e")
        && !text.contains(".E")
        && text.parse::<f64>().is_ok_and(f64::is_finite)
}

fn is_date(text: &str) -> bool {
    let parts: Vec<&str> = text.split('-').collect();
    let [year, month, day] = parts[..] else {
        return false;
    };
    let digits = |part: &str| part.bytes().all(|b| b.is_ascii_digit());
    let wide = year.len() >= 4 && month.len() == 2 && day.len() == 2;
    let read = || {
        let date =
            NaiveDate::from_ymd_opt(year.parse().ok()?, month.parse().ok()?, day.parse().ok()?);
        date.filter(|_| year.bytes().any(|b| b != b'0'))
    };
    wide && parts.iter().all(|part| digits(part)) && read().is_some()
}

/// The time `text` says, `08:00` or with seconds and up to three digits after them.
fn time(text: &str) -> Option<NaiveTime> {
    let (hour_and_minute, seconds) = (text.get(..5)?, text.get(5..)?);
    let (format, wide) = match seconds.split_once('.') {
        Some((whole, part)) => (
            "%H:%M:%S%.f",
            whole.len() == 3 && (1..=3).contains(&part.len()),
        ),
        None if seconds.is_empty() => ("%H:%M", true),
        None => ("%H:%M:%S", seconds.len() == 3),
    };
    let apart = hour_and_minute.as_bytes().get(2) == Some(&b':');
    (wide && apart).then(|| NaiveTime::parse_from_str(text, format).ok())?
}

/// The local date and time `text` says as an input for one holds it: as short as can be,
/// so without the seconds of a whole minute. `None` when it says none.
fn moment(text: &str) -> Option<String> {
    let (date, at) = text.split_once(['T', ' '])?;
    if !is_date(date) {
        return None;
    }
    let at = time(at)?.format("%H:%M:%S%.f").to_string();
    // A part of a second ends in no nought.
    let at = match at.split_once('.') {
        Some(_) => at.trim_end_matches('0'),
        None => at.strip_suffix(":00").unwrap_or(&at),
    };
    Some(format!("{date}T{at}"))
}

/// What the values of a field say, for its [`digest`].
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Says {
    /// Text, whose lines end as they do.
    Text,
    /// What the JSON of a widget says, however a script wrote it.
    Json,
    /// A local date and time: one at a whole minute has no seconds, which some browsers
    /// post and others leave out.
    Moment,
}

/// One digest of the values `posted` of a field that `says`, the same for two posts that
/// say the same: an input left empty is as one that is not there, and so is a widget's
/// that holds nothing, as `is_empty` says.
pub(crate) fn digest<'a>(
    posted: impl Iterator<Item = &'a (String, String)>,
    says: Says,
    is_empty: impl Fn(&Value) -> bool,
) -> String {
    let text = |value: &str| value.replace("\r\n", "\n").replace('\r', "\n");
    let mut said: Vec<(&str, String)> = posted
        .map(|(name, value)| {
            let value = match says {
                Says::Text => text(value),
                Says::Moment => moment(value).unwrap_or_else(|| text(value)),
                Says::Json => match serde_json::from_str::<Value>(value) {
                    Ok(held) if is_empty(&held) => String::new(),
                    // Its keys are in order, whichever a script wrote first.
                    Ok(held) => held.to_string(),
                    Err(_) => text(value),
                },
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

    /// Each as Chrome 159 answers.
    #[test]
    fn an_input_posts_what_it_can_hold() {
        for (kind, given, posted) in [
            ("number", "abc", ""),
            ("number", "1,75", ""),
            ("number", "1.50", "1.50"),
            ("number", "1e3", "1e3"),
            ("number", "-.5E+2", "-.5E+2"),
            ("number", "+3", ""),
            ("number", "5.", ""),
            ("number", "5.e1", ""),
            ("number", " 7 ", ""),
            ("number", "Infinity", ""),
            ("number", "1e999", ""),
            ("date", "2020-05-12", "2020-05-12"),
            ("date", "12020-01-01", "12020-01-01"),
            ("date", "12 May 2020", ""),
            ("date", "2020-02-30", ""),
            ("date", "2020-2-3", ""),
            ("date", "0000-01-01", ""),
            ("datetime-local", "2026-12-01T22:00:00", "2026-12-01T22:00"),
            ("datetime-local", "2026-12-01 22:00", "2026-12-01T22:00"),
            (
                "datetime-local",
                "2026-12-01T22:00:30",
                "2026-12-01T22:00:30",
            ),
            (
                "datetime-local",
                "2026-12-01T22:00:30.500",
                "2026-12-01T22:00:30.5",
            ),
            (
                "datetime-local",
                "2026-12-01T22:00:00.000",
                "2026-12-01T22:00",
            ),
            ("datetime-local", "2026-12-01T22:00:00Z", ""),
            ("datetime-local", "x", ""),
            ("time", "08:00:00", "08:00:00"),
            ("time", "08:00", "08:00"),
            ("time", "8:00", ""),
            ("time", "25:00", ""),
            ("color", "#ABCDEF", "#abcdef"),
            ("color", "", "#000000"),
            ("email", " a@b.c\n", "a@b.c"),
            ("url", "  http://a.b/ \n", "http://a.b/"),
            ("tel", " 1\n2 ", " 12 "),
            ("search", " a ", " a "),
        ] {
            let element = FormElement::input(kind).default_value(given);
            assert_eq!(of(element), pairs(&[("x", posted)]), "{kind} {given:?}");
        }
    }

    #[test]
    fn a_digest_tells_what_was_changed_and_nothing_else() {
        let of = |all: &[(&str, &str)], says: Says| {
            digest(pairs(all).iter(), says, |v| *v == json!({ "sections": [] }))
        };
        let same = |a: &[(&str, &str)], b: &[(&str, &str)]| of(a, Says::Text) == of(b, Says::Text);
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
        assert_eq!(of(&[("x", a)], Says::Json), of(&[("x", b)], Says::Json));
        let nothing = [("x", r#"{"sections":[]}"#)];
        assert_eq!(of(&nothing, Says::Json), of(&[], Says::Json));
        // A whole minute is one, with its seconds and without them.
        let at = |value: &str| of(&[("x", value), ("x_zone", "Europe/Rome")], Says::Moment);
        assert_eq!(at("2026-12-01T22:00:00"), at("2026-12-01T22:00"));
        assert_ne!(at("2026-12-01T22:00:30"), at("2026-12-01T22:00"));
        assert_ne!(at("2026-12-01T22:0"), at("2026-12-01T22:1"));
        assert_ne!(at(""), at("2026-12-01T22:00"));
    }
}
