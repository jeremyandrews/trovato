//! Reading a gettext `.po` file into the locale catalogue's rows.
//!
//! The subset every translation tool writes: `msgctxt`, `msgid`,
//! `msgid_plural`, `msgstr` and `msgstr[n]`, each a quoted string that may
//! continue on following lines that are only a quoted string, with `\n`,
//! `\t`, `\"` and `\\` escapes. Comments are skipped, and so is an entry
//! marked `#, fuzzy` (a guess the translator has not confirmed), the header
//! (the entry whose `msgid` is empty) and an entry with no translation.
//!
//! A plural entry becomes one row keyed by [`super::plural_source_key`],
//! its forms joined by [`super::PLURAL_SEPARATOR`] in the order the file
//! gives them, which is read as the order of the language's CLDR categories
//! ([`super::plural_categories`]: zero, one, two, few, many, other, those the
//! language uses). For a two-form language file (`es`, `it`, `fr`: "one" and
//! "other") the second form serves both "many" and "other".

use super::{PLURAL_SEPARATOR, plural_source_key};

/// One catalogue row: `(source, translation, context)`, as
/// [`crate::services::locale::LocaleService::import_translations`] takes it.
pub type Row = (String, String, String);

#[derive(Default)]
struct Entry {
    context: Option<String>,
    id: Option<String>,
    plural: Option<String>,
    strings: Vec<(usize, String)>,
    fuzzy: bool,
}

#[derive(Clone, Copy)]
enum Field {
    Context,
    Id,
    Plural,
    Str(usize),
}

impl Entry {
    fn field(&mut self, field: Field) -> &mut String {
        match field {
            Field::Context => self.context.get_or_insert_default(),
            Field::Id => self.id.get_or_insert_default(),
            Field::Plural => self.plural.get_or_insert_default(),
            Field::Str(n) => {
                let i = match self.strings.iter().position(|(k, _)| *k == n) {
                    Some(i) => i,
                    None => {
                        self.strings.push((n, String::new()));
                        self.strings.len() - 1
                    }
                };
                &mut self.strings[i].1
            }
        }
    }

    fn row(mut self) -> Option<Row> {
        let id = self.id.filter(|id| !id.is_empty())?;
        if self.fuzzy {
            return None;
        }
        self.strings.sort_by_key(|(n, _)| *n);
        let (source, translation) = match self.plural {
            Some(plural) => {
                let forms: Vec<String> = self.strings.into_iter().map(|(_, s)| s).collect();
                if forms.iter().all(String::is_empty) {
                    return None;
                }
                (
                    plural_source_key(&id, &plural),
                    forms.join(&PLURAL_SEPARATOR.to_string()),
                )
            }
            None => {
                let translation = self.strings.into_iter().next()?.1;
                if translation.is_empty() {
                    return None;
                }
                (id, translation)
            }
        };
        Some((source, translation, self.context.unwrap_or_default()))
    }
}

/// Parse the text of a `.po` file. An error names the line that could not be
/// read.
pub fn parse(text: &str) -> Result<Vec<Row>, String> {
    let mut rows = Vec::new();
    let mut entry = Entry::default();
    let mut current: Option<Field> = None;
    // A keyword after an entry's `msgstr` starts the next entry.
    let mut seen_str = false;

    for (n, raw) in text.lines().enumerate() {
        let line = raw.trim();
        let line_no = n + 1;
        if line.is_empty() {
            continue;
        }
        if let Some(comment) = line.strip_prefix('#') {
            if comment.starts_with(',') && comment.contains("fuzzy") {
                if seen_str {
                    rows.extend(std::mem::take(&mut entry).row());
                    seen_str = false;
                }
                entry.fuzzy = true;
            }
            continue;
        }
        if line.starts_with('"') {
            let Some(field) = current else {
                return Err(format!(
                    "line {line_no}: a string with no keyword before it"
                ));
            };
            let value = unquote(line).ok_or_else(|| format!("line {line_no}: bad string"))?;
            entry.field(field).push_str(&value);
            continue;
        }
        let (keyword, rest) = line
            .split_once(char::is_whitespace)
            .ok_or_else(|| format!("line {line_no}: not a .po line: {line}"))?;
        let field = match keyword {
            "msgctxt" => Field::Context,
            "msgid" => Field::Id,
            "msgid_plural" => Field::Plural,
            "msgstr" => Field::Str(0),
            k if k.starts_with("msgstr[") && k.ends_with(']') => Field::Str(
                k["msgstr[".len()..k.len() - 1]
                    .parse()
                    .map_err(|_| format!("line {line_no}: bad plural index in {k}"))?,
            ),
            other => return Err(format!("line {line_no}: unknown keyword {other}")),
        };
        if seen_str && matches!(field, Field::Context | Field::Id) {
            rows.extend(std::mem::take(&mut entry).row());
            seen_str = false;
        }
        if matches!(field, Field::Str(_)) {
            seen_str = true;
        }
        let value = unquote(rest.trim()).ok_or_else(|| format!("line {line_no}: bad string"))?;
        *entry.field(field) = value;
        current = Some(field);
    }
    rows.extend(entry.row());
    Ok(rows)
}

/// The contents of a quoted `.po` string, escapes resolved.
fn unquote(s: &str) -> Option<String> {
    let inner = s.strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next()? {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                'r' => out.push('\r'),
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                other => {
                    out.push('\\');
                    out.push(other);
                }
            }
        } else {
            out.push(c);
        }
    }
    Some(out)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn entries_contexts_plurals_and_continuations_are_read() {
        let po = r#"
# Italian.
msgid ""
msgstr ""
"Language: it\n"

msgid "Log in"
msgstr "Accedi"

msgctxt "text format"
msgid "Default"
msgstr "Predefinito"

#: templates/page.html
msgid "Hello {name}, "
"welcome"
msgstr "Ciao {name}, "
"benvenuto \"amico\""

msgid "{count} comment"
msgid_plural "{count} comments"
msgstr[0] "{count} commento"
msgstr[1] "{count} commenti"

#, fuzzy
msgid "Search"
msgstr "Cerca forse"

msgid "Not translated"
msgstr ""
"#;
        let rows = parse(po).unwrap();
        assert_eq!(
            rows,
            vec![
                ("Log in".into(), "Accedi".into(), String::new()),
                ("Default".into(), "Predefinito".into(), "text format".into()),
                (
                    "Hello {name}, welcome".into(),
                    "Ciao {name}, benvenuto \"amico\"".into(),
                    String::new()
                ),
                (
                    plural_source_key("{count} comment", "{count} comments"),
                    format!("{{count}} commento{PLURAL_SEPARATOR}{{count}} commenti"),
                    String::new()
                ),
            ]
        );
    }

    #[test]
    fn a_line_that_is_not_po_is_an_error_naming_it() {
        let err = parse("msgid \"a\"\nmsgstr \"b\"\nnonsense\n").unwrap_err();
        assert!(err.starts_with("line 3"), "{err}");
    }

    /// A two-form plural reads as "one" and "other" in Italian, whose CLDR
    /// categories are one, many and other.
    #[test]
    fn a_two_form_plural_serves_every_italian_count() {
        let rows = parse(
            "msgid \"{count} file\"\nmsgid_plural \"{count} files\"\n\
             msgstr[0] \"{count} file\"\nmsgstr[1] \"{count} file plurali\"\n",
        )
        .unwrap();
        assert_eq!(rows.len(), 1);
        let forms: Vec<&str> = rows[0].1.split(PLURAL_SEPARATOR).collect();
        let categories = super::super::plural_categories("it");
        let pick = |n| {
            let wanted = super::super::plural_category("it", n);
            categories
                .iter()
                .position(|c| *c == wanted)
                .and_then(|i| forms.get(i))
                .or(forms.last())
                .copied()
        };
        assert_eq!(pick(1), Some("{count} file"));
        assert_eq!(pick(3), Some("{count} file plurali"));
        assert_eq!(pick(1_000_000), Some("{count} file plurali"));
    }
}
