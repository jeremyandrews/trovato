//! A13 fixture: a site plugin's own page builder components.
//!
//! The two components are declared in `components/`, rendered by
//! `templates/pb/` and styled by `static/`, and none of that is code: a plugin
//! ships page builder components without touching the kernel. The same goes
//! for `components/page.root.toml`, the page root fields a page uses to keep,
//! hide or replace the footer call to action that
//! `templates/elements/tile--custom_html--pb_footer_cta.html` renders. This module
//! declares `pb_landing`, a content type whose `field_layout` is a page
//! builder field, so there is a page to compose them on.
//!
//! B651 adds the live blocks, which are code: `LiveCounter` shows a number
//! from the plugin's own table, `LiveSignup` a small form that stores what was
//! sent and adds one to a counter, and `LiveProbe`, which the editor does not
//! offer, misbehaves the way a test asks. [`tap_component`] draws all three.

use serde_json::{Value, json};
use trovato_sdk::escape_html;
use trovato_sdk::host::db;
use trovato_sdk::prelude::*;

/// The landing page content type.
pub const LANDING_TYPE: &str = "pb_landing";

/// Declare the landing page type.
#[plugin_tap]
pub fn tap_item_info() -> Vec<ContentTypeDefinition> {
    vec![ContentTypeDefinition {
        machine_name: LANDING_TYPE.into(),
        label: "Landing page".into(),
        description: "A page composed in the page builder".into(),
        title_label: None,
        fields: vec![FieldDefinition::new("field_layout", FieldType::PageBuilder).label("Layout")],
    }]
}

/// The id of the form a `LiveSignup` block holds.
const SIGNUP_FORM: &str = "test_page_builder_components_signup";

/// Where that form is posted: this plugin's own route.
const SIGNUP_PATH: &str = "/pb-live/signup";

/// Draw the live blocks of one page.
///
/// Typed but for the answer: a test needs this fixture to answer with
/// something that is not a [`LiveBlockAnswer`]. A real plugin returns that
/// type.
#[plugin_tap]
pub fn tap_component(request: LiveBlockRequest) -> Value {
    let mut answer = LiveBlockAnswer::new();
    let mut broken = Vec::new();
    for block in &request.blocks {
        match block.component.as_str() {
            "LiveCounter" => answer.draw(&block.key, counter(block)),
            "LiveSignup" => answer.draw(&block.key, signup(&request, block)),
            "LiveProbe" => match probe(&request, block) {
                Probe::Draw(drawn) => answer.draw(&block.key, drawn),
                Probe::Skip => {}
                Probe::BrokenEntry => broken.push(block.key.clone()),
                Probe::BrokenAnswer => return json!("not an answer"),
            },
            _ => {}
        }
    }
    let mut answer = serde_json::to_value(answer).unwrap_or_default();
    for key in broken {
        answer["blocks"][key] = json!(7);
    }
    answer
}

/// The number named by the block's `counter` field, 0 when it has no row.
fn counter(block: &LiveBlock) -> LiveBlockOutput {
    let value = counter_value(block.text("counter"));
    LiveBlockOutput::html(format!(
        r#"<div class="live-counter"><p class="live-counter__value">{value}</p><p class="live-counter__label">{}</p></div>"#,
        escape_html(block.text("label")),
    ))
}

fn counter_value(name: &str) -> i64 {
    db::select(&json!({
        "table": "pb_live_counter",
        "columns": ["value"],
        "where": {"name": name},
        "limit": 1
    }))
    .ok()
    .and_then(|rows| rows.first().and_then(|row| row["value"].as_i64()))
    .unwrap_or(0)
}

/// A heading and the signup form. The form carries the counter to add to and
/// the page to go back to.
fn signup(request: &LiveBlockRequest, block: &LiveBlock) -> LiveBlockOutput {
    LiveBlockOutput::html(format!(
        r#"<div class="live-signup"><h2 class="live-signup__heading">{}</h2></div>"#,
        escape_html(block.text("heading")),
    ))
    .with_form(json!({
        "form_id": SIGNUP_FORM,
        "action": SIGNUP_PATH,
        "elements": {
            "email": {"type": "textfield", "title": "Email address", "required": true,
                      "max_length": 200, "weight": 0},
            "note": {"type": "textarea", "title": "Anything to add", "rows": 3, "weight": 1},
            "counter": {"type": "hidden", "default_value": block.text("counter")},
            "back": {"type": "hidden", "default_value": request.path},
            "send": {"type": "submit", "value": block.text("button"), "weight": 10}
        }
    }))
}

/// What a `LiveProbe` block does to the answer.
enum Probe {
    Draw(LiveBlockOutput),
    Skip,
    BrokenEntry,
    BrokenAnswer,
}

fn probe(request: &LiveBlockRequest, block: &LiveBlock) -> Probe {
    let marker = escape_html(block.text("marker"));
    let form = |form_id: &str, action: Option<&str>| {
        let mut form = json!({
            "form_id": form_id,
            "elements": {"word": {"type": "textfield", "title": "Word"},
                         "send": {"type": "submit", "value": "Send", "weight": 10}}
        });
        if let Some(action) = action {
            form["action"] = json!(action);
        }
        Probe::Draw(LiveBlockOutput::html(format!("<p>probe {marker}</p>")).with_form(form))
    };
    match block.text("act") {
        // What the plugin was told, for a test to read.
        "echo" => Probe::Draw(LiveBlockOutput::html(format!(
            "<p>probe {marker}: {} blocks, path {}, language {}, item {}, user {}, signed in {}</p>",
            request.blocks.len(),
            escape_html(&request.path),
            escape_html(&request.language),
            request.item_id.as_deref().unwrap_or("none"),
            escape_html(&request.user_id),
            request.authenticated,
        ))),
        "record" => {
            let _ = db::insert("pb_live_call", &json!({"marker": block.text("marker")}));
            Probe::Draw(LiveBlockOutput::html(format!("<p>probe {marker}</p>")))
        }
        "trap" => panic!("the probe was asked to trap"),
        "loop" => {
            let mut n: u64 = 0;
            loop {
                n = std::hint::black_box(n.wrapping_add(1));
            }
        }
        "missing" => Probe::Skip,
        "bad entry" => Probe::BrokenEntry,
        "bad answer" => Probe::BrokenAnswer,
        "markup" => Probe::Draw(LiveBlockOutput::html(format!(
            r#"<p class="probe" onclick="probeAttack()">probe {marker}</p><script>probeAttack()</script><form action="/probe-attack" method="post"><input name="probe-attack"></form>"#
        ))),
        "dirty form" => Probe::Draw(
            LiveBlockOutput::html(format!("<p>probe {marker}</p>")).with_form(json!({
                "form_id": "test_page_builder_components_dirty",
                "action": SIGNUP_PATH,
                "elements": {
                    "word": {"type": "textfield", "title": "Word",
                             "prefix": "<script>probeAttack()</script>",
                             "attributes": {"onfocus": "probeAttack()", "x onblur=y": "probeAttack()"}},
                    "said": {"type": "markup", "value": "<b>kept</b><img src=x onerror=probeAttack()>"},
                    "send": {"type": "submit", "value": "Send", "weight": 10,
                             "attributes": {"formaction": "https://probe-attack.invalid/"}}
                }
            })),
        ),
        "foreign action" => form("test_page_builder_components_word", Some("/user/login")),
        "no action" => form("test_page_builder_components_word", None),
        "foreign form" => form("user_login", Some(SIGNUP_PATH)),
        _ => Probe::Skip,
    }
}

/// The route the signup form is posted to.
#[plugin_tap]
pub fn tap_menu() -> Vec<MenuRoute> {
    vec![MenuRoute::route("POST", SIGNUP_PATH, "signup").title("Sign up")]
}

/// Store a signup that passed the kernel's checks, and go back to its page.
#[plugin_tap]
pub fn tap_page(request: ApiRequest) -> ApiResponse {
    if request.callback != "signup" {
        return ApiResponse::error(404, "no such callback");
    }
    let (Some(email), Some(counter)) = (request.form_value("email"), request.form_value("counter"))
    else {
        return ApiResponse::error(400, "not a signup");
    };
    let stored = db::batch(&[
        json!({"op": "insert", "table": "pb_live_signup",
               "data": {"counter": counter, "email": email,
                        "note": request.form_value("note").unwrap_or_default()}}),
        json!({"op": "upsert", "table": "pb_live_counter",
               "data": {"name": counter}, "conflict": {"target": ["name"]}}),
        // Added in the database, so two signups at once both count.
        json!({"op": "update", "table": "pb_live_counter", "guard": true,
               "add": {"value": 1}, "where": {"name": counter}}),
    ]);
    if let Err(code) = stored {
        return ApiResponse::error(500, &format!("the signup was not stored ({code})"));
    }
    ApiResponse::redirect(request.form_value("back").unwrap_or("/"))
        .with_message(StatusMessage::status("You are signed up."))
}

/// An email address has an `@`.
#[plugin_tap]
pub fn tap_form_validate(input: Value) -> Value {
    if input["form_id"].as_str() != Some(SIGNUP_FORM) {
        return json!({});
    }
    if input["values"]["email"]
        .as_str()
        .is_some_and(|email| email.contains('@'))
    {
        return json!({});
    }
    json!({"errors": [{"field": "email", "message": "Enter a full email address."}]})
}

#[cfg(test)]
#[allow(clippy::unwrap_used)] // a test fails by panicking
mod tests {
    use super::*;

    #[test]
    fn declares_the_landing_page_type() {
        let types = __inner_tap_item_info();
        assert_eq!(types.len(), 1);
        assert_eq!(types[0].machine_name, LANDING_TYPE);
        assert!(matches!(
            types[0].fields[0].field_type,
            FieldType::PageBuilder
        ));
    }

    fn block(component: &str, fields: Value) -> LiveBlock {
        serde_json::from_value(json!({
            "key": "k1", "component": component, "fields": fields,
        }))
        .unwrap()
    }

    #[test]
    fn a_label_is_escaped() {
        let out = counter(&block(
            "LiveCounter",
            json!({"label": "<b>x</b>", "counter": "c"}),
        ));
        assert!(out.body.contains("&lt;b&gt;x&lt;"));
        assert!(out.body.contains(">0</p>"));
    }

    #[test]
    fn an_address_without_an_at_sign_is_refused() {
        let refused = __inner_tap_form_validate(
            json!({"form_id": SIGNUP_FORM, "values": {"email": "someone"}}),
        );
        assert_eq!(refused["errors"][0]["field"], "email");
        let other = __inner_tap_form_validate(json!({"form_id": "user_login", "values": {}}));
        assert_eq!(other, json!({}));
    }
}
