//! K1 e2e fixture: a plugin that **serves HTTP requests** (G-NO-PLUGIN-HTTP).
//!
//! Before `KERNEL_API_VERSION (0,99)` no such plugin could exist: `tap_menu`'s
//! `callback` was dropped on deserialize, the form taps were never dispatched,
//! and `tap_form_ajax` was admin-only and service-less. This fixture is the
//! smallest thing that proves the surface is real — it registers two `api`
//! routes, gates them on a permission, and **writes a plugin-owned table** from
//! an authenticated reader's request, which is the thing that was impossible.
//!
//! Deliberately minimal: no business logic, one table, and one callback per
//! surface it exercises.

use trovato_sdk::host;
use trovato_sdk::prelude::*;
use trovato_sdk::render::escape_html;
use trovato_sdk::types::{ApiRequest, ApiResponse, MailAttachment, MenuRoute, TimerInput};

const TOOL_WRITE_NOTE: &str = "test_plugin_api_write_note";
const TOOL_LIST_NOTES: &str = "test_plugin_api_list_notes";
const TOOL_SEND_MAIL: &str = "test_plugin_api_send_mail";
const TOOL_FILTER_TEXT: &str = "test_plugin_api_filter_text";
const TOOL_SIGN_JWT: &str = "test_plugin_api_sign_jwt";

/// The form [`show_pipeline_form`] serves through the kernel's form pipeline.
const PIPELINE_FORM: &str = "test_plugin_api_note";

/// The item type whose items [`tap_item_view`] answers for.
const VIEW_TYPE: &str = "test_request_language";

/// Permission required to upload an attachment. Separate from [`PERM_WRITE`] so
/// the suite can grant one without the other.
const PERM_UPLOAD: &str = "upload test attachments";

/// Permission required to write a note. Anonymous callers do not hold it.
const PERM_WRITE: &str = "write test notes";

/// This plugin's one admin screen, declared to `tap_admin_nav` below
/// (BL-162): the kernel fixture proving a plugin's own admin page gets the
/// kernel's sidebar, and that a plugin can add its own link and card to it.
const ADMIN_DASHBOARD_PATH: &str = "/admin/tpa/dashboard";

/// Declare the permission the menu entries gate on.
#[plugin_tap]
pub fn tap_perm() -> Vec<PermissionDefinition> {
    vec![
        PermissionDefinition::new(PERM_WRITE, "Write a note through the test plugin API"),
        PermissionDefinition::new(
            PERM_UPLOAD,
            "Upload an attachment through the test plugin API",
        ),
    ]
}

/// Declare this plugin's one admin sidebar link and dashboard card (BL-162).
///
/// Gated on the same permission its route checks — [`PERM_WRITE`] — so the
/// two cannot disagree about who may reach the screen the link points at.
#[plugin_tap]
pub fn tap_admin_nav() -> Vec<AdminNavDefinition> {
    vec![
        AdminNavDefinition::new("System", "TPA Dashboard", ADMIN_DASHBOARD_PATH, PERM_WRITE)
            .card("Notes written through the test plugin API.")
            .with_keywords(["scratchpad", "jotter"]),
    ]
}

/// Register the plugin-served routes.
///
/// `handler_type = "route"` plus a `callback` is what makes the kernel route a
/// request here. The `permission` field is the gate; an entry with an empty
/// permission is public, which the read route uses on purpose so the test can
/// prove the two cases differ.
#[plugin_tap]
pub fn tap_menu() -> Vec<MenuRoute> {
    vec![
        // A form that works with JavaScript switched off, which needs both
        // halves of the 0.101 surface: a token the plugin can render, and a
        // `_token` field the kernel will accept in place of a header. Public
        // and anonymous on purpose — that is the case a contact form is.
        MenuRoute::route("GET", "/tpa/form", "show_form").title("A form"),
        MenuRoute::route("POST", "/tpa/form", "submit_form").title("Submit the form"),
        // A form the kernel builds, renders and checks (`ApiResponse::form`,
        // B83b). The POST callback hears only of a submission that passed.
        MenuRoute::route("GET", "/tpa/pipeline", "show_pipeline_form")
            .title("A pipeline form")
            .request_headers(["Accept-Language"]),
        MenuRoute::route("POST", "/tpa/pipeline", "submit_pipeline_form")
            .title("Submit the pipeline form"),
        // A render tree as a themed page's body, drawn by the theme (B83b).
        MenuRoute::route("GET", "/tpa/tree", "show_tree").title("A render tree"),
        // Asks to be rendered into the site's page template (0.101). Paired with
        // `/tpa/form`, which does not ask: the two together are what proves
        // theming is opt-in rather than the new default.
        MenuRoute::route("GET", "/tpa/themed", "show_themed").title("A themed page"),
        // A themed page with sections, for a section menu tile (B626).
        MenuRoute::route("GET", "/tpa/sections", "show_sections").title("A page with sections"),
        // A themed page holding the kernel's map markup (B627): the kernel
        // attaches the map behaviour and lets this page load tiles.
        MenuRoute::route("GET", "/tpa/map", "show_map").title("Places to visit"),
        // Status messages for the visitor (`ApiResponse::messages`, B85b):
        // a JSON answer whose messages show on the next page, and a themed
        // page that shows its own at once. Public, like the forms above.
        MenuRoute::route("POST", "/tpa/message", "send_message").title("Send a message"),
        MenuRoute::route("GET", "/tpa/themed-message", "show_themed_message")
            .title("A themed page with a message"),
        // B182: a multipart form carrying a file. The kernel stores it through
        // `FileService` before dispatch and hands this route `ApiRequest::files`;
        // the plugin attaches the id to a `conference` item's `field_logo`
        // through `host::save_item`, which is what promotes it out of
        // `Temporary` — the plugin never touches file storage itself.
        MenuRoute::route("POST", "/tpa/upload", "upload_attachment")
            .title("Upload an attachment")
            .permission(PERM_UPLOAD),
        // The receive half on its own, with no `save-item` call: proves a file
        // the kernel stored ahead of dispatch is `Temporary` until something
        // references it, not promoted just for having been uploaded.
        MenuRoute::route("POST", "/tpa/upload/echo", "echo_upload")
            .title("Upload and echo, no save")
            .permission(PERM_UPLOAD),
        // Request headers, response headers and redirects (B489). The
        // credentials route declares what the kernel must refuse, beside one
        // name it keeps, so the test can tell "refused" from "not routed".
        MenuRoute::route("GET", "/tpa/headers", "echo_headers").request_headers([
            "Accept-Language",
            "Stripe-Signature",
            "X-Repeat",
        ]),
        MenuRoute::route("GET", "/tpa/headers/none", "echo_headers"),
        MenuRoute::route("GET", "/tpa/headers/credentials", "echo_headers").request_headers([
            "Cookie",
            "Authorization",
            "proxy-authorization",
            "bad name",
            "X-Kept",
        ]),
        // The language the request is served in, told both ways (B525), and a
        // form whose page is asked for again when a submission fails.
        MenuRoute::route("GET", "/tpa/language", "show_language"),
        MenuRoute::route("POST", "/tpa/language", "show_language"),
        MenuRoute::route("GET", "/tpa/download", "download"),
        // B364: a raw answer the kernel refuses (a script), and one it serves
        // sandboxed (an SVG).
        MenuRoute::route("GET", "/tpa/script", "script"),
        MenuRoute::route("GET", "/tpa/svg", "svg"),
        // Raw HTML with no token in it, so an anonymous answer sets no
        // cookie and could be shared (B364).
        MenuRoute::route("GET", "/tpa/raw-html", "raw_html"),
        // Lazy CSRF tokens (B549): a page that writes the token twice and
        // also leaks it into a header.
        MenuRoute::route("GET", "/tpa/stand-in", "stand_in"),
        MenuRoute::route("GET", "/tpa/redirect", "redirect"),
        MenuRoute::route("POST", "/tpa/checkout", "checkout"),
        // A page entry, to prove the kernel routes only `api` entries here.
        MenuRoute::page("/tpa/page", "Not an API"),
        // This plugin's one admin screen (BL-162): themed, under `/admin`, and
        // gated on the same permission `tap_admin_nav` declares the link with.
        MenuRoute::route("GET", ADMIN_DASHBOARD_PATH, "show_admin_dashboard")
            .title("TPA Dashboard")
            .permission(PERM_WRITE),
    ]
}

/// Serve one request.
#[plugin_tap]
pub fn tap_page(request: ApiRequest) -> ApiResponse {
    match request.callback.as_str() {
        "show_form" => show_form(&request),
        "submit_form" => submit_form(&request),
        "show_pipeline_form" => show_pipeline_form(&request),
        "submit_pipeline_form" => submit_pipeline_form(&request),
        "show_tree" => show_tree(),
        "show_themed" => show_themed(),
        "show_sections" => show_sections(),
        "show_map" => show_map(&request),
        "send_message" => send_message(),
        "show_themed_message" => show_themed_message(),
        "show_admin_dashboard" => show_admin_dashboard(&request),
        "upload_attachment" => upload_attachment(&request),
        "echo_upload" => echo_upload(&request),
        "echo_headers" => ApiResponse::json(&request.headers)
            .unwrap_or_else(|_| ApiResponse::error(500, "serialize failed")),
        "show_language" => show_language(&request),
        "download" => download(&request),
        "script" => ApiResponse::with_status(200, "document.title = 'from a plugin';")
            .content_type("text/javascript; charset=utf-8"),
        "svg" => ApiResponse::with_status(
            200,
            r#"<svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script></svg>"#,
        )
        .content_type("image/svg+xml"),
        "raw_html" => ApiResponse::with_status(
            200,
            "<!DOCTYPE html><html><body><p>raw</p><script>alert(1)</script></body></html>",
        )
        .content_type("text/html; charset=utf-8"),
        "stand_in" => stand_in(&request),
        "redirect" => redirect(&request),
        "checkout" => ApiResponse::redirect("/tpa/themed")
            .with_message(StatusMessage::status("Payment started.")),
        other => ApiResponse::error(404, &format!("no such callback: {other}")),
    }
}

/// What the kernel says of the request's language: [`ApiRequest::language`]
/// and the host call. With `?form`, on a page with a form.
fn show_language(request: &ApiRequest) -> ApiResponse {
    let told = serde_json::json!({
        "request": request.language,
        "host": host::request_language(),
    });
    if !request.query.contains_key("form") {
        return ApiResponse::json(&told)
            .unwrap_or_else(|_| ApiResponse::error(500, "serialize failed"));
    }
    ApiResponse::themed(
        "Language",
        format!(
            "<p id=\"tpa-language\">{}</p>",
            escape_html(&told.to_string())
        ),
    )
    .with_form(serde_json::json!({
        "form_id": "test_plugin_api_language",
        "elements": {
            "message": {"type": "textfield", "title": "Message", "required": true},
            "save": {"type": "submit", "value": "Save", "weight": 10}
        }
    }))
}

/// Echo the item as the tap received it: its title, its fields by name and
/// the request's language. For items of [`VIEW_TYPE`] alone, so no other
/// page changes.
#[plugin_tap]
pub fn tap_item_view(item: Item) -> String {
    if item.item_type != VIEW_TYPE {
        return String::new();
    }
    let fields: std::collections::BTreeMap<_, _> = item.fields.iter().collect();
    let told = serde_json::json!({
        "title": item.title,
        "fields": fields,
        "language": host::request_language().language,
    });
    format!(
        "<p class=\"tpa-view\">{}</p>",
        escape_html(&told.to_string())
    )
}

/// The request's language as a timer hears it, outside any request.
#[plugin_tap]
pub fn tap_timer(_input: TimerInput) -> serde_json::Value {
    serde_json::json!(host::request_language())
}

/// Serve an HTML form carrying the kernel-minted token in a hidden `_token`.
///
/// No JavaScript, no header: a `<form method="post">` cannot set one, which is
/// the reason [`ApiRequest::csrf_token`] exists.
fn show_form(request: &ApiRequest) -> ApiResponse {
    let body = format!(
        r#"<!DOCTYPE html>
<html><body>
<form method="post" action="/tpa/form">
<input type="hidden" name="_token" value="{token}">
<textarea name="message"></textarea>
<button type="submit">Send</button>
</form>
</body></html>"#,
        token = escape_html(&request.csrf_token),
    );
    ApiResponse::with_status(200, body).content_type("text/html; charset=utf-8")
}

/// Accept the form, having been let through by the kernel's CSRF check.
///
/// Reaching this function at all is the assertion: a state-changing
/// plugin-served request with no `X-CSRF-Token` header is refused with 403
/// unless the `_token` field verified. The body is echoed as it arrived,
/// escaped, which proves the plugin was dispatched with it.
fn submit_form(request: &ApiRequest) -> ApiResponse {
    let body = format!(
        r#"<!DOCTYPE html>
<html><body><p>received: {body}</p></body></html>"#,
        body = escape_html(&request.body),
    );
    ApiResponse::with_status(200, body).content_type("text/html; charset=utf-8")
}

/// A themed page with a form the kernel builds: one required message and an
/// optional mood. The intro carries the visitor's `Accept-Language`, which
/// the page route declares.
fn show_pipeline_form(request: &ApiRequest) -> ApiResponse {
    ApiResponse::themed(
        "A pipeline form",
        format!(
            "<p id=\"tpa-pipeline-intro\" data-accept-language=\"{}\" data-token=\"{}\">Leave a note.</p>",
            escape_html(request.header("accept-language").unwrap_or_default()),
            escape_html(&request.csrf_token)
        ),
    )
    .with_form(serde_json::json!({
        "form_id": PIPELINE_FORM,
        "elements": {
            "message": {"type": "textfield", "title": "Message", "required": true},
            "mood": {
                "type": "select", "title": "Mood", "weight": 1,
                "options": [["calm", "Calm"], ["loud", "Loud"]]
            },
            "save": {"type": "submit", "value": "Save note", "weight": 10}
        }
    }))
}

/// Answer a submission the kernel has checked with the values it passed.
fn submit_pipeline_form(request: &ApiRequest) -> ApiResponse {
    // A message naming a redirect status answers with that redirect (B489).
    if let Some(status) = request
        .form_value("message")
        .and_then(|m| m.strip_prefix("redirect "))
        .and_then(|s| s.parse().ok())
    {
        return ApiResponse::redirect_with_status("/tpa/themed", status);
    }
    match &request.form_values {
        Some(values) => ApiResponse::themed(
            "Saved",
            format!(
                "<p id=\"tpa-pipeline-values\">{}</p>",
                escape_html(&serde_json::Value::Object(values.clone()).to_string())
            ),
        ),
        None => ApiResponse::error(400, "no checked form values"),
    }
}

/// A themed page whose body is a render tree rather than HTML.
fn show_tree() -> ApiResponse {
    let tree = render::container()
        .child(
            "note",
            render::markup("p", "<b>a tree, not JSON</b>")
                .class("tpa-tree-note")
                .build(),
        )
        .build();
    ApiResponse::themed(
        "A render tree",
        serde_json::to_string(&tree).unwrap_or_default(),
    )
}

/// A page that asks to be wrapped in the site's theme.
///
/// The body is page *content*: no `<html>`, no `<head>`, nothing the theme
/// already provides. What comes back should carry the site's header and
/// navigation around this paragraph.
fn show_themed() -> ApiResponse {
    ApiResponse::themed(
        "A Themed Plugin Page",
        "<p id=\"plugin-content\">content from the plugin</p>",
    )
}

/// A themed page with three second level headings and a third level one,
/// one of them with an id of its own, for a section menu tile (B626).
fn show_sections() -> ApiResponse {
    ApiResponse::themed(
        "A Page With Sections",
        "<h2>Getting there</h2><p>By train.</p>\
         <h3>From the station</h3><p>On foot.</p>\
         <h2 id=\"where-to-stay\">Staying</h2><p>A hotel.</p>\
         <h2>Going home</h2><p>By train again.</p>",
    )
}

/// The places the map page draws: a name (one with markup and quotes in
/// it), a latitude and a longitude.
const PLACES: &[(&str, f64, f64)] = &[
    ("Mercato & Duomo, San Gimignano", 43.4677, 11.0432),
    ("Torre \"Grossa\" <b>viewpoint</b>", 43.5480, 11.0410),
    ("Monteriggioni", 43.3896, 11.2235),
    ("Volterra", 43.4022, 10.8609),
];

/// A start for the drives of the pages with `?routes`, as the region's
/// attributes (B629, `docs/design/display.md`, "Driving routes").
const START: &str = " data-origin-latitude=\"43.4703\" data-origin-longitude=\"11.0436\" \
     data-origin-label=\"The house\"";

/// The stored route to the `n`th place, as its element's attributes, and its
/// time in words. The first place has none; the second's is written latitude
/// first, which puts its points out of range, so it is not drawn.
fn drive(n: usize) -> (String, &'static str) {
    let (line, minutes, distance, time) = match n {
        1 => (
            "[[35.68,139.76],[35.7,139.8]]",
            12,
            "",
            "About 12 min by car",
        ),
        2 => (
            "[[11.0436,43.4703],[11.12,43.44],[11.17,43.40],[11.2235,43.3896]]",
            70,
            " data-route-distance=\"28\"",
            "About 1 h 10 min by car, 28 km",
        ),
        3 => (
            "[[11.0436,43.4703],[10.99,43.42],[10.92,43.41],[10.8609,43.4022]]",
            45,
            "",
            "About 45 min by car",
        ),
        _ => return (String::new(), ""),
    };
    let route = escape(&format!(
        "{{\"type\":\"LineString\",\"coordinates\":{line}}}"
    ));
    let data = format!(" data-route=\"{route}\" data-route-minutes=\"{minutes}\"{distance}");
    (data, time)
}

/// `class` around a place's time in words, when it has one.
fn time_markup(time: &str, class: &str) -> String {
    if time.is_empty() {
        String::new()
    } else {
        format!("<span class=\"{class}\">{time}</span>")
    }
}

/// Escape text for HTML, as a plugin writing the map markup must.
fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

/// The map of four places at `height`, each with its "open in maps" menu, written to
/// the kernel's markup contract (B627, `docs/design/display.md`, "Maps"). It
/// names no tile server: it cannot. With `routes`, a start and stored routes.
fn map_markup(height: &str, routes: bool) -> String {
    let mut places = String::new();
    for (n, (name, lat, lon)) in PLACES.iter().enumerate() {
        let name = escape(name);
        let number = n + 1;
        let (route, time) = if routes { drive(n) } else { Default::default() };
        let time = time_markup(time, "map__time");
        places.push_str(&format!(
            "<li class=\"map__place\" data-lat=\"{lat}\" data-lon=\"{lon}\" data-number=\"{number}\"{route}>\
             <span class=\"map__name\">{name}</span>{time}\
             <details class=\"look-maps\" data-behaviour=\"open_in_maps\">\
             <summary class=\"look-maps__button\"><span class=\"look-maps__label\">{name}</span></summary>\
             <div class=\"look-maps__menu\"><ul class=\"look-maps__links\">\
             <li><a class=\"look-maps__link look-maps__link--apple\" \
             href=\"https://maps.apple.com/directions?destination={lat},{lon}&amp;mode=driving\" \
             rel=\"noopener\">Apple Maps</a></li>\
             <li><a class=\"look-maps__link look-maps__link--google\" \
             href=\"https://www.google.com/maps/dir/?api=1&amp;destination={lat},{lon}&amp;travelmode=driving\" \
             rel=\"noopener\">Google Maps</a></li>\
             </ul></div></details></li>"
        ));
    }
    let start = if routes { START } else { "" };
    format!(
        "<div class=\"map map--{height}\" data-behaviour=\"map\" role=\"region\" \
         aria-label=\"Map: places to visit\"{start}><ol class=\"map__places\">{places}</ol></div>"
    )
}

/// The same four places as cards tied to a map, and a fifth card with no
/// place, written to the kernel's markup contract (B628,
/// `docs/design/display.md`, "A list with its map", whose example this is).
fn map_cards_markup(routes: bool) -> String {
    let mut cards = String::new();
    for (n, (name, lat, lon)) in PLACES.iter().enumerate() {
        let name = escape(name);
        let number = n + 1;
        let (route, time) = if routes { drive(n) } else { Default::default() };
        let time = time_markup(time, "map-list__time");
        cards.push_str(&format!(
            "<li class=\"map-list__card\" data-map-card data-number=\"{number}\" \
             data-name=\"{name}\" data-lat=\"{lat}\" data-lon=\"{lon}\"{route}>\
             <span class=\"map-list__number\">{number}</span>\
             <div class=\"map-list__body\"><h2>{name}</h2>{time}\
             <div class=\"map-list__actions\">\
             <button type=\"button\" class=\"map-list__show\" data-map-show hidden>Show on map\
             <span class=\"visually-hidden\">: {name}</span></button>\
             <details class=\"look-maps\" data-behaviour=\"open_in_maps\">\
             <summary class=\"look-maps__button\"><span class=\"look-maps__label\">Directions</span>\
             <span class=\"visually-hidden\">: {name}</span></summary>\
             <div class=\"look-maps__menu\"><ul class=\"look-maps__links\">\
             <li><a class=\"look-maps__link\" \
             href=\"https://www.google.com/maps/dir/?api=1&amp;destination={lat},{lon}&amp;travelmode=driving\" \
             rel=\"noopener\">Google Maps<span class=\"visually-hidden\">: {name}</span></a></li>\
             </ul></div></details></div></div></li>"
        ));
    }
    let number = PLACES.len() + 1;
    let start = if routes { START } else { "" };
    format!(
        "<div class=\"map-lists\"><div class=\"map-list\" data-map-list>\
         <div class=\"map map--large map-list__map\" data-behaviour=\"map\" role=\"region\" \
         aria-label=\"Map: places to visit\"{start} hidden></div>\
         <ol class=\"map-list__cards\" role=\"list\">{cards}\
         <li class=\"map-list__card\" data-map-card data-number=\"{number}\">\
         <span class=\"map-list__number\">{number}</span>\
         <div class=\"map-list__body\"><h2>A walk without an address</h2></div></li>\
         </ol></div></div>"
    )
}

/// Markup that only looks like a map to a pattern over text: the map in a
/// comment, inside another attribute's value and in a template's inert
/// content. A browser builds no map from any of it.
const NOT_A_MAP: &str = "<!-- <div data-behaviour=\"map\"></div> -->\
     <p title='<div data-behaviour=\"map\">'>A title with markup in it.</p>\
     <template><div data-behaviour=\"map\"></div></template>";

/// A themed page with a map of four places ([`map_markup`]). With
/// `?missing` the same page answers 404; with `?not-a-map` it holds only
/// [`NOT_A_MAP`]; with `?far` the map comes after many paragraphs, well
/// below the window; with `?small` it is drawn at the small height; with
/// `?cards` the places are cards tied to the map ([`map_cards_markup`]); with
/// `?routes` either has a start and stored routes ([`drive`]).
fn show_map(request: &ApiRequest) -> ApiResponse {
    let height = if request.query.contains_key("small") {
        "small"
    } else {
        "large"
    };
    let routes = request.query.contains_key("routes");
    let map = if request.query.contains_key("not-a-map") {
        NOT_A_MAP.to_string()
    } else if request.query.contains_key("cards") {
        map_cards_markup(routes)
    } else {
        map_markup(height, routes)
    };
    let far = if request.query.contains_key("far") {
        (1..=80)
            .map(|n| format!("<p>Paragraph {n} before the map.</p>"))
            .collect::<String>()
    } else {
        String::new()
    };
    let body = format!("<p id=\"plugin-content\">Four places near the house.</p>{far}{map}");
    let mut response = ApiResponse::themed("Places to visit", &body);
    if request.query.contains_key("missing") {
        response.status = 404;
    }
    response
}

/// A JSON answer carrying two status messages, shown on the visitor's next
/// page. The second has a brace in it, which is text, not a placeholder.
fn send_message() -> ApiResponse {
    ApiResponse::with_status(200, "{\"ok\":true}")
        .with_message(StatusMessage::status("The plugin did its work."))
        .with_message(StatusMessage::warning("Check the <b>{name}</b> list."))
}

/// A themed page whose message shows on the page itself.
fn show_themed_message() -> ApiResponse {
    ApiResponse::themed("A Page With A Message", "<p>content</p>")
        .with_message(StatusMessage::error("The plugin could not finish."))
}

/// This plugin's one admin screen: themed, so it renders inside
/// `page--admin.html` with the kernel's sidebar (BL-162) — the route itself
/// still checks [`PERM_WRITE`] before this is ever called, exactly as the
/// sidebar link's permission says to expect.
fn show_admin_dashboard(request: &ApiRequest) -> ApiResponse {
    let mut body =
        String::from("<p id=\"tpa-admin-content\">Notes written through the test plugin API.</p>");
    // With `?map`, the map markup of `/tpa/map` (B627): an admin page
    // draws no page behaviours, so it stays a list and loads no tiles.
    if request.query.contains_key("map") {
        body.push_str(&map_markup("large", false));
    }
    ApiResponse::themed("TPA Dashboard", &body)
}

/// Attach an uploaded file to a `conference` item's `field_logo` (B182).
///
/// `request.files` is what proves the point: the kernel already stored the
/// upload through `FileService` and handed over its id and metadata, no bytes
/// included. Putting that id in a File field and calling `host::save_item` is
/// the whole plugin-side job — the item write path indexes the reference and
/// promotes the file out of `Temporary` on its own, the same as it would for a
/// person's own upload widget.
fn upload_attachment(request: &ApiRequest) -> ApiResponse {
    if !request.authenticated {
        return ApiResponse::error(401, "authentication required");
    }
    let Some(upload) = request.files.first() else {
        return ApiResponse::error(400, "no file uploaded");
    };

    // The non-file multipart fields arrive as a JSON object, the same shape a
    // JSON POST's body would parse to.
    let fields: serde_json::Value = request.json().unwrap_or(serde_json::Value::Null);
    let title = fields
        .get("title")
        .and_then(|v| v.as_str())
        .unwrap_or("Untitled")
        .to_string();

    match host::save_item(&serde_json::json!({
        "type": "conference",
        "title": title,
        // The conference type marks its dates required, and every write
        // path judges that.
        "fields": {
            "field_logo": upload.id,
            "field_start_date": "2026-05-01",
            "field_end_date": "2026-05-02",
        },
    })) {
        Ok(Some(item)) => ApiResponse::json(&serde_json::json!({
            "item_id": item.id,
            "field": upload.field,
            "file_id": upload.id,
            "filename": upload.filename,
            "mime_type": upload.mime_type,
            "size": upload.size,
        }))
        .unwrap_or_else(|_| ApiResponse::error(500, "serialize failed")),
        Ok(None) => ApiResponse::error(404, "save-item returned nothing"),
        Err(code) => ApiResponse::error(500, &format!("save failed with code {code}")),
    }
}

/// Receive an upload and answer with its metadata; never calls `save-item`.
///
/// The control for [`upload_attachment`]: this route proves a file the kernel
/// stored ahead of dispatch is not promoted on arrival alone, only once
/// something — here, nothing — references it.
fn echo_upload(request: &ApiRequest) -> ApiResponse {
    if !request.authenticated {
        return ApiResponse::error(401, "authentication required");
    }
    let Some(upload) = request.files.first() else {
        return ApiResponse::error(400, "no file uploaded");
    };
    ApiResponse::json(&serde_json::json!({
        "field": upload.field,
        "file_id": upload.id,
        "filename": upload.filename,
        "mime_type": upload.mime_type,
        "size": upload.size,
    }))
    .unwrap_or_else(|_| ApiResponse::error(500, "serialize failed"))
}

/// A CSV download, also asking for headers the kernel must not serve: a
/// cookie, a location, a content type and a value carrying a second header.
fn download(request: &ApiRequest) -> ApiResponse {
    let response = if request.query.contains_key("themed") {
        ApiResponse::themed("Notes", "<p>notes</p>")
    } else {
        ApiResponse::with_status(200, "slug,text\n").content_type("text/csv; charset=utf-8")
    };
    response
        .with_header("Content-Disposition", "attachment; filename=\"notes.csv\"")
        .with_header("Cache-Control", "public, s-maxage=600")
        .with_header("ETag", "\"v1\"")
        .with_header("Set-Cookie", "plugin=1")
        .with_header("Location", "/elsewhere")
        .with_header("Content-Type", "text/plain")
        .with_header("Link", "</a>\r\nSet-Cookie: plugin=2")
}

/// The token twice in the body, or as the title of a themed page with
/// `?themed`, and once in a header the kernel must leave alone.
fn stand_in(request: &ApiRequest) -> ApiResponse {
    let token = &request.csrf_token;
    let response = if request.query.contains_key("themed") {
        ApiResponse::themed(token, "<p>themed</p>")
    } else {
        ApiResponse::with_status(200, format!("first=[{token}] second=[{token}]"))
            .content_type("text/html; charset=utf-8")
    };
    response.with_header("ETag", token)
}

/// Redirect to `?to=` under `?status=`, 303 when none is given.
fn redirect(request: &ApiRequest) -> ApiResponse {
    let to = request.query.get("to").cloned().unwrap_or_default();
    match request.query.get("status").and_then(|s| s.parse().ok()) {
        Some(status) => ApiResponse::redirect_with_status(to, status),
        None => ApiResponse::redirect(to),
    }
    .with_message(StatusMessage::status("Redirected."))
}

/// The tools this plugin exposes to machines (B419e). Each is what a JSON route
/// of this fixture used to be: a write the caller owns, a read, and three host
/// call probes. They reach the JSON API, MCP and the Assistant through the
/// kernel's one invoker.
#[plugin_tap]
pub fn tap_tools() -> Vec<ToolDeclaration> {
    let text_object = |props: serde_json::Value, required: &[&str]| serde_json::json!({"type": "object", "properties": props, "required": required});
    vec![
        ToolDeclaration::write(
            TOOL_WRITE_NOTE,
            "Write a note",
            "Write a note owned by the caller, replacing the one with the same slug.",
            PERM_WRITE,
        )
        .idempotent(true)
        .input_schema(text_object(
            serde_json::json!({"slug": {"type": "string", "minLength": 1}, "text": {"type": "string"}}),
            &["slug"],
        ))
        .output_schema(text_object(
            serde_json::json!({
                "written": {"type": "boolean"},
                "slug": {"type": "string"},
                "user_id": {"type": "string"},
                "channel": {"type": "string"}
            }),
            &["written", "slug"],
        )),
        // Public on purpose: the tool must gate on what it declares.
        ToolDeclaration::read(
            TOOL_LIST_NOTES,
            "List notes",
            "List the caller's notes.",
            "access content",
        )
        .output_schema(text_object(
            serde_json::json!({"notes": {"type": "array"}}),
            &["notes"],
        )),
        ToolDeclaration::write(
            TOOL_SEND_MAIL,
            "Send mail",
            "Send a message to the site's contact address through the mail host interface.",
            "access content",
        )
        .input_schema(text_object(
            serde_json::json!({
                "subject": {"type": "string"},
                "body": {"type": "string"},
                "attach": {"type": "boolean"}
            }),
            &[],
        ))
        .output_schema(text_object(
            serde_json::json!({"sent": {"type": "boolean"}, "code": {"type": "integer"}}),
            &["sent"],
        )),
        ToolDeclaration::read(
            TOOL_FILTER_TEXT,
            "Filter text",
            "Filter text through a text format, as the caller.",
            "access content",
        )
        .input_schema(text_object(
            serde_json::json!({"text": {"type": "string"}, "format": {"type": "string"}}),
            &[],
        ))
        .output_schema(text_object(
            serde_json::json!({"html": {"type": "string"}, "code": {"type": "integer"}}),
            &[],
        )),
        ToolDeclaration::read(
            TOOL_SIGN_JWT,
            "Sign a JWT",
            "Sign claims with a key the operator mapped, through the crypto host interface.",
            "access content",
        )
        .input_schema(text_object(
            serde_json::json!({
                "key_ref": {"type": "string"},
                "kid": {"type": "string"},
                "claims": {"type": "object"}
            }),
            &["key_ref"],
        ))
        .output_schema(text_object(
            serde_json::json!({"jws": {"type": "string"}, "code": {"type": "integer"}}),
            &[],
        )),
    ]
}

/// Answer one tool call. A write answers `describe` with a sentence and
/// changes nothing.
#[plugin_tap]
pub fn tap_tool(request: ToolRequest) -> ToolResponse {
    match request.tool.as_str() {
        TOOL_WRITE_NOTE => write_note(&request),
        TOOL_LIST_NOTES => list_notes(&request),
        TOOL_SEND_MAIL => send_mail(&request),
        TOOL_FILTER_TEXT => filter_text(&request),
        TOOL_SIGN_JWT => sign_jwt(&request),
        other => ToolResponse::not_found(format!("no such tool: {other}")),
    }
}

/// Write a note owned by the caller: the write that had no surface before this
/// existed.
fn write_note(request: &ToolRequest) -> ToolResponse {
    let Some(slug) = request.input["slug"].as_str().filter(|s| !s.is_empty()) else {
        return ToolResponse::invalid("missing slug");
    };
    let text = request.input["text"].as_str().unwrap_or_default();
    if request.mode == ToolMode::Describe {
        return ToolResponse::described(format!("Would write the note {slug}."));
    }

    // Idempotent on (user, slug), so a re-delivered call updates rather than
    // duplicating.
    let written = host::execute_raw(
        "INSERT INTO tpa_notes (user_id, slug, text, method) VALUES ($1::uuid, $2, $3, $4) \
         ON CONFLICT (user_id, slug) DO UPDATE SET text = EXCLUDED.text",
        &[
            serde_json::json!(request.user_id),
            serde_json::json!(slug),
            serde_json::json!(text),
            serde_json::json!(request.channel),
        ],
    );
    match written {
        Ok(_) => ToolResponse::output(serde_json::json!({
            "written": true,
            "slug": slug,
            "user_id": request.user_id,
            // Echoed so the test can prove the call context crossed intact.
            "channel": request.channel,
        })),
        Err(code) => ToolResponse::failed("internal", format!("write failed with code {code}")),
    }
}

/// Read the caller's notes back.
fn list_notes(request: &ToolRequest) -> ToolResponse {
    let rows = host::query_raw(
        "SELECT slug, text, method FROM tpa_notes WHERE user_id = $1::uuid ORDER BY slug",
        &[serde_json::json!(request.user_id)],
    );
    match rows {
        Ok(json) => {
            let notes: serde_json::Value = serde_json::from_str(&json).unwrap_or_default();
            ToolResponse::output(serde_json::json!({ "notes": notes }))
        }
        Err(code) => ToolResponse::failed("internal", format!("read failed with code {code}")),
    }
}

/// Send the message to the site's contact address.
///
/// The plugin names no recipient: `mail_send_to_site_contacts` sends to the
/// address the site configured, which is what stops this being a relay. On
/// refusal the host error code is reported rather than swallowed, so the test can
/// tell "not configured" from "sent".
fn send_mail(request: &ToolRequest) -> ToolResponse {
    let fields = &request.input;
    let text = |name: &str| fields[name].as_str().unwrap_or_default().to_string();
    let (subject, body) = (text("subject"), text("body"));
    if request.mode == ToolMode::Describe {
        return ToolResponse::described(format!(
            "Would send the site contacts a message: {subject}."
        ));
    }
    let attachments = if fields["attach"] == true {
        vec![MailAttachment::text("message.txt", body.clone())]
    } else {
        Vec::new()
    };
    match host::mail_send_to_site_contacts(&subject, &body, &attachments) {
        Ok(()) => ToolResponse::output(serde_json::json!({"sent": true})),
        Err(code) => ToolResponse::output(serde_json::json!({"sent": false, "code": code})),
    }
}

/// Sign `{key_ref, kid, claims}` with ES256 through `host::crypto_sign_jwt_es256`
/// (B273) and answer `{jws}` or `{code}`.
///
/// `claims` travels as a raw JSON value, since a real caller's claim set (APNs,
/// or anything else) has no shape this fixture should assume. `header` carries
/// only `kid`: `JwtHeader` has no `alg` field, so this tool, unlike a raw WAT
/// caller, cannot ask the host to override it even if it wanted to.
fn sign_jwt(request: &ToolRequest) -> ToolResponse {
    let body = &request.input;
    let key_ref = body["key_ref"].as_str().unwrap_or_default();
    let mut header = trovato_sdk::types::JwtHeader::default();
    if let Some(kid) = body["kid"].as_str() {
        header.kid = Some(kid.to_string());
    }
    let claims = body.get("claims").cloned().unwrap_or(serde_json::json!({}));
    match host::crypto_sign_jwt_es256(key_ref, &header, &claims) {
        Ok(jws) => ToolResponse::output(serde_json::json!({ "jws": jws })),
        Err(code) => ToolResponse::output(serde_json::json!({ "code": code })),
    }
}

/// Filter `{text, format}` through the kernel's text format, as the caller,
/// and answer `{html}` or `{code}`.
///
/// This is the rule a plugin rendering user HTML follows: whatever it returns
/// went through `host::filter_text` first.
fn filter_text(request: &ToolRequest) -> ToolResponse {
    let text = request.input["text"].as_str().unwrap_or_default();
    let format = request.input["format"].as_str().unwrap_or_default();
    match host::filter_text(text, format) {
        Ok(html) => ToolResponse::output(serde_json::json!({ "html": html })),
        Err(code) => ToolResponse::output(serde_json::json!({ "code": code })),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn call(tool: &str, input: serde_json::Value, mode: ToolMode) -> ToolResponse {
        __inner_tap_tool(ToolRequest::new(
            tool,
            input,
            mode,
            "00000000-0000-0000-0000-000000000001",
        ))
    }

    #[test]
    fn a_write_with_no_slug_is_invalid() {
        let answer = call(
            TOOL_WRITE_NOTE,
            serde_json::json!({"text": "t"}),
            ToolMode::Execute,
        );
        assert!(!answer.ok);
        assert_eq!(answer.error.unwrap().kind, "invalid_input");
    }

    #[test]
    fn an_unknown_tool_is_not_found_not_a_trap() {
        let answer = call(
            "test_plugin_api_nope",
            serde_json::json!({}),
            ToolMode::Execute,
        );
        assert_eq!(answer.error.unwrap().kind, "not_found");
    }

    #[test]
    fn every_declared_tool_is_answered_and_names_the_plugin() {
        for declaration in __inner_tap_tools() {
            assert!(declaration.name.starts_with("test_plugin_api_"));
            let answer = call(&declaration.name, serde_json::json!({}), ToolMode::Describe);
            let not_found = answer.error.is_some_and(|e| e.kind == "not_found");
            assert!(
                !not_found,
                "{} is declared but not answered",
                declaration.name
            );
        }
    }

    #[test]
    fn the_write_tools_describe_without_changing_anything() {
        // The native test target has no host, so a describe that touched the
        // database would trap here; it must answer from the input alone.
        assert_tools_describe_without_changing_anything(
            &__inner_tap_tools(),
            __inner_tap_tool,
            |declaration| match declaration.name.as_str() {
                TOOL_WRITE_NOTE => serde_json::json!({"slug": "s", "text": "t"}),
                _ => serde_json::json!({"subject": "s", "body": "b"}),
            },
            String::new,
        );
    }

    #[test]
    fn the_menu_declares_its_page_routes_with_callbacks() {
        let menus = __inner_tap_menu();
        let api: Vec<&MenuRoute> = menus.iter().filter(|m| m.handler_type == "route").collect();
        // 18, the map page (B627), the section page (B626), and the script, SVG and
        // raw HTML answers (B364).
        assert_eq!(api.len(), 23);
        assert!(api.iter().all(|m| !m.callback.is_empty()));
        assert!(api.iter().any(|m| m.callback == "show_map"));
        assert_eq!(
            api.iter()
                .find(|m| m.callback == "upload_attachment")
                .unwrap()
                .permission,
            PERM_UPLOAD
        );
    }

    #[test]
    fn the_admin_nav_declaration_points_at_the_menu_route_it_gates() {
        let nav = __inner_tap_admin_nav();
        assert_eq!(nav.len(), 1);
        assert_eq!(nav[0].href, ADMIN_DASHBOARD_PATH);
        assert_eq!(nav[0].permission, PERM_WRITE);
        assert!(nav[0].card_description.is_some());
        assert_eq!(nav[0].keywords, vec!["scratchpad", "jotter"]);

        let menus = __inner_tap_menu();
        let route = menus
            .iter()
            .find(|m| m.path == ADMIN_DASHBOARD_PATH)
            .expect("the admin dashboard is a real menu route");
        assert_eq!(route.permission, nav[0].permission);
    }

    #[test]
    fn the_admin_dashboard_is_themed_and_needs_its_permission() {
        let response = __inner_tap_page(ApiRequest::new(
            "show_admin_dashboard",
            "GET",
            ADMIN_DASHBOARD_PATH,
            "",
            false,
        ));
        assert_eq!(response.status, 200);
        assert!(response.theme, "the admin page must ask for the site theme");
        assert!(response.body.contains("tpa-admin-content"));
    }

    #[test]
    fn an_unknown_callback_is_a_404_not_a_trap() {
        let request = ApiRequest::new("nope", "GET", "/tpa/x", "", false);
        assert_eq!(__inner_tap_page(request).status, 404);
    }

    #[test]
    fn the_form_carries_the_kernel_minted_token_in_a_token_field() {
        let mut request = ApiRequest::new("show_form", "GET", "/tpa/form", "", false);
        request.csrf_token = "deadbeef".to_string();

        let response = __inner_tap_page(request);

        assert_eq!(response.status, 200);
        assert!(response.content_type.starts_with("text/html"));
        assert!(
            response
                .body
                .contains(r#"<input type="hidden" name="_token" value="deadbeef">"#),
            "the form must carry the token the kernel minted: {}",
            response.body
        );
    }

    #[test]
    fn a_token_carrying_markup_is_escaped_into_the_attribute() {
        let mut request = ApiRequest::new("show_form", "GET", "/tpa/form", "", false);
        request.csrf_token = r#"a"><script>"#.to_string();

        let body = __inner_tap_page(request).body;

        assert!(!body.contains("<script>"), "unescaped markup: {body}");
        assert!(body.contains("&quot;&gt;&lt;script&gt;"), "{body}");
    }

    #[test]
    fn the_submission_echoes_the_body_it_was_dispatched_with() {
        let mut request = ApiRequest::new("submit_form", "POST", "/tpa/form", "", false);
        request.body = "_token=abc&message=hello+there%21".to_string();

        let response = __inner_tap_page(request);

        assert_eq!(response.status, 200);
        assert!(
            response
                .body
                .contains("received: _token=abc&amp;message=hello+there%21"),
            "{}",
            response.body
        );
    }

    #[test]
    fn a_submitted_body_carrying_markup_is_escaped() {
        let mut request = ApiRequest::new("submit_form", "POST", "/tpa/form", "", false);
        request.body = "<img onerror=x>".to_string();

        let body = __inner_tap_page(request).body;

        assert!(!body.contains("<img"), "unescaped markup: {body}");
        assert!(body.contains("&lt;img onerror=x&gt;"), "{body}");
    }

    #[test]
    fn the_pipeline_form_is_handed_to_the_kernel() {
        let response = __inner_tap_page(ApiRequest::new(
            "show_pipeline_form",
            "GET",
            "/tpa/pipeline",
            "",
            false,
        ));
        let form = response.form.expect("a form");
        assert_eq!(form["form_id"], PIPELINE_FORM);
        assert_eq!(form["elements"]["message"]["required"], true);
    }

    #[test]
    fn the_pipeline_submission_answers_with_the_checked_values() {
        let mut request =
            ApiRequest::new("submit_pipeline_form", "POST", "/tpa/pipeline", "", false);
        request.form_values = Some(
            [("message".to_string(), serde_json::json!("hi"))]
                .into_iter()
                .collect(),
        );
        let response = __inner_tap_page(request);
        assert_eq!(response.status, 200);
        assert!(
            response.body.contains("&quot;message&quot;:&quot;hi&quot;"),
            "{}",
            response.body
        );
    }

    #[test]
    fn the_themed_page_asks_for_the_theme_and_names_itself() {
        let response = __inner_tap_page(ApiRequest::new(
            "show_themed",
            "GET",
            "/tpa/themed",
            "",
            false,
        ));

        assert_eq!(response.status, 200);
        assert!(response.theme, "the page must ask for the site theme");
        assert_eq!(response.title, "A Themed Plugin Page");
        assert!(response.body.contains("plugin-content"));
        // Page content, not a document: the theme supplies the rest.
        assert!(!response.body.contains("<html"), "{}", response.body);
    }

    #[test]
    fn an_unauthenticated_upload_is_refused_before_any_file_is_looked_at() {
        let request = ApiRequest::new("upload_attachment", "POST", "/tpa/upload", "", false);
        assert_eq!(__inner_tap_page(request).status, 401);
    }

    #[test]
    fn an_upload_with_no_file_is_a_400() {
        let request = ApiRequest::new(
            "upload_attachment",
            "POST",
            "/tpa/upload",
            "00000000-0000-0000-0000-000000000001",
            true,
        );
        assert_eq!(request.files, Vec::new(), "test setup: no files attached");
        assert_eq!(__inner_tap_page(request).status, 400);
    }
}
