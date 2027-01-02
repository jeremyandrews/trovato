//! Rules across the fields of an item type, and the item title's own
//! constraints: how a type holds them, the check a type save runs on them
//! ([`type_problems`]) and the judgement of one write against them
//! ([`check`]).
//!
//! The rules are stored on the type, in `item_type.settings.rules`, a list of
//! rules (JSON, so a stored type needs no migration), read as [`TypeRule`]s:
//!
//! | Rule | Shape | Code |
//! |---|---|---|
//! | at least one | `{"at_least_one": ["title", "body"]}` | `at_least_one` |
//! | comparison | `{"compare": {"left": "cfp_closes", "op": "lt", "right": "event_ends"}}` | `compare` |
//! | required when | `{"required_when": {"field": "other_detail", "when": {"field": "topic", "equals": "other"}}}` | `required_when` |
//! | required when, every condition of a list | `{"required_when": {"field": "alt", "when": [{"field": "decorative", "equals": ""}, {"field": "status", "equals": "1"}]}}` | `required_when` |
//!
//! A condition says `equals`, compared as the form posts the value (a
//! Boolean is `"1"` checked and `""` not, every value it takes as unchecked,
//! absent included, reading as `""`), or
//! `not_empty`. A `when` list holds only while every one of its conditions
//! holds; one condition object is the list of that one. The refusal names
//! each condition in words ("Alternative text is required when Decorative is
//! not checked and the item is published.").
//!
//! A plugin anchors a rule on one of its fields (`FieldDefinition::rule`, or
//! `FieldDefinition::required_when_all` for a `when` list, stored in the
//! field's `settings.rules`); [`TypeRules::from_settings`] lifts those into
//! the type's rules, so a rule is judged the same wherever it was declared.
//! `"title"` names the item title in every rule, and
//! `settings.title_constraints` gives it `required`, `min_length`,
//! `max_length` (at most 255, its column's size) and `pattern`. `"status"`
//! ([`STATUS`]) names the item's status in a condition, and only there:
//! `"1"` published, `"0"` not.
//!
//! `compare` orders numbers (`Integer`, `Float`) as numbers, dates (`Date`,
//! `DateTime`) by their date, and text (`Text`, the title) by the Unicode code
//! points of the trimmed values; it is skipped while either side is empty.
//! A `required_when` field may not have a `visible_when`, so a form never
//! demands a field it does not show.
//!
//! On an update a rule is judged only when the write changes a field it
//! names, its conditions' included (a change of status is one: publishing an
//! image without alt text is refused), so an item saved before the rule
//! existed stays editable while the edit leaves those fields alone. A stored
//! rule the kernel cannot use (one saved before this check, or naming a field
//! since deleted) is skipped with a warning, never refused for.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tracing::warn;
use trovato_sdk::types::{CompareOp, CompareRule, FieldDefinition, FieldType, Rule, RuleCondition};

use crate::content::constraints::{self, is_empty};
use crate::content::field_values::FieldValueError;

/// The name every rule uses for the item title.
pub const TITLE: &str = "title";

/// The name a condition uses for the item's status, compared as the form
/// posts it: `"1"` published, `"0"` not. Only a condition reads it.
pub const STATUS: &str = "status";

/// A rule as the kernel reads it from a type: the SDK's [`Rule`], whose
/// `required_when` condition may also be a list of conditions that must all
/// hold ([`Conditions`]). Stored and parsed in the same JSON as [`Rule`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TypeRule {
    /// At least one of the named fields is not empty (code `at_least_one`).
    AtLeastOne(Vec<String>),
    /// Two fields of one comparable kind stand in an order (code `compare`).
    Compare(CompareRule),
    /// A field is required while its conditions hold (code `required_when`).
    RequiredWhen(RequiredWhen),
}

/// The field and conditions of a [`TypeRule::RequiredWhen`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequiredWhen {
    /// The field that is required while `when` holds.
    pub field: String,
    /// One condition, or a list of them that must all hold.
    pub when: Conditions,
}

/// A `required_when` rule's `when`: one condition object, or a list of them
/// that holds only when every one holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Conditions {
    /// One condition, as the SDK's [`trovato_sdk::types::RequiredWhenRule`]
    /// holds it.
    One(RuleCondition),
    /// Conditions that must all hold.
    All(Vec<RuleCondition>),
}

impl Conditions {
    /// Every condition, in order.
    pub fn all(&self) -> &[RuleCondition] {
        match self {
            Self::One(condition) => std::slice::from_ref(condition),
            Self::All(conditions) => conditions,
        }
    }
}

impl From<Rule> for TypeRule {
    fn from(rule: Rule) -> Self {
        match rule {
            Rule::AtLeastOne(names) => Self::AtLeastOne(names),
            Rule::Compare(c) => Self::Compare(c),
            Rule::RequiredWhen(r) => Self::RequiredWhen(RequiredWhen {
                field: r.field,
                when: Conditions::One(r.when),
            }),
        }
    }
}

impl PartialEq<Rule> for TypeRule {
    fn eq(&self, other: &Rule) -> bool {
        match (self, other) {
            (Self::AtLeastOne(a), Rule::AtLeastOne(b)) => a == b,
            (Self::Compare(a), Rule::Compare(b)) => a == b,
            (Self::RequiredWhen(a), Rule::RequiredWhen(b)) => {
                a.field == b.field && a.when.all() == std::slice::from_ref(&b.when)
            }
            _ => false,
        }
    }
}

/// The longest title the item's column holds, in characters.
pub const TITLE_COLUMN_LENGTH: usize = 255;

/// The keys `settings.title_constraints` may hold.
const TITLE_KEYS: [&str; 4] = ["required", "min_length", "max_length", "pattern"];

/// The constraints of the item title (`settings.title_constraints`), the
/// usable ones.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TitleConstraints {
    /// Whether an empty title is refused (code `required`).
    pub required: bool,
    /// The fewest characters, after trimming.
    pub min_length: Option<usize>,
    /// The most characters, after trimming.
    pub max_length: Option<usize>,
    /// A `regex` expression the whole trimmed title matches.
    pub pattern: Option<String>,
}

impl TitleConstraints {
    /// Whether no title constraint is set.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Read `settings.title_constraints`: the usable constraints, and a
    /// description of each unusable one.
    fn read(settings: &Value) -> (Self, Vec<String>) {
        let mut title = Self::default();
        let mut problems = Vec::new();
        let Some(declared) = settings.get("title_constraints") else {
            return (title, problems);
        };
        if declared.is_null() {
            return (title, problems);
        }
        let Some(declared) = declared.as_object() else {
            problems.push("title_constraints must be an object".to_string());
            return (title, problems);
        };
        let length = |value: &Value| {
            value
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .ok_or_else(|| "must be a whole number, not negative".to_string())
        };
        for (key, value) in declared {
            if !TITLE_KEYS.contains(&key.as_str()) {
                problems.push(format!("title '{key}' is not a constraint"));
                continue;
            }
            if value.is_null() {
                continue;
            }
            let read = match key.as_str() {
                "required" => value
                    .as_bool()
                    .map(|b| title.required = b)
                    .ok_or_else(|| "must be true or false".to_string()),
                "min_length" => length(value).and_then(|n| {
                    if n > TITLE_COLUMN_LENGTH {
                        Err(format!(
                            "is above {TITLE_COLUMN_LENGTH}, the most a title holds"
                        ))
                    } else {
                        title.min_length = Some(n);
                        Ok(())
                    }
                }),
                "max_length" => length(value).and_then(|n| {
                    if n > TITLE_COLUMN_LENGTH {
                        Err(format!(
                            "is above {TITLE_COLUMN_LENGTH}, the most a title holds"
                        ))
                    } else {
                        title.max_length = Some(n);
                        Ok(())
                    }
                }),
                _ => value
                    .as_str()
                    .ok_or_else(|| "must be text".to_string())
                    .and_then(|p| constraints::compiled(p).map(|_| p.to_string()))
                    .map(|p| title.pattern = Some(p)),
            };
            if let Err(problem) = read {
                problems.push(format!("title '{key}' {problem}"));
            }
        }
        if let (Some(min), Some(max)) = (title.min_length, title.max_length)
            && min > max
        {
            problems.push("title 'min_length' is above 'max_length'".to_string());
            title.min_length = None;
            title.max_length = None;
        }
        (title, problems)
    }
}

/// A type's rules, field anchored ones lifted, and its title's constraints:
/// what [`check`] judges a write against.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TypeRules {
    /// The rules, the type's own first, then those its fields anchor.
    pub rules: Vec<TypeRule>,
    /// The title's constraints.
    pub title: TitleConstraints,
    /// The title's label, which messages name it by.
    pub title_label: String,
    /// The fields whose stored value the writer of an update is not shown. The rules
    /// judge what they see, or the answer would tell of the value.
    pub unseen: Vec<String>,
    /// Those of `unseen` the write keeps, not having been sent a value for them.
    pub kept: Vec<String>,
    /// The links the form of the write showed, by field: one to the same item is not
    /// looked up again, so the answer does not tell a hidden item from one that is gone.
    pub shown: Map<String, Value>,
    /// Whether each value a write changes must be of its field's kind
    /// ([`crate::content::field_value::check_kinds`]): of a comment type.
    pub kinds_kept: bool,
}

impl TypeRules {
    /// The rules and title constraints of a type whose `settings` and field
    /// definitions are given, `title_label` the type's (`"Title"` when it has
    /// none). A rule or constraint the kernel cannot use is left out, with a
    /// warning.
    pub fn from_settings(
        type_name: &str,
        settings: &Value,
        fields: &[FieldDefinition],
        title_label: Option<&str>,
    ) -> Self {
        let (mut rules, mut problems) = read_rules(settings.get("rules"), "rules");
        for (rule, field_problems) in fields.iter().map(anchored) {
            problems.extend(field_problems);
            for rule in rule {
                if !rules.contains(&rule) {
                    rules.push(rule);
                }
            }
        }
        let (title, title_problems) = TitleConstraints::read(settings);
        problems.extend(title_problems);
        if !problems.is_empty() {
            warn!(
                type_name,
                problems = ?problems,
                "a type's stored rules cannot all be used; judging without them"
            );
        }
        Self {
            rules,
            title,
            title_label: title_label
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .unwrap_or("Title")
                .to_string(),
            unseen: Vec::new(),
            kept: Vec::new(),
            shown: Map::new(),
            kinds_kept: false,
        }
    }

    /// Whether the type has no rule and no title constraint, so a write has
    /// nothing here to be judged against.
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty() && self.title.is_empty()
    }

    /// Whether a form and the JSON API let the title be empty: an
    /// `at_least_one` rule names it, so the rule decides, and no title
    /// constraint requires it.
    pub fn title_optional(&self) -> bool {
        !self.title.required
            && self.rules.iter().any(
                |r| matches!(r, TypeRule::AtLeastOne(names) if names.iter().any(|n| n == TITLE)),
            )
    }

    /// Whether the kernel's judgement decides an empty title: a title
    /// constraint requires it, or an `at_least_one` rule names it. The forms
    /// and the JSON API then leave an empty title to it, so it is refused
    /// with the same field, code and message on every path.
    pub fn judges_empty_title(&self) -> bool {
        self.title.required || self.title_optional()
    }
}

/// Read a list of rules from `raw` (labelled `at` in a problem): the rules
/// that parse, and a description of each that does not.
fn read_rules(raw: Option<&Value>, at: &str) -> (Vec<TypeRule>, Vec<String>) {
    match raw {
        None | Some(Value::Null) => (Vec::new(), Vec::new()),
        Some(Value::Array(list)) => {
            let mut rules = Vec::new();
            let mut problems = Vec::new();
            for (n, raw) in list.iter().enumerate() {
                match serde_json::from_value::<TypeRule>(raw.clone()) {
                    Ok(rule) => rules.push(rule),
                    Err(e) => problems.push(format!("{at}[{n}] is not a rule: {e}")),
                }
            }
            (rules, problems)
        }
        Some(_) => (Vec::new(), vec![format!("{at} must be a list")]),
    }
}

/// The rules `field` anchors in its `settings.rules`, and the problems of
/// those that do not parse.
fn anchored(field: &FieldDefinition) -> (Vec<TypeRule>, Vec<String>) {
    if field.settings.get("rules").is_none() {
        return (Vec::new(), Vec::new());
    }
    read_rules(
        field.settings.get("rules"),
        &format!("field '{}' rules", field.field_name),
    )
}

/// The field names `rule` names, in order: a `required_when` names its
/// field, then the field of each condition.
pub fn names(rule: &TypeRule) -> Vec<&str> {
    match rule {
        TypeRule::AtLeastOne(names) => names.iter().map(String::as_str).collect(),
        TypeRule::Compare(c) => vec![c.left.as_str(), c.right.as_str()],
        TypeRule::RequiredWhen(r) => std::iter::once(r.field.as_str())
            .chain(r.when.all().iter().map(|c| c.field.as_str()))
            .collect(),
    }
}

/// Whether `rule` reads [`STATUS`] as a value of its own, which only a
/// condition may.
fn status_as_value(rule: &TypeRule) -> bool {
    match rule {
        TypeRule::AtLeastOne(names) => names.iter().any(|n| n == STATUS),
        TypeRule::Compare(c) => c.left == STATUS || c.right == STATUS,
        TypeRule::RequiredWhen(r) => r.field == STATUS,
    }
}

/// What `compare` orders a field's values as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Comparable {
    Number,
    Date,
    Text,
}

impl Comparable {
    fn of(name: &str, fields: &[FieldDefinition]) -> Option<Self> {
        if name == TITLE {
            return Some(Self::Text);
        }
        match &fields.iter().find(|f| f.field_name == name)?.field_type {
            FieldType::Integer | FieldType::Float => Some(Self::Number),
            FieldType::Date | FieldType::DateTime => Some(Self::Date),
            FieldType::Text { .. } => Some(Self::Text),
            _ => None,
        }
    }

    fn word(self) -> &'static str {
        match self {
            Self::Number => "a number",
            Self::Date => "a date",
            Self::Text => "text",
        }
    }
}

/// Why a type with `fields` and `settings` cannot hold its rules and title
/// constraints, each in words: a list that does not parse, a rule naming a
/// field the type does not have, a `compare` between fields of different or
/// no comparable kinds, a `required_when` on a field with a `visible_when`
/// (a form would demand a field it can hide), a condition (each of a `when`
/// list) that does not say `equals` or `not_empty` or reads a field the type
/// does not have, an empty `when` list, `status` named anywhere but in a
/// condition, an unusable title constraint. Empty when it can.
///
/// The one check every type save runs: the type registry's create, replace,
/// update and field edits, a plugin's declaration, a config import.
pub fn type_problems(fields: &[FieldDefinition], settings: &Value) -> Vec<String> {
    let (mut rules, mut problems) = read_rules(settings.get("rules"), "rules");
    for (rule, field_problems) in fields.iter().map(anchored) {
        rules.extend(rule);
        problems.extend(field_problems);
    }
    let known: HashSet<&str> = fields
        .iter()
        .map(|f| f.field_name.as_str())
        .chain([TITLE])
        .collect();
    for rule in &rules {
        problems.extend(rule_problems(rule, fields, &known));
    }
    problems.extend(TitleConstraints::read(settings).1);
    problems
}

/// [`type_problems`] as one message, `None` when there are none.
pub fn type_problem(fields: &[FieldDefinition], settings: &Value) -> Option<String> {
    let problems = type_problems(fields, settings);
    (!problems.is_empty()).then(|| format!("rules: {}.", problems.join("; ")))
}

fn rule_problems(
    rule: &TypeRule,
    fields: &[FieldDefinition],
    known: &HashSet<&str>,
) -> Vec<String> {
    let mut problems: Vec<String> = Vec::new();
    let mut unknown: HashSet<&str> = HashSet::new();
    for name in names(rule) {
        if name != STATUS && !known.contains(name) && unknown.insert(name) {
            problems.push(format!("'{name}' is not a field of this type"));
        }
    }
    if status_as_value(rule) {
        problems.push(format!("'{STATUS}' may only be named in a condition"));
    }
    match rule {
        TypeRule::AtLeastOne(names) if names.is_empty() => {
            problems.push("at_least_one names no field".to_string());
        }
        TypeRule::AtLeastOne(_) => {}
        TypeRule::Compare(c) if problems.is_empty() => {
            match (
                Comparable::of(&c.left, fields),
                Comparable::of(&c.right, fields),
            ) {
                (Some(a), Some(b)) if a != b => problems.push(format!(
                    "compare: '{}' is {} and '{}' is {}, which cannot be compared",
                    c.left,
                    a.word(),
                    c.right,
                    b.word()
                )),
                (Some(_), Some(_)) => {}
                (a, _) => {
                    let name = if a.is_none() { &c.left } else { &c.right };
                    problems.push(format!(
                        "compare: '{name}' is not a number, date or text field"
                    ));
                }
            }
        }
        TypeRule::Compare(_) => {}
        TypeRule::RequiredWhen(r) => {
            if fields
                .iter()
                .any(|f| f.field_name == r.field && f.visible_when_condition().is_some())
            {
                problems.push(format!(
                    "required_when: '{}' has a visible_when that can hide it",
                    r.field
                ));
            }
            if r.when.all().is_empty() {
                problems.push(format!("required_when on '{}' names no condition", r.field));
            }
            for condition in r.when.all() {
                if condition.equals.is_some() == condition.not_empty {
                    problems.push(format!(
                        "required_when on '{}': the condition on '{}' needs one of 'equals' or 'not_empty'",
                        r.field, condition.field
                    ));
                }
            }
        }
    }
    problems
}

/// One item's title, fields and status, as a write stores them or as
/// stored.
#[derive(Debug, Clone, Copy)]
pub struct Values<'a> {
    /// The item title.
    pub title: &'a str,
    /// The field map.
    pub fields: &'a Value,
    /// The item's status (`1` published, `0` not), which a condition on
    /// [`STATUS`] reads; `None` where the caller has none to give, and then
    /// the condition reads it as empty.
    pub status: Option<i16>,
}

impl<'a> Values<'a> {
    /// The value `name` names: the title as text, the status as the form
    /// posts it (`"1"` or `"0"`), or the field's value.
    fn get(&self, name: &str) -> Option<std::borrow::Cow<'a, Value>> {
        if name == STATUS {
            self.status
                .map(|s| std::borrow::Cow::Owned(Value::String(s.to_string())))
        } else if name == TITLE {
            Some(std::borrow::Cow::Owned(Value::String(
                self.title.to_string(),
            )))
        } else {
            self.fields.get(name).map(std::borrow::Cow::Borrowed)
        }
    }
}

/// The first value of a field that holds several.
fn first(value: Option<&Value>) -> Option<&Value> {
    crate::content::field_value::form_values(value)
        .into_iter()
        .find(|v| !is_empty(Some(v)))
}

/// The text a condition's `equals` compares, as the form posts it: a
/// Boolean is `"1"` or `""`, a number as written, text trimmed.
fn condition_text(value: Option<&Value>) -> String {
    match first(value).map(|v| v.get("value").unwrap_or(v)) {
        Some(Value::Bool(true)) => "1".to_string(),
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

/// Where `left` stands against `right` as `kind`; `None` when either is not
/// a value of that kind (its shape is another check's to refuse).
fn order(kind: Comparable, left: &Value, right: &Value) -> Option<std::cmp::Ordering> {
    match kind {
        // Two whole numbers compare exactly, at any magnitude; a number
        // with a fraction compares as a float.
        Comparable::Number => match (
            constraints::integer_of(left),
            constraints::integer_of(right),
        ) {
            (Some(a), Some(b)) => Some(a.cmp(&b)),
            _ => constraints::number_of(left)?.partial_cmp(&constraints::number_of(right)?),
        },
        Comparable::Date => Some(constraints::date_of(left)?.cmp(&constraints::date_of(right)?)),
        Comparable::Text => {
            let text = |v: &Value| match v.get("value").unwrap_or(v) {
                Value::String(s) => Some(s.trim().to_string()),
                Value::Number(n) => Some(n.to_string()),
                _ => None,
            };
            Some(text(left)?.cmp(&text(right)?))
        }
    }
}

fn holds(op: CompareOp, ordering: std::cmp::Ordering) -> bool {
    use std::cmp::Ordering::{Equal, Greater, Less};
    match op {
        CompareOp::Lt => ordering == Less,
        CompareOp::Le => ordering != Greater,
        CompareOp::Gt => ordering == Greater,
        CompareOp::Ge => ordering != Less,
        CompareOp::Eq => ordering == Equal,
        CompareOp::Ne => ordering != Equal,
    }
}

/// Judge one write against a type's title constraints and rules: every
/// refusal, or none.
///
/// `input` is the title and field map the write stores (on an update, the
/// input merged over the stored item) and `stored` the item as stored
/// (`None` on a create). On an update the title is judged only when it
/// changes, and a rule only when a field it names changes. A rule's refusal
/// names its first field, and an empty value is skipped by every rule but
/// `at_least_one` and `required_when`, which are about empty values.
pub fn check(
    rules: &TypeRules,
    definitions: &[FieldDefinition],
    input: Values<'_>,
    stored: Option<Values<'_>>,
) -> Vec<FieldValueError> {
    if rules.is_empty() {
        return Vec::new();
    }
    // Compared where they are held, so a lookup builds no value.
    let changed = |name: &str| {
        stored.is_none_or(|s| {
            if name == STATUS {
                s.status != input.status
            } else if name == TITLE {
                s.title != input.title
            } else {
                s.fields.get(name) != input.fields.get(name)
            }
        })
    };
    let label = |name: &str| -> String {
        if name == TITLE {
            rules.title_label.clone()
        } else {
            definitions
                .iter()
                .find(|d| d.field_name == name)
                .map_or_else(|| name.to_string(), |d| d.label.clone())
        }
    };
    let known = |name: &str| {
        name == TITLE || name == STATUS || definitions.iter().any(|d| d.field_name == name)
    };

    let mut errors = Vec::new();
    if !rules.title.is_empty() && changed(TITLE) {
        errors.extend(check_title(&rules.title, &rules.title_label, input.title));
    }
    for rule in &rules.rules {
        let named = names(rule);
        if !named.iter().all(|n| known(n)) {
            warn!(rule = ?rule, "a rule names a field the type does not have; skipping it");
            continue;
        }
        let unusable = status_as_value(rule)
            || matches!(rule, TypeRule::RequiredWhen(r) if r.when.all().is_empty());
        if unusable {
            warn!(rule = ?rule, "a rule the kernel cannot judge (status outside a condition, or no condition); skipping it");
            continue;
        }
        if !named.iter().any(|n| changed(n)) {
            continue;
        }
        match rule {
            TypeRule::AtLeastOne(names) => {
                if names.iter().all(|n| is_empty(input.get(n).as_deref())) {
                    let labels: Vec<String> = names.iter().map(|n| label(n)).collect();
                    let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
                    errors.push(FieldValueError::coded(
                        &names[0],
                        constraints::AT_LEAST_ONE,
                        constraints::at_least_one_message(&labels),
                    ));
                }
            }
            TypeRule::Compare(c) => {
                let (Some(kind), Some(right_kind)) = (
                    Comparable::of(&c.left, definitions),
                    Comparable::of(&c.right, definitions),
                ) else {
                    continue;
                };
                if kind != right_kind {
                    continue;
                }
                let left = input.get(&c.left);
                let right = input.get(&c.right);
                let (Some(left), Some(right)) = (first(left.as_deref()), first(right.as_deref()))
                else {
                    continue;
                };
                if order(kind, left, right).is_some_and(|o| !holds(c.op, o)) {
                    errors.push(FieldValueError::coded(
                        &c.left,
                        constraints::COMPARE,
                        constraints::compare_message(
                            &label(&c.left),
                            c.op,
                            &label(&c.right),
                            kind == Comparable::Date,
                        ),
                    ));
                }
            }
            TypeRule::RequiredWhen(r) => {
                let conditions = r.when.all();
                if conditions
                    .iter()
                    .all(|c| condition_holds(c, input, definitions))
                    && is_empty(input.get(&r.field).as_deref())
                {
                    let phrases: Vec<String> = conditions
                        .iter()
                        .map(|c| condition_phrase(c, &label(&c.field), definitions))
                        .collect();
                    errors.push(FieldValueError::coded(
                        &r.field,
                        constraints::REQUIRED_WHEN,
                        constraints::required_when_all_message(&label(&r.field), &phrases),
                    ));
                }
            }
        }
    }
    errors
}

/// A condition in words, for a refusal: `"the item is published"`,
/// `"Decorative is not checked"`, `"Topic is other"`, `"Company is filled
/// in"`. `label` is the label of the field it reads.
fn condition_phrase(
    condition: &RuleCondition,
    label: &str,
    definitions: &[FieldDefinition],
) -> String {
    let equals = condition.equals.as_deref().map(str::trim);
    if condition.field == STATUS {
        return match equals {
            Some("1") => "the item is published".to_string(),
            Some("0") => "the item is not published".to_string(),
            Some(other) => format!("the status is {other}"),
            None => "the item has a status".to_string(),
        };
    }
    let boolean = definitions
        .iter()
        .any(|d| d.field_name == condition.field && matches!(d.field_type, FieldType::Boolean));
    match equals {
        Some("1") if boolean => format!("{label} is checked"),
        Some("") if boolean => format!("{label} is not checked"),
        Some("") => format!("{label} is empty"),
        Some(value) => format!("{label} is {value}"),
        None => format!("{label} is filled in"),
    }
}

fn condition_holds(
    when: &RuleCondition,
    input: Values<'_>,
    definitions: &[FieldDefinition],
) -> bool {
    let value = input.get(&when.field);
    let boolean = definitions
        .iter()
        .any(|d| d.field_name == when.field && matches!(d.field_type, FieldType::Boolean));
    match &when.equals {
        // A Boolean reads as the form reads it: every value the field
        // accepts as unchecked (`false`, `0`, `"false"`, `"off"`, absent) is
        // `""`, every checked one `"1"`.
        Some(equals) if boolean => {
            let text = if crate::content::field_value::form_checked(first(value.as_deref())) {
                "1"
            } else {
                ""
            };
            text == equals.trim()
        }
        Some(equals) => condition_text(value.as_deref()) == equals.trim(),
        None => when.not_empty && !is_empty(value.as_deref()),
    }
}

/// Judge a changed title against its constraints.
fn check_title(title: &TitleConstraints, label: &str, value: &str) -> Vec<FieldValueError> {
    let value = value.trim();
    if value.is_empty() {
        return if title.required {
            vec![FieldValueError::coded(
                TITLE,
                constraints::REQUIRED,
                constraints::required_message(label),
            )]
        } else {
            Vec::new()
        };
    }
    let mut errors = Vec::new();
    let count = value.chars().count();
    if let Some(min) = title.min_length.filter(|min| count < *min) {
        errors.push(FieldValueError::coded(
            TITLE,
            constraints::MIN_LENGTH,
            constraints::min_length_message(label, min),
        ));
    }
    if let Some(max) = title.max_length.filter(|max| count > *max) {
        errors.push(FieldValueError::coded(
            TITLE,
            constraints::MAX_LENGTH,
            constraints::max_length_message(label, max),
        ));
    }
    if let Some(pattern) = &title.pattern
        && let Ok(regex) = constraints::compiled(pattern)
        && !regex.is_match(value)
    {
        errors.push(FieldValueError::coded(
            TITLE,
            constraints::PATTERN,
            constraints::pattern_message(label),
        ));
    }
    errors
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;
    use trovato_sdk::types::{CompareRule, RequiredWhenRule};

    fn defs() -> Vec<FieldDefinition> {
        serde_json::from_value(json!([
            { "field_name": "opens", "field_type": "Date", "label": "Opens" },
            { "field_name": "closes", "field_type": "DateTime", "label": "Closes" },
            { "field_name": "seats", "field_type": "Integer", "label": "Seats" },
            { "field_name": "body", "field_type": "TextLong", "label": "Body" },
            { "field_name": "online", "field_type": "Boolean", "label": "Online" },
            { "field_name": "url", "field_type": { "Text": { "max_length": null } }, "label": "URL",
              "settings": { "visible_when": { "field": "online", "equals": "1" } } }
        ]))
        .unwrap()
    }

    fn rules_of(settings: Value) -> TypeRules {
        TypeRules::from_settings("t", &settings, &defs(), None)
    }

    fn codes(rules: &TypeRules, title: &str, fields: Value) -> Vec<(String, &'static str)> {
        check(
            rules,
            &defs(),
            Values {
                title,
                fields: &fields,
                status: None,
            },
            None,
        )
        .into_iter()
        .map(|e| (e.field, e.code))
        .collect()
    }

    #[test]
    fn each_rule_code_has_its_message() {
        assert_eq!(
            constraints::at_least_one_message(&["Title", "Body"]),
            "Enter at least one of Title or Body."
        );
        assert_eq!(
            constraints::at_least_one_message(&["A", "B", "C"]),
            "Enter at least one of A, B or C."
        );
        assert_eq!(constraints::at_least_one_message(&["Body"]), "Enter Body.");
        assert_eq!(
            constraints::compare_message("Opens", CompareOp::Le, "Closes", true),
            "Opens must be on or before Closes."
        );
        assert_eq!(
            constraints::compare_message("Min", CompareOp::Lt, "Max", false),
            "Min must be less than Max."
        );
    }

    #[test]
    fn a_type_save_names_every_problem() {
        let problems = |settings: Value| type_problems(&defs(), &settings);
        assert!(problems(json!({})).is_empty());
        assert!(
            problems(json!({ "rules": [
                { "at_least_one": ["title", "body"] },
                { "compare": { "left": "opens", "op": "lt", "right": "closes" } },
                { "compare": { "left": "title", "op": "ne", "right": "url" } },
                { "required_when": { "field": "body", "when": { "field": "online", "equals": "1" } } }
            ], "title_constraints": { "required": true, "max_length": 255, "pattern": "[A-Z].*" } }))
            .is_empty()
        );
        let cases = [
            (json!({ "rules": {} }), "rules must be a list"),
            (
                json!({ "rules": [{ "nope": [] }] }),
                "rules[0] is not a rule",
            ),
            (
                json!({ "rules": [{ "at_least_one": ["body", "summary"] }] }),
                "'summary' is not a field",
            ),
            (
                json!({ "rules": [{ "at_least_one": [] }] }),
                "names no field",
            ),
            (
                json!({ "rules": [{ "compare": { "left": "opens", "op": "lt", "right": "seats" } }] }),
                "'opens' is a date and 'seats' is a number",
            ),
            (
                json!({ "rules": [{ "compare": { "left": "body", "op": "lt", "right": "title" } }] }),
                "'body' is not a number, date or text field",
            ),
            (
                json!({ "rules": [{ "required_when": { "field": "url",
                    "when": { "field": "online", "equals": "1" } } }] }),
                "'url' has a visible_when",
            ),
            (
                json!({ "rules": [{ "required_when": { "field": "body",
                    "when": { "field": "online" } } }] }),
                "needs one of 'equals' or 'not_empty'",
            ),
            (
                json!({ "title_constraints": { "max_length": 256 } }),
                "is above 255",
            ),
            (
                json!({ "title_constraints": { "pattern": "(" } }),
                "title 'pattern' does not compile",
            ),
            (
                json!({ "title_constraints": { "unique": true } }),
                "is not a constraint",
            ),
            (
                json!({ "title_constraints": { "required": true, "min_length": 256 } }),
                "title 'min_length' is above 255",
            ),
        ];
        for (settings, expected) in cases {
            let found = problems(settings.clone());
            assert!(
                found.iter().any(|p| p.contains(expected)),
                "{settings}: {found:?}"
            );
        }
        // A `visible_when` of null hides nothing, so its field may be required.
        let mut shown = defs();
        shown[5].settings = json!({ "visible_when": null });
        assert!(
            type_problems(
                &shown,
                &json!({ "rules": [{ "required_when": { "field": "url",
                    "when": { "field": "online", "equals": "1" } } }] })
            )
            .is_empty()
        );
        let mut anchored = defs();
        anchored[3].settings = json!({ "rules": [{ "at_least_one": ["body", "nothing"] }] });
        assert!(
            type_problems(&anchored, &json!({}))
                .iter()
                .any(|p| p.contains("'nothing'"))
        );
    }

    #[test]
    fn field_anchored_rules_are_lifted_once() {
        let own = Rule::AtLeastOne(vec!["title".into(), "body".into()]);
        let mut fields = defs();
        fields[3] = fields[3]
            .clone()
            .rule(own.clone())
            .rule(Rule::Compare(CompareRule {
                left: "opens".into(),
                op: CompareOp::Le,
                right: "closes".into(),
            }));
        let rules = TypeRules::from_settings(
            "t",
            &json!({ "rules": [own.clone()] }),
            &fields,
            Some("Name"),
        );
        assert_eq!(rules.rules.len(), 2, "{:?}", rules.rules);
        assert_eq!(rules.rules[0], own);
        assert_eq!(rules.title_label, "Name");
        assert!(rules.title_optional());
    }

    #[test]
    fn at_least_one_compare_and_required_when_judge_a_create() {
        let rules = rules_of(json!({ "rules": [
            { "at_least_one": ["title", "body"] },
            { "compare": { "left": "opens", "op": "lt", "right": "closes" } },
            { "required_when": { "field": "seats", "when": { "field": "online", "equals": "1" } } }
        ] }));
        assert_eq!(
            codes(
                &rules,
                " ",
                json!({ "body": { "value": "", "format": "plain_text" } })
            ),
            vec![("title".to_string(), constraints::AT_LEAST_ONE)]
        );
        assert!(codes(&rules, "", json!({ "body": { "value": "x" } })).is_empty());
        assert_eq!(
            codes(
                &rules,
                "t",
                json!({ "opens": "2026-05-02", "closes": { "value": "2026-05-01T23:00" } })
            ),
            vec![("opens".to_string(), constraints::COMPARE)]
        );
        assert!(codes(&rules, "t", json!({ "opens": "2026-05-02" })).is_empty());
        assert_eq!(
            codes(&rules, "t", json!({ "online": true })),
            vec![("seats".to_string(), constraints::REQUIRED_WHEN)]
        );
        assert!(codes(&rules, "t", json!({ "online": true, "seats": 0 })).is_empty());
        assert!(codes(&rules, "t", json!({ "online": false })).is_empty());
    }

    #[test]
    fn numbers_and_text_compare_in_their_own_order() {
        let fields: Vec<FieldDefinition> = serde_json::from_value(json!([
            { "field_name": "low", "field_type": "Float", "label": "Low" },
            { "field_name": "high", "field_type": "Integer", "label": "High" },
            { "field_name": "code", "field_type": { "Text": { "max_length": null } }, "label": "Code" }
        ]))
        .unwrap();
        let rules = TypeRules::from_settings(
            "t",
            &json!({ "rules": [
                { "compare": { "left": "low", "op": "le", "right": "high" } },
                { "compare": { "left": "code", "op": "gt", "right": "title" } }
            ] }),
            &fields,
            None,
        );
        let judge = |title: &str, f: Value| {
            check(
                &rules,
                &fields,
                Values {
                    title,
                    fields: &f,
                    status: None,
                },
                None,
            )
            .into_iter()
            .map(|e| e.field)
            .collect::<Vec<_>>()
        };
        // 10 is above 9 as numbers, though "10" sorts before "9" as text.
        assert!(judge("a", json!({ "low": 9, "high": 10, "code": "b" })).is_empty());
        assert_eq!(judge("a", json!({ "low": 10.5, "high": 10 })), vec!["low"]);
        assert_eq!(judge("b", json!({ "code": " a " })), vec!["code"]);
        assert_eq!(
            judge("a", json!({ "code": "Z" })),
            vec!["code"],
            "code points"
        );
        // Whole numbers beyond a float's 2^53 compare exactly.
        let big = json!({ "low": 9_007_199_254_740_992_i64, "high": 9_007_199_254_740_993_i64 });
        assert!(judge("a", big.clone()).is_empty());
        let exact = TypeRules::from_settings(
            "t",
            &json!({ "rules": [{ "compare": { "left": "high", "op": "eq", "right": "low" } }] }),
            &fields,
            None,
        );
        assert_eq!(
            check(
                &exact,
                &fields,
                Values {
                    title: "a",
                    fields: &big,
                    status: None,
                },
                None
            )
            .len(),
            1,
            "two different whole numbers are not equal"
        );
    }

    #[test]
    fn an_update_judges_a_rule_only_when_it_changes_a_field_it_names() {
        let rules = rules_of(json!({ "rules": [
            { "compare": { "left": "opens", "op": "lt", "right": "closes" } }
        ], "title_constraints": { "max_length": 3 } }));
        let stored_fields = json!({ "opens": "2026-05-02", "closes": "2026-05-01", "seats": 1 });
        let stored = Values {
            title: "Long title",
            fields: &stored_fields,
            status: None,
        };
        let untouched = json!({ "opens": "2026-05-02", "closes": "2026-05-01", "seats": 2 });
        assert!(
            check(
                &rules,
                &defs(),
                Values {
                    title: "Long title",
                    fields: &untouched,
                    status: None,
                },
                Some(stored)
            )
            .is_empty()
        );
        let moved = json!({ "opens": "2026-05-03", "closes": "2026-05-01", "seats": 1 });
        let refused: Vec<&str> = check(
            &rules,
            &defs(),
            Values {
                title: "Longer",
                fields: &moved,
                status: None,
            },
            Some(stored),
        )
        .into_iter()
        .map(|e| e.code)
        .collect();
        assert_eq!(refused, vec![constraints::MAX_LENGTH, constraints::COMPARE]);
    }

    #[test]
    fn title_constraints_judge_the_title() {
        let rules = rules_of(json!({ "title_constraints": {
            "required": true, "min_length": 2, "pattern": "[A-Z].*"
        } }));
        assert_eq!(
            codes(&rules, " ", json!({})),
            vec![("title".to_string(), constraints::REQUIRED)]
        );
        assert_eq!(
            codes(&rules, "a", json!({})),
            vec![
                ("title".to_string(), constraints::MIN_LENGTH),
                ("title".to_string(), constraints::PATTERN)
            ]
        );
        assert!(codes(&rules, "Ab", json!({})).is_empty());
        assert!(!rules.title_optional());
    }

    #[test]
    fn a_rule_naming_a_deleted_field_is_skipped() {
        let rules = TypeRules {
            rules: vec![TypeRule::from(Rule::RequiredWhen(RequiredWhenRule {
                field: "gone".into(),
                when: RuleCondition::not_empty("body"),
            }))],
            ..TypeRules::default()
        };
        assert!(codes(&rules, "t", json!({ "body": "x" })).is_empty());
    }

    /// The rule a published image carries: `field` is required while
    /// `online` is not checked and the item is published.
    fn listed() -> TypeRules {
        rules_of(
            json!({ "rules": [{ "required_when": { "field": "body", "when": [
            { "field": "online", "equals": "" },
            { "field": "status", "equals": "1" }
        ] } }] }),
        )
    }

    fn judged(rules: &TypeRules, status: Option<i16>, fields: Value) -> Vec<FieldValueError> {
        check(
            rules,
            &defs(),
            Values {
                title: "t",
                fields: &fields,
                status,
            },
            None,
        )
    }

    #[test]
    fn a_when_list_holds_only_when_every_condition_holds() {
        let rules = listed();
        assert_eq!(rules.rules.len(), 1, "the list parses: {:?}", rules.rules);
        let refused = judged(&rules, Some(1), json!({}));
        assert_eq!(
            refused
                .iter()
                .map(|e| (e.field.as_str(), e.code))
                .collect::<Vec<_>>(),
            vec![("body", constraints::REQUIRED_WHEN)]
        );
        assert_eq!(
            refused[0].message,
            "Body is required when Online is not checked and the item is published."
        );
        assert!(judged(&rules, Some(1), json!({ "online": false })).len() == 1);
        // One condition that does not hold is enough to let it pass.
        assert!(judged(&rules, Some(1), json!({ "online": true })).is_empty());
        assert!(judged(&rules, Some(0), json!({})).is_empty());
        assert!(judged(&rules, Some(1), json!({ "body": "said" })).is_empty());
        // A one condition list judges as the condition alone.
        let one = rules_of(
            json!({ "rules": [{ "required_when": { "field": "body", "when": [
            { "field": "seats", "not_empty": true }
        ] } }] }),
        );
        assert_eq!(judged(&one, None, json!({ "seats": 2 })).len(), 1);
        assert!(judged(&one, None, json!({})).is_empty());
    }

    #[test]
    fn a_condition_on_a_boolean_reads_every_value_the_field_accepts() {
        let rules = listed();
        for unchecked in [
            json!(false),
            json!(0),
            json!("0"),
            json!("false"),
            json!("off"),
            json!(""),
            json!({ "value": "false" }),
            Value::Null,
        ] {
            assert_eq!(
                judged(&rules, Some(1), json!({ "online": unchecked })).len(),
                1,
                "{unchecked} reads as not checked"
            );
        }
        for checked in [
            json!(true),
            json!(1),
            json!("1"),
            json!("true"),
            json!("on"),
            json!({ "value": true }),
        ] {
            assert!(
                judged(&rules, Some(1), json!({ "online": checked })).is_empty(),
                "{checked} reads as checked"
            );
        }
        let when_checked = rules_of(json!({ "rules": [{ "required_when": { "field": "body",
            "when": { "field": "online", "equals": "1" } } }] }));
        assert_eq!(
            judged(&when_checked, None, json!({ "online": "true" })).len(),
            1
        );
        assert!(judged(&when_checked, None, json!({ "online": "off" })).is_empty());
    }

    #[test]
    fn a_condition_on_status_reads_the_items_status() {
        let rules = rules_of(json!({ "rules": [{ "required_when": { "field": "body",
            "when": { "field": "status", "equals": "1" } } }] }));
        assert_eq!(judged(&rules, Some(1), json!({})).len(), 1);
        assert!(judged(&rules, Some(0), json!({})).is_empty());
        assert!(judged(&rules, None, json!({})).is_empty());
        assert_eq!(
            judged(&rules, Some(1), json!({}))[0].message,
            "Body is required when the item is published."
        );
        let unpublished = rules_of(json!({ "rules": [{ "required_when": { "field": "body",
            "when": { "field": "status", "equals": "0" } } }] }));
        assert_eq!(judged(&unpublished, Some(0), json!({})).len(), 1);

        // On an update, a change of status alone is a change the rule names.
        let stored = json!({});
        let refused = check(
            &rules,
            &defs(),
            Values {
                title: "t",
                fields: &stored,
                status: Some(1),
            },
            Some(Values {
                title: "t",
                fields: &stored,
                status: Some(0),
            }),
        );
        assert_eq!(refused.len(), 1, "publishing is judged");
        let untouched = check(
            &rules,
            &defs(),
            Values {
                title: "t",
                fields: &stored,
                status: Some(1),
            },
            Some(Values {
                title: "t",
                fields: &stored,
                status: Some(1),
            }),
        );
        assert!(untouched.is_empty(), "an untouched item stays editable");
    }

    #[test]
    fn a_type_save_checks_every_condition_of_a_list() {
        let problems = |settings: Value| type_problems(&defs(), &settings);
        assert!(
            problems(
                json!({ "rules": [{ "required_when": { "field": "body", "when": [
            { "field": "online", "equals": "" }, { "field": "status", "equals": "1" }
        ] } }] })
            )
            .is_empty()
        );
        let unknown = problems(
            json!({ "rules": [{ "required_when": { "field": "body", "when": [
            { "field": "online", "equals": "" }, { "field": "nowhere", "equals": "1" }
        ] } }] }),
        );
        assert_eq!(
            unknown,
            vec!["'nowhere' is not a field of this type".to_string()]
        );
        let neither = problems(
            json!({ "rules": [{ "required_when": { "field": "body", "when": [
            { "field": "online", "equals": "" }, { "field": "seats" }
        ] } }] }),
        );
        assert_eq!(
            neither,
            vec![
                "required_when on 'body': the condition on 'seats' needs one of 'equals' or 'not_empty'"
                    .to_string()
            ]
        );
        let empty =
            problems(json!({ "rules": [{ "required_when": { "field": "body", "when": [] } }] }));
        assert_eq!(
            empty,
            vec!["required_when on 'body' names no condition".to_string()]
        );
        // `status` is read by a condition, and named nowhere else.
        let required = problems(json!({ "rules": [{ "required_when": { "field": "status",
            "when": { "field": "online", "equals": "1" } } }] }));
        assert_eq!(
            required,
            vec!["'status' may only be named in a condition".to_string()]
        );
        let listed = problems(json!({ "rules": [{ "at_least_one": ["status", "body"] }] }));
        assert_eq!(
            listed,
            vec!["'status' may only be named in a condition".to_string()]
        );
    }
}
