//! Group pages, membership flows and group type administration (B298c).
//!
//! A group is an item; this plugin is the screens around it. Every change to
//! membership or content goes through the `group-api` host calls, as the user
//! the request is for, so the group's own rules and join policy decide it and
//! nothing here carries authority of its own.
//!
//! Public pages work without JavaScript:
//!
//! - `/groups`: the directory of groups the viewer may see.
//! - `/my-groups`: the viewer's groups, invitations and requests.
//! - `/group/:id`, `/group/:id/content`, `/group/:id/members`: a group's tabs.
//! - `POST /group/:id/action`: every button (join, leave, request, approve,
//!   reject, accept, decline, remove, roles, add content). Each is a plain
//!   `<form>` carrying the page's CSRF token.
//!
//! Forms that take typed input (invite, create content, group type settings,
//! roles) are built by the kernel's form pipeline.
//!
//! Administration, for `administer group types`: `/admin/structure/group-types`
//! lists and creates types, `/admin/structure/group-types/:type` edits one
//! type's settings and `/admin/structure/group-types/:type/roles` its roles
//! and what each may do. On a site's own host the kernel decides that gate by
//! `administer site group types`, which a site's owner holds, and the
//! `group-api` calls list and save the site's own types only.
//!
//! Every string a person reads is in the [`s`] module, so the strings are in
//! one place for a translation pass; the plugin SDK has no translation call
//! yet.

use std::collections::HashMap;

use trovato_sdk::host;
use trovato_sdk::host_errors;
use trovato_sdk::prelude::*;
use trovato_sdk::render::escape_html;
use trovato_sdk::types::{AdminNavDefinition, ApiRequest, ApiResponse, MenuRoute};

use serde_json::{Value, json};

const PLUGIN_NAME: &str = "trovato_groups";
/// The gate of the type screens. On a site's own host the kernel decides it
/// by its site counterpart, `administer site group types`.
const PERM_TYPES: &str = "administer group types";
const PAGE_SIZE: u32 = 25;

/// The words on every screen.
mod s {
    pub const DIRECTORY: &str = "Groups";
    pub const MY_GROUPS: &str = "My groups";
    pub const OVERVIEW: &str = "Overview";
    pub const CONTENT: &str = "Content";
    pub const MEMBERS: &str = "Members";
    pub const JOIN: &str = "Join this group";
    pub const LEAVE: &str = "Leave this group";
    pub const REQUEST: &str = "Ask to join";
    pub const WITHDRAW: &str = "Withdraw your request";
    pub const ACCEPT: &str = "Accept the invitation";
    pub const DECLINE: &str = "Decline the invitation";
    pub const APPROVE: &str = "Approve";
    pub const REJECT: &str = "Reject";
    pub const REMOVE: &str = "Remove";
    pub const SAVE_ROLES: &str = "Save roles";
    pub const ADD_EXISTING: &str = "Add an existing item";
    pub const NOT_FOUND: &str = "That group does not exist, or you may not see it.";
    pub const SIGN_IN: &str = "Sign in to do that.";
}

// ─── Declarations ────────────────────────────────────────────────────

/// The permission that administers group types.
#[plugin_tap]
pub fn tap_perm() -> Vec<PermissionDefinition> {
    vec![PermissionDefinition::new(
        PERM_TYPES,
        "Create group types and change their join policy, limits and roles",
    )]
}

/// The admin sidebar link.
#[plugin_tap]
pub fn tap_admin_nav() -> Vec<AdminNavDefinition> {
    vec![
        AdminNavDefinition::new(
            "Structure",
            "Group types",
            "/admin/structure/group-types",
            PERM_TYPES,
        )
        .card("Join policies, limits and roles of each kind of group."),
    ]
}

/// Every route.
#[plugin_tap]
pub fn tap_menu() -> Vec<MenuRoute> {
    let admin = |m: &str, p: &str, cb: &str, title: &str| {
        MenuRoute::route(m, p, cb)
            .title(title)
            .permission(PERM_TYPES)
    };
    vec![
        MenuRoute::route("GET", "/groups", "directory").title(s::DIRECTORY),
        MenuRoute::route("GET", "/my-groups", "my_groups").title(s::MY_GROUPS),
        MenuRoute::route("GET", "/group/:id", "overview").title(s::OVERVIEW),
        MenuRoute::route("GET", "/group/:id/content", "content").title(s::CONTENT),
        MenuRoute::route("GET", "/group/:id/members", "members").title(s::MEMBERS),
        MenuRoute::route("POST", "/group/:id/action", "action").title("Group action"),
        MenuRoute::route("POST", "/group/:id/invite", "invite").title("Invite"),
        MenuRoute::route("POST", "/group/:id/add-member", "add_member").title("Add a member"),
        MenuRoute::route("POST", "/group/:id/create", "create_content").title("Create content"),
        admin(
            "GET",
            "/admin/structure/group-types",
            "types",
            "Group types",
        )
        .parent("/admin/structure")
        .visible(),
        admin(
            "POST",
            "/admin/structure/group-types/add",
            "type_add",
            "Add a group type",
        ),
        admin(
            "GET",
            "/admin/structure/group-types/:type",
            "type_edit",
            "Group type",
        ),
        admin(
            "POST",
            "/admin/structure/group-types/:type",
            "type_save",
            "Save a group type",
        ),
        admin(
            "GET",
            "/admin/structure/group-types/:type/roles",
            "roles",
            "Group roles",
        ),
        admin(
            "POST",
            "/admin/structure/group-types/:type/roles",
            "roles_save",
            "Save group roles",
        ),
        admin(
            "GET",
            "/admin/structure/group-types/:type/delete",
            "type_delete",
            "Delete a group type",
        ),
        admin(
            "POST",
            "/admin/structure/group-types/:type/delete",
            "type_delete_confirmed",
            "Delete a group type",
        ),
    ]
}

/// Serve one request.
#[plugin_tap]
pub fn tap_page(request: ApiRequest) -> ApiResponse {
    match request.callback.as_str() {
        "directory" => directory(&request),
        "my_groups" => my_groups(&request),
        "overview" => overview(&request),
        "content" => content(&request),
        "members" => members(&request),
        "action" => action(&request),
        "invite" => invite(&request),
        "add_member" => add_member(&request),
        "create_content" => create_content(&request),
        "types" => types(&request),
        "type_add" => type_add(&request),
        "type_edit" => type_edit(&request),
        "type_save" => type_save(&request),
        "roles" => roles(&request),
        "roles_save" => roles_save(&request),
        "type_delete" => type_delete(&request),
        "type_delete_confirmed" => type_delete_confirmed(&request),
        other => ApiResponse::error(404, &format!("no such callback: {other}")),
    }
}

// ─── Plumbing ────────────────────────────────────────────────────────

fn rows(sql: &str, params: &[Value]) -> Vec<Value> {
    match host::query_raw(sql, params) {
        Ok(json) => serde_json::from_str(&json).unwrap_or_default(),
        Err(code) => {
            host::log(PLUGIN_NAME, "error", &format!("query failed: {code}"));
            Vec::new()
        }
    }
}

fn text(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn num(v: &Value, key: &str) -> i64 {
    v.get(key).and_then(Value::as_i64).unwrap_or(0)
}

fn esc(s: &str) -> String {
    escape_html(s)
}

fn page(title: &str, body: String) -> ApiResponse {
    ApiResponse::themed(title, format!("<div class=\"group-page\">{body}</div>"))
}

/// A page titled with the site's data (a group's name), which the kernel
/// shows as it is rather than looking it up as interface text.
fn data_page(title: &str, body: String) -> ApiResponse {
    page(title, body).with_data_title()
}

fn not_found() -> ApiResponse {
    ApiResponse::themed_with_status(404, s::NOT_FOUND, format!("<p>{}</p>", s::NOT_FOUND))
}

fn redirect(location: &str) -> ApiResponse {
    // A real `303` the kernel checks and sends. It was a page that refreshed
    // to `location`, which a raw HTML answer can no longer do: the kernel
    // serves one sandboxed, and a sandboxed page does not refresh (B364).
    ApiResponse::redirect(location)
}

/// A refusal shown on a page of its own, with the reason a person can act on.
fn refused(code: i32, back: &str) -> ApiResponse {
    let (status, message) = match code {
        host_errors::ERR_GROUP_DENIED => (403, "You may not do that in this group."),
        host_errors::ERR_GROUP_NOT_FOUND => (404, "That group, item or user does not exist."),
        host_errors::ERR_GROUP_LIMIT => (409, "The group is full."),
        host_errors::ERR_GROUP_CONFLICT => (
            409,
            "The group's join policy or the membership's state does not allow that now.",
        ),
        host_errors::ERR_GROUP_INVALID => (400, "That request is not valid."),
        _ => (500, "Something went wrong."),
    };
    not_done(status, message, back)
}

/// A page of its own saying why nothing was done.
fn not_done(status: u16, message: &str, back: &str) -> ApiResponse {
    ApiResponse::themed_with_status(
        status,
        "Not done",
        format!(
            "<p role=\"alert\">{}</p><p><a href=\"{}\">Go back</a></p>",
            message,
            esc(back)
        ),
    )
}

fn valid_uuid(s: &str) -> bool {
    s.len() == 36
        && s.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
        && s.matches('-').count() == 4
}

fn group_id(request: &ApiRequest) -> Option<String> {
    request
        .params
        .get("id")
        .filter(|id| valid_uuid(id))
        .cloned()
}

/// What a group page needs, or the response to give instead.
#[allow(clippy::result_large_err)] // `Err(ApiResponse)` is the early answer, past the lint's size since 0.107.0.
fn info(request: &ApiRequest) -> Result<(String, Value), ApiResponse> {
    let id = group_id(request).ok_or_else(not_found)?;
    match host::group_info(&id) {
        Ok(json) => Ok((id, serde_json::from_str(&json).unwrap_or(Value::Null))),
        Err(
            host_errors::ERR_GROUP_DENIED
            | host_errors::ERR_GROUP_NOT_FOUND
            | host_errors::ERR_GROUP_INVALID,
        ) => Err(not_found()),
        Err(code) => Err(refused(code, "/groups")),
    }
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
                match u8::from_str_radix(hex, 16) {
                    Ok(b) => {
                        out.push(b);
                        i += 2;
                    }
                    Err(_) => out.push(b'%'),
                }
            }
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A form-urlencoded body as a map; a repeated name keeps every value.
fn parse_body(body: &str) -> HashMap<String, Vec<String>> {
    let mut map: HashMap<String, Vec<String>> = HashMap::new();
    for pair in body.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        map.entry(percent_decode(k))
            .or_default()
            .push(percent_decode(v));
    }
    map
}

fn first(map: &HashMap<String, Vec<String>>, key: &str) -> String {
    map.get(key)
        .and_then(|v| v.first())
        .cloned()
        .unwrap_or_default()
}

/// One button: a POST form carrying the page's CSRF token. Without
/// JavaScript, the only thing a browser needs.
fn button(
    request: &ApiRequest,
    group: &str,
    action: &str,
    extra: &[(&str, &str)],
    label: &str,
    next: &str,
) -> String {
    let mut hidden = String::new();
    for (k, v) in extra {
        hidden.push_str(&format!(
            "<input type=\"hidden\" name=\"{}\" value=\"{}\">",
            esc(k),
            esc(v)
        ));
    }
    format!(
        "<form method=\"post\" action=\"/group/{group}/action\" class=\"group-action\">\
         <input type=\"hidden\" name=\"_token\" value=\"{token}\">\
         <input type=\"hidden\" name=\"action\" value=\"{action}\">\
         <input type=\"hidden\" name=\"next\" value=\"{next}\">{hidden}\
         <button type=\"submit\" class=\"button\">{label}</button></form>",
        group = esc(group),
        token = esc(&request.csrf_token),
        action = esc(action),
        next = esc(next),
        label = esc(label),
    )
}

fn tabs(id: &str, current: &str, info: &Value) -> String {
    let tab = |key: &str, label: &str, path: &str| {
        let here = if key == current {
            " aria-current=\"page\""
        } else {
            ""
        };
        format!("<li><a href=\"/group/{id}{path}\"{here}>{label}</a></li>")
    };
    format!(
        "<nav aria-label=\"Group sections\"><ul class=\"group-tabs\">{}{}{}</ul></nav>\
         <p class=\"group-summary\">{} &middot; {} &middot; {} members &middot; {} items</p>",
        tab("overview", s::OVERVIEW, ""),
        tab("content", s::CONTENT, "/content"),
        tab("members", s::MEMBERS, "/members"),
        esc(&text(info, "type_label")),
        esc(&text(info, "visibility")),
        num(info, "member_count"),
        num(info, "content_count"),
    )
}

fn page_number(request: &ApiRequest) -> u32 {
    request
        .query
        .get("page")
        .and_then(|p| p.parse::<u32>().ok())
        .filter(|p| *p >= 1)
        .unwrap_or(1)
}

fn pager(base: &str, page: u32, total: i64) -> String {
    let pages = (total as u32).div_ceil(PAGE_SIZE).max(1);
    if pages <= 1 {
        return String::new();
    }
    let mut out = String::from("<nav aria-label=\"Pages\" class=\"pager\"><ul>");
    if page > 1 {
        out.push_str(&format!(
            "<li><a href=\"{base}?page={}\" rel=\"prev\">Previous</a></li>",
            page - 1
        ));
    }
    out.push_str(&format!("<li>Page {page} of {pages}</li>"));
    if page < pages {
        out.push_str(&format!(
            "<li><a href=\"{base}?page={}\" rel=\"next\">Next</a></li>",
            page + 1
        ));
    }
    out.push_str("</ul></nav>");
    out
}

// ─── Public pages ────────────────────────────────────────────────────

/// A name no group type has (a machine name holds no `-`): the directory
/// read with it lists the types alone, each with no groups.
const TYPES_ALONE: &str = "-";

/// The kernel's directory (`group-directory`) for `type_name`, parsed.
fn read_directory(type_name: &str) -> Result<Vec<Value>, i32> {
    let json = host::group_directory(type_name)?;
    serde_json::from_str(&json).map_err(|_| host_errors::ERR_SDK_DESERIALIZE)
}

/// Log a directory read that failed.
fn directory_failed(code: i32) {
    host::log(
        PLUGIN_NAME,
        "error",
        &format!("group-directory failed: {code}"),
    );
}

/// The directory's types, with the groups of `wanted` (of every type when
/// it is empty). The kernel reads it in the request's site scope as the
/// viewer: the types this site sees, the groups of each the viewer may view,
/// and their counts. When the whole directory is too large for one reply,
/// the types are read alone and then each type's groups on their own.
fn directory_types(wanted: &str) -> Vec<Value> {
    match read_directory(wanted) {
        Ok(types) => types,
        Err(host_errors::ERR_SDK_OUTPUT_BUFFER_EXCEEDED) if wanted.is_empty() => {
            let mut types = read_directory(TYPES_ALONE).unwrap_or_else(|code| {
                directory_failed(code);
                Vec::new()
            });
            for t in &mut types {
                let name = text(t, "machine_name");
                match read_directory(&name) {
                    Ok(one) => {
                        if let Some(mut found) =
                            one.into_iter().find(|o| text(o, "machine_name") == name)
                        {
                            t["groups"] = found["groups"].take();
                        }
                    }
                    Err(code) => directory_failed(code),
                }
            }
            types
        }
        Err(code) => {
            directory_failed(code);
            Vec::new()
        }
    }
}

/// The directory: every group the viewer may see, by type.
fn directory(request: &ApiRequest) -> ApiResponse {
    let wanted = request.query.get("type").cloned().unwrap_or_default();
    let types = directory_types(&wanted);
    let mut body = String::from("<nav aria-label=\"Group types\"><ul class=\"group-types\">");
    body.push_str("<li><a href=\"/groups\">All</a></li>");
    for t in &types {
        body.push_str(&format!(
            "<li><a href=\"/groups?type={}\">{}</a></li>",
            esc(&text(t, "machine_name")),
            esc(&text(t, "label"))
        ));
    }
    body.push_str("</ul></nav>");
    let mut shown = 0;
    for t in &types {
        if !wanted.is_empty() && wanted != text(t, "machine_name") {
            continue;
        }
        let groups = match t["groups"].as_array() {
            Some(groups) if !groups.is_empty() => groups,
            _ => continue,
        };
        body.push_str(&format!(
            "<section><h2>{}</h2><p>Join policy: {}</p><table class=\"group-directory\">\
             <thead><tr><th scope=\"col\">Group</th><th scope=\"col\">Members</th>\
             <th scope=\"col\">Items</th></tr></thead><tbody>",
            esc(&text(t, "label")),
            esc(&text(t, "join_policy"))
        ));
        for g in groups {
            let id = text(g, "group_id");
            if !valid_uuid(&id) {
                continue;
            }
            body.push_str(&format!(
                "<tr><td><a href=\"/group/{id}\">{title}</a></td><td>{members}</td>\
                 <td>{content}</td></tr>",
                title = esc(&text(g, "title")),
                members = num(g, "member_count"),
                content = num(g, "content_count"),
            ));
            shown += 1;
        }
        body.push_str("</tbody></table></section>");
    }
    if shown == 0 {
        body.push_str("<p>No groups to show.</p>");
    }
    page(s::DIRECTORY, body)
}

/// Memberships shown on one page of My groups.
const MY_GROUPS_PAGE: u32 = 50;

/// Previous and next links for My groups, whose pages hold
/// [`MY_GROUPS_PAGE`] memberships.
fn my_groups_pager(page: u32, total: i64) -> String {
    let pages = (total.max(0) as u32).div_ceil(MY_GROUPS_PAGE).max(1);
    if pages <= 1 {
        return String::new();
    }
    let mut out = String::from("<nav aria-label=\"Pages\" class=\"pager\"><ul>");
    if page > 1 {
        out.push_str(&format!(
            "<li><a href=\"/my-groups?page={}\" rel=\"prev\">Previous</a></li>",
            page - 1
        ));
    }
    out.push_str(&format!("<li>Page {page} of {pages}</li>"));
    if page < pages {
        out.push_str(&format!(
            "<li><a href=\"/my-groups?page={}\" rel=\"next\">Next</a></li>",
            page + 1
        ));
    }
    out.push_str("</ul></nav>");
    out
}

/// The viewer's groups, invitations and requests.
fn my_groups(request: &ApiRequest) -> ApiResponse {
    if !request.authenticated {
        return ApiResponse::themed_with_status(
            403,
            s::MY_GROUPS,
            format!("<p>{} <a href=\"/user/login\">Sign in</a></p>", s::SIGN_IN),
        );
    }
    let current = page_number(request);
    let list = host::group_my_groups((current - 1) * MY_GROUPS_PAGE, MY_GROUPS_PAGE)
        .ok()
        .and_then(|j| serde_json::from_str::<Value>(&j).ok())
        .unwrap_or(Value::Null);
    let groups = list["groups"].as_array().cloned().unwrap_or_default();
    let mut body = String::new();
    for (state, heading) in [
        ("active", "Member of"),
        ("invited", "Invitations"),
        ("pending", "Requests waiting for approval"),
    ] {
        let of: Vec<&Value> = groups
            .iter()
            .filter(|g| text(g, "state") == state)
            .collect();
        if of.is_empty() {
            continue;
        }
        body.push_str(&format!(
            "<section><h2>{heading} ({})</h2><ul class=\"my-groups\">",
            of.len()
        ));
        for g in of {
            let id = text(g, "group_id");
            let title = esc(&text(g, "title"));
            let link = if state == "invited" {
                title.clone()
            } else {
                format!("<a href=\"/group/{id}\">{title}</a>")
            };
            body.push_str(&format!(
                "<li>{link} <span class=\"group-meta\">{} members</span> ",
                num(g, "member_count")
            ));
            match state {
                "invited" => {
                    body.push_str(&button(
                        request,
                        &id,
                        "accept",
                        &[],
                        s::ACCEPT,
                        "/my-groups",
                    ));
                    body.push_str(&button(
                        request,
                        &id,
                        "decline",
                        &[],
                        s::DECLINE,
                        "/my-groups",
                    ));
                }
                "pending" => body.push_str(&button(
                    request,
                    &id,
                    "withdraw",
                    &[],
                    s::WITHDRAW,
                    "/my-groups",
                )),
                _ => {}
            }
            body.push_str("</li>");
        }
        body.push_str("</ul></section>");
    }
    let total = list["total"].as_i64().unwrap_or(0);
    body.push_str(&my_groups_pager(current, total));
    if body.is_empty() {
        body = "<p>You are not in any group. <a href=\"/groups\">Browse the groups.</a></p>".into();
    }
    page(s::MY_GROUPS, body)
}

/// The buttons a viewer's standing and the join policy allow.
fn join_buttons(request: &ApiRequest, id: &str, info: &Value) -> String {
    if !request.authenticated {
        return format!("<p>{} <a href=\"/user/login\">Sign in</a></p>", s::SIGN_IN);
    }
    let next = format!("/group/{id}");
    match (
        text(info, "membership").as_str(),
        text(info, "join_policy").as_str(),
    ) {
        ("active", _) => button(request, id, "leave", &[], s::LEAVE, &next),
        ("pending", _) => format!(
            "<p>Your request is waiting for approval.</p>{}",
            button(request, id, "withdraw", &[], s::WITHDRAW, &next)
        ),
        ("invited", _) => format!(
            "<p>You are invited.</p>{}{}",
            button(request, id, "accept", &[], s::ACCEPT, &next),
            button(request, id, "decline", &[], s::DECLINE, &next)
        ),
        (_, "open") => button(request, id, "join", &[], s::JOIN, &next),
        (_, "request") => button(request, id, "join", &[], s::REQUEST, &next),
        (_, "invite") => "<p>This group is by invitation.</p>".to_string(),
        _ => "<p>Only a group administrator adds members to this group.</p>".to_string(),
    }
}

fn overview(request: &ApiRequest) -> ApiResponse {
    let (id, info) = match info(request) {
        Ok(v) => v,
        Err(response) => return response,
    };
    let title = text(&info, "title");
    let max = info["max_members"]
        .as_i64()
        .map(|m| format!(" (at most {m})"))
        .unwrap_or_default();
    let mut body = tabs(&id, "overview", &info);
    body.push_str(&format!(
        "<dl class=\"group-facts\"><dt>Joining</dt><dd>{}</dd>\
         <dt>Members</dt><dd>{}{}</dd><dt>Your membership</dt><dd>{}</dd>",
        esc(&text(&info, "join_policy")),
        num(&info, "member_count"),
        esc(&max),
        esc(&text(&info, "membership")),
    ));
    let roles: Vec<String> = info["roles"]
        .as_array()
        .map(|a| a.iter().filter_map(|r| r.as_str().map(esc)).collect())
        .unwrap_or_default();
    if !roles.is_empty() {
        body.push_str(&format!("<dt>Your roles</dt><dd>{}</dd>", roles.join(", ")));
    }
    body.push_str("</dl>");
    body.push_str(&join_buttons(request, &id, &info));
    body.push_str(&format!(
        "<p><a href=\"/item/{id}\">Open the group item</a></p>"
    ));
    data_page(&title, body)
}

fn content(request: &ApiRequest) -> ApiResponse {
    let (id, info) = match info(request) {
        Ok(v) => v,
        Err(response) => return response,
    };
    let current = page_number(request);
    let found = rows(
        "SELECT gc.target_id::text AS item_id FROM group_relationship gc \
         WHERE gc.group_id = $1::uuid AND gc.kind = 'content' \
         ORDER BY gc.created DESC, gc.target_id LIMIT $2 OFFSET $3",
        &[
            json!(id),
            json!(PAGE_SIZE),
            json!((current - 1) * PAGE_SIZE),
        ],
    );
    let mut body = tabs(&id, "content", &info);
    let mut list = String::new();
    for r in &found {
        let item_id = text(r, "item_id");
        // The item API applies the group's rule for this viewer.
        let Ok(Some(item)) = host::get_item(&item_id) else {
            continue;
        };
        let remove = if info["can"]["update_group"].as_bool() == Some(true) {
            button(
                request,
                &id,
                "remove_content",
                &[("item", &item_id)],
                s::REMOVE,
                &format!("/group/{id}/content"),
            )
        } else {
            String::new()
        };
        list.push_str(&format!(
            "<li><a href=\"/item/{item_id}\">{}</a> <span class=\"group-meta\">{}</span> {remove}</li>",
            esc(&item.title),
            esc(&item.item_type)
        ));
    }
    if list.is_empty() {
        body.push_str("<p>No content you may see in this group yet.</p>");
    } else {
        body.push_str(&format!("<ul class=\"group-content\">{list}</ul>"));
    }
    let total: i64 = rows(
        "SELECT COUNT(*) AS n FROM group_relationship WHERE group_id = $1::uuid AND kind = 'content'",
        &[json!(id)],
    )
    .first()
    .map_or(0, |r| num(r, "n"));
    body.push_str(&pager(&format!("/group/{id}/content"), current, total));
    let title = text(&info, "title");
    if info["can"]["create_content"].as_bool() == Some(true) {
        body.push_str(&format!(
            "<h2>{}</h2><form method=\"post\" action=\"/group/{id}/action\" class=\"group-add\">\
             <input type=\"hidden\" name=\"_token\" value=\"{}\">\
             <input type=\"hidden\" name=\"action\" value=\"add_content\">\
             <input type=\"hidden\" name=\"next\" value=\"/group/{id}/content\">\
             <label for=\"add-item\">Item id</label>\
             <input id=\"add-item\" name=\"item\" required>\
             <button type=\"submit\" class=\"button\">{}</button></form>",
            s::ADD_EXISTING,
            esc(&request.csrf_token),
            s::ADD_EXISTING
        ));
        let options: Vec<Value> = info["content_types"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .iter()
            .map(|t| json!([t, t]))
            .collect();
        if !options.is_empty() {
            return data_page(&title, body).with_form(json!({
                "form_id": "trovato_groups_create",
                "action": format!("/group/{id}/create"),
                "title": "Create content in this group",
                "elements": {
                    "item_type": {"type": "select", "title": "Type", "options": options,
                                  "weight": 0},
                    "title": {"type": "textfield", "title": "Title", "required": true,
                              "weight": 1},
                    "create": {"type": "submit", "value": "Create", "weight": 10}
                }
            }));
        }
    }
    data_page(&title, body)
}

fn members(request: &ApiRequest) -> ApiResponse {
    let (id, info) = match info(request) {
        Ok(v) => v,
        Err(response) => return response,
    };
    let current = page_number(request);
    let list = host::group_members(&id, (current - 1) * PAGE_SIZE, PAGE_SIZE)
        .ok()
        .and_then(|j| serde_json::from_str::<Value>(&j).ok())
        .unwrap_or(Value::Null);
    let admin = info["can"]["administer_members"].as_bool() == Some(true);
    let next = format!("/group/{id}/members");
    let individual: Vec<(String, String)> = info["individual_roles"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|r| (text(r, "name"), text(r, "label")))
        .collect();
    let mut body = tabs(&id, "members", &info);
    body.push_str(
        "<table class=\"group-members\"><caption class=\"visually-hidden\">Members of this group</caption>\
         <thead><tr><th scope=\"col\">Member</th><th scope=\"col\">State</th>\
         <th scope=\"col\">Roles</th>",
    );
    if admin {
        body.push_str("<th scope=\"col\">Manage</th>");
    }
    body.push_str("</tr></thead><tbody>");
    for m in list["members"].as_array().cloned().unwrap_or_default() {
        let user = text(&m, "user_id");
        let state = text(&m, "state");
        let held: Vec<String> = m["roles"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|r| r.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        body.push_str(&format!(
            "<tr><td>{}</td><td>{}</td><td>{}</td>",
            esc(&text(&m, "name")),
            esc(&state),
            esc(&held.join(", "))
        ));
        if admin {
            let mut cell = String::new();
            if state == "pending" {
                cell.push_str(&button(
                    request,
                    &id,
                    "approve",
                    &[("user", &user)],
                    s::APPROVE,
                    &next,
                ));
                cell.push_str(&button(
                    request,
                    &id,
                    "reject",
                    &[("user", &user)],
                    s::REJECT,
                    &next,
                ));
            } else {
                cell.push_str(&button(
                    request,
                    &id,
                    "remove",
                    &[("user", &user)],
                    s::REMOVE,
                    &next,
                ));
            }
            if state == "active" && !individual.is_empty() {
                let mut boxes = String::new();
                for (name, label) in &individual {
                    let checked = if held.contains(name) { " checked" } else { "" };
                    boxes.push_str(&format!(
                        "<label><input type=\"checkbox\" name=\"role\" value=\"{n}\"{checked}> {l}</label> ",
                        n = esc(name),
                        l = esc(label)
                    ));
                }
                cell.push_str(&format!(
                    "<form method=\"post\" action=\"/group/{id}/action\" class=\"group-roles\">\
                     <input type=\"hidden\" name=\"_token\" value=\"{}\">\
                     <input type=\"hidden\" name=\"action\" value=\"roles\">\
                     <input type=\"hidden\" name=\"next\" value=\"{next}\">\
                     <input type=\"hidden\" name=\"user\" value=\"{user}\">{boxes}\
                     <button type=\"submit\" class=\"button\">{}</button></form>",
                    esc(&request.csrf_token),
                    s::SAVE_ROLES
                ));
            }
            body.push_str(&format!("<td>{cell}</td>"));
        }
        body.push_str("</tr>");
    }
    body.push_str("</tbody></table>");
    body.push_str(&pager(&next, current, list["total"].as_i64().unwrap_or(0)));
    let title = text(&info, "title");
    if admin && text(&info, "join_policy") == "closed" {
        return data_page(&title, body).with_form(json!({
            "form_id": "trovato_groups_add_member",
            "action": format!("/group/{id}/add-member"),
            "title": "Add a member",
            "description": "A user name or an email address. They join at once.",
            "elements": {
                "who": {"type": "textfield", "title": "User name or email", "required": true,
                        "weight": 0},
                "add": {"type": "submit", "value": "Add member", "weight": 10}
            }
        }));
    }
    if admin && text(&info, "join_policy") == "invite" {
        return data_page(&title, body).with_form(json!({
            "form_id": "trovato_groups_invite",
            "action": format!("/group/{id}/invite"),
            "title": "Invite a member",
            "description": "A user name or an email address.",
            "elements": {
                "who": {"type": "textfield", "title": "User name or email", "required": true,
                        "weight": 0},
                "invite": {"type": "submit", "value": "Send invitation", "weight": 10}
            }
        }));
    }
    data_page(&title, body)
}

// ─── Actions ─────────────────────────────────────────────────────────

/// A path on this site, never another site.
fn safe_next(next: &str, fallback: &str) -> String {
    if next.starts_with('/') && !next.starts_with("//") && !next.contains(['\\', '\r', '\n']) {
        next.to_string()
    } else {
        fallback.to_string()
    }
}

fn action(request: &ApiRequest) -> ApiResponse {
    let Some(id) = group_id(request) else {
        return not_found();
    };
    if !request.authenticated {
        return redirect("/user/login");
    }
    let form = parse_body(&request.body);
    let next = safe_next(&first(&form, "next"), &format!("/group/{id}"));
    let me = request.user_id.clone();
    let user = first(&form, "user");
    let item = first(&form, "item");
    let ok_user = |u: &str| valid_uuid(u);
    let result: Result<(), i32> = match first(&form, "action").as_str() {
        // A join, a request or an acceptance: the group's policy picks.
        "join" => host::group_add_relationship(
            &id,
            &json!({"kind": "member", "target_id": me}).to_string(),
        )
        .map(|_| ()),
        "accept" => host::group_add_relationship(
            &id,
            &json!({"kind": "member", "target_id": me, "op": "accept"}).to_string(),
        )
        .map(|_| ()),
        // Each names the state it ends, so a form left open in a tab cannot
        // end a membership that has changed since.
        "leave" | "withdraw" | "decline" => host::group_remove_relationship(
            &id,
            &json!({"kind": "member", "target_id": me, "op": first(&form, "action")}).to_string(),
        )
        .map(|_| ()),
        "approve" | "reject" if ok_user(&user) => {
            let op = first(&form, "action");
            host::group_add_relationship(
                &id,
                &json!({"kind": "member", "target_id": user, "op": op}).to_string(),
            )
            .map(|_| ())
        }
        "remove" if ok_user(&user) => host::group_remove_relationship(
            &id,
            &json!({"kind": "member", "target_id": user}).to_string(),
        )
        .map(|_| ()),
        "roles" if ok_user(&user) => {
            let roles = form.get("role").cloned().unwrap_or_default();
            host::group_add_relationship(
                &id,
                &json!({"kind": "member", "target_id": user, "op": "roles", "roles": roles})
                    .to_string(),
            )
            .map(|_| ())
        }
        "add_content" if valid_uuid(&item) => host::group_add_relationship(
            &id,
            &json!({"kind": "content", "target_id": item}).to_string(),
        )
        .map(|_| ()),
        "remove_content" if valid_uuid(&item) => host::group_remove_relationship(
            &id,
            &json!({"kind": "content", "target_id": item}).to_string(),
        )
        .map(|_| ()),
        _ => Err(host_errors::ERR_GROUP_INVALID),
    };
    match result {
        Ok(()) => redirect(&next),
        Err(code) => refused(code, &next),
    }
}

fn values(request: &ApiRequest) -> Option<Value> {
    request.form_values.clone().map(Value::Object)
}

fn invite(request: &ApiRequest) -> ApiResponse {
    let Some(id) = group_id(request) else {
        return not_found();
    };
    let back = format!("/group/{id}/members");
    let Some(values) = values(request) else {
        return redirect(&back);
    };
    let who = text(&values, "who");
    match host::group_add_relationship(
        &id,
        &json!({"kind": "member", "op": "invite", "name_or_email": who.trim()}).to_string(),
    ) {
        Ok(_) => redirect(&back),
        Err(host_errors::ERR_GROUP_INVALID) => ApiResponse::themed_with_status(
            404,
            "Not invited",
            format!(
                "<p role=\"alert\">No user matches that name or address.</p>\
                 <p><a href=\"{}\">Go back</a></p>",
                esc(&back)
            ),
        ),
        Err(code) => refused(code, &back),
    }
}

fn add_member(request: &ApiRequest) -> ApiResponse {
    let Some(id) = group_id(request) else {
        return not_found();
    };
    let back = format!("/group/{id}/members");
    let Some(values) = values(request) else {
        return redirect(&back);
    };
    let who = text(&values, "who");
    match host::group_add_relationship(
        &id,
        &json!({"kind": "member", "op": "add", "name_or_email": who.trim()}).to_string(),
    ) {
        Ok(_) => redirect(&back),
        Err(host_errors::ERR_GROUP_INVALID) => ApiResponse::themed_with_status(
            404,
            "Not added",
            format!(
                "<p role=\"alert\">No user matches that name or address.</p>\
                 <p><a href=\"{}\">Go back</a></p>",
                esc(&back)
            ),
        ),
        Err(code) => refused(code, &back),
    }
}

fn create_content(request: &ApiRequest) -> ApiResponse {
    let Some(id) = group_id(request) else {
        return not_found();
    };
    let back = format!("/group/{id}/content");
    let Some(values) = values(request) else {
        return redirect(&back);
    };
    let create = json!({
        "item_type": text(&values, "item_type"),
        "title": text(&values, "title").trim(),
        "status": 1
    });
    match host::group_add_relationship(
        &id,
        &json!({"kind": "content", "create": create}).to_string(),
    ) {
        Ok(json) => {
            let item = serde_json::from_str::<Value>(&json)
                .ok()
                .map(|v| text(&v, "item_id"))
                .unwrap_or_default();
            if valid_uuid(&item) {
                redirect(&format!("/item/{item}"))
            } else {
                redirect(&back)
            }
        }
        Err(code) => refused(code, &back),
    }
}

// ─── Administration ──────────────────────────────────────────────────

fn load_types() -> Result<Vec<Value>, i32> {
    host::group_types().map(|j| serde_json::from_str(&j).unwrap_or_default())
}

#[allow(clippy::result_large_err)] // `Err(ApiResponse)` is the early answer, past the lint's size since 0.107.0.
fn type_named(request: &ApiRequest) -> Result<Value, ApiResponse> {
    let name = request.params.get("type").cloned().unwrap_or_default();
    match load_types() {
        Ok(all) => all
            .into_iter()
            .find(|t| text(t, "machine_name") == name)
            .ok_or_else(|| ApiResponse::error(404, "no such group type")),
        Err(code) => Err(refused(code, "/admin/structure/group-types")),
    }
}

fn types(_request: &ApiRequest) -> ApiResponse {
    let all = match load_types() {
        Ok(all) => all,
        Err(code) => return refused(code, "/admin"),
    };
    let mut body = String::new();
    if all.is_empty() {
        body.push_str("<p>No group types yet.</p>");
    } else {
        body.push_str(
            "<table><caption class=\"visually-hidden\">Group types</caption><thead><tr>\
             <th scope=\"col\">Type</th><th scope=\"col\">Visibility</th>\
             <th scope=\"col\">Joining</th><th scope=\"col\">Members at most</th>\
             <th scope=\"col\">Invitations last</th><th scope=\"col\">Manage</th></tr></thead><tbody>",
        );
        for t in &all {
            let name = esc(&text(t, "machine_name"));
            let max = t["max_members"]
                .as_i64()
                .map_or("no limit".to_string(), |m| m.to_string());
            body.push_str(&format!(
                "<tr><td>{label} ({name})</td><td>{vis}</td><td>{policy}</td><td>{max}</td>\
                 <td>{days} days</td><td><a href=\"/admin/structure/group-types/{name}\">Settings</a> \
                 <a href=\"/admin/structure/group-types/{name}/roles\">Roles</a> \
                 <a href=\"/admin/structure/group-types/{name}/delete\">Delete</a></td></tr>",
                label = esc(&text(t, "label")),
                vis = esc(&text(t, "visibility")),
                policy = esc(&text(t, "join_policy")),
                days = num(t, "invite_expiry_days"),
            ));
        }
        body.push_str("</tbody></table>");
    }
    page("Group types", body).with_form(json!({
        "form_id": "trovato_groups_type_add",
        "action": "/admin/structure/group-types/add",
        "title": "Add a group type",
        "elements": {
            "machine_name": {"type": "textfield", "title": "Machine name", "required": true,
                "description": "Lowercase letters, digits and underscores. It is also the item type of the groups.",
                "weight": 0},
            "label": {"type": "textfield", "title": "Name", "required": true, "weight": 1},
            "add": {"type": "submit", "value": "Add group type", "weight": 10}
        }
    }))
}

fn type_add(request: &ApiRequest) -> ApiResponse {
    let Some(values) = values(request) else {
        return redirect("/admin/structure/group-types");
    };
    let name = text(&values, "machine_name");
    // Adding never replaces: a type that exists keeps its roles and settings.
    match load_types() {
        Ok(all) if all.iter().any(|t| text(t, "machine_name") == name.trim()) => {
            return name_taken();
        }
        Ok(_) => {}
        Err(code) => return refused(code, "/admin/structure/group-types"),
    }
    let new = json!({
        "machine_name": name.trim(),
        "label": text(&values, "label").trim(),
        "visibility": "public",
        "join_policy": "closed"
    });
    match host::save_group_type(&new.to_string()) {
        Ok(()) => redirect(&format!("/admin/structure/group-types/{}", name.trim())),
        Err(host_errors::ERR_GROUP_CONFLICT) => name_taken(),
        Err(code) => refused(code, "/admin/structure/group-types"),
    }
}

fn name_taken() -> ApiResponse {
    not_done(
        409,
        "This site already has a group type or a content type with that machine name.",
        "/admin/structure/group-types",
    )
}

/// The question before a group type is deleted.
fn type_delete(request: &ApiRequest) -> ApiResponse {
    let t = match type_named(request) {
        Ok(t) => t,
        Err(response) => return response,
    };
    let name = text(&t, "machine_name");
    data_page(
        &format!("Delete group type {}", text(&t, "label")),
        "<p>Its settings and roles are deleted for good. Its content type and the content \
         types its groups may hold stay.</p>\
         <p>A type that still has groups is not deleted: delete its groups first.</p>\
         <p><a href=\"/admin/structure/group-types\">Cancel</a></p>"
            .to_string(),
    )
    .with_form(json!({
        "form_id": "trovato_groups_type_delete",
        "action": format!("/admin/structure/group-types/{name}/delete"),
        "title": "Delete this group type",
        "elements": {
            "delete": {"type": "submit", "value": "Delete", "weight": 10}
        }
    }))
}

fn type_delete_confirmed(request: &ApiRequest) -> ApiResponse {
    let t = match type_named(request) {
        Ok(t) => t,
        Err(response) => return response,
    };
    // No values: the form was not sent, or not by this page.
    if values(request).is_none() {
        return type_delete(request);
    }
    let list = "/admin/structure/group-types";
    match host::delete_group_type(&text(&t, "machine_name")) {
        Ok(()) => redirect(list),
        Err(host_errors::ERR_GROUP_CONFLICT) => not_done(
            409,
            "This site still has groups of that type. Delete them first.",
            list,
        ),
        Err(code) => refused(code, list),
    }
}

fn type_edit(request: &ApiRequest) -> ApiResponse {
    let t = match type_named(request) {
        Ok(t) => t,
        Err(response) => return response,
    };
    let name = text(&t, "machine_name");
    let max = t["max_members"]
        .as_i64()
        .map(|m| m.to_string())
        .unwrap_or_default();
    data_page(
        &format!("Group type {}", text(&t, "label")),
        format!(
            "<p><a href=\"/admin/structure/group-types/{n}/roles\">Roles of this type</a> \
             &middot; <a href=\"/admin/structure/group-types\">All group types</a></p>",
            n = esc(&name)
        ),
    )
    .with_form(json!({
        "form_id": "trovato_groups_type_settings",
        "action": format!("/admin/structure/group-types/{name}"),
        "title": "Settings",
        "elements": {
            "label": {"type": "textfield", "title": "Name", "required": true,
                      "default_value": text(&t, "label"), "weight": 0},
            "visibility": {"type": "select", "title": "Who may see its groups",
                "options": [["public", "Public: outsiders see what their roles allow"],
                            ["private", "Private: outsiders see nothing"]],
                "default_value": text(&t, "visibility"), "weight": 1},
            "join_policy": {"type": "select", "title": "How people join",
                "options": [["open", "Open: anyone may join"],
                            ["request", "Request: an administrator approves"],
                            ["invite", "Invite: administrators invite"],
                            ["closed", "Closed: administrators add members"]],
                "default_value": text(&t, "join_policy"), "weight": 2},
            "max_members": {"type": "textfield", "title": "Most members",
                "description": "Leave empty for no limit.", "default_value": max, "weight": 3},
            "invite_expiry_days": {"type": "textfield", "title": "Days an invitation lasts",
                "default_value": num(&t, "invite_expiry_days").to_string(), "weight": 4},
            "save": {"type": "submit", "value": "Save settings", "weight": 10}
        }
    }))
}

fn type_save(request: &ApiRequest) -> ApiResponse {
    let mut t = match type_named(request) {
        Ok(t) => t,
        Err(response) => return response,
    };
    let Some(values) = values(request) else {
        return type_edit(request);
    };
    let name = text(&t, "machine_name");
    t["label"] = json!(text(&values, "label").trim());
    t["visibility"] = json!(text(&values, "visibility"));
    t["join_policy"] = json!(text(&values, "join_policy"));
    let max = text(&values, "max_members");
    t["max_members"] = match max.trim() {
        "" => Value::Null,
        n => n.parse::<u32>().map_or(json!(0), |n| json!(n)),
    };
    t["invite_expiry_days"] = json!(
        text(&values, "invite_expiry_days")
            .trim()
            .parse::<u32>()
            .unwrap_or(0)
    );
    match host::save_group_type(&t.to_string()) {
        Ok(()) => redirect("/admin/structure/group-types"),
        Err(code) => refused(code, &format!("/admin/structure/group-types/{name}")),
    }
}

const GROUP_PERMISSIONS: &[&str] = &[
    "view group",
    "view unpublished group",
    "update group",
    "delete group",
    "view content",
    "view unpublished content",
    "view own unpublished content",
    "update any content",
    "update own content",
    "delete any content",
    "delete own content",
    "administer members",
    "create content",
];

fn permission_key(role_index: usize, index: usize) -> String {
    format!("r{role_index:02}__p{index:02}")
}

fn roles(request: &ApiRequest) -> ApiResponse {
    let t = match type_named(request) {
        Ok(t) => t,
        Err(response) => return response,
    };
    let name = text(&t, "machine_name");
    let mut elements = serde_json::Map::new();
    let mut summary = String::from(
        "<table><caption class=\"visually-hidden\">Roles</caption><thead><tr>\
         <th scope=\"col\">Role</th><th scope=\"col\">Scope</th>\
         <th scope=\"col\">Site roles it applies to</th></tr></thead><tbody>",
    );
    for (ri, r) in t["roles"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .enumerate()
    {
        let rname = text(&r, "name");
        let admin = r["admin"].as_bool() == Some(true);
        let held: Vec<String> = r["permissions"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|p| p.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        let sites: Vec<String> = r["site_roles"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|p| p.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        summary.push_str(&format!(
            "<tr><td>{} ({})</td><td>{}</td><td>{}</td></tr>",
            esc(&text(&r, "label")),
            esc(&rname),
            esc(&text(&r, "scope")),
            esc(&sites.join(", "))
        ));
        elements.insert(
            format!("r{ri:02}__admin"),
            json!({"type": "checkbox",
                   "title": format!("{}: holds every permission in its scope", text(&r, "label")),
                   "default_value": admin}),
        );
        for (i, perm) in GROUP_PERMISSIONS.iter().enumerate() {
            elements.insert(
                permission_key(ri, i),
                json!({"type": "checkbox",
                       "title": format!("{}: {perm}", text(&r, "label")),
                       "default_value": held.iter().any(|h| h == perm)}),
            );
        }
    }
    summary.push_str("</tbody></table>");
    elements.insert(
        "new_role_name".into(),
        json!({"type": "textfield", "title": "New role: machine name",
               "description": "Leave empty to add no role. Its permissions are set after it is saved.",
               "weight": 5}),
    );
    elements.insert(
        "new_role_label".into(),
        json!({"type": "textfield", "title": "New role: name", "weight": 6}),
    );
    elements.insert(
        "new_role_scope".into(),
        json!({"type": "select", "title": "New role: scope",
               "options": [["individual", "Individual: given to one member at a time"],
                           ["insider", "Insider: every active member holding a site role"],
                           ["outsider", "Outsider: visitors who are not members"]],
               "default_value": "individual", "weight": 7}),
    );
    elements.insert(
        "new_role_site_roles".into(),
        json!({"type": "textfield", "title": "New role: site roles (machine names, comma separated)",
               "description": "For an insider or outsider role: site role machine names such as anonymous or authenticated.", "weight": 8}),
    );
    elements.insert(
        "save".into(),
        json!({"type": "submit", "value": "Save roles", "weight": 10}),
    );
    data_page(
        &format!("Roles of {}", text(&t, "label")),
        format!(
            "<p>Outsiders are signed in or anonymous visitors who are not members; insiders \
             are active members; individual roles are given to one member at a time. \
             Permissions add up.</p>{summary}"
        ),
    )
    .with_form(json!({
        "form_id": "trovato_groups_roles",
        "action": format!("/admin/structure/group-types/{name}/roles"),
        "title": "What each role may do",
        "elements": Value::Object(elements)
    }))
}

fn roles_save(request: &ApiRequest) -> ApiResponse {
    let mut t = match type_named(request) {
        Ok(t) => t,
        Err(response) => return response,
    };
    let Some(values) = values(request) else {
        return roles(request);
    };
    let name = text(&t, "machine_name");
    let checked = |key: &str| matches!(values.get(key).and_then(Value::as_str), Some("1" | "on"));
    if let Some(list) = t["roles"].as_array_mut() {
        for (ri, r) in list.iter_mut().enumerate() {
            r["admin"] = json!(checked(&format!("r{ri:02}__admin")));
            // A grant this form does not list (a newer kernel's) is kept.
            let mut held: Vec<String> = r["permissions"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|p| p.as_str())
                .filter(|p| !GROUP_PERMISSIONS.contains(p))
                .map(String::from)
                .collect();
            held.extend(
                GROUP_PERMISSIONS
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| checked(&permission_key(ri, *i)))
                    .map(|(_, p)| (*p).to_string()),
            );
            r["permissions"] = json!(held);
        }
    }
    let new_name = text(&values, "new_role_name");
    if !new_name.trim().is_empty() {
        let site_roles: Vec<String> = text(&values, "new_role_site_roles")
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let label = text(&values, "new_role_label");
        let role = json!({
            "name": new_name.trim(),
            "label": if label.trim().is_empty() { new_name.trim() } else { label.trim() },
            "scope": text(&values, "new_role_scope"),
            "site_roles": site_roles,
            "admin": false,
            "permissions": []
        });
        if let Some(list) = t["roles"].as_array_mut() {
            list.push(role);
        } else {
            t["roles"] = json!([role]);
        }
    }
    match host::save_group_type(&t.to_string()) {
        Ok(()) => redirect(&format!("/admin/structure/group-types/{name}/roles")),
        Err(code) => refused(code, &format!("/admin/structure/group-types/{name}/roles")),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn a_body_is_decoded_and_a_repeated_name_keeps_every_value() {
        let map = parse_body("action=roles&role=a%20b&role=c&next=%2Fgroup%2F1");
        assert_eq!(first(&map, "action"), "roles");
        assert_eq!(map["role"], vec!["a b".to_string(), "c".to_string()]);
        assert_eq!(first(&map, "next"), "/group/1");
    }

    #[test]
    fn only_a_path_on_this_site_is_followed() {
        assert_eq!(safe_next("/group/1", "/x"), "/group/1");
        assert_eq!(safe_next("//evil.example", "/x"), "/x");
        assert_eq!(safe_next("https://evil.example", "/x"), "/x");
        assert_eq!(safe_next("/a\r\nSet-Cookie: x", "/x"), "/x");
    }

    #[test]
    fn ids_are_checked_before_they_reach_a_query() {
        assert!(valid_uuid("0190f3c0-0000-7000-8000-000000000001"));
        assert!(!valid_uuid("0190f3c0'; DROP TABLE item; --"));
        assert!(!valid_uuid(""));
    }

    #[test]
    fn a_label_is_escaped() {
        assert!(esc("<b>").contains("&lt;b&gt;"));
    }
}
