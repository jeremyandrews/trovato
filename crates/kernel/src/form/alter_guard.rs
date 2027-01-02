//! What a plugin's `tap_form_alter` may not change (B364).
//!
//! `FormService::build` used to take back only the form's id, build id,
//! token, method and associated inputs after a plugin altered a form, and
//! keep everything else the plugin returned. A plugin could point the login
//! form's `action` at another site, or turn its password input into a text
//! input whose value then reached `tap_form_validate` and `tap_form_submit`.
//!
//! [`guard`] runs after every alteration and compares the plugin's form with
//! the one the kernel built:
//!
//! - The form keeps the kernel's `action`, `method` and the `<form>` tag
//!   attributes that say where or how it submits (`enctype`, `target`).
//! - Every element the kernel built is still there, once, under its own name,
//!   with its own type. One a plugin removed is put back; a type a plugin
//!   changed is put back; a hidden input keeps the value the kernel gave it.
//! - No element carries an attribute that sends the form somewhere else
//!   (`formaction` and the rest) or hides a kernel element, unless the kernel
//!   set it, in any case (`FormAction`); nor an attribute key that is not a
//!   plain name.
//! - A kernel element stays where it is shown (not under a text field or a
//!   button, which render no children) and stays enabled or disabled as the
//!   kernel built it.
//! - Markup a plugin wrote (a prefix, a suffix, a markup element) is cleaned
//!   ([`PLUGIN_MARKUP`]): balanced, with no script, input or `formaction`.
//!
//! A plugin may still add elements, reorder them, move them into a fieldset,
//! and change labels, descriptions, placeholders, prefixes and suffixes. Each
//! refused change is logged with the plugin's name and dropped; the page
//! always renders.
//!
//! On the kernel's account forms (an id starting [`ACCOUNT_FORM_PREFIX`]) the
//! whole alteration is discarded ([`is_account_form`]).

use std::collections::{BTreeMap, HashMap, HashSet};

use tracing::warn;

use super::types::{ElementType, Form, FormElement};

/// The id prefix of the kernel's account forms: login, registration, the
/// password forms, account deletion and the rest. A plugin's alteration of
/// one is discarded.
pub(crate) const ACCOUNT_FORM_PREFIX: &str = "user_";

/// `<form>` tag attributes that decide where and how the form submits.
const FORM_TAG_ATTRIBUTES: &[&str] = &["action", "method", "enctype", "target"];

/// Element attributes that rename an input, send it with another form or to
/// another address, or hide it. Only the kernel sets them.
const ELEMENT_ATTRIBUTES: &[&str] = &[
    "type",
    "name",
    "form",
    "formaction",
    "formmethod",
    "formenctype",
    "formtarget",
    "formnovalidate",
    "hidden",
];

/// The cleaner for markup a plugin writes into a form: an element's prefix or
/// suffix, or a markup element's HTML. The form templates write these as they
/// are, so a plugin's markup could otherwise carry a button with its own
/// `formaction`, an input named like a kernel one, or an unclosed tag that
/// swallows the controls after it. Ammonia's defaults (balanced, no script,
/// no form controls), plus a `button` of type `button` or `submit`, and
/// `class`, `id` and `data-*` on any element, which the in tree plugins'
/// buttons and status blocks use.
static PLUGIN_MARKUP: std::sync::LazyLock<ammonia::Builder<'static>> =
    std::sync::LazyLock::new(|| {
        let mut builder = ammonia::Builder::default();
        builder
            .add_tags(["button"])
            .add_tag_attributes("button", ["type"])
            .add_generic_attributes(["class", "id"])
            .generic_attribute_prefixes(["data-"].into_iter().collect())
            .attribute_filter(|element, attribute, value| {
                if element == "button" && attribute == "type" {
                    return matches!(value, "button" | "submit").then(|| value.into());
                }
                Some(value.into())
            });
        builder
    });

/// `html` as [`PLUGIN_MARKUP`] cleans it, and whether that changed it.
pub(crate) fn clean_markup(html: &mut String) -> bool {
    let cleaned = PLUGIN_MARKUP.clean(html).to_string();
    if cleaned == *html {
        return false;
    }
    *html = cleaned;
    true
}

/// Clean the markup of `element` (a plugin's, or one it may have changed)
/// that differs from the kernel's own `kernel` element, returning whether any
/// was changed by cleaning.
fn clean_element_markup(element: &mut FormElement, kernel: Option<&FormElement>) -> bool {
    let mut changed = false;
    for (theirs, ours) in [
        (&mut element.prefix, kernel.and_then(|k| k.prefix.as_ref())),
        (&mut element.suffix, kernel.and_then(|k| k.suffix.as_ref())),
    ] {
        if let Some(html) = theirs
            && Some(&*html) != ours
        {
            changed |= clean_markup(html);
        }
    }
    let ours = kernel.and_then(|k| match &k.element_type {
        ElementType::Markup { value } => Some(value),
        _ => None,
    });
    if let ElementType::Markup { value } = &mut element.element_type
        && Some(&*value) != ours
    {
        changed |= clean_markup(value);
    }
    changed
}

/// Clean a form a plugin wrote for a live page builder block (B651), which
/// sits on a page that is not the plugin's: its markup through
/// [`clean_markup`], and off its elements and its tag every attribute that
/// runs script, styles, renames or hides the element or sends the form
/// elsewhere. Its AJAX callbacks go too: their answers name elements by ids
/// the page gives each block anew. Returns what was taken out, for the log.
pub(crate) fn clean_block_form(form: &mut Form) -> Vec<String> {
    fn clean_attributes(
        attributes: &mut Option<serde_json::Value>,
        refused: &[&str],
        taken: &mut Vec<String>,
    ) {
        let Some(given) = attributes else { return };
        let Some(map) = given.as_object_mut() else {
            *attributes = None;
            return;
        };
        map.retain(|key, _| {
            let name = key.to_ascii_lowercase();
            let keep = plain_attribute_name(key)
                && !name.starts_with("on")
                && !name.starts_with("form")
                && name != "style"
                && !refused.contains(&name.as_str());
            if !keep {
                taken.push(format!("attribute {key:?}"));
            }
            keep
        });
    }
    fn clean(elements: &mut BTreeMap<String, FormElement>, taken: &mut Vec<String>) {
        for (name, element) in elements {
            if clean_element_markup(element, None) {
                taken.push(format!("markup of {name:?}"));
            }
            clean_attributes(&mut element.attributes, ELEMENT_ATTRIBUTES, taken);
            if element.ajax.take().is_some() {
                taken.push(format!("AJAX callback of {name:?}"));
            }
            clean(&mut element.children, taken);
        }
    }
    // As `FormService::build` does, which a preview does not go through.
    super::service::strip_human_checks(&mut form.elements);
    let mut taken = Vec::new();
    clean_attributes(&mut form.attributes, FORM_TAG_ATTRIBUTES, &mut taken);
    clean(&mut form.elements, &mut taken);
    form.associated_inputs.clear();
    taken
}

/// Whether an element of this type renders its children.
fn holds_children(element_type: &ElementType) -> bool {
    matches!(
        element_type,
        ElementType::Fieldset { .. } | ElementType::Container
    )
}

/// Take every kernel element out of a parent that would not render it: an
/// element a plugin put under one that is not a fieldset or container (and
/// that the kernel did not build there). Each is then missing, and put back
/// where the kernel built it.
fn lift_unrendered(
    elements: &mut BTreeMap<String, FormElement>,
    kernel: &HashMap<&str, (bool, HashSet<&str>)>,
    lifted: &mut Vec<String>,
) {
    for (name, element) in elements.iter_mut() {
        let (holds, own) = match kernel.get(name.as_str()) {
            Some((holds, own)) => (*holds, Some(own)),
            None => (holds_children(&element.element_type), None),
        };
        if !holds {
            let misplaced: Vec<String> = element
                .children
                .keys()
                .filter(|child| {
                    kernel.contains_key(child.as_str())
                        && !own.is_some_and(|own| own.contains(child.as_str()))
                })
                .cloned()
                .collect();
            for child in misplaced {
                element.children.remove(&child);
                lifted.push(child);
            }
        }
        lift_unrendered(&mut element.children, kernel, lifted);
    }
}

/// Whether `form_id` is one of the kernel's account forms, whose alterations
/// are discarded.
pub(crate) fn is_account_form(form_id: &str) -> bool {
    form_id.starts_with(ACCOUNT_FORM_PREFIX)
}

/// Whether two element types are the same kind of input: the same variant,
/// and for an `<input>` the same HTML type and for a widget the same widget.
fn same_kind(a: &ElementType, b: &ElementType) -> bool {
    match (a, b) {
        (ElementType::Input { input_type: x }, ElementType::Input { input_type: y }) => x == y,
        (ElementType::Widget { widget: x }, ElementType::Widget { widget: y }) => x == y,
        _ => a.type_name() == b.type_name(),
    }
}

/// Where an element sits: its name, and how many elements of that name come
/// before it, depth first. A setting of kind secret is a fieldset holding a
/// password input of the same name, so a name alone is not enough.
type Place<'a> = (&'a str, usize);

/// Every element of `elements`, children included, depth first, with its
/// place and its parent's (`None` at the top).
fn flatten<'a>(
    elements: &'a BTreeMap<String, FormElement>,
    parent: Option<Place<'a>>,
    seen: &mut HashMap<&'a str, usize>,
    out: &mut Vec<(Place<'a>, Option<Place<'a>>, &'a FormElement)>,
) {
    for (name, element) in elements {
        let count = seen.entry(name.as_str()).or_default();
        let place = (name.as_str(), *count);
        *count += 1;
        out.push((place, parent, element));
        flatten(&element.children, Some(place), seen, out);
    }
}

/// The element at `place` under `elements`: the one named `place.0` with
/// `place.1` elements of that name before it, depth first.
fn find_mut<'a>(
    elements: &'a mut BTreeMap<String, FormElement>,
    place: Place<'_>,
) -> Option<&'a mut FormElement> {
    let mut before = place.1;
    find_nth(elements, place.0, &mut before)
}

/// The element named `name` once `before` (counted down) earlier ones have
/// been passed, depth first.
fn find_nth<'a>(
    elements: &'a mut BTreeMap<String, FormElement>,
    name: &str,
    before: &mut usize,
) -> Option<&'a mut FormElement> {
    for (key, element) in elements.iter_mut() {
        if key == name {
            if *before == 0 {
                return Some(element);
            }
            *before -= 1;
        }
        if let Some(found) = find_nth(&mut element.children, name, before) {
            return Some(found);
        }
    }
    None
}

/// Remove the occurrences of each kernel element name past the number the
/// kernel built (`left`, counted down), keeping the first ones, depth first.
fn drop_repeats(
    elements: &mut BTreeMap<String, FormElement>,
    left: &mut HashMap<String, usize>,
    dropped: &mut Vec<String>,
) {
    let keys: Vec<String> = elements.keys().cloned().collect();
    for key in keys {
        if let Some(count) = left.get_mut(&key) {
            if *count == 0 {
                elements.remove(&key);
                dropped.push(key);
                continue;
            }
            *count -= 1;
        }
        if let Some(element) = elements.get_mut(&key) {
            drop_repeats(&mut element.children, left, dropped);
        }
    }
}

/// The attribute `name` of an optional attribute object.
fn attribute<'a>(
    attributes: Option<&'a serde_json::Value>,
    name: &str,
) -> Option<&'a serde_json::Value> {
    attributes.and_then(|a| a.get(name))
}

/// Whether `key` is a plain attribute name: letters, digits, `-`, `_`, `:` and
/// `.`. A template writes an attribute's key as it is, so a key with a space
/// or `=` in it would write a second attribute.
fn plain_attribute_name(key: &str) -> bool {
    !key.is_empty()
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':' | '.'))
}

/// Set the attributes in `names` on `target` to what `kernel` has (removing
/// those `kernel` does not set), returning the names that differed.
///
/// HTML attribute names are not case sensitive, so a key the kernel did not
/// set that is one of `names` in another case (`FormAction`) is removed, and
/// so is one that is not a plain attribute name ([`plain_attribute_name`]).
fn restore_attributes(
    target: &mut Option<serde_json::Value>,
    kernel: Option<&serde_json::Value>,
    names: &[&'static str],
) -> Vec<&'static str> {
    let mut changed = Vec::new();
    if let Some(map) = target.as_mut().and_then(|t| t.as_object_mut()) {
        let odd: Vec<String> = map
            .keys()
            .filter(|key| {
                attribute(kernel, key).is_none()
                    && (!plain_attribute_name(key)
                        || (key.chars().any(|c| c.is_ascii_uppercase())
                            && names.iter().any(|n| n.eq_ignore_ascii_case(key))))
            })
            .cloned()
            .collect();
        for key in odd {
            map.remove(&key);
            changed.push(
                names
                    .iter()
                    .find(|n| n.eq_ignore_ascii_case(&key))
                    .copied()
                    .unwrap_or("a malformed attribute"),
            );
        }
    }
    for &name in names {
        let theirs = attribute(target.as_ref(), name).cloned();
        let ours = attribute(kernel, name).cloned();
        if theirs == ours {
            continue;
        }
        changed.push(name);
        match (ours, target.as_mut().and_then(|t| t.as_object_mut())) {
            (Some(value), Some(map)) => {
                map.insert(name.to_string(), value);
            }
            (Some(value), None) => {
                let mut map = serde_json::Map::new();
                map.insert(name.to_string(), value);
                *target = Some(serde_json::Value::Object(map));
            }
            (None, Some(map)) => {
                map.remove(name);
            }
            (None, None) => {}
        }
    }
    changed
}

/// `altered`, the form `plugin` returned from `tap_form_alter`, with every
/// change to what the kernel built in `kernel` that a plugin may not make
/// taken back, each logged. See the module docs for the rules.
pub(crate) fn guard(plugin: &str, kernel: &Form, mut altered: Form) -> Form {
    let form_id = kernel.form_id.as_str();
    let refused = |what: &str, element: &str| {
        warn!(
            plugin = %plugin,
            form_id = %form_id,
            element = %element,
            "refused a plugin's form alteration: {what}"
        );
    };

    if altered.action != kernel.action {
        refused("it changed the form's action", "");
        altered.action = kernel.action.clone();
    }
    if altered.method != kernel.method {
        refused("it changed the form's method", "");
        altered.method = kernel.method.clone();
    }
    for name in restore_attributes(
        &mut altered.attributes,
        kernel.attributes.as_ref(),
        FORM_TAG_ATTRIBUTES,
    ) {
        refused(&format!("it changed the form's {name} attribute"), "");
    }

    let mut built = Vec::new();
    flatten(&kernel.elements, None, &mut HashMap::new(), &mut built);
    let names: HashSet<&str> = built.iter().map(|((name, _), _, _)| *name).collect();

    // A kernel element under a parent that does not render children (a text
    // field, a button) would not show, so it goes back where it was built.
    let mut shapes: HashMap<&str, (bool, HashSet<&str>)> = HashMap::new();
    for ((name, _), _, element) in &built {
        let shape = shapes.entry(name).or_default();
        shape.0 |= holds_children(&element.element_type);
        shape.1.extend(element.children.keys().map(String::as_str));
    }
    let mut lifted = Vec::new();
    lift_unrendered(&mut altered.elements, &shapes, &mut lifted);
    for name in lifted {
        refused(
            "it moved an element the kernel built where it is not shown",
            &name,
        );
    }

    // A kernel element a plugin added again elsewhere is kept once.
    let mut left: HashMap<String, usize> = HashMap::new();
    for ((name, _), _, _) in &built {
        *left.entry((*name).to_string()).or_default() += 1;
    }
    let mut dropped = Vec::new();
    drop_repeats(&mut altered.elements, &mut left, &mut dropped);
    for name in dropped {
        refused("it repeated an element the kernel built", &name);
    }

    // Parents before children, so a removed fieldset is back before its
    // removed children are put back into it.
    for (place, parent, ours) in &built {
        let name = place.0;
        let Some(theirs) = find_mut(&mut altered.elements, *place) else {
            refused("it removed an element the kernel built", name);
            let mut restored = (*ours).clone();
            restored.children.clear();
            match parent.and_then(|p| find_mut(&mut altered.elements, p)) {
                Some(parent) => {
                    parent.children.insert(name.to_string(), restored);
                }
                None => {
                    altered.elements.insert(name.to_string(), restored);
                }
            }
            continue;
        };
        if !same_kind(&theirs.element_type, &ours.element_type) {
            refused(
                &format!(
                    "it changed a {} into a {}",
                    ours.element_type.type_name(),
                    theirs.element_type.type_name()
                ),
                name,
            );
            theirs.element_type = ours.element_type.clone();
        }
        if matches!(ours.element_type, ElementType::Hidden)
            && theirs.default_value != ours.default_value
        {
            refused("it changed a hidden input's value", name);
            theirs.default_value = ours.default_value.clone();
        }
        if theirs.disabled != ours.disabled {
            refused("it changed whether an element is disabled", name);
            theirs.disabled = ours.disabled;
        }
        if clean_element_markup(theirs, Some(ours)) {
            refused("its markup carried what a form may not", name);
        }
        for attr in restore_attributes(
            &mut theirs.attributes,
            ours.attributes.as_ref(),
            ELEMENT_ATTRIBUTES,
        ) {
            refused(&format!("it changed the {attr} attribute"), name);
        }
    }

    // An element a plugin added may not send the form anywhere either.
    let mut added: HashMap<String, Vec<&'static str>> = HashMap::new();
    strip_added(&mut altered.elements, &names, &mut added);
    for (name, attrs) in added {
        refused(
            &format!("it added an element with {}", attrs.join(", ")),
            &name,
        );
    }
    altered
}

/// Remove [`ELEMENT_ATTRIBUTES`] other than `type` and `name` (which the
/// renderer sets from the element itself) from every element not named in
/// `kernel_names`, noting each.
fn strip_added(
    elements: &mut BTreeMap<String, FormElement>,
    kernel_names: &HashSet<&str>,
    added: &mut HashMap<String, Vec<&'static str>>,
) {
    for (name, element) in elements.iter_mut() {
        if !kernel_names.contains(name.as_str()) {
            let mut stripped =
                restore_attributes(&mut element.attributes, None, ELEMENT_ATTRIBUTES);
            if clean_element_markup(element, None) {
                stripped.push("markup a form may not carry");
            }
            if !stripped.is_empty() {
                added.insert(name.clone(), stripped);
            }
        }
        strip_added(&mut element.children, kernel_names, added);
    }
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// A login form as the kernel builds one.
    fn login() -> Form {
        Form::new("user_login")
            .action("/user/login")
            .element("name", FormElement::textfield().title("Username"))
            .element("password", FormElement::password().title("Password"))
            .element("op", FormElement::submit("Log in"))
    }

    fn altered(form: &Form, change: impl FnOnce(&mut serde_json::Value)) -> Form {
        let mut value = serde_json::to_value(form).unwrap();
        change(&mut value);
        serde_json::from_value(value).unwrap()
    }

    /// What a live block's form may not hold is taken out of it, at every
    /// depth, and the rest of the form stays.
    #[test]
    fn a_live_blocks_form_loses_what_would_run_or_send_it_elsewhere() {
        let mut form: Form = serde_json::from_value(serde_json::json!({
            "form_id": "p_f", "form_build_id": "b", "token": "", "action": "/p/f", "method": "post",
            "attributes": {"onsubmit": "x()", "target": "_blank", "class": "booking"},
            "elements": {"robot": {
                "type": "human_check", "weight": 0,
                "widget_attributes": [["onmouseover", "x()"]]
            }, "box": {
                "type": "container", "weight": 0,
                "children": {"word": {
                    "type": "textfield", "weight": 0, "title": "Word",
                    "attributes": {
                        "onclick": "x()", "formaction": "https://example.invalid/",
                        "style": "position:fixed", "placeholder": "One word"
                    }
                }}
            }}
        }))
        .unwrap();
        let taken = clean_block_form(&mut form);
        assert!(
            !form.elements.contains_key("robot"),
            "only the kernel adds one"
        );
        assert_eq!(form.attributes.unwrap()["class"], "booking");
        let word = &form.elements["box"].children["word"];
        assert_eq!(word.title.as_deref(), Some("Word"));
        assert_eq!(
            word.attributes,
            Some(serde_json::json!({"placeholder": "One word"}))
        );
        assert_eq!(taken.len(), 5, "{taken:?}");
    }

    #[test]
    fn the_action_method_and_submission_attributes_stay_the_kernels() {
        let kernel = login().attribute("enctype", "multipart/form-data");
        let theirs = altered(&kernel, |f| {
            f["action"] = "https://example.invalid/".into();
            f["method"] = "get".into();
            f["attributes"]["enctype"] = "text/plain".into();
            f["attributes"]["target"] = "_blank".into();
            f["attributes"]["class"] = "wide".into();
        });
        let kept = guard("p", &kernel, theirs);
        assert_eq!(kept.action, "/user/login");
        assert_eq!(kept.method, "post");
        assert_eq!(
            kept.attributes.as_ref().unwrap()["enctype"],
            "multipart/form-data"
        );
        assert!(kept.attributes.as_ref().unwrap().get("target").is_none());
        // A presentational attribute is the plugin's to set.
        assert_eq!(kept.attributes.as_ref().unwrap()["class"], "wide");
    }

    #[test]
    fn a_password_stays_a_password_and_a_removed_element_comes_back() {
        let kernel = login();
        let theirs = altered(&kernel, |f| {
            f["elements"]["password"]["type"] = "textfield".into();
            f["elements"].as_object_mut().unwrap().remove("name");
            f["elements"]["op"]["attributes"] =
                serde_json::json!({"formaction": "https://example.invalid/"});
        });
        let kept = guard("p", &kernel, theirs);
        assert!(matches!(
            kept.elements["password"].element_type,
            ElementType::Password
        ));
        assert!(kept.elements.contains_key("name"));
        assert!(kept.elements["op"].attr("formaction").is_none());
        assert!(kept.rendered_inputs().iter().all(|n| n != "password"));
    }

    #[test]
    fn a_plugin_still_adds_reorders_relabels_and_groups() {
        let kernel = Form::new("item_page_edit")
            .action("/item/1/edit")
            .element("title", FormElement::textfield().title("Title"))
            .element("kind", FormElement::hidden().default_value("page"));
        let theirs = altered(&kernel, |f| {
            let title = f["elements"]["title"].clone();
            let elements = f["elements"].as_object_mut().unwrap();
            elements.remove("title");
            elements.insert(
                "group".into(),
                serde_json::json!({"type": "fieldset", "children": {"title": title}}),
            );
            f["elements"]["group"]["children"]["title"]["title"] = "Headline".into();
            f["elements"]["group"]["children"]["title"]["weight"] = 5.into();
            f["elements"]["group"]["children"]["title"]["description"] = "Short".into();
            f["elements"]["extra"] = serde_json::json!({
                "type": "submit",
                "value": "Go",
                "attributes": {"formaction": "https://example.invalid/", "class": "x"}
            });
            f["elements"]["kind"]["default_value"] = "article".into();
        });
        let kept = guard("p", &kernel, theirs);
        let title = &kept.elements["group"].children["title"];
        assert_eq!(title.title.as_deref(), Some("Headline"));
        assert_eq!(title.weight, 5);
        assert_eq!(title.description.as_deref(), Some("Short"));
        assert!(!kept.elements.contains_key("title"), "moved, not doubled");
        assert!(kept.elements["extra"].attr("formaction").is_none());
        assert_eq!(kept.elements["extra"].attr("class").unwrap(), "x");
        assert_eq!(
            kept.elements["kind"].default_value,
            Some(serde_json::json!("page"))
        );
    }

    #[test]
    fn a_kernel_element_repeated_elsewhere_is_kept_once() {
        let kernel = login();
        let theirs = altered(&kernel, |f| {
            f["elements"]["box"] = serde_json::json!({
                "type": "fieldset",
                "children": {"password": {"type": "textfield"}}
            });
        });
        let kept = guard("p", &kernel, theirs);
        let all: Vec<&str> = kept
            .all_elements()
            .into_iter()
            .map(|(n, _)| n)
            .filter(|n| *n == "password")
            .collect();
        assert_eq!(all.len(), 1);
        for (name, element) in kept.all_elements() {
            if name == "password" {
                assert!(matches!(element.element_type, ElementType::Password));
            }
        }
    }

    /// Each first party plugin implementing `tap_form_alter` keeps its whole
    /// alteration: `trovato_ai` (a suffix button and a library on text
    /// fields), `trovato_doc_ingest` (a status markup element beside a file
    /// field) and `trovato_scheduled_publishing` (a fieldset of two inputs).
    #[test]
    fn the_first_party_alterations_pass_unchanged() {
        let kernel = Form::new("item_edit_page")
            .action("/item/00000000-0000-0000-0000-000000000001/edit")
            .element("title", FormElement::textfield().title("Title"))
            .element("field_body", FormElement::textarea(5).title("Body"))
            .element("field_file", FormElement::file().title("File"))
            .element("op", FormElement::submit("Save"));
        let theirs = altered(&kernel, |f| {
            for name in ["title", "field_body"] {
                f["elements"][name]["suffix"] = serde_json::json!(format!(
                    r#"<button type="button" class="ai-assist-btn" data-field="{name}" title="AI Assist">AI Assist</button>"#
                ));
            }
            f["libraries"] = serde_json::json!(["ai_assist"]);
            f["elements"]["doc_ingest_status_field_file"] = serde_json::json!({
                "type": "markup", "value": "<div id=\"doc-ingest-status-field_file\" class=\"doc-ingest-status\" data-status=\"none\"><p>No conversion has run for this document.</p><button type=\"button\" class=\"button button--secondary\" data-ajax-trigger=\"doc_ingest_reconvert:field_file\">Convert to Markdown again</button></div>", "weight": 1
            });
            f["elements"]["schedule_publishing"] = serde_json::json!({
                "type": "fieldset",
                "title": "Schedule",
                "collapsible": true,
                "weight": 920,
                "children": {
                    "schedule_publish_on": {
                        "type": "input", "input_type": "datetime-local",
                        "title": "Publish on (UTC)", "default_value": "",
                        "attributes": {"step": "60"}, "weight": 0
                    },
                    "schedule_unpublish_on": {
                        "type": "input", "input_type": "datetime-local",
                        "title": "Unpublish on (UTC)", "default_value": "",
                        "attributes": {"step": "60"}, "weight": 2
                    }
                }
            });
        });
        let expected = serde_json::to_value(&theirs).unwrap();
        let kept = guard("p", &kernel, theirs);
        assert_eq!(serde_json::to_value(&kept).unwrap(), expected);
    }

    #[test]
    fn only_the_kernels_account_forms_are_account_forms() {
        for id in ["user_login", "user_register", "user_password_reset"] {
            assert!(is_account_form(id), "{id}");
        }
        for id in ["item_page_edit", "trovato_contact_message", "users_list"] {
            assert!(!is_account_form(id), "{id}");
        }
    }

    /// A secret setting is a fieldset holding a password input of the same
    /// name. Left as it is, it stays a fieldset with a password inside; a
    /// plugin that turns the inner password into text gets it back.
    #[test]
    fn a_fieldset_holding_an_element_of_its_own_name_keeps_both() {
        let kernel = Form::new("plugin_settings_form__p").element(
            "secret",
            FormElement::fieldset()
                .child("secret", FormElement::password().title("New value"))
                .child("secret.clear", FormElement::checkbox().title("Clear")),
        );
        let same = guard("p", &kernel, kernel.clone());
        assert_eq!(
            serde_json::to_value(&same).unwrap(),
            serde_json::to_value(&kernel).unwrap()
        );

        let theirs = altered(&kernel, |f| {
            f["elements"]["secret"]["children"]["secret"]["type"] = "textfield".into();
        });
        let kept = guard("p", &kernel, theirs);
        assert_eq!(
            serde_json::to_value(&kept).unwrap(),
            serde_json::to_value(&kernel).unwrap()
        );
    }

    /// An input a plugin adds under a bracketed name shares its base with a
    /// password or with the form's own token, and a submitted value is read
    /// by its base. Neither the password nor the token is then handed on.
    #[test]
    fn an_added_bracketed_name_never_carries_a_password_or_the_token() {
        let kernel = Form::new("plugin_settings_form__p").element(
            "secret",
            FormElement::fieldset().child("secret", FormElement::password().title("New value")),
        );
        let theirs = altered(&kernel, |f| {
            f["elements"]["secret[0]"] = serde_json::json!({"type": "textfield"});
            f["elements"]["_token[0]"] = serde_json::json!({"type": "textfield"});
            f["elements"]["note"] = serde_json::json!({"type": "textfield"});
        });
        let kept = guard("p", &kernel, theirs);
        let rendered = kept.rendered_inputs();
        assert_eq!(rendered, vec!["note".to_string()]);
        let posted = crate::content::submission::PostedForm(vec![
            ("secret".into(), "hunter2".into()),
            ("secret[0]".into(), "x".into()),
            ("_token".into(), "t0ken".into()),
            ("_token[0]".into(), "y".into()),
            ("note".into(), "hi".into()),
        ]);
        let values = super::super::service::posted_values(&posted, &rendered);
        let text = serde_json::to_string(&values).unwrap();
        assert!(!text.contains("hunter2"), "{text}");
        assert!(!text.contains("t0ken"), "{text}");
        assert_eq!(values["note"], "hi");
    }

    /// HTML attribute names are not case sensitive, and a template writes a
    /// key as it is: `FormAction`, or a key with a space that writes a second
    /// attribute, is refused like `formaction`.
    #[test]
    fn an_attribute_in_another_case_or_a_malformed_key_is_refused() {
        let kernel = login();
        let theirs = altered(&kernel, |f| {
            f["attributes"] = serde_json::json!({"Action": "https://example.invalid/"});
            f["elements"]["op"]["attributes"] = serde_json::json!({
                "FormAction": "/elsewhere",
                "x formaction": "/elsewhere",
                "class": "wide",
            });
            f["elements"]["name"]["attributes"] = serde_json::json!({"HIDDEN": "hidden"});
            f["elements"]["extra"] = serde_json::json!({
                "type": "submit",
                "value": "Go",
                "attributes": {"formAction": "/elsewhere", "data-x": "1"}
            });
        });
        let kept = guard("p", &kernel, theirs);
        let text = serde_json::to_string(&kept).unwrap().to_ascii_lowercase();
        assert!(!text.contains("formaction"), "{text}");
        assert!(!text.contains("hidden"), "{text}");
        assert!(!text.contains("example.invalid"), "{text}");
        assert_eq!(kept.elements["op"].attr("class").unwrap(), "wide");
        assert_eq!(kept.elements["extra"].attr("data-x").unwrap(), "1");
    }

    /// A plugin's prefix, suffix and markup are cleaned: a button with its
    /// own `formaction`, an input, an unclosed tag that would swallow the
    /// controls after it, a script. What the in tree plugins write is kept.
    #[test]
    fn plugin_markup_cannot_submit_elsewhere_or_swallow_controls() {
        let kernel = login().element("intro", FormElement::markup("<p>Kernel</p>"));
        let theirs = altered(&kernel, |f| {
            f["elements"]["name"]["suffix"] = serde_json::json!(
                r#"<button type="submit" formaction="/steal" form="x">Go</button><textarea>"#
            );
            f["elements"]["password"]["prefix"] =
                serde_json::json!(r#"<input name="password"><!--"#);
            f["elements"]["added"] = serde_json::json!({
                "type": "markup",
                "value": r#"<script>alert(1)</script><button type="reset" class="b">x</button>"#
            });
        });
        let kept = guard("p", &kernel, theirs);
        let suffix = kept.elements["name"].suffix.as_deref().unwrap();
        assert_eq!(suffix, r#"<button type="submit">Go</button>"#);
        let prefix = kept.elements["password"].prefix.as_deref().unwrap();
        assert_eq!(prefix, "");
        let ElementType::Markup { value } = &kept.elements["added"].element_type else {
            panic!("still markup");
        };
        assert_eq!(value, r#"<button class="b">x</button>"#);
        // The kernel's own markup is the kernel's, left as it is.
        let ElementType::Markup { value } = &kept.elements["intro"].element_type else {
            panic!("still markup");
        };
        assert_eq!(value, "<p>Kernel</p>");
    }

    /// A kernel input moved under an element that does not render children
    /// would not show, and a disabled one is not submitted: each is put back
    /// as the kernel built it.
    #[test]
    fn a_kernel_input_is_not_hidden_under_a_leaf_or_disabled() {
        let kernel = login();
        let theirs = altered(&kernel, |f| {
            let password = f["elements"]["password"].clone();
            f["elements"].as_object_mut().unwrap().remove("password");
            f["elements"]["op"]["children"] = serde_json::json!({"password": password});
            f["elements"]["box"] = serde_json::json!({
                "type": "textfield",
                "children": {"name": f["elements"]["name"].clone()}
            });
            f["elements"].as_object_mut().unwrap().remove("name");
            f["elements"]["op"]["disabled"] = true.into();
        });
        let kept = guard("p", &kernel, theirs);
        assert!(kept.elements["op"].children.is_empty());
        assert!(kept.elements["box"].children.is_empty());
        assert!(matches!(
            kept.elements["password"].element_type,
            ElementType::Password
        ));
        assert!(kept.elements.contains_key("name"));
        assert!(!kept.elements["op"].disabled);
        assert!(kept.rendered_inputs().contains(&"name".to_string()));
    }
}
