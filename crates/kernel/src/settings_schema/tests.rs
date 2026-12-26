//! Tests of the settings schema: each kind valid, invalid, default and read
//! leniently; the load time checks; strict and lenient whole schema rules;
//! responsive resolution; property tests against an independent statement
//! of each kind's domain; and the generated form, rendered and submitted.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, BTreeSet};

use proptest::prelude::*;
use serde_json::{Map, Value, json};

use super::validate::is_safe_url;
use super::*;
use crate::content::submission::PostedForm;
use crate::theme::tokens::{ManifestTokens, ThemeTokens};

/// A schema with a setting of every kind, `responsive` of three kinds, and
/// one constraint of each rule but `excludes` (tested on its own).
const EVERY_KIND: &str = r#"
[[settings]]
name = "title"
type = "text"
max_length = 20
default = "Hello"

[[settings]]
name = "intro"
type = "rich_text"
max_length = 200
help = "Markdown."

[[settings]]
name = "scale"
type = "number"
min = 0
max = 10
default = 1.5

[[settings]]
name = "even"
type = "integer"
min = 2
max = 10
step = 2
default = 4

[[settings]]
name = "interval"
type = "duration"
min = 1000
max = 60000
default = 5000

[[settings]]
name = "heading"
type = "heading_level"
default = 2

[[settings]]
name = "more_url"
type = "url"

[[settings]]
name = "hero"
type = "image"

[[settings]]
name = "cta"
type = "link"

[[settings]]
name = "style"
type = "select"
options = [{ value = "plain" }, { value = "boxed", label = "Boxed" }]
default = "plain"

[[settings]]
name = "autoplay"
type = "boolean"
default = false

[[settings]]
name = "pause_control"
type = "boolean"
default = true

[[settings]]
name = "items"
type = "list"
max_items = 3
  [[settings.fields]]
  name = "label"
  type = "text"
  [[settings.fields]]
  name = "url"
  type = "url"

[[settings]]
name = "source"
type = "reference"
target = "gather"

[[settings]]
name = "featured"
type = "reference"
target = "item"

[[settings]]
name = "gap"
type = "spacing"
default = "md"

[[settings]]
name = "ratio"
type = "aspect_ratio"
default = "16:9"

[[settings]]
name = "tone"
type = "color"
default = "surface"

[[settings]]
name = "image_field"
type = "field"
types = ["file", "image"]

[[settings]]
name = "row_lens"
type = "lens"
default = "card"

[[settings]]
name = "date_look"
type = "look"

[[settings]]
name = "images"
type = "image_set"

[[settings]]
name = "per_row"
type = "responsive"
of = "integer"
min = 1
max = 6
default = { base = 1, md = 2, lg = 3 }

[[settings]]
name = "row_gap"
type = "responsive"
of = "spacing"
default = { base = "sm" }

[[settings]]
name = "stacked"
type = "responsive"
of = "boolean"
default = { base = true, lg = false }

[[settings]]
name = "min_cols"
type = "integer"
default = 1

[[settings]]
name = "max_cols"
type = "integer"
default = 4

[[constraints]]
rule = "forces"
when = "autoplay"
then = "pause_control"

[[constraints]]
rule = "min_le_max"
min = "min_cols"
max = "max_cols"

[[constraints]]
rule = "requires_one_of"
settings = ["title", "hero"]
"#;

fn every_kind() -> SettingsSchema {
    SettingsSchema::parse(EVERY_KIND).unwrap()
}

/// A theme with two breakpoints and an extra colour token.
fn lake_tokens() -> ThemeTokens {
    toml::from_str::<ManifestTokens>(
        "color_tokens = [\"brand\"]\n[breakpoints]\nsm = 600\nlg = 1100\n",
    )
    .unwrap()
    .apply(&ThemeTokens::default())
    .unwrap()
}

fn item_fields() -> Vec<ItemField> {
    vec![
        ItemField {
            name: "field_photo".into(),
            field_type: "file".into(),
        },
        ItemField {
            name: "body".into(),
            field_type: "text_long".into(),
        },
    ]
}

/// Registries holding the defaults' names and one more each.
struct Registries {
    lenses: BTreeSet<String>,
    looks: BTreeMap<String, Vec<String>>,
    image_sets: BTreeSet<String>,
}

fn registries() -> Registries {
    Registries {
        lenses: ["card", "teaser"].into_iter().map(String::from).collect(),
        looks: [
            ("date".to_string(), vec!["date".to_string()]),
            ("plain".to_string(), vec![]),
        ]
        .into_iter()
        .collect(),
        image_sets: ["hero_wide"].into_iter().map(String::from).collect(),
    }
}

fn full_ctx<'a>(
    tokens: &'a ThemeTokens,
    fields: &'a [ItemField],
    r: &'a Registries,
) -> ValidationContext<'a> {
    ValidationContext {
        tokens,
        item_fields: Some(fields),
        field_type: Some("date"),
        lenses: Some(&r.lenses),
        looks: Some(&r.looks),
        image_sets: Some(&r.image_sets),
    }
}

fn obj(v: Value) -> Map<String, Value> {
    v.as_object().unwrap().clone()
}

// ---------------------------------------------------------------------------
// Each kind: valid, invalid, default, lenient read
// ---------------------------------------------------------------------------

/// One kind's cases: its declaration, values it accepts, values it refuses
/// (each with a word of the message), and its default.
struct Case {
    decl: &'static str,
    valid: Vec<Value>,
    invalid: Vec<(Value, &'static str)>,
    default: Value,
}

fn cases() -> Vec<Case> {
    let uuid = "6f1c2a52-8a4e-4f53-9a43-0d5c1c3f6a10";
    vec![
        Case {
            decl: "type = \"text\"\nmax_length = 5\nmin_length = 2",
            valid: vec![json!("abc"), json!("héllo")],
            invalid: vec![
                (json!("a"), "at least"),
                (json!("toolong"), "at most"),
                (json!(3), "text"),
            ],
            default: json!("ok"),
        },
        Case {
            decl: "type = \"rich_text\"\nmax_length = 10",
            valid: vec![json!("*a*")],
            invalid: vec![(json!("x".repeat(11)), "at most"), (json!(true), "text")],
            default: json!("# Hi"),
        },
        Case {
            decl: "type = \"number\"\nmin = 0\nmax = 1",
            valid: vec![json!(0), json!(0.5), json!(1)],
            invalid: vec![
                (json!(1.5), "at most"),
                (json!(-0.1), "at least"),
                (json!("1"), "number"),
            ],
            default: json!(0.25),
        },
        Case {
            decl: "type = \"number\"\ninteger = true",
            valid: vec![json!(3), json!(-2)],
            invalid: vec![(json!(2.5), "whole")],
            default: json!(1),
        },
        Case {
            decl: "type = \"integer\"\nmin = 1\nmax = 9\nstep = 2",
            valid: vec![json!(1), json!(3), json!(9)],
            invalid: vec![
                (json!(2), "multiple of 2"),
                (json!(11), "at most"),
                (json!(-1), "at least"),
                (json!(3.0), "whole"),
                (json!("3"), "whole"),
            ],
            default: json!(5),
        },
        Case {
            decl: "type = \"duration\"\nmin = 500\nmax = 10000",
            valid: vec![json!(500), json!(10000), json!(1234)],
            invalid: vec![
                (json!(499), "at least 0.5 seconds"),
                (json!(10001), "at most 10 seconds"),
                (json!(1.5), "milliseconds"),
                (json!(-5), "milliseconds"),
            ],
            default: json!(3000),
        },
        Case {
            decl: "type = \"heading_level\"",
            valid: vec![json!(2), json!(6)],
            invalid: vec![
                (json!(1), "2 to 6"),
                (json!(7), "2 to 6"),
                (json!("h2"), "2 to 6"),
            ],
            default: json!(3),
        },
        Case {
            decl: "type = \"url\"",
            valid: vec![json!("/about"), json!("https://example.com")],
            invalid: vec![
                (json!("javascript:alert(1)"), "relative URL"),
                (json!(1), "URL"),
            ],
            default: json!("/"),
        },
        Case {
            decl: "type = \"image\"",
            valid: vec![
                json!({ "src": "/a.jpg", "alt": "A" }),
                json!({ "src": "/a.jpg", "decorative": true }),
            ],
            invalid: vec![
                (json!({ "src": "/a.jpg", "alt": "" }), "alt text"),
                (json!({ "src": "javascript:x", "alt": "A" }), "relative URL"),
                (json!({ "src": 5, "alt": "A" }), "wrong type"),
                (
                    json!({ "src": "/a.jpg", "alt": "A", "onload": "x" }),
                    "not a part",
                ),
                (json!({ "alt": "A" }), "required"),
                (json!("a.jpg"), "image"),
            ],
            default: json!({ "src": "/d.jpg", "alt": "D" }),
        },
        Case {
            decl: "type = \"link\"",
            valid: vec![
                json!({ "url": "/x", "label": "X" }),
                json!({ "url": "/x", "label": "X", "new_tab": true }),
            ],
            invalid: vec![
                (json!({ "url": "/x", "label": "" }), "label"),
                (json!({ "url": "data:x", "label": "X" }), "relative URL"),
                (
                    json!({ "url": "/x", "label": "X", "new_tab": "yes" }),
                    "true or false",
                ),
                (json!({ "label": "X" }), "required"),
            ],
            default: json!({ "url": "/", "label": "Home" }),
        },
        Case {
            decl: "type = \"select\"\noptions = [{ value = \"a\" }, { value = \"b\" }]",
            valid: vec![json!("a"), json!("b")],
            invalid: vec![(json!("c"), "not one of"), (json!(1), "listed values")],
            default: json!("a"),
        },
        Case {
            decl: "type = \"boolean\"",
            valid: vec![json!(true), json!(false)],
            invalid: vec![
                (json!("true"), "true or false"),
                (json!(1), "true or false"),
            ],
            default: json!(true),
        },
        Case {
            decl: "type = \"list\"\nmax_items = 2\nfields = [{ name = \"t\", type = \"text\", required = true }]",
            valid: vec![json!([{ "t": "a" }]), json!([])],
            invalid: vec![
                (
                    json!([{ "t": "a" }, { "t": "b" }, { "t": "c" }]),
                    "at most 2",
                ),
                (json!([{}]), "required"),
                (json!(["x"]), "object"),
                (json!([{ "t": "a", "z": 1 }]), "not a field"),
                (json!({ "t": "a" }), "list"),
            ],
            default: json!([{ "t": "first" }]),
        },
        Case {
            decl: "type = \"reference\"\ntarget = \"item\"",
            valid: vec![json!(uuid)],
            invalid: vec![(json!("not-a-uuid"), "UUID"), (json!(5), "id")],
            default: json!(uuid),
        },
        Case {
            decl: "type = \"reference\"\ntarget = \"gather\"",
            valid: vec![json!("recent_posts")],
            invalid: vec![(json!("Recent Posts"), "gather query id")],
            default: json!("recent_posts"),
        },
        Case {
            decl: "type = \"spacing\"",
            valid: vec![json!("none"), json!("xl")],
            invalid: vec![(json!("12px"), "gap token"), (json!("xxl"), "gap token")],
            default: json!("md"),
        },
        Case {
            decl: "type = \"aspect_ratio\"",
            valid: vec![json!("auto"), json!("16:9"), json!("3:4")],
            invalid: vec![
                (json!("5:4"), "aspect ratio"),
                (json!("16/9"), "aspect ratio"),
            ],
            default: json!("1:1"),
        },
        Case {
            decl: "type = \"color\"",
            valid: vec![json!("accent"), json!("text")],
            invalid: vec![
                (json!("#ff0000"), "colour token"),
                (json!("red"), "colour token"),
            ],
            default: json!("muted"),
        },
        Case {
            decl: "type = \"field\"\ntypes = [\"file\"]",
            valid: vec![json!("any_field")],
            invalid: vec![
                (json!("Bad Name"), "machine name"),
                (json!(1), "machine name"),
            ],
            default: json!("field_photo"),
        },
        Case {
            decl: "type = \"lens\"",
            valid: vec![json!("teaser")],
            invalid: vec![(json!("../etc"), "lens name")],
            default: json!("card"),
        },
        Case {
            decl: "type = \"look\"",
            valid: vec![json!("date")],
            invalid: vec![(json!("Date Look"), "look name")],
            default: json!("plain"),
        },
        Case {
            decl: "type = \"image_set\"",
            valid: vec![json!("hero_wide")],
            invalid: vec![
                (json!("a b"), "image set name"),
                (json!(7), "image set name"),
            ],
            default: json!("hero_wide"),
        },
        Case {
            decl: "type = \"responsive\"\nof = \"integer\"\nmin = 1\nmax = 4",
            valid: vec![json!({ "base": 1 }), json!({ "base": 1, "md": 2, "xl": 4 })],
            invalid: vec![
                (json!({ "md": 2 }), "required"),
                (json!({ "base": 1, "md": 9 }), "at most"),
                (json!({ "base": 1, "xxl": 2 }), "not a breakpoint"),
                (json!(2), "per breakpoint"),
            ],
            default: json!({ "base": 2, "lg": 3 }),
        },
    ]
}

/// The one setting schema for a case, required, so an empty value fails.
fn case_schema(case: &Case) -> SettingsSchema {
    let default = toml::Value::try_from(&case.default).unwrap().to_string();
    SettingsSchema::parse(&format!(
        "[[settings]]\nname = \"s\"\nrequired = true\ndefault = {default}\n{}\n",
        case.decl
    ))
    .unwrap_or_else(|e| panic!("{}: {e}", case.decl))
}

#[test]
fn every_kind_accepts_its_valid_values_and_refuses_the_rest() {
    for case in cases() {
        let schema = case_schema(&case);
        let ctx = ValidationContext::default();
        for v in &case.valid {
            let got = schema.validate(&json!({ "s": v }), &ctx);
            assert_eq!(got, Ok(obj(json!({ "s": v }))), "{}: {v}", case.decl);
        }
        for (v, needle) in &case.invalid {
            let errors = schema.validate(&json!({ "s": v }), &ctx).unwrap_err();
            let text: Vec<String> = errors.iter().map(ToString::to_string).collect();
            assert!(
                text.iter().any(|t| t.contains(needle)),
                "{}: {v} gave {text:?}, wanted {needle:?}",
                case.decl
            );
            assert!(
                errors.iter().all(|e| e.setting() == "s"),
                "{}: {errors:?}",
                case.decl
            );
        }
    }
}

#[test]
fn every_kind_fills_in_its_default_and_refuses_an_empty_required_value() {
    for case in cases() {
        let schema = case_schema(&case);
        let ctx = ValidationContext::default();
        assert_eq!(schema.defaults(), obj(json!({ "s": case.default })));
        // Required: left out, null or empty, it is refused, never filled.
        for given in [json!({}), json!({ "s": null }), json!({ "s": "" })] {
            let errors = schema.validate(&given, &ctx).unwrap_err();
            assert_eq!(errors.len(), 1, "{}: {given}", case.decl);
            assert_eq!(errors[0].path, "s");
            assert_eq!(errors[0].message, "is required");
        }
        // Optional: left out, it takes its default.
        let optional = SettingsSchema::new(
            vec![FieldDefinition {
                required: false,
                ..schema.settings()[0].clone()
            }],
            vec![],
        )
        .unwrap();
        assert_eq!(
            optional.validate(&json!({}), &ctx),
            Ok(obj(json!({ "s": case.default }))),
            "{}",
            case.decl
        );
        // Optional with no default: left out, it is absent.
        let bare = SettingsSchema::new(
            vec![FieldDefinition {
                required: false,
                default: None,
                ..schema.settings()[0].clone()
            }],
            vec![],
        )
        .unwrap();
        assert_eq!(bare.validate(&json!({ "s": null }), &ctx), Ok(Map::new()));
    }
}

#[test]
fn every_kind_reads_an_out_of_domain_value_as_its_default() {
    for case in cases() {
        let schema = case_schema(&case);
        let ctx = ValidationContext::default();
        for v in &case.valid {
            assert_eq!(
                schema.read(&json!({ "s": v }), &ctx, "test"),
                obj(json!({ "s": v })),
                "{}",
                case.decl
            );
        }
        for (v, _) in &case.invalid {
            assert_eq!(
                schema.read(&json!({ "s": v, "gone": 1 }), &ctx, "test"),
                obj(json!({ "s": case.default })),
                "{}: {v}",
                case.decl
            );
        }
    }
}

#[test]
fn context_decides_fields_looks_lenses_image_sets_tokens_and_breakpoints() {
    let tokens = lake_tokens();
    let fields = item_fields();
    let r = registries();
    let ctx = full_ctx(&tokens, &fields, &r);
    let check = |decl: &str, v: Value| -> Result<(), String> {
        SettingsSchema::parse(&format!("[[settings]]\nname = \"s\"\n{decl}\n"))
            .unwrap()
            .validate(&json!({ "s": v }), &ctx)
            .map(|_| ())
            .map_err(|e| e[0].to_string())
    };
    let field = "type = \"field\"\ntypes = [\"file\"]";
    assert!(check(field, json!("field_photo")).is_ok());
    assert!(
        check(field, json!("body"))
            .unwrap_err()
            .contains("text_long")
    );
    assert!(
        check(field, json!("nope"))
            .unwrap_err()
            .contains("no field")
    );
    assert!(check("type = \"lens\"", json!("card")).is_ok());
    assert!(
        check("type = \"lens\"", json!("gone"))
            .unwrap_err()
            .contains("no lens")
    );
    assert!(check("type = \"look\"", json!("date")).is_ok());
    assert!(check("type = \"look\"", json!("plain")).is_ok());
    assert!(
        check("type = \"look\"", json!("gone"))
            .unwrap_err()
            .contains("no look")
    );
    assert!(check("type = \"image_set\"", json!("other")).is_err());
    assert!(check("type = \"color\"", json!("brand")).is_ok());
    // The stock theme has no `brand` token.
    let stock = SettingsSchema::parse("[[settings]]\nname = \"s\"\ntype = \"color\"\n")
        .unwrap()
        .validate(&json!({ "s": "brand" }), &ValidationContext::default());
    assert!(stock.is_err());
    // A look drawing a text field may not be `date`.
    let text_ctx = ValidationContext {
        field_type: Some("text"),
        ..ctx
    };
    let e = SettingsSchema::parse("[[settings]]\nname = \"s\"\ntype = \"look\"\n")
        .unwrap()
        .validate(&json!({ "s": "date" }), &text_ctx)
        .unwrap_err();
    assert!(e[0].message.contains("does not draw a text field"), "{e:?}");
    // A breakpoint the theme does not declare is kept in the value.
    let resp = "type = \"responsive\"\nof = \"spacing\"";
    assert!(check(resp, json!({ "base": "sm", "md": "lg" })).is_ok());
}

// ---------------------------------------------------------------------------
// The schema as a whole
// ---------------------------------------------------------------------------

#[test]
fn the_every_kind_schema_loads_and_its_defaults_validate() {
    let schema = every_kind();
    assert_eq!(schema.settings().len(), 27);
    let ctx = ValidationContext::default();
    let values = schema.validate(&Value::Null, &ctx).unwrap();
    assert_eq!(values["per_row"], json!({ "base": 1, "md": 2, "lg": 3 }));
    assert_eq!(values["pause_control"], json!(true));
    assert!(!values.contains_key("hero"));
}

#[test]
fn a_schema_is_refused_at_load_naming_the_setting() {
    for (text, setting, needle) in [
        (
            "[[settings]]\nname = \"gap\"\ntype = \"spacing\"\ndefault = \"12px\"\n",
            "gap",
            "default does not validate",
        ),
        (
            "[[settings]]\nname = \"n\"\ntype = \"integer\"\nrequired = true\n",
            "n",
            "is required",
        ),
        (
            "[[settings]]\nname = \"a\"\ntype = \"boolean\"\n[[constraints]]\nrule = \"requires\"\nwhen = \"a\"\nthen = \"b\"\n",
            "b",
            "no such setting",
        ),
        (
            "[[settings]]\nname = \"a\"\ntype = \"boolean\"\n[[settings]]\nname = \"b\"\ntype = \"text\"\n[[constraints]]\nrule = \"requires\"\nwhen = \"a\"\nthen = \"b\"\n",
            "b",
            "not a value it can hold",
        ),
        (
            "[[settings]]\nname = \"a\"\ntype = \"text\"\n[[settings]]\nname = \"b\"\ntype = \"integer\"\n[[constraints]]\nrule = \"min_le_max\"\nmin = \"a\"\nmax = \"b\"\n",
            "a",
            "not a number",
        ),
        (
            "[[settings]]\nname = \"a\"\ntype = \"boolean\"\ndefault = true\n[[settings]]\nname = \"b\"\ntype = \"boolean\"\ndefault = false\n[[constraints]]\nrule = \"forces\"\nwhen = \"a\"\nthen = \"b\"\n",
            "b",
            "default does not validate",
        ),
        (
            "[[settings]]\nname = \"a\"\ntype = \"boolean\"\n[[constraints]]\nrule = \"requires_one_of\"\nsettings = [\"a\"]\n",
            "a",
            "at least two",
        ),
    ] {
        let err = SettingsSchema::parse(text).unwrap_err();
        assert_eq!(err.setting, setting, "{text}: {err}");
        assert!(err.to_string().contains(needle), "{text}: {err}");
    }
    for (text, needle) in [
        (
            "[[settings]]\nname = \"a\"\ntype = \"colour\"\n",
            "unknown type 'colour'",
        ),
        (
            "[[settings]]\nname = \"a\"\ntype = \"integer\"\nstep = 0\n",
            "step",
        ),
        (
            "[[settings]]\nname = \"a\"\ntype = \"integer\"\nmin = 1.5\n",
            "whole",
        ),
        (
            "[[settings]]\nname = \"a\"\ntype = \"duration\"\nmax = 99999999999\n",
            "milliseconds",
        ),
        (
            "[[settings]]\nname = \"a\"\ntype = \"spacing\"\nmin = 1\n",
            "does not apply",
        ),
        (
            "[[settings]]\nname = \"a\"\ntype = \"responsive\"\n",
            "needs `of`",
        ),
        (
            "[[settings]]\nname = \"a\"\ntype = \"responsive\"\nof = \"list\"\n",
            "must be one of",
        ),
        (
            "[[settings]]\nname = \"a\"\ntype = \"responsive\"\nof = \"integer\"\noptions = []\n",
            "does not apply to a integer",
        ),
        (
            "[[settings]]\nname = \"a\"\ntype = \"field\"\ntypes = [\"Bad\"]\n",
            "field type name",
        ),
        ("css = \"x\"\n", "unknown field"),
        ("[[constraints]]\nrule = \"when_dark\"\n", "unknown variant"),
    ] {
        let err = SettingsSchema::parse(text).unwrap_err().to_string();
        assert!(err.contains(needle), "{text}: {err}");
    }
}

#[test]
fn a_component_file_still_cannot_use_a_display_kind() {
    let err = crate::content::page_builder_components::schema::parse_component(
        "type = \"A\"\nlabel = \"A\"\ncategory = \"c\"\n[[fields]]\nname = \"g\"\ntype = \"spacing\"\n",
        crate::content::page_builder_components::ComponentSource::Kernel,
        "/static/",
        &|_| true,
    )
    .unwrap_err();
    assert!(
        format!("{err:#}").contains(
            "unknown type 'spacing' (expected text, rich_text, number, heading_level, url, image, \
             link, select, boolean, list, reference or lens)"
        ),
        "{err:#}"
    );
}

#[test]
fn strict_validation_refuses_unknown_keys_and_broken_constraints() {
    let schema = every_kind();
    let ctx = ValidationContext::default();
    let errors = schema
        .validate(&json!({ "css": "color: red", "title": "x" }), &ctx)
        .unwrap_err();
    assert_eq!(errors[0].path, "css");
    assert!(errors[0].message.contains("not a setting"));

    // `forces`: autoplay on sets the pause control whatever was sent.
    let values = schema
        .validate(&json!({ "autoplay": true, "pause_control": false }), &ctx)
        .unwrap();
    assert_eq!(values["pause_control"], json!(true));

    let errors = schema
        .validate(&json!({ "min_cols": 5 }), &ctx)
        .unwrap_err();
    assert_eq!(errors[0].path, "max_cols");

    // Clearing the title leaves its default, which keeps requires_one_of.
    assert!(schema.validate(&json!({ "title": "" }), &ctx).is_ok());

    assert!(schema.validate(&json!([1]), &ctx).is_err());

    let excludes = SettingsSchema::parse(
        "[[settings]]\nname = \"a\"\ntype = \"boolean\"\n[[settings]]\nname = \"b\"\ntype = \"select\"\noptions = [{ value = \"x\" }, { value = \"y\" }]\n[[constraints]]\nrule = \"excludes\"\nwhen = \"a\"\nthen = \"b\"\nvalue = \"x\"\n",
    )
    .unwrap();
    assert!(
        excludes
            .validate(&json!({ "a": true, "b": "x" }), &ctx)
            .is_err()
    );
    assert!(
        excludes
            .validate(&json!({ "a": true, "b": "y" }), &ctx)
            .is_ok()
    );
}

#[test]
fn lenient_read_drops_unknown_keys_and_repairs_broken_constraints() {
    let schema = every_kind();
    let ctx = ValidationContext::default();
    let read = schema.read(
        &json!({
            "css": "x",
            "autoplay": true,
            "pause_control": false,
            "gap": "huge",
            "min_cols": 9,
            "max_cols": 2,
        }),
        &ctx,
        "test",
    );
    assert!(!read.contains_key("css"));
    // A forced setting reads as forced.
    assert_eq!(read["autoplay"], json!(true));
    assert_eq!(read["pause_control"], json!(true));
    // Both settings of the broken rule are read as their defaults.
    assert_eq!(read["min_cols"], json!(1));
    assert_eq!(read["max_cols"], json!(4));
    assert_eq!(read["gap"], json!("md"));
    assert!(schema.validate(&Value::Object(read), &ctx).is_ok());
    // Not an object at all: the defaults.
    assert_eq!(
        schema.read(&json!("x"), &ctx, "test"),
        schema.validate(&Value::Null, &ctx).unwrap()
    );
}

#[test]
fn responsive_values_resolve_to_the_declared_breakpoints() {
    let stock = ThemeTokens::default();
    let lake = lake_tokens(); // sm and lg only
    let v = json!({ "base": 1, "md": 2, "xl": 4 });
    assert_eq!(
        resolve_responsive(&v, &stock),
        vec![
            (Breakpoint::Base, json!(1)),
            (Breakpoint::Md, json!(2)),
            (Breakpoint::Xl, json!(4)),
        ]
    );
    // md folds into sm, xl into lg.
    assert_eq!(
        resolve_responsive(&v, &lake),
        vec![
            (Breakpoint::Base, json!(1)),
            (Breakpoint::Sm, json!(2)),
            (Breakpoint::Lg, json!(4)),
        ]
    );
    // A value of the declared breakpoint itself wins over a folded one.
    assert_eq!(
        resolve_responsive(&json!({ "base": 1, "sm": 5, "md": 2 }), &lake),
        vec![(Breakpoint::Base, json!(1)), (Breakpoint::Sm, json!(5))]
    );
    assert!(resolve_responsive(&json!(3), &stock).is_empty());
}

#[test]
fn display_heading_levels_are_relative_and_clamped() {
    assert_eq!(resolve_heading_level(2, 1), 2, "a spread on a page");
    assert_eq!(resolve_heading_level(2, 3), 4, "in a tile under an h3");
    assert_eq!(resolve_heading_level(3, 5), 6);
    assert_eq!(resolve_heading_level(6, 6), 6, "never past h6");
    assert_eq!(resolve_heading_level(0, 1), 2);
}

// ---------------------------------------------------------------------------
// Properties
// ---------------------------------------------------------------------------

/// Each kind's domain, written out apart from the validator: what a value
/// that passed strict validation must be.
fn in_domain(kind: &FieldKind, v: &Value, ctx: &ValidationContext<'_>) -> bool {
    let chars = |s: &str| s.chars().count();
    match kind {
        FieldKind::Text {
            max_length,
            min_length,
            ..
        } => v.as_str().is_some_and(|s| {
            max_length.is_none_or(|m| chars(s) <= m) && min_length.is_none_or(|m| chars(s) >= m)
        }),
        FieldKind::RichText { max_length, .. } => v
            .as_str()
            .is_some_and(|s| max_length.is_none_or(|m| chars(s) <= m)),
        FieldKind::Number { min, max, integer } => v.as_f64().is_some_and(|n| {
            min.is_none_or(|m| n >= m)
                && max.is_none_or(|m| n <= m)
                && (!integer || n.fract() == 0.0)
        }),
        FieldKind::Integer { min, max, step } => {
            v.is_i64()
                && v.as_i64().is_some_and(|n| {
                    min.is_none_or(|m| n >= m)
                        && max.is_none_or(|m| n <= m)
                        && (i128::from(n) - i128::from(min.unwrap_or(0))) % i128::from(*step) == 0
                })
        }
        FieldKind::Duration { min, max } => {
            v.is_u64() && v.as_u64().is_some_and(|n| n >= *min && n <= *max)
        }
        FieldKind::HeadingLevel => v.as_u64().is_some_and(|l| (2..=6).contains(&l)),
        FieldKind::Email => v.as_str().is_some_and(validate::is_one_email),
        FieldKind::Secret { max_length } => v
            .as_str()
            .is_some_and(|s| s.chars().count() <= *max_length && !s.chars().any(char::is_control)),
        FieldKind::Url => v.as_str().is_some_and(is_safe_url),
        FieldKind::Image { alt_max_length } => v.as_object().is_some_and(|o| {
            o.keys()
                .all(|k| ["src", "alt", "decorative"].contains(&k.as_str()))
                && o.get("src")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.is_empty() && is_safe_url(s))
                && o.get("decorative")
                    .is_none_or(|d| d.is_boolean() || d.is_null())
                && o.get("alt").is_none_or(|a| a.is_string() || a.is_null())
                && {
                    let alt = o.get("alt").and_then(Value::as_str).unwrap_or("");
                    let decorative = o.get("decorative") == Some(&json!(true));
                    (decorative || !alt.trim().is_empty()) && chars(alt) <= *alt_max_length
                }
        }),
        FieldKind::Link { label_max_length } => v.as_object().is_some_and(|o| {
            o.keys()
                .all(|k| ["url", "label", "new_tab"].contains(&k.as_str()))
                && o.get("url")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.is_empty() && is_safe_url(s))
                && o.get("new_tab")
                    .is_none_or(|d| d.is_boolean() || d.is_null())
                && o.get("label")
                    .and_then(Value::as_str)
                    .is_some_and(|l| !l.trim().is_empty() && chars(l) <= *label_max_length)
        }),
        FieldKind::Select { options } => v
            .as_str()
            .is_some_and(|s| options.iter().any(|o| o.value == s)),
        FieldKind::Boolean => v.is_boolean(),
        FieldKind::List {
            fields,
            min_items,
            max_items,
            ..
        } => v.as_array().is_some_and(|items| {
            min_items.is_none_or(|m| items.len() >= m)
                && max_items.is_none_or(|m| items.len() <= m)
                && items.iter().all(|item| {
                    item.as_object().is_some_and(|o| {
                        o.keys().all(|k| fields.iter().any(|f| f.name == *k))
                            && fields.iter().all(|f| match o.get(&f.name) {
                                None => !f.required,
                                Some(x) if is_empty(x) => !f.required,
                                Some(x) => in_domain(&f.kind, x, ctx),
                            })
                    })
                })
        }),
        FieldKind::Reference { target, .. } => v.as_str().is_some_and(|s| match target {
            ReferenceTarget::Item => uuid::Uuid::parse_str(s).is_ok(),
            ReferenceTarget::Gather => is_gather_id(s),
        }),
        FieldKind::Spacing => v.as_str().is_some_and(|s| {
            crate::theme::tokens::GAP_TOKENS.contains(&s) && ctx.tokens.has_gap(s)
        }),
        FieldKind::AspectRatio => v
            .as_str()
            .is_some_and(|s| crate::theme::tokens::ASPECT_RATIOS.contains(&s)),
        FieldKind::Color => v
            .as_str()
            .is_some_and(|s| ctx.tokens.colors.iter().any(|c| c == s)),
        FieldKind::Field { types } => v.as_str().is_some_and(|s| {
            is_machine_name(s)
                && ctx.item_fields.is_none_or(|fields| {
                    fields
                        .iter()
                        .any(|f| f.name == s && (types.is_empty() || types.contains(&f.field_type)))
                })
        }),
        FieldKind::Lens => v
            .as_str()
            .is_some_and(|s| is_machine_name(s) && ctx.lenses.is_none_or(|l| l.contains(s))),
        FieldKind::ImageSet => v
            .as_str()
            .is_some_and(|s| is_machine_name(s) && ctx.image_sets.is_none_or(|l| l.contains(s))),
        FieldKind::Look => v.as_str().is_some_and(|s| {
            is_machine_name(s)
                && ctx.looks.is_none_or(|looks| {
                    looks.get(s).is_some_and(|accepts| {
                        accepts.is_empty()
                            || ctx
                                .field_type
                                .is_none_or(|t| accepts.iter().any(|a| a == t))
                    })
                })
        }),
        FieldKind::Responsive { of } => v.as_object().is_some_and(|o| {
            o.keys()
                .all(|k| ["base", "sm", "md", "lg", "xl"].contains(&k.as_str()))
                && o.get("base").is_some_and(|b| !is_empty(b))
                && o.values().all(|x| is_empty(x) || in_domain(of, x, ctx))
        }),
    }
}

/// Values that are, or are close to, a value of some kind in the
/// every-kind schema, so the properties reach the accepting branches.
fn near_values() -> Vec<Value> {
    vec![
        json!("Hello"),
        json!("x".repeat(25)),
        json!("# Intro"),
        json!(0),
        json!(1),
        json!(2),
        json!(3),
        json!(4),
        json!(5),
        json!(6),
        json!(7),
        json!(10),
        json!(11),
        json!(-2),
        json!(1.5),
        json!(4.0),
        json!(999),
        json!(1000),
        json!(5000),
        json!(60000),
        json!(60001),
        json!(true),
        json!(false),
        json!("/about"),
        json!("javascript:x"),
        json!({ "src": "/a.jpg", "alt": "A" }),
        json!({ "src": "/a.jpg", "decorative": true }),
        json!({ "src": "/a.jpg", "decorative": "yes", "alt": "A" }),
        json!({ "src": 3, "alt": "A" }),
        json!({ "src": "/a.jpg", "alt": "A", "x": 1 }),
        json!({ "url": "/x", "label": "X" }),
        json!({ "url": "/x", "label": "X", "new_tab": 1 }),
        json!({ "url": "/x", "label": 5 }),
        json!("plain"),
        json!("boxed"),
        json!([{ "label": "a", "url": "/u" }]),
        json!([{ "label": "a", "other": 1 }]),
        json!([{ "label": 1 }]),
        json!([{}, {}, {}, {}]),
        json!("recent_posts"),
        json!("6f1c2a52-8a4e-4f53-9a43-0d5c1c3f6a10"),
        json!("none"),
        json!("md"),
        json!("xxl"),
        json!("16:9"),
        json!("5:4"),
        json!("brand"),
        json!("accent"),
        json!("field_photo"),
        json!("body"),
        json!("card"),
        json!("teaser"),
        json!("date"),
        json!("plain"),
        json!("hero_wide"),
        json!("Not A Name"),
        json!({ "base": 1, "md": 2 }),
        json!({ "base": 1, "md": 9 }),
        json!({ "base": "sm", "lg": "xl" }),
        json!({ "base": true, "xl": false }),
        json!({ "base": true, "xl": "no" }),
        json!({ "md": 2 }),
        json!({ "base": 1, "huge": 2 }),
        json!(""),
        json!(null),
    ]
}

fn arb_json() -> impl Strategy<Value = Value> {
    let leaf = prop_oneof![
        Just(Value::Null),
        any::<bool>().prop_map(Value::Bool),
        any::<i64>().prop_map(Value::from),
        (-1.0e6f64..1.0e6).prop_map(Value::from),
        "[a-z:/#. 0-9]{0,12}".prop_map(Value::String),
        prop::sample::select(near_values()),
    ];
    leaf.prop_recursive(3, 24, 4, |inner| {
        prop_oneof![
            prop::collection::vec(inner.clone(), 0..4).prop_map(Value::Array),
            prop::collection::btree_map(
                prop::sample::select(vec![
                    "src",
                    "alt",
                    "decorative",
                    "url",
                    "label",
                    "new_tab",
                    "base",
                    "sm",
                    "md",
                    "lg",
                    "xl",
                    "zz",
                ]),
                inner,
                0..4
            )
            .prop_map(|m| Value::Object(m.into_iter().map(|(k, v)| (k.to_string(), v)).collect())),
        ]
    })
}

fn arb_settings() -> impl Strategy<Value = Value> {
    let names: Vec<String> = every_kind()
        .settings()
        .iter()
        .map(|s| s.name.clone())
        .chain(["bogus".to_string()])
        .collect();
    prop::collection::vec(
        (
            prop::sample::select(names),
            prop_oneof![3 => prop::sample::select(near_values()), 1 => arb_json()],
        ),
        0..14,
    )
    .prop_map(|pairs| Value::Object(pairs.into_iter().collect()))
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 2048, ..ProptestConfig::default() })]

    /// Whatever strict validation accepts is within each setting's domain,
    /// and keeps every constraint.
    #[test]
    fn strictly_accepted_values_are_in_their_domain(values in arb_settings(), full in any::<bool>()) {
        let schema = every_kind();
        let tokens = lake_tokens();
        let fields = item_fields();
        let r = registries();
        let ctx = if full { full_ctx(&tokens, &fields, &r) } else { ValidationContext::default() };
        if let Ok(accepted) = schema.validate(&values, &ctx) {
            for (name, v) in &accepted {
                let setting = schema.setting(name).unwrap();
                prop_assert!(in_domain(&setting.kind, v, &ctx), "{name} = {v}");
            }
            for setting in schema.settings() {
                prop_assert!(!setting.required || accepted.contains_key(&setting.name));
            }
            for c in schema.constraints() {
                prop_assert!(c.check(&accepted).is_ok());
            }
        }
    }

    /// Any stored JSON reads leniently as settings strict validation
    /// accepts, unchanged.
    #[test]
    fn a_lenient_read_is_always_strictly_valid(
        stored in prop_oneof![arb_settings(), arb_json()],
        full in any::<bool>(),
    ) {
        let schema = every_kind();
        let tokens = lake_tokens();
        let fields = item_fields();
        let r = registries();
        let ctx = if full { full_ctx(&tokens, &fields, &r) } else { ValidationContext::default() };
        let read = schema.read(&stored, &ctx, "property");
        let strict = schema.validate(&Value::Object(read.clone()), &ctx);
        prop_assert_eq!(strict, Ok(read));
    }

    /// A lenient read of a value strict validation accepted gives it back.
    #[test]
    fn a_lenient_read_keeps_a_valid_value(values in arb_settings()) {
        let schema = every_kind();
        let ctx = ValidationContext::default();
        if let Ok(accepted) = schema.validate(&values, &ctx) {
            let read = schema.read(&Value::Object(accepted.clone()), &ctx, "property");
            prop_assert_eq!(read, accepted);
        }
    }
}

// ---------------------------------------------------------------------------
// The generated form
// ---------------------------------------------------------------------------

fn engine() -> crate::theme::ThemeEngine {
    let templates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../templates");
    crate::theme::ThemeEngine::new(&[templates], None, Default::default()).unwrap()
}

#[test]
fn the_form_renders_every_kind_and_submits_unchanged_as_the_defaults() {
    let engine = engine();
    let schema = every_kind();
    let tokens = lake_tokens();
    let fields = item_fields();
    let r = registries();
    let ctx = full_ctx(&tokens, &fields, &r);
    let current = schema.read(&Value::Null, &ctx, "form");
    let (html, outcome, again) =
        form::render_and_submit(&engine, &schema, &current, &ctx, &[]).unwrap();
    assert!(again.is_none(), "{outcome:?}");
    assert_eq!(outcome.unwrap(), current);

    // One control (or fieldset) per setting, the breakpoints the theme
    // declares, token pickers listing the theme's names.
    for name in [
        "title",
        "intro",
        "scale",
        "even",
        "interval",
        "heading",
        "more_url",
        "hero.src",
        "hero.alt",
        "hero.decorative",
        "cta.url",
        "cta.label",
        "cta.new_tab",
        "style",
        "autoplay",
        "pause_control",
        "items.0.label",
        "items.0.url",
        "source",
        "featured",
        "gap",
        "ratio",
        "tone",
        "image_field",
        "row_lens",
        "date_look",
        "images",
        "per_row.base",
        "per_row.sm",
        "per_row.lg",
        "row_gap.base",
        "stacked.base",
        "stacked.lg",
    ] {
        assert!(
            html.contains(&format!("name=\"{name}\"")),
            "no control {name}"
        );
    }
    // md is not declared: its stored value is carried, not shown.
    assert!(
        html.contains("<input type=\"hidden\" id=\"per_row.md\" name=\"per_row.md\" value=\"2\">"),
        "{html}"
    );
    assert!(
        !html.contains("for=\"per_row.md\""),
        "md has no visible control"
    );
    assert!(
        html.contains("<option value=\"brand\""),
        "the theme's colour token"
    );
    assert!(html.contains("<option value=\"16:9\" selected"), "{html}");
    assert!(html.contains("<option value=\"field_photo\""));
    assert!(
        !html.contains("<option value=\"body\""),
        "a text field is not an image field"
    );
    assert!(html.contains("value=\"5\""), "the interval in seconds");
    // The unit is drawn translated beside the input, which it describes.
    let interval = html
        .split("<input")
        .find(|i| i.contains("name=\"interval\""))
        .unwrap();
    assert!(
        interval.contains("aria-describedby=\"interval-unit\""),
        "{interval}"
    );
    assert!(
        html.contains("<span class=\"form-item__unit\" id=\"interval-unit\">seconds</span>"),
        "{html}"
    );
    // Autoplay is off: the pause control is the author's to set.
    assert!(!html.contains("data-forced-by"));

    // Autoplay on: the pause control is shown forced, disabled and ticked.
    let mut on = current.clone();
    on.insert("autoplay".into(), json!(true));
    let form = form::build_form(&schema, &on, &ctx, "f", "/admin/f");
    let html = engine.render_form(&form).unwrap();
    let control = html
        .split("<input")
        .find(|i| i.contains("name=\"pause_control\""))
        .unwrap();
    assert!(
        control.contains(" disabled") && control.contains(" checked"),
        "{control}"
    );
    assert!(
        control.contains("data-forced-by=\"autoplay=true\""),
        "{control}"
    );
    // Submitting it, the disabled control posts nothing, and the save
    // still stores the forced value.
    let (_, outcome, _) = form::render_and_submit(&engine, &schema, &on, &ctx, &[]).unwrap();
    assert_eq!(outcome.unwrap()["pause_control"], json!(true));
}

#[test]
fn the_form_submits_a_value_of_every_kind() {
    let engine = engine();
    let schema = every_kind();
    let tokens = lake_tokens();
    let fields = item_fields();
    let r = registries();
    let ctx = full_ctx(&tokens, &fields, &r);
    let current = schema.read(&Value::Null, &ctx, "form");
    let uuid = "6f1c2a52-8a4e-4f53-9a43-0d5c1c3f6a10";
    let (_, outcome, again) = form::render_and_submit(
        &engine,
        &schema,
        &current,
        &ctx,
        &[
            ("title", Some("Hi & bye")),
            ("intro", Some("*Some* text")),
            ("scale", Some("2.5")),
            ("even", Some("8")),
            ("interval", Some("1.5")),
            ("heading", Some("3")),
            ("more_url", Some("/more")),
            ("hero.src", Some("/files/a.jpg")),
            ("hero.alt", Some("A lake")),
            ("cta.url", Some("https://example.com/")),
            ("cta.label", Some("Go")),
            ("cta.new_tab", Some("1")),
            ("style", Some("boxed")),
            ("autoplay", Some("1")),
            ("items.0.label", Some("First")),
            ("items.0.url", Some("/first")),
            ("source", Some("recent_posts")),
            ("featured", Some(uuid)),
            ("gap", Some("xl")),
            ("ratio", Some("4:3")),
            ("tone", Some("brand")),
            ("image_field", Some("field_photo")),
            ("row_lens", Some("teaser")),
            ("date_look", Some("date")),
            ("images", Some("hero_wide")),
            ("per_row.base", Some("2")),
            ("per_row.sm", Some("")),
            ("per_row.lg", Some("4")),
            ("row_gap.sm", Some("lg")),
            ("stacked.base", None),
            ("stacked.lg", Some("")),
            ("min_cols", Some("2")),
            ("max_cols", Some("6")),
        ],
    )
    .unwrap();
    assert!(again.is_none(), "{outcome:?}");
    let values = outcome.unwrap();
    assert_eq!(
        Value::Object(values),
        json!({
            "title": "Hi & bye",
            "intro": "*Some* text",
            "scale": 2.5,
            "even": 8,
            "interval": 1500,
            "heading": 3,
            "more_url": "/more",
            "hero": { "src": "/files/a.jpg", "alt": "A lake", "decorative": false },
            "cta": { "url": "https://example.com/", "label": "Go", "new_tab": true },
            "style": "boxed",
            "autoplay": true,
            "pause_control": true,
            "items": [{ "label": "First", "url": "/first" }],
            "source": "recent_posts",
            "featured": uuid,
            "gap": "xl",
            "ratio": "4:3",
            "tone": "brand",
            "image_field": "field_photo",
            "row_lens": "teaser",
            "date_look": "date",
            "images": "hero_wide",
            // md, which this theme does not declare, keeps its value.
            "per_row": { "base": 2, "md": 2, "lg": 4 },
            "row_gap": { "base": "sm", "sm": "lg" },
            "stacked": { "base": false },
            "min_cols": 2,
            "max_cols": 6,
        })
    );
}

#[test]
fn the_form_puts_each_refusal_beside_its_control() {
    let engine = engine();
    let schema = every_kind();
    let ctx = ValidationContext::default();
    let current = schema.read(&Value::Null, &ctx, "form");
    let (_, outcome, again) = form::render_and_submit(
        &engine,
        &schema,
        &current,
        &ctx,
        &[
            ("title", Some("x".repeat(30).as_str())),
            ("even", Some("3")),
            ("interval", Some("0.0005")),
            ("hero.src", Some("/a.jpg")),
            ("per_row.base", Some("9")),
            ("autoplay", Some("1")),
            ("pause_control", None),
            ("min_cols", Some("5")),
        ],
    )
    .unwrap();
    let errors = outcome.unwrap_err();
    let paths: Vec<&str> = errors.iter().map(|e| e.path.as_str()).collect();
    for path in ["title", "even", "interval", "hero.alt", "per_row.base"] {
        assert!(paths.contains(&path), "{path} not in {paths:?}");
    }
    let again = again.unwrap();
    for input in ["title", "even", "interval", "hero.alt", "per_row.base"] {
        assert!(
            again.contains(&format!("id=\"{input}-error\"")),
            "no error shown for {input}"
        );
    }
    // Constraints are checked once the values are each valid.
    let (_, outcome, _) = form::render_and_submit(
        &engine,
        &schema,
        &current,
        &ctx,
        &[
            ("autoplay", Some("1")),
            ("pause_control", None),
            ("min_cols", Some("5")),
        ],
    )
    .unwrap();
    let paths: Vec<String> = outcome.unwrap_err().into_iter().map(|e| e.path).collect();
    // The pause control is forced on, not refused.
    assert_eq!(paths, vec!["max_cols"]);
    // A browser cannot post an option a select lacks.
    assert!(
        form::render_and_submit(&engine, &schema, &current, &ctx, &[("gap", Some("12px"))])
            .is_err()
    );
}

#[test]
fn a_tampered_post_is_refused_by_the_same_validation() {
    let schema = every_kind();
    let ctx = ValidationContext::default();
    let posted = crate::content::submission::PostedForm(vec![
        ("gap".into(), "12px".into()),
        ("tone".into(), "#f00".into()),
        ("ratio".into(), "5:4".into()),
    ]);
    let errors = form::values_from_post(&schema, &posted, &Map::new(), &ctx).unwrap_err();
    let paths: Vec<&str> = errors.iter().map(|e| e.path.as_str()).collect();
    assert_eq!(paths, vec!["gap", "ratio", "tone"]);
}

#[test]
fn a_constraint_compares_numbers_by_value() {
    let schema = SettingsSchema::parse(
        "[[settings]]\nname = \"n\"\ntype = \"number\"\n[[settings]]\nname = \"flag\"\ntype = \"boolean\"\n\
         [[constraints]]\nrule = \"requires\"\nwhen = \"n\"\nis = 1\nthen = \"flag\"\n",
    )
    .unwrap();
    let ctx = ValidationContext::default();
    for n in [json!(1), json!(1.0)] {
        assert!(
            schema
                .validate(&json!({ "n": n, "flag": false }), &ctx)
                .is_err(),
            "{n}"
        );
    }
    assert!(
        schema
            .validate(&json!({ "n": 1.5, "flag": false }), &ctx)
            .is_ok()
    );
}

#[test]
fn a_carried_duration_on_an_undeclared_breakpoint_survives_a_save() {
    let engine = engine();
    let schema = SettingsSchema::parse(
        "[[settings]]\nname = \"pause\"\ntype = \"responsive\"\nof = \"duration\"\ndefault = { base = 1000 }\n",
    )
    .unwrap();
    let tokens = lake_tokens(); // no md
    let ctx = ValidationContext::new(&tokens);
    let current = obj(json!({ "pause": { "base": 1000, "md": 1500 } }));
    for _ in 0..2 {
        let (_, outcome, _) =
            form::render_and_submit(&engine, &schema, &current, &ctx, &[]).unwrap();
        assert_eq!(outcome.unwrap(), current);
    }
}

#[test]
fn an_unticked_required_checkbox_in_a_list_entry_is_false() {
    let engine = engine();
    let schema = SettingsSchema::parse(
        "[[settings]]\nname = \"rows\"\ntype = \"list\"\n  [[settings.fields]]\n  name = \"t\"\n  type = \"text\"\n  \
         [[settings.fields]]\n  name = \"on\"\n  type = \"boolean\"\n  required = true\n",
    )
    .unwrap();
    let ctx = ValidationContext::default();
    let (_, outcome, _) = form::render_and_submit(
        &engine,
        &schema,
        &Map::new(),
        &ctx,
        &[("rows.0.t", Some("a"))],
    )
    .unwrap();
    assert_eq!(
        outcome.unwrap(),
        obj(json!({ "rows": [{ "t": "a", "on": false }] }))
    );
    // The empty row alone makes no entry.
    let (_, outcome, _) =
        form::render_and_submit(&engine, &schema, &Map::new(), &ctx, &[]).unwrap();
    assert_eq!(outcome.unwrap(), Map::new());
}

#[test]
fn a_forced_value_the_context_lacks_is_refused_and_never_read() {
    // `card` is a well formed lens name, so the rule loads; this site's
    // lenses lack it.
    let schema = SettingsSchema::parse(
        "[[settings]]\nname = \"compact\"\ntype = \"boolean\"\ndefault = false\n\
         [[settings]]\nname = \"row_lens\"\ntype = \"lens\"\n\
         [[constraints]]\nrule = \"forces\"\nwhen = \"compact\"\nthen = \"row_lens\"\nvalue = \"card\"\n",
    )
    .unwrap();
    let tokens = ThemeTokens::default();
    let lenses: BTreeSet<String> = ["teaser".to_string()].into_iter().collect();
    let ctx = ValidationContext {
        lenses: Some(&lenses),
        ..ValidationContext::new(&tokens)
    };
    let errors = schema
        .validate(&json!({ "compact": true, "row_lens": "teaser" }), &ctx)
        .unwrap_err();
    assert_eq!(errors[0].path, "row_lens");
    let read = schema.read(
        &json!({ "compact": true, "row_lens": "teaser" }),
        &ctx,
        "test",
    );
    assert_ne!(read.get("row_lens"), Some(&json!("card")));
    assert!(schema.validate(&Value::Object(read), &ctx).is_ok());
}

#[test]
fn integers_past_two_to_the_53_compare_exactly() {
    let schema = SettingsSchema::parse(
        "[[settings]]\nname = \"lo\"\ntype = \"integer\"\n[[settings]]\nname = \"hi\"\ntype = \"integer\"\n\
         [[settings]]\nname = \"flag\"\ntype = \"boolean\"\n\
         [[constraints]]\nrule = \"min_le_max\"\nmin = \"lo\"\nmax = \"hi\"\n\
         [[constraints]]\nrule = \"requires\"\nwhen = \"lo\"\nis = 9007199254740993\nthen = \"flag\"\n",
    )
    .unwrap();
    let ctx = ValidationContext::default();
    let errors = schema
        .validate(
            &json!({ "lo": 9_007_199_254_740_993_i64, "hi": 9_007_199_254_740_992_i64, "flag": true }),
            &ctx,
        )
        .unwrap_err();
    assert_eq!(errors[0].path, "hi");
    // 2^53 itself does not trigger a rule on 2^53 + 1.
    assert!(
        schema
            .validate(
                &json!({ "lo": 9_007_199_254_740_992_i64, "hi": 9_007_199_254_740_992_i64 }),
                &ctx
            )
            .is_ok()
    );
}

#[test]
fn an_empty_breakpoint_entry_is_refused_not_stored() {
    let schema = SettingsSchema::parse(
        "[[settings]]\nname = \"n\"\ntype = \"responsive\"\nof = \"integer\"\n",
    )
    .unwrap();
    let ctx = ValidationContext::default();
    for v in [
        json!({ "base": 1, "md": "" }),
        json!({ "base": 1, "md": null }),
    ] {
        let errors = schema.validate(&json!({ "n": v }), &ctx).unwrap_err();
        assert_eq!(errors[0].path, "n.md", "{v}");
    }
    assert_eq!(
        schema.read(&json!({ "n": { "base": 1, "md": null } }), &ctx, "test"),
        Map::new()
    );
}

#[test]
fn list_entry_defaults_are_checked_when_the_schema_loads() {
    for (text, needle) in [
        (
            "[[settings]]\nname = \"rows\"\ntype = \"list\"\ndefault_item = { n = \"bad\" }\n  \
             [[settings.fields]]\n  name = \"n\"\n  type = \"integer\"\n",
            "rows[0].n",
        ),
        (
            "[[settings]]\nname = \"rows\"\ntype = \"list\"\n  [[settings.fields]]\n  name = \"n\"\n  \
             type = \"integer\"\n  default = \"bad\"\n",
            "rows.n",
        ),
    ] {
        let err = SettingsSchema::parse(text).unwrap_err();
        assert_eq!(err.setting, "rows");
        assert!(err.message.contains(needle), "{err}");
    }
}

#[test]
fn a_schema_built_in_code_gets_the_reader_s_structural_checks() {
    let int = |name: &str, step: i64| FieldDefinition {
        name: name.into(),
        label: None,
        help: None,
        required: false,
        default: None,
        hidden: false,
        deprecated: None,
        advanced: false,
        section: None,
        decorative: false,
        kind: FieldKind::Integer {
            min: None,
            max: None,
            step,
        },
    };
    let err = SettingsSchema::new(vec![int("a", 1), int("a", 1)], vec![]).unwrap_err();
    assert!(err.to_string().contains("declared twice"), "{err}");
    let err = SettingsSchema::new(vec![int("a", 0)], vec![]).unwrap_err();
    assert!(err.to_string().contains("step"), "{err}");
    let err = SettingsSchema::new(vec![int("Bad name", 1)], vec![]).unwrap_err();
    assert!(err.to_string().contains("not a setting name"), "{err}");
}

#[test]
fn lenient_read_warnings_are_bounded_and_cut() {
    let schema = SettingsSchema::parse("[[settings]]\nname = \"a\"\ntype = \"boolean\"\n").unwrap();
    let ctx = ValidationContext::default();
    let mut stored = Map::new();
    for i in 0..(super::LOGGED_CAP + 50) {
        stored.insert(format!("{}{i}", "k".repeat(500)), json!(1));
    }
    schema.read(&Value::Object(stored), &ctx, "bounded");
    let seen = super::LOGGED.lock();
    assert!(seen.len() <= super::LOGGED_CAP);
    assert!(
        seen.iter().all(|k| k.chars().count() < 64 * 2 + 200),
        "names are cut"
    );
}

#[test]
fn a_stored_entry_of_unticked_checkboxes_survives_a_save() {
    let engine = engine();
    let schema = SettingsSchema::parse(
        "[[settings]]\nname = \"rows\"\ntype = \"list\"\n  [[settings.fields]]\n  name = \"enabled\"\n  type = \"boolean\"\n",
    )
    .unwrap();
    let ctx = ValidationContext::default();
    let current = obj(json!({ "rows": [{ "enabled": false }] }));
    let (_, outcome, _) = form::render_and_submit(&engine, &schema, &current, &ctx, &[]).unwrap();
    assert_eq!(outcome.unwrap(), current);
}

#[test]
fn the_new_entry_row_and_a_responsive_checkbox_are_never_browser_required() {
    let engine = engine();
    let schema = SettingsSchema::parse(
        "[[settings]]\nname = \"rows\"\ntype = \"list\"\n  [[settings.fields]]\n  name = \"t\"\n  type = \"text\"\n  required = true\n\
         [[settings]]\nname = \"stack\"\ntype = \"responsive\"\nof = \"boolean\"\nrequired = true\ndefault = { base = true }\n",
    )
    .unwrap();
    let ctx = ValidationContext::default();
    let current = obj(json!({ "rows": [{ "t": "a" }], "stack": { "base": true } }));
    let form = form::build_form(&schema, &current, &ctx, "f", "/admin/f");
    let html = engine.render_form(&form).unwrap();
    let input = |name: &str| {
        html.split('<')
            .find(|t| t.contains(&format!("name=\"{name}\"")))
            .unwrap()
            .to_string()
    };
    assert!(
        input("rows.0.t").contains(" required"),
        "a stored entry's field"
    );
    assert!(
        !input("rows.1.t").contains(" required"),
        "{}",
        input("rows.1.t")
    );
    assert!(
        !input("stack.base").contains(" required"),
        "{}",
        input("stack.base")
    );
    // Unticking the base saves false.
    let (_, outcome, _) =
        form::render_and_submit(&engine, &schema, &current, &ctx, &[("stack.base", None)]).unwrap();
    assert_eq!(outcome.unwrap()["stack"], json!({ "base": false }));
    // A half filled new row is still refused for its missing field.
    let schema2 = SettingsSchema::parse(
        "[[settings]]\nname = \"rows\"\ntype = \"list\"\n  [[settings.fields]]\n  name = \"t\"\n  type = \"text\"\n  required = true\n  \
         [[settings.fields]]\n  name = \"u\"\n  type = \"url\"\n",
    )
    .unwrap();
    let (_, outcome, _) = form::render_and_submit(
        &engine,
        &schema2,
        &Map::new(),
        &ctx,
        &[("rows.0.u", Some("/x"))],
    )
    .unwrap();
    assert_eq!(outcome.unwrap_err()[0].path, "rows[0].t");
}

#[test]
fn a_post_naming_an_input_the_form_lacks_is_refused() {
    let schema = every_kind();
    let ctx = ValidationContext::default();
    for name in [
        "css",
        "gap.xxl",
        "per_row.huge",
        "items.0.bogus",
        "hero.onload",
        "title.x",
    ] {
        let posted = crate::content::submission::PostedForm(vec![
            ("_token".into(), "t".into()),
            ("_form_build_id".into(), "b".into()),
            ("op".into(), "Save".into()),
            (name.into(), "1".into()),
        ]);
        let errors = form::values_from_post(&schema, &posted, &Map::new(), &ctx).unwrap_err();
        assert_eq!(errors[0].path, name, "{errors:?}");
    }
    let posted = crate::content::submission::PostedForm(vec![
        ("_token".into(), "t".into()),
        ("op".into(), "Save".into()),
    ]);
    assert!(form::values_from_post(&schema, &posted, &Map::new(), &ctx).is_ok());
}

// ---------------------------------------------------------------------------
// Plugin settings: the plugin surface, `email`, `secret`, `advanced`, `section`
// ---------------------------------------------------------------------------

/// A schema read as a plugin manifest's `[config.settings]` would be.
fn plugin_schema(text: &str) -> Result<SettingsSchema, String> {
    let raw: RawSettingsSchema = toml::from_str(text).map_err(|e| e.to_string())?;
    let settings = kind::check_fields(raw.settings, &[], 0, Surface::PluginSettings)
        .map_err(|e| format!("{e:#}"))?;
    SettingsSchema::new(settings, raw.constraints).map_err(|e| e.to_string())
}

#[test]
fn every_kind_a_plugin_may_use_parses_on_the_plugin_surface() {
    let schema = plugin_schema(
        r#"
[[settings]]
name = "title"
type = "text"
max_length = 20
min_length = 2
multiline = true
[[settings]]
name = "count"
type = "integer"
min = 1
max = 9
[[settings]]
name = "ratio"
type = "number"
[[settings]]
name = "on"
type = "boolean"
[[settings]]
name = "mode"
type = "select"
options = [{ value = "a" }, { value = "b" }]
[[settings]]
name = "home"
type = "url"
[[settings]]
name = "wait"
type = "duration"
max = 5000
[[settings]]
name = "contact"
type = "email"
[[settings]]
name = "token"
type = "secret"
"#,
    )
    .unwrap();
    let kinds: Vec<&str> = schema
        .settings()
        .iter()
        .map(|s| s.kind.type_name())
        .collect();
    assert_eq!(
        kinds,
        [
            "text", "integer", "number", "boolean", "select", "url", "duration", "email", "secret"
        ]
    );
    assert!(matches!(
        schema.setting("token").unwrap().kind,
        FieldKind::Secret { max_length: 512 }
    ));
}

#[test]
fn other_kinds_and_the_plugin_only_keys_are_refused_where_they_do_not_belong() {
    for kind in ["image", "link", "reference", "list", "rich_text", "spacing"] {
        let body = match kind {
            "reference" => "target = \"item\"\n",
            "list" => "fields = [{ name = \"a\", type = \"text\" }]\n",
            _ => "",
        };
        let err = plugin_schema(&format!(
            "[[settings]]\nname = \"x\"\ntype = \"{kind}\"\n{body}"
        ))
        .unwrap_err();
        assert!(err.contains("'x'") && err.contains(kind), "{kind}: {err}");
    }
    // `email`, `secret`, `advanced` and `section` are not offered elsewhere.
    for text in [
        "[[settings]]\nname = \"x\"\ntype = \"email\"\n",
        "[[settings]]\nname = \"x\"\ntype = \"secret\"\n",
        "[[settings]]\nname = \"x\"\ntype = \"text\"\nadvanced = true\n",
        "[[settings]]\nname = \"x\"\ntype = \"text\"\nsection = \"S\"\n",
    ] {
        assert!(SettingsSchema::parse(text).is_err(), "{text}");
        let raw: RawSettingsSchema = toml::from_str(text).unwrap();
        assert!(
            kind::check_fields(raw.settings, &[], 0, Surface::PageBuilder).is_err(),
            "{text}"
        );
    }
    // A secret never ships a default.
    assert!(
        plugin_schema("[[settings]]\nname = \"x\"\ntype = \"secret\"\ndefault = \"s\"\n").is_err()
    );
}

#[test]
fn email_and_secret_are_checked() {
    let schema = plugin_schema(
        "[[settings]]\nname = \"to\"\ntype = \"email\"\n\
         [[settings]]\nname = \"token\"\ntype = \"secret\"\nmax_length = 8\n",
    )
    .unwrap();
    let ctx = ValidationContext::default();
    assert!(
        schema
            .validate(
                &json!({ "to": "ops@example.com", "token": "12345678" }),
                &ctx
            )
            .is_ok()
    );
    for given in [
        json!({ "to": "not an address" }),
        json!({ "to": "a@example.com, b@example.com" }),
        json!({ "to": 5 }),
        json!({ "token": "123456789" }),
        json!({ "token": "a\nb" }),
        json!({ "token": 7 }),
    ] {
        let errors = schema.validate(&given, &ctx).unwrap_err();
        assert_eq!(errors.len(), 1, "{given}: {errors:?}");
    }
    // A refusal never repeats the secret.
    let errors = schema
        .validate(&json!({ "token": "123456789-secret" }), &ctx)
        .unwrap_err();
    assert!(!errors[0].to_string().contains("123456789-secret"));
}

#[test]
fn a_secret_renders_no_value_and_an_empty_submission_keeps_it() {
    let engine = engine();
    let schema = plugin_schema(
        "[[settings]]\nname = \"name\"\ntype = \"text\"\n\
         [[settings]]\nname = \"token\"\ntype = \"secret\"\n",
    )
    .unwrap();
    let ctx = ValidationContext::default();
    let current = obj(json!({ "name": "n", "token": "hunter2-hunter2" }));
    let (html, outcome, _) =
        form::render_and_submit(&engine, &schema, &current, &ctx, &[]).unwrap();
    assert!(!html.contains("hunter2"), "the secret is never in the HTML");
    assert!(html.contains(r#"<p class="description">Set</p>"#), "{html}");
    // Empty: kept.
    assert_eq!(outcome.unwrap(), current);
    // Typed: replaced. Cleared: removed.
    let (_, typed, _) = form::render_and_submit(
        &engine,
        &schema,
        &current,
        &ctx,
        &[("token", Some("new-one"))],
    )
    .unwrap();
    assert_eq!(typed.unwrap()["token"], json!("new-one"));
    let (_, cleared, _) = form::render_and_submit(
        &engine,
        &schema,
        &current,
        &ctx,
        &[("token.clear", Some("1"))],
    )
    .unwrap();
    assert!(!cleared.unwrap().contains_key("token"));
    // Nothing stored: says so.
    let (html, _, _) = form::render_and_submit(&engine, &schema, &Map::new(), &ctx, &[]).unwrap();
    assert!(html.contains(r#"<p class="description">Not set</p>"#));
    // A redisplay after a refusal never echoes what was typed.
    let posted = PostedForm(vec![
        ("name".into(), "x".repeat(300)),
        ("token".into(), "typed-secret-value".into()),
    ]);
    let shown = form::posted_values(&schema, &posted, &current);
    let html = engine
        .render_form(&form::build_form(&schema, &shown, &ctx, "f", "/a"))
        .unwrap();
    assert!(!html.contains("typed-secret-value") && !html.contains("hunter2"));
}

#[test]
fn advanced_settings_share_one_details_after_the_rest_and_sections_group() {
    let engine = engine();
    let schema = plugin_schema(
        "[[settings]]\nname = \"a\"\ntype = \"text\"\nsection = \"Alpha\"\n\
         [[settings]]\nname = \"hidden_away\"\ntype = \"text\"\nadvanced = true\n\
         [[settings]]\nname = \"b\"\ntype = \"text\"\nsection = \"Beta\"\n\
         [[settings]]\nname = \"c\"\ntype = \"text\"\nsection = \"Alpha\"\n\
         [[settings]]\nname = \"plain\"\ntype = \"text\"\n\
         [[settings]]\nname = \"also_away\"\ntype = \"boolean\"\nadvanced = true\n",
    )
    .unwrap();
    let ctx = ValidationContext::default();
    let html = engine
        .render_form(&form::build_form(&schema, &Map::new(), &ctx, "f", "/a"))
        .unwrap();
    assert_eq!(html.matches("<details").count(), 1, "{html}");
    assert!(html.contains("Advanced settings"));
    let at = |needle: &str| {
        html.find(needle)
            .unwrap_or_else(|| panic!("{needle} in {html}"))
    };
    let details = at("<details");
    // Everything not advanced comes before the group; both advanced inside.
    for name in ["name=\"a\"", "name=\"b\"", "name=\"c\"", "name=\"plain\""] {
        assert!(at(name) < details, "{name}");
    }
    for name in ["name=\"hidden_away\"", "name=\"also_away\""] {
        assert!(at(name) > details, "{name}");
    }
    // Sections in first appearance order, a and c together.
    assert!(at("Alpha") < at("Beta"));
    assert!(at("name=\"a\"") < at("name=\"c\"") && at("name=\"c\"") < at("name=\"b\""));
    assert_eq!(html.matches("<legend").count(), 2);
}

#[test]
fn a_plugin_constraint_failure_is_reported_against_its_setting() {
    let schema = plugin_schema(
        "[[settings]]\nname = \"low\"\ntype = \"integer\"\n\
         [[settings]]\nname = \"high\"\ntype = \"integer\"\n\
         [[constraints]]\nrule = \"min_le_max\"\nmin = \"low\"\nmax = \"high\"\n",
    )
    .unwrap();
    let errors = schema
        .validate(
            &json!({ "low": 5, "high": 2 }),
            &ValidationContext::default(),
        )
        .unwrap_err();
    assert_eq!(errors.len(), 1);
    assert!(["low", "high"].contains(&errors[0].setting()), "{errors:?}");
}

#[test]
fn a_posted_name_the_plugin_did_not_declare_is_refused() {
    let schema = plugin_schema("[[settings]]\nname = \"a\"\ntype = \"text\"\n").unwrap();
    let posted = PostedForm(vec![
        ("a".into(), "ok".into()),
        ("plugin.demo.other".into(), "sneaky".into()),
        ("b".into(), "sneaky".into()),
    ]);
    let errors =
        form::values_from_post(&schema, &posted, &Map::new(), &ValidationContext::default())
            .unwrap_err();
    let paths: Vec<&str> = errors.iter().map(|e| e.path.as_str()).collect();
    assert!(
        paths.contains(&"plugin.demo.other") && paths.contains(&"b"),
        "{paths:?}"
    );
}

#[test]
fn a_duration_with_help_still_names_its_unit() {
    let engine = engine();
    let schema = SettingsSchema::parse(
        "[[settings]]\nname = \"every\"\nlabel = \"Refresh\"\nhelp = \"Time between updates\"\n\
         type = \"duration\"\nmin = 1000\nmax = 60000\ndefault = 5000\n",
    )
    .unwrap();
    let tokens = ThemeTokens::default();
    let fields = item_fields();
    let r = registries();
    let ctx = full_ctx(&tokens, &fields, &r);
    let current = schema.read(&Value::Null, &ctx, "form");
    let form = form::build_form(&schema, &current, &ctx, "f", "/admin/f");
    let html = engine.render_form(&form).unwrap();
    assert!(html.contains("Time between updates"), "{html}");
    assert!(
        html.contains("<span class=\"form-item__unit\" id=\"every-unit\">seconds</span>"),
        "{html}"
    );
    assert!(
        html.contains("aria-describedby=\"every-hint every-unit\""),
        "{html}"
    );
}
