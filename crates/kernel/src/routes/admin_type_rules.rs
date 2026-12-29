//! The title constraints and the rules across fields on the content type
//! edit form (design "Everything is an item", part 3).
//!
//! The rules are rows, one per rule of the type's `settings.rules`: "at
//! least one of" (checkboxes of the fields), "compare" (a field, a
//! comparison, a field) and "required when" (a field, the field of its
//! condition, and whether that field equals a value or is filled in). A row is
//! added by choosing its kind and pressing "Add rule", and removed by its own
//! "Remove this rule" button: each submits the form, which comes back with the
//! row added or gone and nothing saved, so the editor works with no script.
//! A rule the rows cannot show (a `required_when` with several conditions)
//! is kept as written, shown read only, and can be removed.
//!
//! Every check is the kernel's own ([`crate::content::rules::type_problems`]),
//! run on each row alone so its refusal is shown beside the control it is
//! about, and on the title constraints the same way.

use std::collections::HashSet;

use serde_json::{Value, json};
use trovato_sdk::types::FieldDefinition;

use crate::content::rules::{self, TITLE};
use crate::content::submission::PostedForm;
use crate::form::{FormElement, ValidationError};

/// The kinds of row, as their hidden `rule_N_kind` posts them, with the
/// legend of the row and the label the "Add a rule" select gives them.
const KINDS: &[(&str, &str, &str)] = &[
    (
        "at_least_one",
        "Rule: at least one of these is filled in",
        "At least one of several fields is filled in",
    ),
    (
        "compare",
        "Rule: one field compared with another",
        "One field compared with another",
    ),
    (
        "required_when",
        "Rule: a field required when a condition holds",
        "A field required when a condition holds",
    ),
];

/// The row kind of a rule kept as written.
const KEPT: &str = "kept";

/// The comparisons of a compare rule: value and English label.
const OPS: &[(&str, &str)] = &[
    ("lt", "is less than (before)"),
    ("le", "is at most (on or before)"),
    ("gt", "is greater than (after)"),
    ("ge", "is at least (on or after)"),
    ("eq", "is the same as"),
    ("ne", "is different from"),
];

/// The conditions of a required when rule: value and English label.
const WHEN: &[(&str, &str)] = &[("equals", "equals"), ("not_empty", "is filled in")];

/// One row of the editor, as posted or as read from a stored rule.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct RuleRow {
    kind: String,
    names: Vec<String>,
    left: String,
    op: String,
    right: String,
    field: String,
    when_field: String,
    when: String,
    equals: String,
    json: String,
}

impl RuleRow {
    /// A new, empty row of `kind`.
    fn new(kind: &str) -> Self {
        Self {
            kind: kind.to_string(),
            op: "lt".to_string(),
            when: "equals".to_string(),
            ..Self::default()
        }
    }

    /// The row of a stored rule.
    fn of(rule: &Value) -> Self {
        let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
        if let Some(names) = rule.get("at_least_one").and_then(Value::as_array) {
            return Self {
                names: names.iter().map(text).collect(),
                ..Self::new("at_least_one")
            };
        }
        if let Some(c) = rule.get("compare") {
            return Self {
                left: text(&c["left"]),
                op: text(&c["op"]),
                right: text(&c["right"]),
                ..Self::new("compare")
            };
        }
        if let Some(r) = rule.get("required_when")
            && let Some(when) = r.get("when").filter(|w| w.is_object())
        {
            let not_empty = when.get("not_empty").and_then(Value::as_bool) == Some(true);
            return Self {
                field: text(&r["field"]),
                when_field: text(&when["field"]),
                when: if not_empty { "not_empty" } else { "equals" }.to_string(),
                equals: when.get("equals").map(text).unwrap_or_default(),
                ..Self::new("required_when")
            };
        }
        Self {
            kind: KEPT.to_string(),
            json: rule.to_string(),
            ..Self::default()
        }
    }

    /// The row `n` of a submission, `None` when the form had no such row.
    fn posted(posted: &PostedForm, n: usize) -> Option<Self> {
        let name = |key: &str| format!("rule_{n}_{key}");
        let get = |key: &str| {
            posted
                .get(&name(key))
                .unwrap_or_default()
                .trim()
                .to_string()
        };
        let kind = posted.get(&name("kind"))?.to_string();
        Some(Self {
            names: {
                let mut seen = HashSet::new();
                posted
                    .checkbox_values(&name("names"))
                    .into_iter()
                    .filter(|n| seen.insert(*n))
                    .take(MAX_NAMES + 1)
                    .map(str::to_string)
                    .collect()
            },
            left: get("left"),
            op: get("op"),
            right: get("right"),
            field: get("field"),
            when_field: get("when_field"),
            when: get("when"),
            equals: posted.get(&name("equals")).unwrap_or_default().to_string(),
            json: get("json"),
            kind,
        })
    }

    /// The rule this row stands for, as `settings.rules` stores it, or the
    /// refusal of an incomplete row beside the control it is about.
    fn rule(&self, n: usize) -> Result<Value, ValidationError> {
        let at = |key: &str| format!("rule_{n}_{key}");
        let chosen = |value: &str, key: &str| {
            if value.is_empty() {
                Err(ValidationError::field(at(key), "Choose a field."))
            } else {
                Ok(value.to_string())
            }
        };
        match self.kind.as_str() {
            "at_least_one" => {
                if self.names.is_empty() {
                    return Err(ValidationError::field(
                        at("names"),
                        "Choose at least one field.",
                    ));
                }
                Ok(json!({ "at_least_one": self.names }))
            }
            "compare" => {
                let left = chosen(&self.left, "left")?;
                let right = chosen(&self.right, "right")?;
                if !OPS.iter().any(|(op, _)| *op == self.op) {
                    return Err(ValidationError::field(at("op"), "Choose a comparison."));
                }
                Ok(json!({ "compare": { "left": left, "op": self.op, "right": right } }))
            }
            "required_when" => {
                let field = chosen(&self.field, "field")?;
                let when_field = chosen(&self.when_field, "when_field")?;
                let when = match self.when.as_str() {
                    "not_empty" => json!({ "field": when_field, "not_empty": true }),
                    "equals" => json!({ "field": when_field, "equals": self.equals.trim() }),
                    _ => {
                        return Err(ValidationError::field(at("when"), "Choose a condition."));
                    }
                };
                Ok(json!({ "required_when": { "field": field, "when": when } }))
            }
            KEPT => serde_json::from_str(&self.json).map_err(|_| {
                ValidationError::form("A rule kept as written could not be read. Remove it.")
            }),
            _ => Err(ValidationError::form(
                "A rule of an unknown kind was posted.",
            )),
        }
    }

    /// The control a problem the kernel found in this row's rule belongs
    /// beside: the one naming `name` when the problem is a field the type
    /// does not have or one a comparison cannot read, else the row's first.
    fn control_for(&self, n: usize, problem: &str) -> String {
        let at = |key: &str| format!("rule_{n}_{key}");
        let named = |name: &str| {
            problem.contains(&format!("'{name}' is not a field"))
                || problem.contains(&format!("'{name}' is not a number"))
        };
        match self.kind.as_str() {
            "compare" if !self.left.is_empty() && named(&self.left) => at("left"),
            "compare" if !self.right.is_empty() && named(&self.right) => at("right"),
            "compare" => at("left"),
            "required_when" if !self.when_field.is_empty() && named(&self.when_field) => {
                at("when_field")
            }
            "required_when" => at("field"),
            _ => at("names"),
        }
    }

    /// The names this row shows that the type does not have.
    fn names_shown(&self) -> Vec<&str> {
        self.names
            .iter()
            .map(String::as_str)
            .chain([
                self.left.as_str(),
                self.right.as_str(),
                self.field.as_str(),
                self.when_field.as_str(),
            ])
            .filter(|n| !n.is_empty())
            .collect()
    }
}

/// The message for a problem the kernel's check found in a rule, as the form
/// shows it.
fn rule_message(problem: &str) -> String {
    let fixed = if problem.contains("is not a field of this type") {
        "Choose a field of this type."
    } else if problem.contains("cannot be compared") {
        "These two fields cannot be compared: choose two numbers, two dates or two texts."
    } else if problem.contains("is not a number, date or text field") {
        "Choose a number, date or text field."
    } else if problem.contains("visible_when") {
        "A condition on another field can hide this field, so no rule may require it."
    } else if problem.contains("may only be named in a condition") {
        "The status can only be named in a condition."
    } else if problem.contains("names no field") {
        "Choose at least one field."
    } else {
        return problem.to_string();
    };
    fixed.to_string()
}

/// The title constraints as the form shows them.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct TitleValues {
    required: bool,
    min_length: String,
    max_length: String,
    pattern: String,
}

/// What the submission of the type form asks for, beside saving.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Action {
    /// Save the type.
    Save,
    /// Show the form again with a new row of this kind.
    Add(String),
    /// Show the form again without row `n`.
    Remove(usize),
}

/// The title constraints and the rules, as the edit form shows them.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct TypeRulesForm {
    title: TitleValues,
    rows: Vec<RuleRow>,
    /// The type holds, or the submission carries, more rules than
    /// [`MAX_ROWS`] or a rule of more fields than [`MAX_NAMES`]: shown as far
    /// as the form goes and never saved, so no rule is cut off.
    too_large: bool,
}

/// How many rows the form saves, and how many a submission is read for:
/// far more than any type needs, so a crafted post cannot make the form
/// loop. A type holding more is shown, and saved only from its config file.
const MAX_ROWS: usize = 100;

/// How many fields one rule of a submission may name.
const MAX_NAMES: usize = 256;

/// How many names a form shown again marks as no field of the type.
const MAX_UNKNOWN: usize = 16;

impl TypeRulesForm {
    /// The form of a type whose `settings` are given.
    pub(super) fn from_settings(settings: &Value) -> Self {
        let tc = settings.get("title_constraints");
        let number = |key: &str| {
            tc.and_then(|t| t.get(key))
                .and_then(Value::as_u64)
                .map(|n| n.to_string())
                .unwrap_or_default()
        };
        let rows: Vec<RuleRow> = settings
            .get("rules")
            .and_then(Value::as_array)
            .map(|rules| rules.iter().map(RuleRow::of).collect())
            .unwrap_or_default();
        Self {
            title: TitleValues {
                required: tc
                    .and_then(|t| t.get("required"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                min_length: number("min_length"),
                max_length: number("max_length"),
                pattern: tc
                    .and_then(|t| t.get("pattern"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
            },
            too_large: Self::over(&rows),
            rows,
        }
    }

    /// The form a submission holds, with what it asks for.
    pub(super) fn from_posted(posted: &PostedForm) -> (Self, Action) {
        let get = |key: &str| posted.get(key).unwrap_or_default().trim().to_string();
        // One row past the most the form saves, to know there are more.
        let rows: Vec<RuleRow> = (0..=MAX_ROWS)
            .map_while(|n| RuleRow::posted(posted, n))
            .collect();
        let form = Self {
            title: TitleValues {
                required: posted.contains("title_required"),
                min_length: get("title_min_length"),
                max_length: get("title_max_length"),
                pattern: posted.get("title_pattern").unwrap_or_default().to_string(),
            },
            too_large: Self::over(&rows),
            rows,
        };
        let action = if posted.contains("add_rule") {
            Action::Add(get("new_rule_kind"))
        } else if let Some(n) =
            (0..form.rows.len()).find(|n| posted.contains(&format!("remove_rule_{n}")))
        {
            Action::Remove(n)
        } else {
            Action::Save
        };
        (form, action)
    }

    /// Whether `rows` are more than the form saves.
    fn over(rows: &[RuleRow]) -> bool {
        rows.len() > MAX_ROWS || rows.iter().any(|r| r.names.len() > MAX_NAMES)
    }

    /// Apply `action`: a row added or removed. `Save` changes nothing, and no
    /// row is added past [`MAX_ROWS`].
    pub(super) fn apply(&mut self, action: &Action) {
        match action {
            Action::Add(kind)
                if self.rows.len() < MAX_ROWS && KINDS.iter().any(|(k, _, _)| k == kind) =>
            {
                self.rows.push(RuleRow::new(kind));
            }
            Action::Remove(n) if *n < self.rows.len() => {
                self.rows.remove(*n);
            }
            _ => {}
        }
    }

    /// The `rules` and `title_constraints` settings this form stores, or every
    /// refusal, each beside its control. `fields` are the type's.
    pub(super) fn settings(
        &self,
        fields: &[FieldDefinition],
    ) -> Result<(Value, Value), Vec<ValidationError>> {
        let mut errors = Vec::new();
        if self.too_large {
            errors.push(ValidationError::form(
                "This form saves at most 100 rules, each naming at most 256 fields, and this \
                 type has more. Nothing was saved: change these rules in the type's config file.",
            ));
        }
        let mut title = serde_json::Map::new();
        if self.title.required {
            title.insert("required".into(), Value::Bool(true));
        }
        for (key, text) in [
            ("min_length", &self.title.min_length),
            ("max_length", &self.title.max_length),
        ] {
            if text.is_empty() {
                continue;
            }
            match text.parse::<u64>() {
                Ok(n) => {
                    title.insert(key.into(), Value::from(n));
                }
                Err(_) => errors.push(ValidationError::field(
                    format!("title_{key}"),
                    "Enter a whole number, 0 or more.",
                )),
            }
        }
        if !self.title.pattern.trim().is_empty() {
            // As typed: a space at either end is part of the pattern.
            title.insert("pattern".into(), Value::from(self.title.pattern.as_str()));
        }
        let title = Value::Object(title);
        for problem in rules::type_problems(fields, &json!({ "title_constraints": title })) {
            let key = ["min_length", "max_length", "pattern", "required"]
                .into_iter()
                .find(|k| problem.starts_with(&format!("title '{k}'")))
                .unwrap_or("max_length");
            let message = if problem.contains("is above 'max_length'") {
                "The minimum length is above the maximum length."
            } else if problem.contains("the most a title holds") {
                "A title holds at most 255 characters."
            } else if key == "pattern" {
                "This pattern cannot be used: it is not a regular expression the site \
                 understands, or it is longer than 1024 bytes."
            } else {
                "Enter a whole number, 0 or more."
            };
            errors.push(ValidationError::field(format!("title_{key}"), message));
        }

        let mut stored = Vec::new();
        for (n, row) in self.rows.iter().enumerate() {
            let rule = match row.rule(n) {
                Ok(rule) => rule,
                Err(e) => {
                    errors.push(e);
                    continue;
                }
            };
            for problem in rules::type_problems(fields, &json!({ "rules": [rule] })) {
                errors.push(ValidationError::field(
                    row.control_for(n, &problem),
                    rule_message(&problem),
                ));
            }
            stored.push(rule);
        }
        if errors.is_empty() {
            let title = if title.as_object().is_some_and(|o| o.is_empty()) {
                Value::Null
            } else {
                title
            };
            Ok((Value::Array(stored), title))
        } else {
            Err(errors)
        }
    }

    /// The form's elements: a fieldset for the title constraints and one for
    /// the rules, for a type whose fields are `fields` and whose title is
    /// called `title_label`. `text` translates what is built here.
    pub(super) fn elements(
        &self,
        fields: &[FieldDefinition],
        title_label: &str,
        anchored: bool,
        text: &super::admin_nav::AdminText,
    ) -> Vec<(String, FormElement)> {
        let title = FormElement::fieldset()
            .title("Title rules")
            .description(
                "What every item's title must be. Items saved before a rule is set keep \
                 their title, and still save while the title is left as it is.",
            )
            .weight(0)
            .child(
                "title_required",
                FormElement::checkbox()
                    .title("The title is required")
                    .default_value(self.title.required)
                    .weight(0),
            )
            .child(
                "title_min_length",
                FormElement::input("number")
                    .title("Shortest title, in characters")
                    .default_value(self.title.min_length.clone())
                    .attribute("min", "0")
                    .attribute("max", "255")
                    .weight(1),
            )
            .child(
                "title_max_length",
                FormElement::input("number")
                    .title("Longest title, in characters")
                    .description("At most 255. Empty: 255.")
                    .default_value(self.title.max_length.clone())
                    .attribute("min", "0")
                    .attribute("max", "255")
                    .weight(2),
            )
            .child(
                "title_pattern",
                FormElement::textfield()
                    .title("Pattern the title matches")
                    .description(
                        "A regular expression the whole title must match, such as \
                         [A-Z].* for a title that starts with a capital letter. Empty: \
                         any title.",
                    )
                    .default_value(self.title.pattern.clone())
                    .attribute("spellcheck", "false")
                    .attribute("autocapitalize", "none")
                    .weight(3),
            );

        // The names every rule may use: the title, then each field.
        let shown_label = |name: &str, label: &str| format!("{label} ({name})");
        let mut names: Vec<(String, String)> = vec![(
            TITLE.to_string(),
            text.plain("{label} (the title)", &[("label", title_label)]),
        )];
        names.extend(
            fields
                .iter()
                .map(|f| (f.field_name.clone(), shown_label(&f.field_name, &f.label))),
        );
        // A name a submission or a stored rule holds that the type lacks
        // keeps its place, marked, so the form shows what was typed.
        // At most a few: they are there to show what was typed beside its
        // refusal, which a save gives whatever the form shows.
        let mut listed: HashSet<String> = names.iter().map(|(n, _)| n.clone()).collect();
        let mut unknown = 0;
        for name in self.rows.iter().flat_map(RuleRow::names_shown) {
            if unknown == MAX_UNKNOWN {
                break;
            }
            if name != rules::STATUS && listed.insert(name.to_string()) {
                unknown += 1;
                names.push((
                    name.to_string(),
                    text.plain("{name} (no such field)", &[("name", name)]),
                ));
            }
        }
        let mut conditions = names.clone();
        conditions.push((
            rules::STATUS.to_string(),
            text.plain("Published (1 published, 0 not)", &[]),
        ));

        let mut rules_set = FormElement::fieldset()
            .title("Rules across fields")
            .description(
                "Each rule names several fields and is checked whenever an item is saved \
                 with a change to one of them. Items saved before a rule is set still save \
                 while those fields are left as they are.",
            )
            .weight(1);
        if anchored {
            rules_set = rules_set.child(
                "anchored_rules",
                FormElement::markup(format!(
                    "<p class=\"form-item__description\">{}</p>",
                    text.html(
                        "A plugin declares more rules on its fields. They are checked too, and \
                         only the plugin changes them.",
                        &[]
                    )
                ))
                .weight(-1),
            );
        }
        for (n, row) in self.rows.iter().enumerate() {
            rules_set = rules_set.child(
                format!("rule_{n}"),
                row_element(n, row, &names, &conditions).weight(n as i32),
            );
        }
        rules_set = rules_set
            .child(
                "new_rule_kind",
                FormElement::select(
                    KINDS
                        .iter()
                        .map(|(k, _, label)| ((*k).to_string(), (*label).to_string()))
                        .collect(),
                )
                .title("New rule")
                .placeholder("")
                .default_value("at_least_one")
                .weight(MAX_ROWS as i32 + 1),
            )
            .child(
                "add_rule",
                FormElement::submit("Add rule")
                    .attribute("class", "button--secondary")
                    .attribute("formnovalidate", "formnovalidate")
                    .weight(MAX_ROWS as i32 + 2),
            );
        vec![
            ("title_rules".to_string(), title),
            ("field_rules".to_string(), rules_set),
        ]
    }
}

/// The fieldset of row `n`.
fn row_element(
    n: usize,
    row: &RuleRow,
    names: &[(String, String)],
    conditions: &[(String, String)],
) -> FormElement {
    let at = |key: &str| format!("rule_{n}_{key}");
    let legend = KINDS
        .iter()
        .find(|(k, _, _)| *k == row.kind)
        .map_or("Rule kept as written", |(_, legend, _)| legend);
    let field_select = |options: &[(String, String)], value: &str, title: &str| {
        FormElement::select(options.to_vec())
            .data_options()
            .title(title)
            .default_value(value.to_string())
    };
    let mut set = FormElement::fieldset().title(legend).child(
        at("kind"),
        FormElement::hidden().default_value(row.kind.clone()),
    );
    set = match row.kind.as_str() {
        "at_least_one" => set.child(
            at("names"),
            FormElement::checkboxes(names.to_vec())
                .data_options()
                .title("Fields, at least one of which is filled in")
                .default_value(json!(row.names))
                .weight(1),
        ),
        "compare" => set
            .child(
                at("left"),
                field_select(names, &row.left, "Field").weight(1),
            )
            .child(
                at("op"),
                FormElement::select(
                    OPS.iter()
                        .map(|(k, l)| ((*k).to_string(), (*l).to_string()))
                        .collect(),
                )
                .title("Must be")
                .placeholder("")
                .default_value(row.op.clone())
                .weight(2),
            )
            .child(
                at("right"),
                field_select(names, &row.right, "Than or as the field")
                    .description(
                        "Two numbers, two dates or two texts. The rule is skipped while \
                         either field is empty.",
                    )
                    .weight(3),
            ),
        "required_when" => set
            .child(
                at("field"),
                field_select(names, &row.field, "Field that becomes required").weight(1),
            )
            .child(
                at("when_field"),
                field_select(conditions, &row.when_field, "When the field").weight(2),
            )
            .child(
                at("when"),
                FormElement::select(
                    WHEN.iter()
                        .map(|(k, l)| ((*k).to_string(), (*l).to_string()))
                        .collect(),
                )
                .title("Condition")
                .placeholder("")
                .default_value(row.when.clone())
                .weight(3),
            )
            .child(
                at("equals"),
                FormElement::textfield()
                    .title("Value")
                    .description(
                        "For equals: the value as the form posts it, such as a list key, \
                         1 for a checked box or nothing for an unchecked one.",
                    )
                    .default_value(row.equals.clone())
                    .weight(4),
            ),
        // The rule as stored, in a read only box: its template prints the
        // value as data, and the box posts it back so a save keeps it.
        _ => set.child(
            at("json"),
            FormElement::textarea(3)
                .title("The rule, as stored")
                .description(
                    "This rule cannot be edited here. It is kept as it is unless you remove it.",
                )
                .default_value(row.json.clone())
                .attribute("readonly", "readonly")
                .attribute("spellcheck", "false")
                .weight(1),
        ),
    };
    set.child(
        format!("remove_rule_{n}"),
        FormElement::submit("Remove this rule")
            .attribute("class", "button--secondary")
            .attribute("formnovalidate", "formnovalidate")
            .weight(10),
    )
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn posted(pairs: &[(&str, &str)]) -> PostedForm {
        PostedForm(
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        )
    }

    #[test]
    fn stored_rules_read_back_as_rows_and_store_the_same() {
        let settings = json!({ "rules": [
            { "at_least_one": ["title", "body"] },
            { "compare": { "left": "a", "op": "le", "right": "b" } },
            { "required_when": { "field": "c", "when": { "field": "d", "not_empty": true } } },
            { "required_when": { "field": "c", "when": [
                { "field": "d", "equals": "x" }, { "field": "e", "equals": "y" } ] } }
        ] });
        let form = TypeRulesForm::from_settings(&settings);
        assert_eq!(form.rows.len(), 4);
        assert_eq!(form.rows[3].kind, KEPT);
        for (n, row) in form.rows.iter().enumerate() {
            assert_eq!(row.rule(n).unwrap(), settings["rules"][n], "row {n}");
        }
    }

    #[test]
    fn a_row_is_added_and_removed_by_the_button_pressed() {
        let (mut form, action) = TypeRulesForm::from_posted(&posted(&[
            ("rule_0_kind", "compare"),
            ("rule_0_left", "a"),
            ("new_rule_kind", "required_when"),
            ("add_rule", ""),
        ]));
        assert_eq!(action, Action::Add("required_when".into()));
        form.apply(&action);
        assert_eq!(form.rows.len(), 2);
        let (mut form, action) = TypeRulesForm::from_posted(&posted(&[
            ("rule_0_kind", "compare"),
            ("remove_rule_0", ""),
        ]));
        assert_eq!(action, Action::Remove(0));
        form.apply(&action);
        assert!(form.rows.is_empty());
    }

    #[test]
    fn an_incomplete_row_is_refused_beside_its_control() {
        let row = RuleRow::new("compare");
        let err = row.rule(2).unwrap_err();
        assert_eq!(err.field.as_deref(), Some("rule_2_left"));
    }

    fn fields() -> Vec<FieldDefinition> {
        serde_json::from_value(json!([
            { "field_name": "a", "field_type": { "Text": { "max_length": null } }, "label": "A" },
            { "field_name": "n", "field_type": "Integer", "label": "N" },
            { "field_name": "d", "field_type": "Date", "label": "D" },
            { "field_name": "b", "field_type": "Boolean", "label": "B" },
            { "field_name": "v", "field_type": { "Text": { "max_length": null } }, "label": "V",
              "settings": { "visible_when": { "field": "b", "equals": "1" } } }
        ]))
        .unwrap()
    }

    /// The refusals of `form`, as (control, message).
    fn refusals(form: &TypeRulesForm) -> Vec<(Option<String>, String)> {
        form.settings(&fields())
            .unwrap_err()
            .into_iter()
            .map(|e| (e.field, e.message))
            .collect()
    }

    /// A type holding more rules than the form saves is shown and never
    /// saved, so no rule past the last row is dropped; no row is added past
    /// the most, and a submission one row over is refused as well.
    #[test]
    fn more_rules_than_the_form_saves_are_never_cut_off() {
        let rule = json!({ "at_least_one": ["a"] });
        let settings = json!({ "rules": vec![rule.clone(); MAX_ROWS + 1] });
        let form = TypeRulesForm::from_settings(&settings);
        assert_eq!(form.rows.len(), MAX_ROWS + 1, "every stored rule is shown");
        let refused = refusals(&form);
        assert_eq!(refused.len(), 1, "{refused:?}");
        assert_eq!(refused[0].0, None, "a refusal of the whole form");

        let mut full = TypeRulesForm::from_settings(&json!({ "rules": vec![rule; MAX_ROWS] }));
        assert!(full.settings(&fields()).is_ok(), "the most the form saves");
        full.apply(&Action::Add("compare".into()));
        assert_eq!(full.rows.len(), MAX_ROWS, "no row added past the most");

        let mut pairs: Vec<(String, String)> = Vec::new();
        for n in 0..=MAX_ROWS {
            pairs.push((format!("rule_{n}_kind"), "at_least_one".into()));
            pairs.push((format!("rule_{n}_names[]"), "a".into()));
        }
        pairs.push((format!("remove_rule_{MAX_ROWS}"), String::new()));
        let (mut posted, action) = TypeRulesForm::from_posted(&PostedForm(pairs));
        assert_eq!(
            action,
            Action::Remove(MAX_ROWS),
            "the last row's own button"
        );
        assert!(refusals(&posted).len() == 1, "one row over is not saved");
        posted.apply(&action);
        posted.too_large = TypeRulesForm::over(&posted.rows);
        assert!(
            posted.settings(&fields()).is_ok(),
            "removed down to the most"
        );
    }

    /// The names a row posts are read once each and no more than a rule may
    /// name: a post of more is refused, never cut short and saved.
    #[test]
    fn a_rows_names_are_read_once_each_and_bounded() {
        let mut pairs = vec![("rule_0_kind".to_string(), "at_least_one".to_string())];
        for _ in 0..3 {
            pairs.push(("rule_0_names[]".into(), "a".into()));
        }
        let (form, _) = TypeRulesForm::from_posted(&PostedForm(pairs.clone()));
        assert_eq!(form.rows[0].names, vec!["a".to_string()]);
        for n in 0..(MAX_NAMES * 4) {
            pairs.push(("rule_0_names[]".into(), format!("x{n}")));
        }
        let (form, _) = TypeRulesForm::from_posted(&PostedForm(pairs));
        assert_eq!(form.rows[0].names.len(), MAX_NAMES + 1);
        assert!(form.too_large);
        assert!(form.settings(&fields()).is_err());
    }

    /// A title pattern is stored as typed: a space at either end is part of
    /// it, and a pattern of spaces alone is no pattern.
    #[test]
    fn a_title_pattern_is_stored_as_typed() {
        let (form, _) = TypeRulesForm::from_posted(&posted(&[("title_pattern", "a| b ")]));
        let (_, title) = form.settings(&fields()).unwrap();
        assert_eq!(title["pattern"], "a| b ");
        let (form, _) = TypeRulesForm::from_posted(&posted(&[("title_pattern", "  ")]));
        let (_, title) = form.settings(&fields()).unwrap();
        assert!(title.is_null(), "{title}");
    }

    /// Every problem the kernel's check finds in a rule or a title constraint
    /// the form can post is shown with the form's own message, beside the
    /// control it is about: the wording `rules.rs` gives each problem is what
    /// this form reads, and a change to it fails here.
    #[test]
    fn every_problem_the_kernel_finds_is_placed_and_worded_by_the_form() {
        let row = |pairs: &[(&str, &str)]| {
            let (form, _) = TypeRulesForm::from_posted(&posted(pairs));
            refusals(&form)
        };
        let cases: Vec<(Vec<(&str, &str)>, &str, &str)> = vec![
            (
                vec![("rule_0_kind", "at_least_one"), ("rule_0_names[]", "gone")],
                "rule_0_names",
                "Choose a field of this type.",
            ),
            (
                vec![
                    ("rule_0_kind", "compare"),
                    ("rule_0_left", "a"),
                    ("rule_0_op", "lt"),
                    ("rule_0_right", "gone"),
                ],
                "rule_0_right",
                "Choose a field of this type.",
            ),
            (
                vec![
                    ("rule_0_kind", "compare"),
                    ("rule_0_left", "n"),
                    ("rule_0_op", "lt"),
                    ("rule_0_right", "d"),
                ],
                "rule_0_left",
                "These two fields cannot be compared: choose two numbers, two dates or two texts.",
            ),
            (
                vec![
                    ("rule_0_kind", "compare"),
                    ("rule_0_left", "n"),
                    ("rule_0_op", "lt"),
                    ("rule_0_right", "b"),
                ],
                "rule_0_right",
                "Choose a number, date or text field.",
            ),
            (
                vec![
                    ("rule_0_kind", "compare"),
                    ("rule_0_left", "status"),
                    ("rule_0_op", "lt"),
                    ("rule_0_right", "n"),
                ],
                "rule_0_left",
                "The status can only be named in a condition.",
            ),
            (
                vec![
                    ("rule_0_kind", "required_when"),
                    ("rule_0_field", "v"),
                    ("rule_0_when_field", "a"),
                    ("rule_0_when", "not_empty"),
                ],
                "rule_0_field",
                "A condition on another field can hide this field, so no rule may require it.",
            ),
            (
                vec![
                    ("rule_0_kind", "required_when"),
                    ("rule_0_field", "a"),
                    ("rule_0_when_field", "gone"),
                    ("rule_0_when", "not_empty"),
                ],
                "rule_0_when_field",
                "Choose a field of this type.",
            ),
            (
                vec![("title_min_length", "10"), ("title_max_length", "5")],
                "title_min_length",
                "The minimum length is above the maximum length.",
            ),
            (
                vec![("title_max_length", "300")],
                "title_max_length",
                "A title holds at most 255 characters.",
            ),
            (
                vec![("title_min_length", "300")],
                "title_min_length",
                "A title holds at most 255 characters.",
            ),
            (
                vec![("title_pattern", "([a-z")],
                "title_pattern",
                "This pattern cannot be used: it is not a regular expression the site \
                 understands, or it is longer than 1024 bytes.",
            ),
        ];
        for (pairs, control, message) in cases {
            let refused = row(&pairs);
            assert_eq!(
                refused,
                vec![(Some(control.to_string()), message.to_string())],
                "{pairs:?}"
            );
        }
    }
}
