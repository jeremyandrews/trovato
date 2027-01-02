//! Shared route helpers for page rendering.

use std::collections::HashSet;

use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Response};
use tower_sessions::Session;
use uuid::Uuid;

use serde::{Deserialize, Serialize};

use crate::content::page_builder_components::ReferenceTarget;
use crate::models::stage::LIVE_STAGE_ID;
use crate::models::{SiteConfig, User};
use crate::routes::auth::SESSION_USER_ID;
use crate::state::AppState;
use crate::tap::UserContext;

/// Standard JSON success response for API endpoints.
#[derive(Debug, Serialize)]
pub struct JsonSuccess {
    /// Whether the operation succeeded.
    pub success: bool,
    /// Human-readable success message.
    pub message: String,
}

/// Error message for invalid machine names.
///
/// Used by content type, category, and gather admin forms.
pub const MACHINE_NAME_ERROR: &str = "Machine name must start with a letter and contain only lowercase letters, numbers, and underscores.";

/// Generic form struct for POST endpoints that only need a CSRF token.
///
/// Used by delete, approve, unpublish, and similar action-only endpoints.
#[derive(Debug, Deserialize)]
pub struct CsrfOnlyForm {
    #[serde(rename = "_token")]
    pub token: String,
}

/// The session's signed-in user, if there is one: the user the session names,
/// provided that user still exists and is active.
///
/// The one place a request handler reads `SESSION_USER_ID` to decide who is
/// asking. A session naming a blocked user is deleted here, so every guard built
/// on this signs a blocked account out the same way. A session naming a user
/// who no longer exists is simply nobody.
pub async fn session_user(state: &AppState, session: &Session) -> Option<User> {
    crate::shallow::shallow(session_user_boxed(state, session)).await
}

/// `session_user`'s body, boxed by it (`crate::shallow`).
async fn session_user_boxed(state: &AppState, session: &Session) -> Option<User> {
    let id: Uuid = crate::routes::auth::session_user_id_in_scope(session).await?;
    let user = state.users().find_by_id(id).await.ok().flatten()?;
    if !user.is_active() {
        end_blocked_session(state, session, id).await;
        return None;
    }
    let mut user = user;
    attach_credential_grant(session, &mut user).await?;
    Some(user)
}

/// Put the request's token grant, if it came in by an API token, on `user`.
///
/// The token middleware leaves the grant it resolved for this request in the
/// request's ephemeral session; a cookie session never holds one. A user acting
/// through a grant without `full` is not an administrator here, so the
/// handlers that ask `PermissionService::is_administrator` refuse them too, and
/// [`user_context_for`] intersects their permissions with it. `None` when the
/// stored grant cannot be read: refused, never widened.
async fn attach_credential_grant(session: &Session, user: &mut User) -> Option<()> {
    let grant = session
        .get::<crate::auth_scope::TokenGrant>(crate::auth_scope::SESSION_TOKEN_GRANT)
        .await
        .ok()?;
    if let Some(grant) = grant {
        user.credential_grant = Some(grant);
    }
    Some(())
}

/// End the session of a blocked account: flush it, drop its device from the
/// user's session index, and record `session.ended` (reason `"blocked"`).
///
/// `flush`, not `delete`: see `routes::auth::logout`. A session only deleted
/// from the store is saved again by the session layer if this request writes to
/// it, and that save fails on the missing key. The device id is read first
/// because `flush` clears it, and the index entry would otherwise outlive the
/// session. Runs only for a blocked account, never on an ordinary request.
async fn end_blocked_session(state: &AppState, session: &Session, user_id: Uuid) {
    crate::shallow::shallow(end_blocked_session_boxed(state, session, user_id)).await;
}

/// `end_blocked_session`'s body, boxed by it (`crate::shallow`).
async fn end_blocked_session_boxed(state: &AppState, session: &Session, user_id: Uuid) {
    let device_id: Option<Uuid> = session
        .get(crate::services::session_registry::SESSION_DEVICE_ID)
        .await
        .ok()
        .flatten();
    let session_id = session.id().map(|id| id.to_string());
    match session.flush().await {
        Ok(()) => {
            // A flushed session keeps its old id for the next save, so a page
            // that writes after this (a form's CSRF token) would bring the
            // ended record back. A new id makes that write a new session.
            if let Err(e) = session.cycle_id().await {
                tracing::warn!(error = %e, user_id = %user_id, "failed to renew a blocked account's session id");
            }
            crate::services::session_registry::session_ended(
                state,
                user_id,
                device_id,
                session_id.as_deref(),
                "blocked",
            )
            .await;
        }
        Err(e) => {
            // Not ended, so not recorded as ended; the index entry still goes,
            // as it always has, since a blocked account's sessions are refused
            // on every request whatever the store holds.
            tracing::warn!(error = %e, user_id = %user_id, "failed to flush a blocked account's session");
            crate::services::session_registry::forget_ended_session(state, user_id, device_id)
                .await;
        }
    }
}

/// Whether `user` holds `permission`; an administrator holds every permission.
async fn holds(state: &AppState, user: &User, permission: &str) -> bool {
    // Through a token, the one intersection decides.
    if user.credential_grant.is_some() {
        return user_context_for(state, user).await.can(permission);
    }
    state
        .permissions()
        .user_has_permission(user, permission)
        .await
        .unwrap_or(false)
}

/// The HTML refusal for a signed-in user who may not do this.
fn html_forbidden() -> Response {
    render_forbidden("You do not have permission to view this page.")
}

/// The HTML refusal for nobody signed in: `401`, which the error-page layer
/// shows a browser as the `403` "Access denied" page with the login form,
/// carrying the requested path as the form's destination.
fn html_login() -> Response {
    render_login_required()
}

/// Require an authenticated, active user, or refuse with the login form.
///
/// Returns the [`User`] if one is logged in and active (`status=1`).
/// Ends the session of a blocked user and refuses as for nobody
/// ([`render_login_required`]).
///
/// This is the HTML half of the one refusal rule; [`require_login_json`] is
/// the JSON half.
pub async fn require_login(state: &AppState, session: &Session) -> Result<User, Response> {
    session_user(state, session).await.ok_or_else(html_login)
}

/// Require an authenticated, active **admin** user, or redirect/reject.
///
/// Returns the admin [`User`] on success. Refuses with [`render_login_required`] if the
/// session has no valid user or the user is blocked. Returns 403 if the user
/// exists and is active but is not an admin.
pub async fn require_admin(state: &AppState, session: &Session) -> Result<User, Response> {
    let user = require_login(state, session).await?;
    if state.permissions().is_administrator(&user).await {
        Ok(user)
    } else {
        Err(html_forbidden())
    }
}

/// Require an authenticated, active user with a specific permission.
///
/// Returns the [`User`] if the session user is active and has the named
/// permission. Admin users (`is_admin == true`) are implicitly granted all
/// permissions. [`render_login_required`] if unauthenticated or blocked.
/// Returns 403 if the user exists but lacks the permission.
pub async fn require_permission(
    state: &AppState,
    session: &Session,
    permission: &str,
) -> Result<User, Response> {
    crate::shallow::shallow(require_permission_boxed(state, session, permission)).await
}

/// `require_permission`'s body, boxed by it (`crate::shallow`).
async fn require_permission_boxed(
    state: &AppState,
    session: &Session,
    permission: &str,
) -> Result<User, Response> {
    let user = require_login(state, session).await?;
    if holds(state, &user, permission).await {
        Ok(user)
    } else {
        Err(html_forbidden())
    }
}

/// Require an authenticated, active user holding at least one of
/// `permissions`.
///
/// For a screen that more than one permission opens, as Drupal's do: the
/// content list to `access content overview` or `edit any content`, the term
/// forms to `administer categories` or the term permission for the action.
/// Refused as [`require_permission`] refuses.
pub async fn require_any_permission(
    state: &AppState,
    session: &Session,
    permissions: &[&str],
) -> Result<User, Response> {
    let user = require_login(state, session).await?;
    for permission in permissions {
        if holds(state, &user, permission).await {
            return Ok(user);
        }
    }
    Err(html_forbidden())
}

/// The refusal every JSON caller gets for being nobody: `401` with an
/// [`AppError`](crate::error::AppError) body.
fn json_login() -> crate::error::AppError {
    crate::error::AppError::unauthorized("Authentication required")
}

/// Require an authenticated, active user for a JSON endpoint.
///
/// The JSON half of [`require_login`]: the same question, answered with an
/// [`AppError`](crate::error::AppError) `401` instead of a redirect, because a
/// script cannot follow a redirect to a login form.
pub async fn require_login_json(
    state: &AppState,
    session: &Session,
) -> Result<User, crate::error::AppError> {
    session_user(state, session).await.ok_or_else(json_login)
}

/// Require an authenticated, active user with a specific permission for JSON
/// API endpoints.
///
/// `401` when nobody is signed in, `403` when the signed-in user lacks the
/// permission — the same rule [`require_permission`] applies to HTML, in
/// [`AppError`](crate::error::AppError) form.
pub async fn require_permission_json(
    state: &AppState,
    session: &Session,
    permission: &str,
) -> Result<User, crate::error::AppError> {
    let user = require_login_json(state, session).await?;
    if holds(state, &user, permission).await {
        Ok(user)
    } else {
        Err(crate::error::AppError::forbidden(format!(
            "Permission required: {permission}"
        )))
    }
}

/// The refusal for `viewer`, decided by the one rule: `401` when nobody is
/// signed in, `403` when someone is and may not do this.
///
/// For a handler that has already loaded the viewer's [`UserContext`] and asks
/// a question no guard above can ask for it, such as "may this viewer create
/// this type", rather than a guard reading the session a second time.
pub fn refusal_for(viewer: &UserContext, reason: impl Into<String>) -> crate::error::AppError {
    if viewer.authenticated {
        crate::error::AppError::forbidden(reason)
    } else {
        json_login()
    }
}

/// Inject site-wide context variables into a Tera context.
///
/// Adds: `site_name`, `site_slogan`, `venue` (when the site sets one), `privacy_notice_href` (when it has a notice), `menus`, `user_authenticated`, `user_name`
/// (signed-in only), `current_path`,
/// `regions` (region name to its tiles' HTML), `region_list`, and the older
/// `header_tiles`, `navigation_tiles`, `sidebar_tiles`, `footer_tiles`
///
/// `active_language` and `text_direction` are a *fallback*, not a value: they
/// are filled in only when the context does not already carry them, so a route
/// that knows the language the response was negotiated in keeps its own value.
///
/// **A route that knows the language must insert it before calling this.** The
/// fallback rule alone made the value order-independent, which is not the same
/// as making the call order-independent: this function *reads* the language back
/// out of the context and builds the localized menus from it. A language
/// inserted afterwards still reaches `<html lang>` and reaches nothing derived
/// from it, which renders a page that announces one language over navigation
/// built for another. Anything added here that reads `active_language` inherits
/// that requirement.
///
/// The `path` parameter is the current request path, used for sidebar tile
/// visibility filtering.
///
/// The viewer is loaded once through [`get_user_context`] and drives three
/// things: which plugin-registered menus appear in `menus` (see
/// [`MenuRegistry::root_menus_for`](crate::menu::MenuRegistry::root_menus_for)),
/// the `user_authenticated` / `user_can_access_admin` flags, and the roles that tile
/// visibility is filtered by. `user_authenticated` therefore reflects whether
/// the session's user actually exists, not merely whether the session names
/// one — a session pointing at a deleted user now renders as logged out
/// instead of showing a logout form for an account that is gone.
///
/// It also becomes `viewer` (see [`Viewer`](crate::theme::Viewer)): the
/// viewer's id, whether they are signed in, and their role names, which is all
/// a template is told about who is looking.
///
/// A route that has already loaded the viewer calls
/// [`inject_site_context_for`] instead, so one request loads it once.
pub async fn inject_site_context(
    state: &AppState,
    session: &Session,
    context: &mut tera::Context,
    path: &str,
) {
    let viewer = get_user_context(session, state).await;
    inject_site_context_for(state, session, &viewer, context, path).await;
}

/// [`inject_site_context`] for a route that already holds the viewer's
/// [`UserContext`].
pub async fn inject_site_context_for(
    state: &AppState,
    session: &Session,
    viewer: &UserContext,
    context: &mut tera::Context,
    path: &str,
) {
    inject_site_context_with_sections(state, session, viewer, context, path, None, None).await;
}

/// [`inject_site_context_for`] for a route that draws a body of its own (a
/// gather page, a page a plugin draws) whose headings a section menu tile may
/// list: `sections` holds the body, anchored only if a tile asks for its
/// headings. The route then draws its page from
/// [`crate::content::headings::PageSections::into_parts`] and, when headings
/// were asked for, passes the finished page through
/// [`crate::content::headings::settle`]. `tiles` are the live site's active
/// tiles when the route already loaded them, with those it drew
/// ([`crate::services::tile::PageTiles`]); `None` loads them here.
pub async fn inject_site_context_with_sections(
    state: &AppState,
    session: &Session,
    viewer: &UserContext,
    context: &mut tera::Context,
    path: &str,
    sections: Option<&crate::content::headings::PageSections>,
    tiles: Option<crate::services::tile::PageTiles>,
) {
    crate::shallow::shallow(inject_site_context_with_sections_boxed(
        state, session, viewer, context, path, sections, tiles,
    ))
    .await;
}

/// `inject_site_context_with_sections`'s body, boxed by it (`crate::shallow`).
async fn inject_site_context_with_sections_boxed(
    state: &AppState,
    session: &Session,
    viewer: &UserContext,
    context: &mut tera::Context,
    path: &str,
    sections: Option<&crate::content::headings::PageSections>,
    tiles: Option<crate::services::tile::PageTiles>,
) {
    // Load site name and slogan in a single query: on a site's own host,
    // the site's own name and slogan.
    let all_config = SiteConfig::all_shown_here(state.db()).await;
    if let Err(e) = &all_config {
        tracing::warn!(error = %e, "could not read the site settings");
    }
    let ai_policy = crate::services::ai_switch::SitePolicy::from_shown(all_config.as_ref().ok());
    let all_config = all_config.unwrap_or_default();
    let site_name = all_config
        .get("site_name")
        .and_then(|v| v.as_str())
        .unwrap_or("Trovato")
        .to_string();
    let site_slogan = all_config
        .get("site_slogan")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();

    context.insert("site_name", &site_name);
    context.insert("site_slogan", &site_slogan);

    // RSS autodiscovery. Resolved at startup, so this is a slice read rather
    // than a scan of the gather registry per render.
    context.insert("feeds", &state.feeds().links);

    // Language context variables.
    //
    // The contract: `active_language` and `text_direction` belong to the route,
    // which knows the language the response was actually negotiated in. What is
    // set here is only a fallback for a route that does not set them, so a value
    // already in the context wins and is never overwritten. Inserting them
    // unconditionally made the order of the route's own inserts decide the
    // outcome: a route that set the language before calling this helper had it
    // silently replaced by the site default, and every translated page it served
    // rendered with the wrong `<html lang>`. The fallback is the request's
    // negotiated language (`crate::i18n::request_language`), the one its
    // interface text is translated into, and the default outside a request.
    context.insert("available_languages", &state.known_languages());
    context.insert("default_language", &state.default_language());
    let request_language =
        crate::i18n::request_language().unwrap_or_else(|| state.default_language());
    if !context.contains_key("active_language") {
        context.insert("active_language", &request_language);
    }
    if !context.contains_key("text_direction") {
        context.insert(
            "text_direction",
            crate::middleware::language::text_direction_for_language(&request_language),
        );
    }

    // The language the menus below are built for. Read back out of the context
    // rather than taken from `state`, because the line above has just settled
    // whose value wins.
    let active_language = context
        .get("active_language")
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .unwrap_or_else(|| state.default_language());

    // What a template writes before a local path so the link stays in this
    // language: `/it` on an Italian page, nothing in the default language
    // unless the site prefixes it (`LanguageSet::prefix`).
    context.insert(
        "language_prefix",
        &state.languages().prefix(&active_language),
    );

    // Where the site's privacy notice is, from the settings read above:
    // `base.html` links it in the footer, and the forms that collect
    // personal data read it back (`services::privacy_notice`).
    if let Some(href) = crate::services::privacy_notice::href(state, &all_config, &active_language)
    {
        context.insert(crate::services::privacy_notice::CONTEXT_KEY, &href);
    }

    // A venue theme's details (`theme::venue`), from the settings read above.
    if let Some(venue) = all_config.get("venue").and_then(|value| {
        crate::theme::venue::Venue::read(value, &active_language, &state.default_language())
    }) {
        context.insert("venue", &venue);
    }

    // The address as asked for, kept beside `current_path` rather than instead
    // of it. A route that knows the original sets it before calling this; the
    // fallback is `current_path`, which is right for every route that is never
    // reached through an alias or a language prefix.
    if !context.contains_key("requested_path") {
        context.insert("requested_path", &path);
    }

    // A page served as the front page is canonically `/`, whatever path it is
    // configured as. A route with head metadata of its own (the item route)
    // sets it after this and names `/` itself.
    if crate::routes::front::is_front_page_request() && !context.contains_key("page_meta") {
        context.insert(
            "page_meta",
            &crate::content::PageMeta::for_path(&state.base_url(), "/"),
        );
    }

    // The viewer, with real permissions, loaded once by the caller and used for
    // everything below: navigation visibility, the authentication flags, tile
    // roles, and the template `viewer`.
    context.insert("viewer", &crate::theme::Viewer::of(viewer));

    // Navigation, from the cached config menus and the menu registry, filtered
    // for this viewer and matched against the address as asked for. Every key a
    // theme has always had keeps its shape; `menus_by_name` and
    // `menus_by_parent` are the same links as trees.
    //
    // `main_menu_owned` says whether the site has a `main` menu of its own at
    // all, which is what decides that the plugin menu is not drawn. Without it
    // a viewer who may follow none of the links would get the plugin menu the
    // site replaced, rather than the site's menu with nothing in it.
    let requested_path = context
        .get("requested_path")
        .and_then(|v| v.as_str())
        .unwrap_or(path)
        .to_string();
    //
    // A menu a tile draws (`services::standard_menus`) is left out of what the
    // template draws, so the visitor sees it once; `menus_by_name` still has
    // it, for the tile and for the sticky bar's panel. The page's one read of
    // its tiles is made here, since a tile of the owner's own may be the one.
    let page_tiles = match tiles {
        Some(tiles) => tiles,
        None => crate::services::tile::PageTiles {
            active: state
                .tiles()
                .of_page(state, &state.theme().current_theme_name(), &active_language)
                .await
                .unwrap_or_default(),
            ..Default::default()
        },
    };
    let user_roles = crate::services::tile::viewer_roles(viewer);

    // The item this page shows (B186), when it shows one: the item route sets
    // `item` in the context before calling this, the same way it sets
    // `available_translations` above. Read back the same way, so a
    // `gather_query` tile can filter out, or filter by a field of, the item
    // it is rendered beside, and an `item_types` visibility rule has
    // something to compare against.
    let current_item: Option<crate::models::Item> = context
        .get("item")
        .and_then(|value| serde_json::from_value(value.clone()).ok());

    // The theme's regions decide which tiles are drawn.
    let tenant = crate::tenant_scope::tenant().unwrap_or(crate::models::tenant::DEFAULT_TENANT_ID);
    let theme_regions = state.theme().front_regions(tenant);
    // The `sticky_bar` region is drawn only inside the bar (templates/
    // page.html, and a theme's own copy of its block), so with the bar off
    // its tiles are not rendered at all: a section menu placed there anchors
    // no headings and loads no module on a page that cannot show it.
    let sticky_bar = state.theme().current_settings().sticky_bar;
    let drawn_regions: Vec<crate::theme::regions::Region> = theme_regions
        .iter()
        .filter(|region| sticky_bar || region.name != "sticky_bar")
        .cloned()
        .collect();
    let mut site_menus =
        crate::menu::navigation::site_menus(state, viewer, &active_language, &requested_path).await;
    let page_facts = crate::models::tile_conditions::PageFacts::new(
        path,
        &active_language,
        viewer.authenticated,
        &user_roles,
        current_item.as_ref().map(|item| item.item_type.as_str()),
    )
    .counted_in(page_tiles.assets.judging());
    let drawn_menus = crate::services::standard_menus::settle(
        state,
        &all_config,
        &page_tiles.active,
        &mut site_menus,
        |tile| {
            drawn_regions
                .iter()
                .any(|region| region.name == tile.region)
                && tile.is_shown_on(&page_facts)
        },
    );
    context.insert("account_in_tiles", &drawn_menus.account);
    context.insert("main_menu_owned", &site_menus.main_menu_owned);
    context.insert("main_menu", &site_menus.main_menu);
    context.insert("footer_menu", &site_menus.footer_menu);
    context.insert("menus", &site_menus.menus);
    context.insert("menus_tree", &site_menus.menus_tree);
    context.insert("menus_by_name", &site_menus.menus_by_name);
    context.insert("menus_by_parent", &site_menus.menus_by_parent);

    // User authentication status and roles for tile visibility
    context.insert("user_authenticated", &viewer.authenticated);

    // The signed-in user's account name, so a theme can say who is signed in
    // on every page, not only the profile. Taken from the user record the
    // viewer was built from, so it costs no query; absent (not empty) for an
    // anonymous visitor, so `{% if user_name is defined %}` is the test. The
    // name and nothing else: no email, roles or permissions travel this way.
    if viewer.authenticated
        && let Some(name) = viewer.name()
    {
        context.insert("user_name", name);
    }

    // For a signed-in viewer: a CSRF token for the page's scripts (the
    // `csrf-token` meta tag), and the form the header's Log out button posts
    // (`site_logout_form`), with a token of its own, since a script may spend
    // the meta tag's, and no saved state (`admin_form::render_logout`). The
    // form is hidden at the foot of the page and the button, in the header,
    // joins it through its `form` attribute, so it keeps the header link's
    // look.
    if viewer.authenticated {
        let csrf_token = crate::form::csrf::generate_csrf_token(session).await;
        context.insert("csrf_token", &csrf_token);
        let logout = crate::form::Form::new("site_logout_form")
            .action("/user/logout")
            .attribute("hidden", "hidden");
        let logout_token = crate::form::csrf::generate_csrf_token(session).await;
        match super::admin_form::render_logout(state, logout, logout_token) {
            Ok(html) => context.insert("logout_form", &html),
            Err(e) => tracing::error!(error = %e, "failed to render the log out form"),
        }
    }

    // The preview banner (B431): only for a signed-in viewer whose session
    // works in a stage, so a Live page pays nothing for it. Rendered by
    // base.html, the wrapper every front end page shares, in every theme
    // that keeps it.
    // A page that shows a stage of its own choosing (an item link naming
    // its stage) says so in `stage_ui::PAGE_STAGE_KEY`; an admin page has
    // the stage indicator instead.
    let page_stage = context
        .get(super::stage_ui::PAGE_STAGE_KEY)
        .and_then(|v| v.as_str())
        .map(|s| s.parse::<Uuid>().ok());
    if viewer.authenticated
        && !crate::theme::ThemeEngine::is_admin_path(&requested_path)
        && let Some(banner) =
            super::stage_ui::preview_banner(state, viewer, session, &requested_path, page_stage)
                .await
    {
        context.insert("stage_preview", &banner);
    }

    // Whether to show the "Admin" link, so it asks the question `/admin` itself
    // asks — `require_permission(.., "access administration pages")` — rather
    // than whether the viewer is a site administrator. A role that cannot enter
    // the section is not shown the door, and one that can is not made to guess
    // the address.
    context.insert(
        "user_can_access_admin",
        &viewer.can("access administration pages"),
    );

    // The AI Assistant's launcher context, read out of the site config already
    // loaded above rather than with a query of its own — a launcher that costs a
    // round trip on every page render is not a launcher worth having.
    //
    // `assistant_enabled` gates the partial: a site that has not turned the
    // assistant on never advertises it. `assistant_scopes` is name-to-label for
    // the scopes *this viewer* may open, so a template can offer one without
    // asking whether the person is allowed.
    let assistant_config: crate::services::ai_assistant::AssistantConfig = all_config
        .get(crate::services::ai_assistant::CONFIG_KEY)
        .and_then(|value| serde_json::from_value(value.clone()).ok())
        .unwrap_or_default();
    // The AI switch (B409b), from the same loaded config: a control whose
    // feature is off, or that a hosted site has no provider for, is not
    // drawn, rather than drawn and refused. A template
    // reads `ai_allowed.<feature>` (`visitor_chat`, `assistant`, ...).
    let (ai_status, _) = state.ai_providers().switch_view(ai_policy.as_ref());
    let ai_allowed: std::collections::BTreeMap<&str, bool> = ai_status
        .features
        .iter()
        .map(|(feature, status)| {
            let served = ai_policy.as_ref().is_some_and(|p| p.can_serve(*feature));
            (feature.name(), status.allowed && served)
        })
        .collect();
    let allowed = |feature: crate::services::ai_switch::AiFeature| {
        ai_allowed.get(feature.name()).copied().unwrap_or(false)
    };
    let visitor_chat = allowed(crate::services::ai_switch::AiFeature::VisitorChat);
    let assistant_enabled =
        assistant_config.enabled && allowed(crate::services::ai_switch::AiFeature::Assistant);
    context.insert("ai_allowed", &ai_allowed);
    context.insert("assistant_enabled", &assistant_enabled);
    let mut assistant_scopes: std::collections::BTreeMap<String, String> = Default::default();
    if assistant_enabled && viewer.can("use ai") && viewer.can("use ai assistant") {
        for registered in state.assistant_scopes().scopes() {
            let scope = &registered.scope;
            if !assistant_config.scope_enabled(&scope.name) {
                continue;
            }
            if scope.permission.is_empty() || viewer.can(&scope.permission) {
                assistant_scopes.insert(scope.name.clone(), scope.label.clone());
            }
        }
    }
    context.insert("assistant_scopes", &assistant_scopes);

    // The page's root values: a route rendering page builder content sets
    // them first (the item route); every other page gets the declared
    // defaults, so a page, region or tile template can always read
    // `page_root.<field>`.
    if !context.contains_key("page_root") {
        context.insert(
            "page_root",
            &crate::content::page_builder::page_root_defaults(state.theme().components()),
        );
    }
    let page_root = context
        .get("page_root")
        .cloned()
        .unwrap_or(serde_json::Value::Null);

    // The translations the route computed for this page, when it knows them
    // (an item page does, read back out of the context it inserted
    // `available_translations` into before calling this). `None` for any
    // route that does not — a language switcher tile falls back to each
    // language's front page.
    let translations: Option<Vec<TranslationLink>> = context
        .get("available_translations")
        .and_then(|value| serde_json::from_value(value.clone()).ok());

    // The `h2` and `h3` of the item route's rendered body, read back the
    // same way, for an "On this page" tile.
    let headings: Option<Vec<crate::content::headings::Heading>> = context
        .get("page_headings")
        .and_then(|value| serde_json::from_value(value.clone()).ok());

    // The arguments of the gather route this page was reached by, when it was
    // reached by one: the gather route puts them in the context as
    // `route_args`, read back the same way, for a `gather_query` tile set to
    // run its gather with them. `None` on every other page.
    let route_args: Option<std::collections::HashMap<String, String>> = context
        .get("route_args")
        .and_then(|value| serde_json::from_value(value.clone()).ok());

    // Load tiles for all regions filtered by request path and user roles, each
    // rendered for this viewer, in this language, from the menus built above,
    // with the page's root values.
    let crate::services::tile::PageTiles {
        active,
        drawn,
        assets: tile_assets,
    } = page_tiles;
    let tile_render = crate::services::tile::TileRenderContext {
        state,
        session,
        viewer,
        language: &active_language,
        roles: &user_roles,
        menus_by_name: &site_menus.menus_by_name,
        standard_menus: &drawn_menus,
        page_root: &page_root,
        current_path: &requested_path,
        translations: translations.as_deref(),
        current_item: current_item.as_ref(),
        headings: headings.as_deref(),
        sections,
        route_args: route_args.as_ref(),
        assets: &tile_assets,
        visitor_chat,
    };
    // `regions` maps a region's machine name to its HTML, leaving out a region
    // with nothing to show; `region_list` is the theme's regions in order, for a
    // template that wants their labels.
    let rendered = state
        .tiles()
        .render_regions(&drawn_regions, &active, &drawn, path, &tile_render)
        .await;
    tile_assets.judging().report(tenant);
    // The four variables themes read before regions were declared. They go
    // in the release after this one (UPGRADING.md); `regions` replaces them.
    for legacy in ["header", "navigation", "sidebar", "footer"] {
        context.insert(
            format!("{legacy}_tiles"),
            rendered.get(legacy).map_or("", String::as_str),
        );
    }
    context.insert("regions", &rendered);
    context.insert("region_list", &theme_regions);
    let extra: Vec<&crate::theme::regions::Region> = theme_regions
        .iter()
        .filter(|r| {
            !crate::theme::regions::STANDARD
                .iter()
                .any(|(name, _, _)| *name == r.name)
        })
        .collect();
    context.insert("extra_regions", &extra);
    // The stylesheets and modules the tiles' spreads need, beside the
    // page's own.
    let (stylesheets, scripts) = tile_assets.take();
    merge_page_assets(
        state.theme(),
        context,
        &stylesheets,
        &scripts,
        state.runtime().map_tiles.as_ref(),
    );
    context.insert("current_path", &path);

    // The status messages waiting for this session (`routes::flash`), shown
    // once, in the page's language. An admin page rendered through here (a
    // plugin's) translates them again in the admin language with `t_message`.
    super::flash::take_into(
        session,
        context,
        state.locale().map(|l| &**l),
        &active_language,
    )
    .await;
}

/// Add `stylesheets` and `scripts` to the page's per page collections,
/// `page_stylesheets` (`<link rel="stylesheet">`) and `display_behaviours`
/// (`<script type="module">`, same origin, as the Content Security Policy
/// allows), each once and after what the page already holds. The one way a
/// look, a spread, a page builder component, a tile, a page a plugin draws
/// or the page itself attaches an asset: only on a page that uses it, each
/// address with its version.
///
/// A page whose modules hold the `map` behaviour's is a page with a map
/// (`docs/design/display.md`, "Maps"). With `tiles`, the install's tile
/// server, it gains Leaflet's stylesheet and `map_tiles`, what the map
/// module draws on, and the response is marked so the page may load tiles
/// from that server and no other
/// (`middleware::security_headers::record_map_page`). With maps off
/// (`None`) the map module is not attached at all: the page shows the list
/// of places and their links, as it does without script.
pub fn merge_page_assets(
    theme: &crate::theme::ThemeEngine,
    context: &mut tera::Context,
    stylesheets: &[String],
    scripts: &[String],
    tiles: Option<&crate::display::map::MapTiles>,
) {
    merge_assets_with(context, stylesheets, scripts, tiles, &|address| {
        theme.asset_address(address)
    });
}

/// [`merge_page_assets`] with the versioning given: what the unit tests drive.
fn merge_assets_with(
    context: &mut tera::Context,
    stylesheets: &[String],
    scripts: &[String],
    tiles: Option<&crate::display::map::MapTiles>,
    versioned: &dyn Fn(&str) -> String,
) {
    use crate::display::behaviour::{Behaviour, LIGHTBOX_SCRIPT, MAP_LEAFLET, MAP_SCRIPT};
    if stylesheets.is_empty() && scripts.is_empty() {
        return;
    }
    // A module address, its version `?v=…` aside, that is the map's.
    let is_module = |address: &String, module: &str| address.split('?').next() == Some(module);
    let is_map = |address: &String| is_module(address, &MAP_SCRIPT);
    let current = |context: &mut tera::Context, key: &str| -> Vec<String> {
        context
            .remove(key)
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default()
    };
    let had_sheets = context.contains_key("page_stylesheets");
    let had_modules = context.contains_key("display_behaviours");
    let mut sheets = current(context, "page_stylesheets");
    let mut modules = current(context, "display_behaviours");
    let add = |list: &mut Vec<String>, item: &str| {
        let address = versioned(item);
        if !list.contains(&address) {
            list.push(address);
        }
    };
    for item in scripts {
        add(&mut modules, item);
    }
    for item in stylesheets {
        add(&mut sheets, item);
    }
    if modules.iter().any(|m| is_module(m, &LIGHTBOX_SCRIPT)) {
        let used = [Behaviour::Lightbox].into_iter().collect();
        for item in crate::display::behaviour::stylesheets(&used) {
            add(&mut sheets, &item);
        }
    }
    if modules.iter().any(is_map) {
        match tiles {
            Some(tiles) => {
                let used = [Behaviour::Map].into_iter().collect();
                for item in crate::display::behaviour::stylesheets(&used) {
                    add(&mut sheets, &item);
                }
                context.insert(
                    "map_tiles",
                    &serde_json::json!({
                        "url": tiles.url(),
                        "attribution": tiles.attribution(),
                        "attribution_url": tiles.attribution_url(),
                        "leaflet": versioned(MAP_LEAFLET),
                    }),
                );
                crate::middleware::security_headers::record_map_page();
            }
            None => modules.retain(|m| !is_map(m)),
        }
    }
    if !sheets.is_empty() || had_sheets {
        context.insert("page_stylesheets", &sheets);
    }
    if !modules.is_empty() || had_modules {
        context.insert("display_behaviours", &modules);
    }
}

/// Render an admin template with common context: `enabled_plugins`, and
/// `admin_nav`, the sidebar filtered to what `viewer` may open.
///
/// This is the shared implementation used by all admin route modules
/// (admin, gather_admin, plugin_admin). The `enabled_plugins` list is
/// sorted for deterministic template output. The active sidebar link is read
/// from the context's `path`.
pub async fn render_admin_template(
    state: &AppState,
    viewer: &UserContext,
    template: &str,
    context: tera::Context,
) -> Response {
    crate::shallow::shallow(render_admin_template_boxed(
        state, viewer, template, context,
    ))
    .await
}

/// `render_admin_template`'s body, boxed by it (`crate::shallow`).
async fn render_admin_template_boxed(
    state: &AppState,
    viewer: &UserContext,
    template: &str,
    mut context: tera::Context,
) -> Response {
    // The sidebar holds only the screens this viewer may open (BL-117), kernel
    // and plugin-declared alike (BL-162).
    let path = context
        .get("path")
        .and_then(|p| p.as_str())
        .unwrap_or_default()
        .to_string();
    let shell = super::admin_nav::insert_context(state, viewer, &path, &mut context).await;
    // The status messages waiting for this request's session (`routes::flash`).
    super::flash::take_for_request(&mut context, state.locale().map(|l| &**l), &shell.lang).await;
    // Every admin page gives its scripts a CSRF token (the `csrf-token` meta
    // tag `Trovato.fetch` reads), as every signed-in front end page does. A
    // script never takes a form's own token: spending it would leave the form
    // unable to submit.
    if viewer.authenticated
        && !context.contains_key("csrf_token")
        && let Some(session) = super::flash::request_session()
    {
        let token = crate::form::csrf::generate_csrf_token(&session).await;
        context.insert("csrf_token", &token);
    }
    add_site_problems_banner(state, viewer, &mut context);
    add_second_factor_banner(state, viewer, &mut context).await;
    // Where this viewer works, and the switcher (B431), for a holder of
    // `use stages`: once per page.
    if let Some(session) = super::flash::request_session()
        && let Some(indicator) =
            super::stage_ui::admin_indicator(state, viewer, &session, &path, &shell).await
    {
        context.insert("admin_stage", &indicator);
    }
    // Ensure "errors" is always available for form templates that use form::errors().
    if context.get("errors").is_none() {
        let empty: Vec<String> = Vec::new();
        context.insert("errors", &empty);
    }
    match crate::telemetry::render("admin", || {
        shell.render(|| state.theme().tera().render(template, &context))
    }) {
        Ok(html) => Html(html).into_response(),
        Err(e) => {
            tracing::error!(error = %e, template = %template, "failed to render template");
            render_server_error("This page could not be displayed.")
        }
    }
}

/// Tell the people who can fix them (`administer site`) that a site reached at
/// a public address has settings that cannot work, on every admin page
/// (`crate::site_problems`): sets `site_problems` for `page--admin.html`.
pub fn add_site_problems_banner(
    state: &AppState,
    viewer: &UserContext,
    context: &mut tera::Context,
) {
    if viewer.can("administer site")
        && let Some(problems) = state.visible_site_problems()
    {
        context.insert(
            "site_problems",
            &serde_json::json!({
                "site_address": problems.site_address,
                "no_mail": problems.no_mail,
                "site_url": problems.site_url,
                "host": crate::site_problems::request_public_host(),
            }),
        );
    }
}

/// Tell the people who manage roles or the site, on every admin page, that
/// nobody can set up a second factor where this request is, so the one that
/// administrators and site owners need by default is not asked for (B676):
/// sets `second_factor_unasked` to the warning for `page--admin.html`, on a
/// kernel admin page and a plugin's alike. The cheap checks come first: a
/// server with `ENCRYPTION_KEY`, or a viewer who would not see it, reads
/// neither the site's passkey address nor the database.
pub async fn add_second_factor_banner(
    state: &AppState,
    viewer: &UserContext,
    context: &mut tera::Context,
) {
    if state.secret_box().is_some()
        || !(viewer.can("administer site")
            || viewer.can(crate::services::people::permission_here()))
    {
        return;
    }
    let here = state.factors_here();
    match crate::services::second_factor::defaults_unasked(state.db(), here).await {
        Ok(true) => context.insert(
            "second_factor_unasked",
            crate::services::second_factor::DEFAULTS_UNASKED,
        ),
        Ok(false) => {}
        Err(e) => {
            tracing::error!(error = %e, "failed to read whether a second factor goes unasked");
        }
    }
}

/// Tell a visitor on a page with a form that sends mail when this site cannot
/// send it (`crate::site_problems`): sets `site_mail_notice` for the template.
pub fn add_site_mail_notice(state: &AppState, context: &mut tera::Context) {
    if state.visible_site_problems().is_some() {
        context.insert("site_mail_notice", &true);
    }
}

/// Verify a CSRF token, returning an error response on failure.
///
/// Call sites use this as:
/// ```ignore
/// if let Err(resp) = require_csrf(&session, &form.token).await {
///     return resp;
/// }
/// ```
pub async fn require_csrf(session: &Session, token: &str) -> Result<(), Response> {
    let valid = crate::form::csrf::verify_csrf_token(session, token)
        .await
        .unwrap_or(false);
    if !valid {
        Err(render_error(
            "Invalid or expired form token. Please try again.",
        ))
    } else {
        Ok(())
    }
}

/// Verify a CSRF token from the `X-CSRF-Token` header, returning a JSON error on failure.
///
/// For use with JSON API endpoints that use cookie-based session auth.
/// The client must include the token in a custom header rather than a form field.
///
/// A request authenticated by an API token passes without one. CSRF exists
/// because a browser attaches a cookie to a cross-site request by itself; no
/// browser attaches a bearer token, so a token request has nothing to forge.
/// The decision rests on
/// [`crate::middleware::api_token::is_token_authenticated`], which only the
/// token middleware can make true and which no session can carry, so a
/// cookie-authenticated request is refused exactly as before.
pub async fn require_csrf_header(
    session: &Session,
    headers: &axum::http::HeaderMap,
) -> Result<(), crate::error::AppError> {
    if crate::middleware::api_token::is_token_authenticated() {
        return Ok(());
    }
    let token = headers
        .get("X-CSRF-Token")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let valid = crate::form::csrf::verify_csrf_token(session, token)
        .await
        .unwrap_or(false);
    if !valid {
        Err(crate::error::AppError::forbidden(
            "Invalid or missing CSRF token. Include X-CSRF-Token header.",
        ))
    } else {
        // Spent: the response carries the next one (`form::csrf::scope_request`).
        crate::form::csrf::note_header_token_spent();
        Ok(())
    }
}

/// The field every Trovato form carries its CSRF token in.
///
/// `form/service.rs` reads it, forty templates write it, and every hand-written
/// form struct renames a field to it. A plugin serving its own HTML form has to
/// be able to use the same name, which is what [`require_csrf_header_or_field`]
/// is for.
pub const CSRF_FORM_FIELD: &str = "_token";

/// Verify a CSRF token from the `X-CSRF-Token` header, or from a `_token` field
/// in a form-urlencoded body.
///
/// This exists because **a plain HTML `<form>` cannot set a header.** A caller
/// posting `application/x-www-form-urlencoded` without JavaScript has exactly
/// one place to put a token, and it is the body;
/// [`require_csrf_header`] cannot read it, so a plugin serving its own form was
/// refused with 403 no matter what it rendered. The check itself is unchanged:
/// both paths end in `form::csrf::verify_csrf_token`, the same single-use,
/// session-bound, hour-limited verification every kernel form uses.
///
/// The header is tried first, so a JavaScript client's behaviour is exactly what
/// it was. Trying it costs nothing when it is absent: `verify_csrf_token`
/// refuses an empty token before touching the session, and a token that does not
/// match is not consumed, so the fallback still has a live token to check.
///
/// The body is only read when the content type says it is a form. A JSON caller
/// that omits the header gets the same 403 it always got, rather than having its
/// body scanned for a field that would not be there.
///
/// A token-authenticated request passes, for the reason given on
/// [`require_csrf_header`], which this calls first.
pub async fn require_csrf_header_or_field(
    session: &Session,
    headers: &axum::http::HeaderMap,
    body: &str,
) -> Result<(), crate::error::AppError> {
    if require_csrf_header(session, headers).await.is_ok() {
        return Ok(());
    }

    if is_form_urlencoded(headers)
        && let Some(token) = single_form_field(body, CSRF_FORM_FIELD)
        && crate::form::csrf::verify_csrf_token(session, &token)
            .await
            .unwrap_or(false)
    {
        return Ok(());
    }

    Err(crate::error::AppError::forbidden(format!(
        "Invalid or missing CSRF token. Include an X-CSRF-Token header, \
         or a {CSRF_FORM_FIELD} field in a form-urlencoded body."
    )))
}

/// Verify a CSRF token from the `X-CSRF-Token` header, or from a `_token`
/// value already pulled out of a multipart field.
///
/// A multipart body cannot be re-scanned the way [`require_csrf_header_or_field`]
/// scans a url-encoded one: by the time a caller knows whether there is a
/// `_token` field, the part carrying it has already been read off the stream.
/// So this takes the resolved value rather than the body. `None` covers both
/// "no such field" and "the field appeared more than once" — a repeated
/// `_token` is refused rather than resolved, the same ambiguity
/// `single_form_field` refuses for the url-encoded body.
pub async fn require_csrf_header_or_resolved_field(
    session: &Session,
    headers: &axum::http::HeaderMap,
    token: Option<&str>,
) -> Result<(), crate::error::AppError> {
    if require_csrf_header(session, headers).await.is_ok() {
        return Ok(());
    }

    if let Some(token) = token
        && crate::form::csrf::verify_csrf_token(session, token)
            .await
            .unwrap_or(false)
    {
        return Ok(());
    }

    Err(crate::error::AppError::forbidden(format!(
        "Invalid or missing CSRF token. Include an X-CSRF-Token header, \
         or a {CSRF_FORM_FIELD} field in the multipart body."
    )))
}

/// Whether the request body is a URL-encoded form.
///
/// Matches on the media type alone, so a `charset` parameter does not change the
/// answer.
pub(crate) fn is_form_urlencoded(headers: &axum::http::HeaderMap) -> bool {
    headers
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(|value| {
            value
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .eq_ignore_ascii_case("application/x-www-form-urlencoded")
        })
        .unwrap_or(false)
}

/// Read one field out of a URL-encoded body, requiring it to appear exactly once.
///
/// A repeated name is refused rather than resolved. There is no agreed answer to
/// which duplicate wins — a `HashMap` built from the pairs keeps the last, this
/// function would otherwise keep whichever it was written to keep — and a
/// security check should not depend on that choice. Two tokens in one body is a
/// malformed request, so it is treated as one.
pub(crate) fn single_form_field(body: &str, field: &str) -> Option<String> {
    let mut found = None;
    for (key, value) in url::form_urlencoded::parse(body.as_bytes()) {
        if key != field {
            continue;
        }
        if found.is_some() {
            return None;
        }
        found = Some(value.into_owned());
    }
    found
}

/// Maximum length for a tag slug (matches `category_tag.slug` `VARCHAR(128)`).
pub const MAX_SLUG_LENGTH: usize = 128;

/// Error message for invalid slug format.
pub const SLUG_FORMAT_ERROR: &str = "Slug must start with a lowercase letter or digit and contain only lowercase letters, digits, and hyphens.";

/// Read an optional sampling temperature from an admin form field.
///
/// Blank means unset: the request then carries no `temperature` at all, which
/// is the only value every current model accepts. A number is clamped to
/// 0.0–2.0. Anything else, NaN and infinity included (`f32::clamp` would let
/// NaN through), is refused with a message for the form.
pub fn parse_optional_temperature(raw: &str) -> Result<Option<f32>, &'static str> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(None);
    }
    match raw.parse::<f32>() {
        Ok(value) if value.is_finite() => Ok(Some(value.clamp(0.0, 2.0))),
        _ => Err("Temperature must be a number, or blank to leave it unset."),
    }
}

/// Validate that a slug is URL-safe for use in gather route aliases.
///
/// A valid slug starts with `[a-z0-9]` and contains only lowercase ASCII
/// letters, digits, and hyphens. Maximum length is [`MAX_SLUG_LENGTH`].
pub fn is_valid_slug(slug: &str) -> bool {
    if slug.is_empty() || slug.len() > MAX_SLUG_LENGTH {
        return false;
    }

    let mut chars = slug.chars();

    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_lowercase() && !first.is_ascii_digit() {
        return false;
    }

    chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// Validate that a machine name starts with a lowercase letter and contains
/// only lowercase letters, digits, and underscores.
pub fn is_valid_machine_name(name: &str) -> bool {
    if name.is_empty() {
        return false;
    }

    let mut chars = name.chars();

    // First character must be lowercase letter
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_lowercase() {
        return false;
    }

    // Rest must be lowercase letters, digits, or underscores
    chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// An error page for `status` with `message`, marked for the error-page layer.
///
/// The body is the built-in page, which is what a caller sees only when the
/// layer is absent (a unit test of a handler); with the layer in place a
/// browser gets the site's themed `error.html` and any other caller the
/// `AppError` body (see [`crate::middleware::error_page`]).
pub(crate) fn error_page(status: StatusCode, message: &str) -> Response {
    let marker = crate::middleware::ErrorPage {
        status,
        message: message.to_string(),
    };
    let html = crate::middleware::error_page::fallback_page(
        &marker,
        ("/", "Go to the home page"),
        crate::middleware::error_page::STYLESHEET,
    );
    let mut response = (status, Html(html)).into_response();
    response.extensions_mut().insert(marker);
    response
}

/// An error page for a request that could not be used: `400 Bad Request`.
pub fn render_error(message: &str) -> Response {
    error_page(StatusCode::BAD_REQUEST, message)
}

/// A refusal page for an actor who may use a screen but not on this target:
/// `403 Forbidden`.
pub fn render_forbidden(message: &str) -> Response {
    error_page(StatusCode::FORBIDDEN, message)
}

/// An error page for a server-side failure: `500 Internal Server Error`.
///
/// Also the one page a route serves when its own template cannot be rendered;
/// no route writes a fallback document of its own.
pub fn render_server_error(message: &str) -> Response {
    error_page(StatusCode::INTERNAL_SERVER_ERROR, message)
}

/// The refusal for nobody signed in on a page that needs a sign in: `401`.
///
/// A browser is shown it as the `403` "Access denied" page with the login form
/// on it, whose destination is the page that was asked for, so signing in
/// lands the visitor where they were going (`middleware::error_page`). It used
/// to be a bare redirect to `/user/login`, which lost the requested page and
/// answered `200` where a crawler or an old link should see a refusal.
pub fn render_login_required() -> Response {
    error_page(StatusCode::UNAUTHORIZED, LOGIN_REQUIRED_MESSAGE)
}

/// What the access-denied page says to nobody signed in.
pub const LOGIN_REQUIRED_MESSAGE: &str = "You are not authorized to access this page.";

/// A `404 Not Found` page.
pub fn render_not_found() -> Response {
    error_page(
        StatusCode::NOT_FOUND,
        "The requested page could not be found.",
    )
}

/// The path parameters of an HTML page route, parsed as [`axum::extract::Path`]
/// parses them, with a segment that does not parse answered as a page that
/// does not exist.
///
/// For the `GET` page routes a visitor follows links to, such as
/// `/comment/reply/{item_id}`: an old link whose id is not a UUID (an imported
/// site's `/comment/reply/<nid>` for a node that is gone) gets the
/// [`render_not_found`] page, the one an unknown UUID gets, where `Path`
/// would answer `400`. API routes, and the form posts an item route shares
/// with JSON clients, keep `Path` and its `400`: a caller that built a
/// malformed request is told so.
///
/// Only a rejection `Path` answers `400` (a segment that fails to parse) is
/// not found; a rejection it answers `500`, a route whose captures do not
/// match the extractor, is answered as `Path` answers it, so a wiring mistake
/// is not hidden behind a missing page.
#[derive(Debug, Clone, Copy)]
pub struct PageId<T>(pub T);

impl<T, S> axum::extract::FromRequestParts<S> for PageId<T>
where
    T: serde::de::DeserializeOwned + Send,
    S: Send + Sync,
{
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        state: &S,
    ) -> Result<Self, Self::Rejection> {
        match axum::extract::Path::<T>::from_request_parts(parts, state).await {
            Ok(axum::extract::Path(value)) => Ok(Self(value)),
            Err(rejection) if rejection.status() == StatusCode::BAD_REQUEST => {
                Err(render_not_found())
            }
            Err(rejection) => Err(rejection.into_response()),
        }
    }
}

/// Build local task tab data from the menu registry, merged with hardcoded tabs.
///
/// Looks up plugin-registered local tasks for the given `parent_path` and
/// merges them with `base_tabs`. Plugin tabs are appended after base tabs,
/// sorted by weight. Plugin task paths have `:id` placeholders substituted
/// with `id_value` (if provided) and are marked active when they match
/// `current_path`.
pub fn build_local_tasks(
    state: &crate::state::AppState,
    parent_path: &str,
    current_path: &str,
    id_value: Option<&str>,
    base_tabs: Vec<serde_json::Value>,
) -> serde_json::Value {
    let mut tabs = base_tabs;

    // Append plugin-registered local tasks from menu registry
    for task in state.menu_registry().local_tasks(parent_path) {
        let concrete_path = if let Some(id) = id_value {
            task.path.replace(":id", id)
        } else {
            task.path.clone()
        };
        tabs.push(serde_json::json!({
            "title": task.title,
            "path": concrete_path,
            "active": concrete_path == current_path,
        }));
    }

    serde_json::Value::Array(tabs)
}

/// Validate a password against the site's [`crate::models::PasswordPolicy`]
/// (B351): length and, when the site asks for them, character classes.
///
/// Loads the policy fresh from `state`, so every caller enforces whatever an
/// administrator has configured at `/admin/config/people/security` with no
/// cache to go stale. A policy that cannot be read refuses the password: a
/// failed read never lets one through under a weaker rule. [`crate::generate`]
/// keeps its own fixed rule rather than calling this: it runs before a site
/// (and so a policy) exists.
pub async fn validate_password(state: &AppState, password: &str) -> Result<(), String> {
    match crate::models::PasswordPolicy::load(state.db()).await {
        Ok(policy) => policy.validate(password),
        Err(e) => {
            tracing::error!(error = %e, "failed to load the password policy");
            Err(POLICY_UNAVAILABLE.to_string())
        }
    }
}

/// What a password check says when the site's password policy cannot be read.
pub const POLICY_UNAVAILABLE: &str =
    "The password could not be checked against the site's password policy. Try again later.";

/// The `minlength` a password field carries: the site's minimum
/// ([`crate::models::PasswordPolicy::form_min_length`]), as an attribute
/// value.
pub async fn password_minlength(state: &AppState) -> String {
    crate::models::PasswordPolicy::form_min_length(state.db())
        .await
        .to_string()
}

/// Validate a username meets format requirements.
///
/// Checks: non-empty, 2–60 characters, alphanumeric + underscores + hyphens + periods only.
/// Returns `Ok(())` on success, or `Err` with a human-readable error message.
pub fn validate_username(name: &str) -> Result<(), &'static str> {
    if name.is_empty() {
        return Err("Username is required.");
    }
    if name.len() < 2 {
        return Err("Username must be at least 2 characters.");
    }
    if name.len() > 60 {
        return Err("Username must be 60 characters or fewer.");
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.')
    {
        return Err(
            "Username may only contain letters, numbers, underscores, hyphens, and periods.",
        );
    }
    Ok(())
}

/// Validate an account's display name: `name` trimmed, as it is stored.
///
/// Empty is always valid (it means "not set"); otherwise at most 255
/// characters and no control characters, the same shape a username's own
/// check gives a theme to rely on. The limit counts characters, not bytes,
/// matching `VARCHAR(255)`, which Postgres also counts in characters.
pub fn validate_display_name(name: &str) -> Result<(), &'static str> {
    if name.chars().count() > 255 {
        return Err("Display name must be 255 characters or fewer.");
    }
    if name.chars().any(|c| c.is_control()) {
        return Err("Display name may not contain control characters.");
    }
    Ok(())
}

/// Require an authenticated, active **admin** user for JSON API endpoints.
///
/// `401` when nobody is signed in, `403` when the signed-in user is not an
/// administrator.
pub async fn require_admin_json(
    state: &AppState,
    session: &Session,
) -> Result<User, crate::error::AppError> {
    let user = require_login_json(state, session).await?;
    if state.permissions().is_administrator(&user).await {
        Ok(user)
    } else {
        Err(crate::error::AppError::forbidden("Admin access required"))
    }
}

/// Build a [`UserContext`] for an admin user, carrying their real permissions.
///
/// Admin routes call [`require_admin`], which returns a [`User`]; service-layer
/// methods need a `UserContext`. This is the sibling of [`get_user_context`] for
/// handlers that already hold the loaded user, and it goes through the same
/// loader: [`user_context_for`].
///
/// It used to return `authenticated(user.id, vec!["administer site"])`, which
/// dropped the admin's real permissions and worked only because `is_admin()`
/// short-circuits every permission check. That is the same
/// fabricate-instead-of-load shape that broke the front page, one short-circuit
/// away from the same failure, so it now loads.
pub async fn admin_user_context(state: &AppState, user: &User) -> UserContext {
    user_context_for(state, user).await
}

/// Build a request-scoped [`UserContext`] for an already-loaded [`User`].
///
/// The sanctioned loader for handlers past [`require_admin`], [`require_login`]
/// or [`require_permission`], all of which hand back the `User`. Session-derived
/// callers want [`get_user_context`] instead.
///
/// Delegates the context shape to
/// [`PermissionService::user_context`](crate::permissions::PermissionService::user_context)
/// and applies the web failure policy from [`permissions_or_deny_all`].
pub async fn user_context_for(state: &AppState, user: &User) -> UserContext {
    crate::shallow::shallow(user_context_for_boxed(state, user)).await
}

/// `user_context_for`'s body, boxed by it (`crate::shallow`).
async fn user_context_for_boxed(state: &AppState, user: &User) -> UserContext {
    // A token request reads its roles from the database, not the process local
    // cache, so a role removed elsewhere takes effect on the next call.
    let access = if user.credential_grant.is_some() {
        state.permissions().user_access_fresh(user).await
    } else {
        state.permissions().user_access(user).await
    };
    // The role names ride on the same load; on a failure they are as empty as
    // the deny-all permission set, never guessed.
    let roles = access
        .as_ref()
        .map(|access| access.roles.to_vec())
        .unwrap_or_default();
    let is_admin = access.as_ref().is_ok_and(|access| access.is_admin);
    let site_admin = access.as_ref().is_ok_and(|access| access.site_admin);
    let permissions = permissions_or_deny_all(
        access.map(|access| access.permissions),
        state.metrics(),
        user.id,
    );
    let context = crate::permissions::context_from_permissions(user, permissions, is_admin)
        .with_site_admin(site_admin)
        .with_roles(roles);
    // What a token may do is the user's permissions intersected with its grant;
    // a person at a browser has no grant and is the user as they are.
    crate::auth_scope::effective_rights(context, user.credential_grant.as_ref())
}

/// Get the current viewer's context from the session, with **real** permissions
/// loaded from the database.
///
/// This is the sanctioned way for a request handler to obtain a
/// [`UserContext`], and the only one that starts from a session. Around thirty
/// read and render handlers use it (item, gather, search, file, comment, batch,
/// api_v1, and the navigation builder in [`inject_site_context`]). Handlers that
/// already hold a loaded [`User`] use [`user_context_for`] instead. Nothing in a
/// request path should build a context from a literal permission list.
///
/// A session naming a user who no longer exists yields the anonymous context,
/// carrying the anonymous role's permissions, exactly as no session does.
pub async fn get_user_context(session: &Session, state: &AppState) -> UserContext {
    crate::shallow::shallow(get_user_context_boxed(session, state)).await
}

/// `get_user_context`'s body, boxed by it (`crate::shallow`).
async fn get_user_context_boxed(session: &Session, state: &AppState) -> UserContext {
    let user_id: Option<Uuid> = session.get(SESSION_USER_ID).await.ok().flatten();

    // Both branches load a real user and go through the same builder: the
    // session user, or the anonymous user row that carries the anonymous role's
    // permissions.
    let Some(id) = user_id else {
        return anonymous_user_context(state).await;
    };
    match crate::models::User::find_by_id(state.db(), id)
        .await
        .ok()
        .flatten()
    {
        // A blocked account is nobody: its session is deleted and the request
        // is answered as anonymous, exactly as `require_login` does for the
        // routes that gate on it. Without this every render and read handler
        // went on treating a blocked user as themselves.
        Some(user) if !user.is_active() => {
            end_blocked_session(state, session, id).await;
            anonymous_user_context(state).await
        }
        Some(mut user) => {
            if attach_credential_grant(session, &mut user).await.is_none() {
                return anonymous_user_context(state).await;
            }
            user_context_for(state, &user).await
        }
        // A deleted user is nobody, and nobody has the anonymous role.
        None => anonymous_user_context(state).await,
    }
}

/// The stage the session asked to read, if any: the active stage stored by
/// `/admin/stage/switch`, parsed. Live, nothing stored, or a value that is not a
/// stage id are all `None`. Whether the session may read it is
/// [`read_stages`]'s decision, not this one's.
pub async fn session_stage(session: &Session) -> Option<Uuid> {
    let value: Option<String> = session
        .get::<Option<String>>(crate::routes::auth::SESSION_ACTIVE_STAGE)
        .await
        .ok()
        .flatten()
        .flatten();
    value
        .and_then(|s| s.parse::<Uuid>().ok())
        .filter(|id| *id != LIVE_STAGE_ID)
}

/// The stage `viewer`'s session reads beside Live, as [`read_stages`]
/// decides it: `None` on Live. No query when the session asked for no stage,
/// so a Live read pays nothing for stages.
pub async fn viewer_stage(
    state: &AppState,
    viewer: &UserContext,
    session: &Session,
) -> Option<Uuid> {
    let requested = session_stage(session).await?;
    read_stages(state, viewer, Some(requested))
        .await
        .into_iter()
        .find(|s| *s != LIVE_STAGE_ID)
}

/// A save the session placed in a stage that it cannot go to: the stage is
/// gone, or the account may no longer work in stages. The save is refused
/// rather than written on Live; the message says what to do.
#[derive(Debug)]
pub struct StageWriteRefused(pub &'static str);

impl std::fmt::Display for StageWriteRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for StageWriteRefused {}

/// The stage a save by `viewer` is placed in (B441): `None` only when the
/// session works on Live. A read may fall back to Live; a save never does.
/// A session stage that cannot be read, is not a stage id, no longer exists,
/// or that the account may no longer use fails the save
/// ([`StageWriteRefused`] for the last two) instead of writing Live.
pub async fn write_stage(
    state: &AppState,
    viewer: &UserContext,
    session: &Session,
) -> anyhow::Result<Option<Uuid>> {
    use anyhow::Context as _;
    let stored: Option<String> = session
        .get::<Option<String>>(crate::routes::auth::SESSION_ACTIVE_STAGE)
        .await
        .context("the session's stage could not be read")?
        .flatten();
    let Some(stored) = stored else {
        return Ok(None);
    };
    let requested: Uuid = stored
        .parse()
        .context("the session's stage is not a stage id")?;
    if requested == LIVE_STAGE_ID {
        return Ok(None);
    }
    let exists = state
        .items()
        .stage_view()
        .await
        .map(|view| view.stage(requested).is_some());
    write_stage_of(requested, viewer.can(crate::content::USE_STAGES), exists)
}

/// [`write_stage`]'s decision for a session stage other than Live, given
/// whether the viewer may use stages and whether it exists (or why that
/// could not be told).
fn write_stage_of(
    requested: Uuid,
    permitted: bool,
    exists: anyhow::Result<bool>,
) -> anyhow::Result<Option<Uuid>> {
    if !permitted {
        return Err(StageWriteRefused(
            "This account may no longer work in stages: switch to Live, then save again.",
        )
        .into());
    }
    match exists {
        Ok(true) => Ok(Some(requested)),
        Ok(false) => Err(StageWriteRefused(
            "The stage you are working in no longer exists: switch stages, then save again.",
        )
        .into()),
        Err(e) => Err(e.context("the stage this save belongs to could not be read")),
    }
}

/// The `403` page for a write the last administrator guard stopped
/// ([`crate::models::role::AdminGuard`]), carrying its reason; `None` for any
/// other error, which the caller reports as it always did.
pub fn last_administrator_refusal(error: &anyhow::Error) -> Option<Response> {
    error
        .downcast_ref::<crate::models::role::LastAdministrator>()
        .map(ToString::to_string)
        .or_else(|| {
            error
                .downcast_ref::<crate::services::site_roles::LastOwner>()
                .map(ToString::to_string)
        })
        .map(|reason| render_forbidden(&reason))
}
#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod write_stage_tests {
    use super::{StageWriteRefused, write_stage_of};
    use uuid::Uuid;

    #[test]
    fn a_failed_stage_lookup_fails_the_save_instead_of_writing_live() {
        let stage = Uuid::now_v7();
        assert!(write_stage_of(stage, true, Err(anyhow::anyhow!("pool timed out"))).is_err());
        assert_eq!(write_stage_of(stage, true, Ok(true)).unwrap(), Some(stage));
    }

    #[test]
    fn a_stage_gone_or_no_longer_permitted_refuses_the_save_instead_of_writing_live() {
        let stage = Uuid::now_v7();
        for refused in [
            write_stage_of(stage, true, Ok(false)),
            write_stage_of(stage, false, Ok(true)),
        ] {
            let e = refused.unwrap_err();
            assert!(e.downcast_ref::<StageWriteRefused>().is_some(), "{e:#}");
        }
    }
}

/// The stages a read draws on for `viewer`: the one stage resolver.
///
/// Live, for everyone. A holder of `use stages` (an administrator holds it
/// implicitly) who asked for another stage, by a request parameter or the
/// session's active stage, reads that stage with Live beneath it. A stage that
/// does not exist is Live. Deny wherever there is a choice: without the
/// permission, what was asked for is ignored rather than refused, so a link
/// carrying `?stage=` still works and shows Live.
///
/// No query on the common path: the permission is the viewer's, and the stage
/// is checked against the item service's cached stage view.
pub async fn read_stages(
    state: &AppState,
    viewer: &UserContext,
    requested: Option<Uuid>,
) -> Vec<Uuid> {
    let Some(stage) = requested.filter(|id| *id != LIVE_STAGE_ID) else {
        return vec![LIVE_STAGE_ID];
    };
    if !viewer.can(crate::content::USE_STAGES) {
        return vec![LIVE_STAGE_ID];
    }
    match state.items().stage_view().await {
        Ok(view) if view.stage(stage).is_some() => vec![stage, LIVE_STAGE_ID],
        Ok(_) => vec![LIVE_STAGE_ID],
        Err(e) => {
            tracing::warn!(error = %e, "stage lookup failed, reading Live");
            vec![LIVE_STAGE_ID]
        }
    }
}

/// The breadcrumb trail of the page at `path` titled `title`, for the
/// `breadcrumbs` context variable: `Home`, then a crumb for each parent
/// segment of `path` that is a page `viewer` may open, then the page itself.
///
/// `path` is the page's own address without its language prefix (`/learn/part-1`,
/// not `/it/learn/part-1`). Each parent (`/learn`) is resolved to a page: an
/// item alias (a Live item, or any item for an administrator), a gather page
/// (`/gather/{id}` through an alias, as a gather's `canonical_url` is served,
/// or one of its routes with no parameters), or a plugin's page route with a
/// title. A parent that is none of these, or that
/// the viewer may not open (an unpublished item for an anonymous visitor, a
/// gather or route behind a permission they lack), is left out rather than
/// shown. Every crumb is `{path, title}`, its path carrying the request's
/// language prefix, and the last also has `current: true`.
///
/// A source path (`/item/{id}`, `/gather/{id}`) has no parents worth naming,
/// and the front page has no trail at all (an empty vector). Otherwise every
/// parent is resolved in one query, whatever the depth.
pub async fn breadcrumb_trail(
    state: &AppState,
    viewer: &UserContext,
    path: &str,
    title: &str,
    stage_ids: &[Uuid],
    language: &str,
) -> Vec<serde_json::Value> {
    if super::front::is_front_page_request() {
        return Vec::new();
    }

    let path = path.split(['?', '#']).next().unwrap_or(path);
    let parents = if path.starts_with("/item/") || path.starts_with("/gather/") {
        Vec::new()
    } else {
        parent_paths(path)
    };

    let mut titles: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    if !parents.is_empty() {
        // A translated title lives in the content translation plugin's table,
        // which exists only where that plugin is on.
        let translate_to = (language != state.default_language()
            && state.is_plugin_enabled(crate::plugin::names::CONTENT_TRANSLATION))
        .then_some(language);
        let pages = crate::models::UrlAlias::pages_at_aliases(
            state.db(),
            &parents,
            stage_ids,
            language,
            translate_to,
        )
        .await
        .unwrap_or_else(|e| {
            tracing::warn!(error = %e, "failed to resolve breadcrumb parents");
            Vec::new()
        });
        let mut aliased: std::collections::HashMap<String, crate::models::AliasedPage> = pages
            .into_iter()
            .map(|page| (page.alias.clone(), page))
            .collect();
        for parent in &parents {
            let found = match aliased.remove(parent) {
                Some(page) => match page.item {
                    // A Live item is decided as its own page would be, and so
                    // is any item for an administrator: neither decision
                    // reads the database. For anyone else a staged item's
                    // visibility costs a stage lookup per parent, more than
                    // the one query a trail may spend, so it is left out (it
                    // fails closed).
                    Some(item) if item.stage_id == LIVE_STAGE_ID || viewer.is_admin() => state
                        .items()
                        .check_access(&item, "view", viewer)
                        .await
                        .unwrap_or(false)
                        .then_some(item.title),
                    Some(_) => None,
                    None => route_page_title(state, viewer, &page.source),
                },
                None => route_page_title(state, viewer, parent),
            };
            if let Some(found) = found {
                titles.insert(parent.clone(), found);
            }
        }
    }

    let prefix = crate::i18n::request_language_prefix();
    let home = if prefix.is_empty() {
        "/".to_string()
    } else {
        prefix.clone()
    };
    let mut trail = vec![serde_json::json!({"path": home, "title": "Home"})];
    for parent in &parents {
        if let Some(found) = titles.get(parent) {
            trail.push(serde_json::json!({"path": format!("{prefix}{parent}"), "title": found}));
        }
    }
    trail.push(serde_json::json!({
        "path": format!("{prefix}{path}"),
        "title": title,
        "current": true,
    }));
    trail
}

/// The address a request asked for, as an alias is stored: without its
/// query string and language prefix, and percent-decoded. What
/// [`breadcrumb_trail`] walks.
pub fn page_path(state: &AppState, requested: &str) -> String {
    let path = requested.split(['?', '#']).next().unwrap_or(requested);
    let (path, _) =
        crate::middleware::path_alias::strip_language_prefix(path, &state.known_languages());
    match urlencoding::decode(&path) {
        Ok(decoded) => decoded.into_owned(),
        Err(_) => path.clone(),
    }
}

/// Every proper prefix of `path` that ends at a segment: `/a/b/c` gives
/// `/a` and `/a/b`.
fn parent_paths(path: &str) -> Vec<String> {
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    (1..segments.len())
        .map(|n| format!("/{}", segments[..n].join("/")))
        .collect()
}

/// The title of the page the kernel or a plugin serves at `path` itself, when
/// `viewer` may open it: a gather page, or a plugin's page route with no
/// parameters. A gather route that takes parameters is a family of pages, not
/// one, so it is no crumb.
fn route_page_title(state: &AppState, viewer: &UserContext, path: &str) -> Option<String> {
    if let Some(query) = state.gather().page_query_at(path) {
        return crate::gather::authorize_gather(viewer, &query)
            .is_ok()
            .then(|| query.label.clone());
    }
    let menu = state
        .menu_registry()
        .get(path)
        .filter(|menu| crate::plugin::site_plugins::active_here(&menu.plugin))?;
    let is_page = menu.handler_type == "page"
        && menu.method.eq_ignore_ascii_case("GET")
        && !crate::menu::has_route_parameter(&menu.path);
    let may_open =
        menu.permission.is_empty() || crate::models::role::holds_here(viewer, &menu.permission);
    (is_page && may_open && !menu.title.is_empty()).then(|| menu.title.clone())
}

/// The context of a visitor with no session user: the anonymous principal with
/// the anonymous role's real permissions.
///
/// This is what [`get_user_context`] returns for a request without a login, so a
/// handler asking "could an anonymous visitor see this too?" gets exactly the
/// answer an anonymous request would.
pub async fn anonymous_user_context(state: &AppState) -> UserContext {
    let mut ctx = UserContext::anonymous();
    if let Ok(permissions) = state.permissions().anonymous_permissions().await {
        ctx.permissions = permissions.into_iter().collect();
    }
    ctx
}

/// The web failure policy for a permission load: **degrade to the deny-all set,
/// loudly**.
///
/// [`get_user_context`] cannot propagate an error — it returns a `UserContext`
/// to two dozen render handlers with a dozen different return types — so the
/// policy has to be chosen here rather than fall out of an `unwrap_or_default`.
/// It is chosen deliberately:
///
/// - **Degrade, not fail closed.** A permission-load error almost always means
///   the database is unreachable, and the handler is about to query it anyway;
///   turning it into a 500 here buys nothing over the 500 the handler produces
///   on its own, at the cost of routing an error type through every read path.
/// - **Loudly.** The reason the old `unwrap_or_default()` was dangerous is not
///   the empty set, which denies rather than grants; it is that an empty set is
///   *indistinguishable from a working permission model*. Content vanishes, the
///   site looks fine, and nothing says why — the exact signature of the
///   front-page bug. So each failure logs at ERROR with the user id and
///   increments `trovato_permission_load_failures_total`, which should alert on
///   any non-zero value.
///
/// Callers that *can* propagate should fail closed instead: use
/// [`PermissionService::user_context`](crate::permissions::PermissionService::user_context),
/// which returns the error.
pub fn permissions_or_deny_all(
    loaded: anyhow::Result<HashSet<String>>,
    metrics: &crate::metrics::Metrics,
    user_id: Uuid,
) -> HashSet<String> {
    match loaded {
        Ok(permissions) => permissions,
        Err(e) => {
            tracing::error!(
                error = %e,
                user_id = %user_id,
                "failed to load user permissions; degrading this request to the deny-all \
                 permission set. The viewer sees only what is public, so content they are \
                 entitled to will be missing"
            );
            metrics.permission_load_failures.inc();
            HashSet::new()
        }
    }
}

pub fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#x27;")
}

/// Basic email format validation.
///
/// Checks that the address has the structure `local@domain.tld` where:
/// - Local part is non-empty
/// - Domain contains at least one dot
/// - Domain labels are non-empty
/// - Total length is within RFC 5321 limits (254 chars)
///
/// This is deliberately lenient — full RFC 5322 compliance is not
/// attempted. The goal is to reject obviously invalid addresses while
/// accepting the vast majority of real-world addresses.
pub fn is_valid_email(email: &str) -> bool {
    if email.len() > 254 {
        return false;
    }

    let Some((local, domain)) = email.split_once('@') else {
        return false;
    };

    // Local part must be non-empty and <= 64 chars
    if local.is_empty() || local.len() > 64 {
        return false;
    }

    // Domain must contain at least one dot with non-empty labels
    if !domain.contains('.') {
        return false;
    }

    // All domain labels must be non-empty
    domain.split('.').all(|label| !label.is_empty())
}

/// Basic timezone format validation.
///
/// Accepts IANA timezone identifiers (e.g. `America/New_York`, `UTC`,
/// `Europe/London`) by checking that the value contains only ASCII
/// alphanumeric characters, `/`, `_`, `+`, and `-`.
pub fn is_valid_timezone(tz: &str) -> bool {
    !tz.is_empty()
        && tz.len() <= 64
        && tz
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '/' || c == '_' || c == '+' || c == '-')
}

/// Escape the five XML predefined entities in text content.
///
/// Shared by every kernel route that writes XML by hand — the RSS feeds and the
/// sitemap. A URL alias may legitimately contain an `&`, and an unescaped one
/// makes the whole document unparseable rather than making one entry wrong.
pub fn xml_escape(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// One language a page can be read in, and the address it is read at.
///
/// Goes into the render context as `available_translations`, which is what a
/// theme builds a language switcher out of, and is the input to
/// [`build_hreflang_links`]. The two must not disagree: a switcher offering an
/// address that the `hreflang` tags do not name is a page telling a person and a
/// crawler different things.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TranslationLink {
    /// The language code.
    pub language: String,
    /// The address this page is served at in that language.
    pub path: String,
}

/// Build `<link rel="alternate" hreflang="...">` data for template rendering.
///
/// Takes the languages a page actually exists in, rather than every language the
/// site knows: `hreflang` naming an address that 404s is worse than no tag,
/// because a crawler acts on it. `x-default` points at the default language's
/// address, falling back to the first entry when the page has no default-language
/// version.
pub fn build_hreflang_links(
    translations: &[TranslationLink],
    default_language: &str,
) -> Vec<serde_json::Value> {
    if translations.is_empty() {
        return Vec::new();
    }

    let mut links = Vec::with_capacity(translations.len() + 1);

    for alternate in translations {
        links.push(serde_json::json!({ "lang": alternate.language, "href": alternate.path }));
    }

    let x_default = translations
        .iter()
        .find(|t| t.language == default_language)
        .unwrap_or(&translations[0]);
    links.push(serde_json::json!({ "lang": "x-default", "href": x_default.path }));

    links
}

/// Every language a page can be read in, with the address for each.
///
/// The default language's address is the canonical alias verbatim; every other
/// language is that same address behind a `/{lang}` prefix, which is how the
/// language prefix negotiator reads it back. Existence comes from
/// the published translations in one query, and a translation in a language the site no
/// longer configures is dropped rather than offered.
pub async fn available_translations(
    state: &crate::state::AppState,
    item_id: uuid::Uuid,
    canonical_path: &str,
) -> Vec<TranslationLink> {
    let languages = state.languages();
    let default_language = languages.default_language().to_string();

    // The default language's address carries its prefix on a site that
    // prefixes it (B161).
    let mut links = vec![TranslationLink {
        path: format!("{}{canonical_path}", languages.prefix(&default_language)),
        language: default_language.clone(),
    }];

    let translated = state
        .items()
        .translated_languages(item_id)
        .await
        .unwrap_or_default();

    for language in translated {
        if language == default_language || !state.known_languages().contains(&language) {
            continue;
        }
        links.push(TranslationLink {
            path: format!("/{language}{canonical_path}"),
            language,
        });
    }

    links
}

/// Apply a translation overlay to an item's title and fields.
///
/// If a translation exists for `language`, its words are put over the item's
/// ([`crate::content::translation::overlay`]). Errors are logged and ignored,
/// so the caller falls back to the default language.
pub async fn apply_translation_overlay(
    items: &crate::content::ItemService,
    item: &mut crate::models::Item,
    language: &str,
) {
    match items.load_translation(item.id, language).await {
        Ok(Some(translation)) => {
            let definitions = items.field_definitions(&item.item_type);
            crate::content::translation::overlay(item, &translation, &definitions);
        }
        Ok(None) => {}
        Err(e) => {
            tracing::warn!(
                item_id = %item.id,
                language = %language,
                error = %e,
                "failed to load item translation, falling back to default"
            );
        }
    }
}

/// The item a page builder field belongs to, as the viewer sees it: what a
/// gather reference's `{ "from": "item.<field>" }` arguments read. Its fields
/// are already cut by the item's field access filter, so a field the viewer
/// may not see reads as empty. The default (no item: the editor's preview of
/// an unsaved page) gives every `from` argument nothing to read.
#[derive(Debug, Clone, Copy, Default)]
pub struct PageItem<'a> {
    /// The item's id.
    pub id: Option<Uuid>,
    /// Its fields, after its field access filter.
    pub fields: Option<&'a serde_json::Value>,
}

/// A page builder field's value, read, with its references resolved
/// ([`prepare_page_builder_field`]): everything
/// [`draw_page_builder_field`] needs but what its live blocks draw.
#[derive(Debug)]
pub struct PreparedPage<'a> {
    /// The stored value.
    value: &'a serde_json::Value,
    /// The value, parsed.
    pub page: crate::content::page_builder::PuckPage,
    /// What its references resolved to, and, once
    /// [`super::live_blocks::draw`] ran, what its live blocks drew.
    pub references: PageReferences,
}

/// Read a page builder field's value for `viewer` and resolve its reference
/// fields as that viewer sees them.
///
/// An item reference resolves to `{ id, title, type, url, rendered }` if the
/// item exists and `viewer` may view it, `rendered` the item drawn through
/// the reference's lens by the display plan with the item's field access
/// applied; every item reference of the page is loaded, checked and drawn in
/// one batch ([`resolve_page_references`]). A gather reference resolves to
/// `{ id, label, url, total, rows, html }` (the first page, the field's
/// `limit` rows fetched and no more, each with its `url`; `html` the rows
/// drawn through the gather's spread) if the gather exists and `viewer` may
/// run it, its arguments read from the reference and from `item`. Anything
/// else is left out, and the template renders without it. The item page, the
/// front page and the revision preview all go through here, then
/// [`super::live_blocks::draw`], then [`draw_page_builder_field`].
pub async fn prepare_page_builder_field<'a>(
    state: &AppState,
    viewer: &UserContext,
    value: &'a serde_json::Value,
    item: PageItem<'_>,
) -> anyhow::Result<PreparedPage<'a>> {
    use crate::content::page_builder::PuckPage;
    use anyhow::Context as _;

    let page: PuckPage =
        serde_json::from_value(value.clone()).context("failed to parse page builder JSON")?;
    let references = resolve_page_references(state, viewer, &page, item).await;
    Ok(PreparedPage {
        value,
        page,
        references,
    })
}

/// Draw a page builder field [`prepare_page_builder_field`] read. Reads
/// nothing.
///
/// A component that cannot be drawn hides only itself; a viewer who may
/// compose layouts sees a placeholder naming it.
pub fn draw_page_builder_field(
    state: &AppState,
    viewer: &UserContext,
    prepared: &PreparedPage<'_>,
) -> anyhow::Result<crate::content::page_builder::RenderedPage> {
    let references = &prepared.references;
    // Every reference resolved was this page's, in its order: its spreads
    // are all of them, so the page is not walked for them again.
    let keys: Vec<&crate::content::page_builder::ReferenceKey> =
        references.spreads.iter().map(|(key, _, _)| key).collect();
    render_with_spreads(state, viewer, prepared.value, references, false, keys)
}

/// What a page's references resolved to for one viewer, and what each
/// gather reference's spread needs attached: see
/// [`resolve_page_references`].
#[derive(Debug, Default)]
pub struct PageReferences {
    /// What each reference resolved to.
    pub resolved: crate::content::page_builder::ResolvedReferences,
    /// Each resolved reference's stylesheets and modules.
    spreads: Vec<(
        crate::content::page_builder::ReferenceKey,
        Vec<String>,
        Vec<String>,
    )>,
}

/// Resolve `page`'s references as `viewer` sees them, each once: at most
/// [`crate::content::page_builder::MAX_ITEM_REFERENCES`] item references,
/// in one batch whatever their number, and at most
/// [`crate::content::page_builder::MAX_GATHER_REFERENCES`] gather
/// references, each its own query. See [`prepare_page_builder_field`].
pub async fn resolve_page_references(
    state: &AppState,
    viewer: &UserContext,
    page: &crate::content::page_builder::PuckPage,
    item: PageItem<'_>,
) -> PageReferences {
    let (keys, over) = references_within_limits(state, page);
    let mut items = resolve_item_references(state, viewer, &keys).await;
    let mut out = PageReferences::default();
    for key in keys {
        let resolution = match key.target {
            ReferenceTarget::Item => items.remove(&key),
            ReferenceTarget::Gather => resolve_gather_key(state, viewer, &key, item).await,
        };
        record(&mut out, key, resolution);
    }
    for key in over {
        out.resolved.insert_over_limit(&key);
    }
    out
}

/// What one reference resolved to for one viewer: its template value, and
/// for a gather its spread's stylesheets and modules. `None` when it is
/// gone or the viewer may not see it.
type Resolution = Option<(serde_json::Value, Option<(Vec<String>, Vec<String>)>)>;

/// The references one preview request has resolved, each by its whole key
/// (a gather's row limit and arguments, an item's lens included), a miss as
/// well as a hit, so a batch resolves each reference at most once however
/// many components hold it.
#[derive(Debug, Default)]
pub struct ReferenceCache(
    std::collections::HashMap<crate::content::page_builder::ReferenceKey, Resolution>,
);

/// Resolve `page`'s references within the page's limits as a page does,
/// taking each `cache` already holds from it and adding the rest (the item
/// references among them in one batch): the preview resolves each batched
/// component as it would be alone. The preview has no saved item, so a
/// `from` argument lists nothing there.
pub async fn resolve_page_references_cached(
    state: &AppState,
    viewer: &UserContext,
    page: &crate::content::page_builder::PuckPage,
    cache: &mut ReferenceCache,
) -> PageReferences {
    let (keys, over) = references_within_limits(state, page);
    let unknown: Vec<crate::content::page_builder::ReferenceKey> = keys
        .iter()
        .filter(|k| k.target == ReferenceTarget::Item && !cache.0.contains_key(*k))
        .cloned()
        .collect();
    let mut items = resolve_item_references(state, viewer, &unknown).await;
    for key in unknown {
        let resolution = items.remove(&key);
        cache.0.insert(key, resolution);
    }
    let mut out = PageReferences::default();
    for key in keys {
        let resolution = match cache.0.get(&key) {
            Some(known) => known.clone(),
            None => {
                let resolution = resolve_gather_key(state, viewer, &key, PageItem::default()).await;
                cache.0.insert(key.clone(), resolution.clone());
                resolution
            }
        };
        record(&mut out, key, resolution);
    }
    for key in over {
        out.resolved.insert_over_limit(&key);
    }
    out
}

/// `page`'s references in page order, cut to the page's limits, and the
/// gather references past them
/// ([`crate::content::page_builder::within_limits`]).
fn references_within_limits(
    state: &AppState,
    page: &crate::content::page_builder::PuckPage,
) -> (
    Vec<crate::content::page_builder::ReferenceKey>,
    Vec<crate::content::page_builder::ReferenceKey>,
) {
    crate::content::page_builder::within_limits(crate::content::page_builder::collect_references(
        page,
        state.theme().components(),
    ))
}

/// Add `key`'s resolution to `out`.
fn record(
    out: &mut PageReferences,
    key: crate::content::page_builder::ReferenceKey,
    resolution: Resolution,
) {
    let Some((value, spread)) = resolution else {
        return;
    };
    out.resolved.insert(&key, value);
    if let Some((sheets, scripts)) = spread {
        out.spreads.push((key, sheets, scripts));
    }
}

/// Resolve one gather reference as `viewer` sees it, on the page of `item`.
async fn resolve_gather_key(
    state: &AppState,
    viewer: &UserContext,
    key: &crate::content::page_builder::ReferenceKey,
    item: PageItem<'_>,
) -> Resolution {
    let reference =
        resolve_gather_reference_with(state, viewer, &key.id, key.limit, &key.args, item).await?;
    Some((
        reference.value,
        Some((reference.stylesheets, reference.scripts)),
    ))
}

/// The item references among `keys`, resolved for `viewer` in one batch:
/// the items loaded in one statement, their access decided for the batch
/// (`ItemService::filter_viewable`, the decision `check_access` makes, each
/// item cut by its field access filter as on its own page), their addresses
/// read in one query, their authors in one lookup, then drawn by the display
/// plan in one batch, each through its reference's lens
/// ([`crate::display::listing::render`]), never a statement per reference
/// or per lens. Each entry carries the stylesheets and modules its lens
/// needs. An item that is gone, or that `viewer` may not view, has no entry.
async fn resolve_item_references(
    state: &AppState,
    viewer: &UserContext,
    keys: &[crate::content::page_builder::ReferenceKey],
) -> std::collections::HashMap<
    crate::content::page_builder::ReferenceKey,
    (serde_json::Value, Option<(Vec<String>, Vec<String>)>),
> {
    use crate::content::page_builder::DEFAULT_REFERENCE_LENS;
    use std::collections::{BTreeSet, HashMap};

    let mut out = HashMap::new();
    let wanted: Vec<(&crate::content::page_builder::ReferenceKey, Uuid)> = keys
        .iter()
        .filter(|k| k.target == ReferenceTarget::Item)
        .filter_map(|k| Some((k, Uuid::parse_str(&k.id).ok()?)))
        .collect();
    if wanted.is_empty() {
        return out;
    }
    let ids: Vec<Uuid> = wanted.iter().map(|(_, id)| *id).collect();
    let loaded = match state.items().load_many(&ids).await {
        // As `ItemService::load_shown` decides for a single item.
        Ok(items) => items
            .into_iter()
            .filter(|item| crate::content::kind::shown_alone(item.kind))
            .collect(),
        Err(e) => {
            tracing::warn!(error = %e, "failed to load a page's referenced items");
            return out;
        }
    };
    let visible = state.items().filter_viewable(loaded, viewer, "view").await;
    if visible.is_empty() {
        return out;
    }
    let language = crate::i18n::request_language().unwrap_or_else(|| state.default_language());
    let id_strings: Vec<String> = visible.iter().map(|item| item.id.to_string()).collect();
    let urls = crate::models::UrlAlias::canonical_urls_for_ids(
        state.db(),
        &id_strings,
        &[LIVE_STAGE_ID],
        &language,
    )
    .await;
    let author_ids: Vec<Uuid> = visible.iter().map(|item| item.author_id).collect();
    let authors = state.users().author_views(&author_ids, viewer).await;
    let url_of = |id: Uuid| {
        urls.get(&id.to_string())
            .cloned()
            .unwrap_or_else(|| format!("/item/{id}"))
    };

    // Every (lens, item) pair in use is one row of one batch, each row
    // through its own lens ([`crate::display::listing::Options::row_lenses`]):
    // the lookups the lenses need are made once however many lenses the
    // page uses.
    let pairs: Vec<(&str, Uuid)> = wanted
        .iter()
        .map(|(k, id)| (k.lens.as_deref().unwrap_or(DEFAULT_REFERENCE_LENS), *id))
        .filter(|(_, id)| visible.iter().any(|item| item.id == *id))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let row_lenses: Vec<&str> = pairs.iter().map(|(lens, _)| *lens).collect();
    let rows: Vec<crate::display::listing::Row> = pairs
        .iter()
        .filter_map(|(_, id)| visible.iter().find(|item| item.id == *id))
        .map(|item| crate::display::listing::Row {
            id: Some(item.id),
            meta: crate::display::plan::ItemMeta {
                url: Some(url_of(item.id)),
                created: Some(item.created),
                changed: Some(item.changed),
                author: authors
                    .get(&item.author_id)
                    .map(|a| crate::display::plan::Author {
                        name: a.name.clone(),
                        url: a.url.clone(),
                    }),
                type_label: None,
                excerpt: None,
                comment: item.kind == crate::content::kind::COMMENT_CODE,
            },
            item_type: item.item_type.clone(),
            title: item.title.clone(),
            fields: item.fields.clone(),
            files: HashMap::new(),
            media_read: false,
            comments: None,
            comment_mode: item.comment_mode.clone(),
        })
        .collect();
    let listing = crate::display::listing::render(
        state,
        viewer,
        rows,
        crate::display::listing::Options {
            row_lenses: &row_lenses,
            ..crate::display::listing::Options::new(
                DEFAULT_REFERENCE_LENS,
                &language,
                &[LIVE_STAGE_ID],
            )
        },
    )
    .await;
    // Each drawn row with its pair, matched in order (a row the listing
    // skips leaves its pair undrawn), and the stylesheets and modules its
    // lens needs, which the page links as it links a spread's.
    let mut drawn: HashMap<(&str, Uuid), (String, Vec<String>, Vec<String>)> = HashMap::new();
    let mut remaining = pairs.iter();
    for row in listing.rows {
        let Some(id) = row.id else { continue };
        let Some((lens, _)) = remaining.by_ref().find(|(_, pair_id)| *pair_id == id) else {
            break;
        };
        drawn.insert(
            (lens, id),
            (
                row.html,
                row.tree.stylesheets.iter().cloned().collect(),
                crate::display::behaviour::scripts(&row.tree.behaviours),
            ),
        );
    }

    for (key, id) in wanted {
        let Some(item) = visible.iter().find(|item| item.id == id) else {
            continue;
        };
        let lens = key.lens.as_deref().unwrap_or(DEFAULT_REFERENCE_LENS);
        let (rendered, sheets, scripts) = drawn.get(&(lens, id)).cloned().unwrap_or_default();
        out.insert(
            key.clone(),
            (
                serde_json::json!({
                    "id": item.id,
                    "title": item.title,
                    "type": item.item_type,
                    "url": url_of(item.id),
                    "rendered": rendered,
                }),
                Some((sheets, scripts)),
            ),
        );
    }
    out
}

/// Render a page builder value (a whole page, or a page of one component
/// the editor previews) with references already resolved by
/// [`resolve_page_references`], for `viewer`. Links the stylesheets and
/// modules of the gather references this value holds, and no others.
/// `canvas` draws the top level components' zones as empty slots for the
/// editor ([`crate::content::page_builder::render_puck_preview`]). Reads
/// nothing.
pub fn render_page_builder_with(
    state: &AppState,
    viewer: &UserContext,
    value: &serde_json::Value,
    references: &PageReferences,
    canvas: bool,
) -> anyhow::Result<crate::content::page_builder::RenderedPage> {
    use crate::content::page_builder::PuckPage;
    use anyhow::Context as _;

    let page: PuckPage =
        serde_json::from_value(value.clone()).context("failed to parse page builder JSON")?;
    let (keys, _) = references_within_limits(state, &page);
    render_with_spreads(
        state,
        viewer,
        value,
        references,
        canvas,
        keys.iter().collect(),
    )
}

/// [`render_page_builder_with`], linking the spreads of `keys` (the
/// references `value` holds, in its order).
fn render_with_spreads(
    state: &AppState,
    viewer: &UserContext,
    value: &serde_json::Value,
    references: &PageReferences,
    canvas: bool,
    keys: Vec<&crate::content::page_builder::ReferenceKey>,
) -> anyhow::Result<crate::content::page_builder::RenderedPage> {
    let mut spread_stylesheets: Vec<String> = Vec::new();
    let mut spread_scripts: Vec<String> = Vec::new();
    for key in keys {
        let Some((_, sheets, scripts)) = references.spreads.iter().find(|(k, _, _)| k == key)
        else {
            continue;
        };
        for sheet in sheets {
            if !spread_stylesheets.contains(sheet) {
                spread_stylesheets.push(sheet.clone());
            }
        }
        for script in scripts {
            if !spread_scripts.contains(script) {
                spread_scripts.push(script.clone());
            }
        }
    }
    let may_edit = crate::content::page_builder::may_edit_layout(viewer);
    let mut rendered = if canvas {
        state
            .theme()
            .render_page_builder_preview(value, &references.resolved, may_edit)?
    } else {
        state
            .theme()
            .render_page_builder_content(value, &references.resolved, may_edit)?
    };
    for sheet in spread_stylesheets {
        if !rendered.stylesheets.contains(&sheet) {
            rendered.stylesheets.push(sheet);
        }
    }
    // Only when something was drawn, as the components' own stylesheets.
    if !rendered.html.trim().is_empty() {
        for script in spread_scripts {
            if !rendered.scripts.contains(&script) {
                rendered.scripts.push(script);
            }
        }
    }
    Ok(rendered)
}

/// A page field's stored value as plain values a gather filter compares:
/// text, a number or a boolean as text; a reference's id (`{ "target_id" }`,
/// `{ "id" }`) or a wrapped value (`{ "value" }`); a list of those, one
/// value being that value alone. `None` when nothing usable is left: an
/// empty or absent field.
fn argument_value(value: &serde_json::Value) -> Option<serde_json::Value> {
    use serde_json::Value;
    fn scalar(value: &Value) -> Option<String> {
        match value {
            Value::String(s) => Some(s.trim().to_string()).filter(|s| !s.is_empty()),
            Value::Number(n) => Some(n.to_string()),
            Value::Bool(b) => Some(b.to_string()),
            Value::Object(map) => ["target_id", "id", "value"]
                .iter()
                .find_map(|key| map.get(*key).and_then(scalar)),
            _ => None,
        }
    }
    match value {
        Value::Array(items) => {
            let mut values: Vec<String> = items.iter().filter_map(scalar).collect();
            match values.len() {
                0 => None,
                1 => values.pop().map(Value::String),
                _ => Some(Value::Array(
                    values.into_iter().map(Value::String).collect(),
                )),
            }
        }
        other => scalar(other).map(Value::String),
    }
}

/// Whether `operator` compares with a list of values, so a `from` field
/// holding several may fill it.
fn takes_a_list(operator: &crate::gather::FilterOperator) -> bool {
    use crate::gather::FilterOperator;
    matches!(
        operator,
        FilterOperator::In
            | FilterOperator::NotIn
            | FilterOperator::HasAnyTag
            | FilterOperator::HasAllTags
    )
}
/// A page builder gather reference resolved: what its template receives,
/// and what the page attaches for its spread.
#[derive(Debug, Clone)]
pub struct GatherReference {
    /// `{ id, label, url, total, rows, html }`.
    pub value: serde_json::Value,
    /// The stylesheets its spread needs.
    pub stylesheets: Vec<String>,
    /// The ES modules its rows' behaviours and its spread need.
    pub scripts: Vec<String>,
}

/// A page builder gather reference as `viewer` sees it: `{ id, label, url,
/// total, rows, html }` and the stylesheets and modules its spread needs, or
/// `None` when the gather does not exist or `viewer` may not run it.
///
/// The reference's `limit` is the page size the gather runs with, so only the
/// rows shown are fetched (`LIMIT` in the query, not a cut afterwards). `rows`
/// each carry a `url`; `html` is the rows drawn through the gather's spread,
/// without a pager, under a level 2 heading.
pub async fn resolve_gather_reference(
    state: &AppState,
    viewer: &UserContext,
    query_id: &str,
    limit: u32,
) -> Option<GatherReference> {
    resolve_gather_reference_with(
        state,
        viewer,
        query_id,
        limit,
        &std::collections::BTreeMap::new(),
        PageItem::default(),
    )
    .await
}

/// [`resolve_gather_reference`], with the reference's `args`, on the page of
/// `item`.
///
/// A fixed argument reaches the gather as the URL argument of its name would.
/// A `{ "from": "item.<field>" }` argument reads `item`'s field after its
/// field access filter, as the gather's own "this item's field" value does:
/// a field that is empty there, or hidden from `viewer`, makes the listing
/// show its empty text, never every row. An argument the gather does not
/// declare is not passed (the save refuses one). The values travel as any
/// URL argument's do: typed filter values the query builder writes as
/// escaped SeaQuery literals, never text spliced into SQL.
pub async fn resolve_gather_reference_with(
    state: &AppState,
    viewer: &UserContext,
    query_id: &str,
    limit: u32,
    args: &std::collections::BTreeMap<String, crate::content::page_builder::GatherArgument>,
    item: PageItem<'_>,
) -> Option<GatherReference> {
    use crate::content::page_builder::GatherArgument;
    use crate::gather::{ContextualValue, FilterValue};

    let query = state.gather().get_query(query_id)?;
    if crate::gather::authorize_gather(viewer, &query).is_err() {
        return None;
    }
    let mut shown = query.clone();
    let mut url_args = std::collections::HashMap::new();
    let mut reads_item = false;
    // What each `from` field gives, reduced to plain values, only when every
    // filter it fills can use it: anything else is left out, so the filter
    // finds the field empty and the listing shows nothing.
    let mut from_values = serde_json::Map::new();
    if !args.is_empty() {
        let declared = query.definition.declared_arguments();
        let mut unusable: std::collections::HashSet<String> = std::collections::HashSet::new();
        for (name, argument) in args {
            if !declared.contains(name) {
                continue;
            }
            match argument {
                GatherArgument::Fixed(value) => {
                    url_args.insert(name.clone(), value.clone());
                }
                GatherArgument::From { .. } => {
                    let field = argument.from_field().unwrap_or_default().to_string();
                    reads_item = true;
                    let value = item
                        .fields
                        .and_then(|fields| fields.get(&field))
                        .and_then(argument_value);
                    for filter in shown.definition.filters_and_conditions_mut() {
                        if matches!(&filter.value,
                            FilterValue::Contextual(ContextualValue::UrlArg(arg)) if arg == name)
                        {
                            if value
                                .as_ref()
                                .is_none_or(|v| v.is_array() && !takes_a_list(&filter.operator))
                            {
                                unusable.insert(field.clone());
                            }
                            filter.value = FilterValue::Contextual(
                                ContextualValue::CurrentItemField(field.clone()),
                            );
                        }
                    }
                    if let Some(value) = value {
                        from_values.insert(field, value);
                    }
                }
            }
        }
        for field in unusable {
            from_values.remove(&field);
        }
    }
    let context = crate::gather::QueryContext {
        current_user_id: viewer.authenticated.then_some(viewer.id),
        viewer: Some(viewer.clone()),
        url_args,
        // Only a `from` argument reads the page's item; without one the
        // gather runs as it always has, with no current item.
        current_item_id: if reads_item { item.id } else { None },
        current_item_fields: reads_item.then_some(serde_json::Value::Object(from_values)),
        language: None,
        ..Default::default()
    };
    shown.display.layout.wrapper.pager = Some(crate::gather::PagerKind::None);
    let effective = crate::display::spread::effective(&shown);
    let fetched = crate::display::spread::fetched(&shown, &effective.row);
    let result = super::gather::run_gather(
        state,
        &fetched,
        1,
        std::collections::HashMap::new(),
        &[LIVE_STAGE_ID],
        &context,
        None,
        Some(limit.max(1)),
    )
    .await
    .ok()?;
    let mut rows: Vec<serde_json::Value> = result.items.clone();
    for row in &mut rows {
        if let Some(id) = row.get("id").and_then(|v| v.as_str()).map(String::from)
            && let Some(obj) = row.as_object_mut()
        {
            obj.entry("url").or_insert_with(|| {
                serde_json::Value::String(format!(
                    "{}/item/{id}",
                    crate::i18n::request_language_prefix()
                ))
            });
        }
    }
    // The rows drawn through the gather's spread, as its own page draws
    // them, without a pager: the same plan, the same cost. A sortable
    // heading leads to the gather's own page, sorted.
    let language = crate::i18n::request_language().unwrap_or_else(|| state.default_language());
    let drawn = crate::display::spread_render::render(
        state,
        crate::display::spread_render::Page {
            query: &shown,
            result: &result,
            viewer,
            language: &language,
            stage_ids: &[LIVE_STAGE_ID],
            heading_level: 2,
            links: crate::display::spread_render::Links {
                sort_prefix: format!("{}?", super::gather::gather_page_path(&query)),
                ..Default::default()
            },
            term: None,
            argument: None,
            exposed_form: String::new(),
            filtered: false,
            page_sizes: false,
            region: crate::display::cell_width::ContentRegion::viewport(),
            default_title: false,
            // Two listings of one gather on a page differ by their row limit
            // or their arguments; each keeps ids of its own.
            instance: Some(if args.is_empty() {
                format!("ref-{limit}")
            } else {
                use std::hash::{Hash as _, Hasher as _};
                let mut hasher = std::collections::hash_map::DefaultHasher::new();
                args.hash(&mut hasher);
                format!("ref-{limit}-{:x}", hasher.finish() & 0xffff_ffff)
            }),
            eager_first_image: false,
        },
        &effective,
    )
    .await;
    Some(GatherReference {
        value: serde_json::json!({
            "id": query.query_id,
            "label": query.label,
            "url": format!("/gather/{}", query.query_id),
            "total": result.total,
            "rows": rows,
            "html": drawn.html,
        }),
        stylesheets: drawn.stylesheets,
        scripts: drawn.scripts,
    })
}

/// An item's own address on the live site: its canonical alias when it has
/// one, prefixed for the request's language, or `/item/{id}`. Where a form
/// lands after saving the item, and where the comment pages link back to it.
pub async fn item_path(state: &AppState, item_id: Uuid) -> String {
    let language = crate::i18n::request_language().unwrap_or_else(|| state.default_language());
    let alias = item_alias(state, item_id, &language).await;
    alias.unwrap_or_else(|| format!("/item/{item_id}"))
}

/// The address of an item on the live site in `language`: [`item_path`], for a
/// reader who is sent there from an address in no language.
pub async fn item_path_in(state: &AppState, item_id: Uuid, language: &str) -> String {
    let source = format!("/item/{item_id}");
    let sources = std::slice::from_ref(&source);
    let aliases = crate::models::UrlAlias::canonical_aliases_for_stages(
        state.db(),
        sources,
        &[LIVE_STAGE_ID],
        language,
    )
    .await
    .unwrap_or_else(|e| {
        tracing::warn!(error = %e, "failed to resolve an item's address, falling back to its id");
        Default::default()
    });
    let path = aliases.get(&source).filter(|path| is_local_path(path));
    // Not `canonical_urls_for_ids`, whose prefix is the request's.
    let prefix = state.languages().prefix(language).to_string();
    format!("{prefix}{}", path.unwrap_or(&source))
}

/// An item's canonical alias in `language` with the prefix of the request's, if it
/// has one.
async fn item_alias(state: &AppState, item_id: Uuid, language: &str) -> Option<String> {
    let id = item_id.to_string();
    let urls = crate::models::UrlAlias::canonical_urls_for_ids(
        state.db(),
        std::slice::from_ref(&id),
        &[LIVE_STAGE_ID],
        language,
    )
    .await;
    urls.get(&id).filter(|url| is_local_path(url)).cloned()
}

/// Where `viewer` goes from a form about `item`, once it is saved or left:
/// the item's page ([`item_path`]) when it is content. An item of another kind
/// has no page, so its edit form, or the front page for someone who may not
/// edit it.
///
/// The item is read here, not taken: one that came back from a tool went
/// through JSON, which does not say its kind.
pub async fn item_landing(state: &AppState, viewer: &UserContext, id: uuid::Uuid) -> String {
    let items = state.items();
    match items.load(id).await {
        Ok(Some(item)) if item.kind != crate::content::kind::CONTENT_CODE => {
            if items
                .check_access(&item, "edit", viewer)
                .await
                .unwrap_or(false)
            {
                format!("/item/{id}/edit")
            } else {
                "/".to_string()
            }
        }
        _ => item_path(state, id).await,
    }
}

/// Whether `url` is a path on this site, safe as a redirect target: one
/// leading `/` and no second `/` or `\` after it, which a browser would read
/// as another host. An alias stored before `normalize_path` refused them
/// (or written straight to the table) is not followed off the site.
pub(super) fn is_local_path(url: &str) -> bool {
    url.starts_with('/') && !url[1..].starts_with(['/', '\\'])
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// A version on every address, as the theme engine writes one.
    fn versioned(address: &str) -> String {
        format!("{address}?v=1")
    }

    fn list(context: &tera::Context, key: &str) -> Vec<String> {
        context
            .get(key)
            .map(|v| serde_json::from_value(v.clone()).unwrap())
            .unwrap_or_default()
    }

    /// A page whose modules hold the map's gains Leaflet's stylesheet and
    /// the tile server, and is marked as a map page; one without gains
    /// neither, and is not.
    #[tokio::test]
    async fn only_a_page_with_a_map_gains_its_stylesheet_tiles_and_policy() {
        use crate::display::behaviour::{Behaviour, scripts};
        let tiles = crate::display::map::MapTiles::default();
        let map: std::collections::BTreeSet<_> = [Behaviour::Map].into_iter().collect();
        let response = crate::middleware::security_headers::scope_map_page(async {
            let mut context = tera::Context::new();
            merge_assets_with(&mut context, &[], &scripts(&map), Some(&tiles), &versioned);
            assert_eq!(
                list(&context, "display_behaviours"),
                [
                    "/static/js/behaviours/open-in-maps.js?v=1",
                    "/static/js/behaviours/map.js?v=1"
                ]
            );
            assert_eq!(
                list(&context, "page_stylesheets"),
                [
                    "/static/vendor/leaflet/leaflet.css?v=1",
                    "/static/css/map.css?v=1"
                ]
            );
            let written = context.get("map_tiles").unwrap();
            assert_eq!(
                written["url"],
                "https://tile.openstreetmap.org/{z}/{x}/{y}.png"
            );
            assert_eq!(written["attribution"], "© OpenStreetMap contributors");
            assert_eq!(written["leaflet"], "/static/vendor/leaflet/leaflet.js?v=1");
            axum::response::Response::new(axum::body::Body::empty())
        })
        .await;
        assert!(
            response
                .extensions()
                .get::<crate::middleware::security_headers::MapPolicy>()
                .is_some()
        );

        let lightbox: std::collections::BTreeSet<_> = [Behaviour::Lightbox].into_iter().collect();
        let response = crate::middleware::security_headers::scope_map_page(async {
            let mut context = tera::Context::new();
            merge_assets_with(
                &mut context,
                &[],
                &scripts(&lightbox),
                Some(&tiles),
                &versioned,
            );
            assert_eq!(
                list(&context, "display_behaviours"),
                ["/static/js/behaviours/lightbox.js?v=1"]
            );
            assert_eq!(
                list(&context, "page_stylesheets"),
                ["/static/css/lightbox.css?v=1"]
            );
            assert!(context.get("map_tiles").is_none());
            axum::response::Response::new(axum::body::Body::empty())
        })
        .await;
        assert!(
            response
                .extensions()
                .get::<crate::middleware::security_headers::MapPolicy>()
                .is_none()
        );
    }

    /// Maps off for the install: the map module is not attached (the list of
    /// places and their menus stays, as without script), and the page is no
    /// map page.
    #[tokio::test]
    async fn with_maps_off_a_map_page_attaches_no_map() {
        use crate::display::behaviour::{Behaviour, scripts};
        let map: std::collections::BTreeSet<_> = [Behaviour::Map].into_iter().collect();
        let response = crate::middleware::security_headers::scope_map_page(async {
            let mut context = tera::Context::new();
            merge_assets_with(&mut context, &[], &scripts(&map), None, &versioned);
            assert_eq!(
                list(&context, "display_behaviours"),
                ["/static/js/behaviours/open-in-maps.js?v=1"]
            );
            assert!(context.get("page_stylesheets").is_none());
            assert!(context.get("map_tiles").is_none());
            axum::response::Response::new(axum::body::Body::empty())
        })
        .await;
        assert!(
            response
                .extensions()
                .get::<crate::middleware::security_headers::MapPolicy>()
                .is_none()
        );
    }

    /// Site settings that could not be read refuse every AI feature; read
    /// settings with no switch row allow them.
    #[test]
    fn unread_site_settings_refuse_every_ai_feature() {
        use crate::services::ai_switch::SitePolicy;
        assert!(
            SitePolicy::from_shown(None).is_none(),
            "unread settings give no policy, which refuses everything"
        );
        let read = std::collections::HashMap::new();
        assert!(SitePolicy::from_shown(Some(&read)).is_some());
    }

    #[test]
    fn only_a_path_on_this_site_is_a_landing() {
        assert!(is_local_path("/about"));
        assert!(is_local_path("/es/about"));
        assert!(is_local_path("/"));
        assert!(!is_local_path("//evil.example/x"));
        assert!(!is_local_path("/\\evil.example"));
        assert!(!is_local_path("https://evil.example"));
        assert!(!is_local_path(""));
    }

    #[test]
    fn a_path_has_a_parent_for_every_segment_but_its_last() {
        assert_eq!(
            parent_paths("/blog/2026/post"),
            vec!["/blog".to_string(), "/blog/2026".to_string()]
        );
        assert_eq!(parent_paths("/learn/part-1"), vec!["/learn".to_string()]);
        assert!(parent_paths("/news").is_empty());
        assert!(parent_paths("/").is_empty());
        assert_eq!(parent_paths("/a//b/"), vec!["/a".to_string()]);
    }

    #[test]
    fn a_blank_temperature_is_unset_and_a_number_is_clamped() {
        assert_eq!(parse_optional_temperature(""), Ok(None));
        assert_eq!(parse_optional_temperature("   "), Ok(None));
        assert_eq!(parse_optional_temperature("0.3"), Ok(Some(0.3)));
        assert_eq!(parse_optional_temperature("7"), Ok(Some(2.0)));
        assert_eq!(parse_optional_temperature("-1"), Ok(Some(0.0)));
        assert!(parse_optional_temperature("NaN").is_err());
        assert!(parse_optional_temperature("inf").is_err());
        assert!(parse_optional_temperature("warm").is_err());
    }

    #[test]
    fn test_html_escape_special_chars() {
        assert_eq!(
            html_escape("<script>alert('xss')</script>"),
            "&lt;script&gt;alert(&#x27;xss&#x27;)&lt;/script&gt;"
        );
    }

    #[test]
    fn display_name_length_counts_characters_not_bytes() {
        // 128 copies of 'e' with an acute accent: 256 UTF-8 bytes but 128
        // characters, well under the 255 character limit `VARCHAR(255)`
        // itself counts in.
        let name: String = std::iter::repeat_n('\u{e9}', 128).collect();
        assert_eq!(validate_display_name(&name), Ok(()));
        let too_long: String = std::iter::repeat_n('\u{e9}', 256).collect();
        assert!(validate_display_name(&too_long).is_err());
    }

    fn headers_with_content_type(value: &str) -> axum::http::HeaderMap {
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(
            axum::http::header::CONTENT_TYPE,
            axum::http::HeaderValue::from_str(value).unwrap(),
        );
        headers
    }

    #[test]
    fn a_form_content_type_is_recognized_with_or_without_parameters() {
        assert!(is_form_urlencoded(&headers_with_content_type(
            "application/x-www-form-urlencoded"
        )));
        // A browser is entitled to add a charset, and does.
        assert!(is_form_urlencoded(&headers_with_content_type(
            "application/x-www-form-urlencoded; charset=UTF-8"
        )));
        // Case is not significant in a media type.
        assert!(is_form_urlencoded(&headers_with_content_type(
            "Application/X-WWW-Form-Urlencoded"
        )));
    }

    #[test]
    fn anything_else_is_not_a_form() {
        assert!(!is_form_urlencoded(&headers_with_content_type(
            "application/json"
        )));
        assert!(!is_form_urlencoded(&headers_with_content_type(
            "multipart/form-data; boundary=x"
        )));
        // No content type at all: a body of unknown shape is not scanned.
        assert!(!is_form_urlencoded(&axum::http::HeaderMap::new()));
    }

    #[test]
    fn a_form_field_is_read_and_percent_decoded() {
        assert_eq!(
            single_form_field("_token=abc123&message=hi", "_token").as_deref(),
            Some("abc123")
        );
        // Order does not matter, and `+` and `%xx` decode as a form encodes them.
        assert_eq!(
            single_form_field("message=hello+world&_token=a%2Fb", "_token").as_deref(),
            Some("a/b")
        );
    }

    #[test]
    fn a_missing_or_empty_field_is_none_or_empty_and_never_a_pass() {
        assert_eq!(single_form_field("message=hi", "_token"), None);
        assert_eq!(single_form_field("", "_token"), None);
        // Present but empty is Some(""), which `verify_csrf_token` refuses. The
        // distinction is kept here so the caller does the refusing.
        assert_eq!(single_form_field("_token=", "_token").as_deref(), Some(""));
    }

    #[test]
    fn a_repeated_field_is_refused_rather_than_resolved() {
        assert_eq!(single_form_field("_token=a&_token=b", "_token"), None);
        assert_eq!(
            single_form_field("_token=a&message=hi&_token=a", "_token"),
            None
        );
    }

    #[test]
    fn test_html_escape_ampersand() {
        assert_eq!(html_escape("a & b"), "a &amp; b");
    }

    #[test]
    fn test_html_escape_quotes() {
        assert_eq!(html_escape(r#"say "hello""#), "say &quot;hello&quot;");
    }

    #[test]
    fn test_html_escape_plain_text() {
        assert_eq!(html_escape("hello world"), "hello world");
    }

    #[test]
    fn test_html_escape_empty() {
        assert_eq!(html_escape(""), "");
    }

    #[test]
    fn test_is_valid_email_valid() {
        assert!(is_valid_email("user@example.com"));
        assert!(is_valid_email("user@sub.domain.co.uk"));
        assert!(is_valid_email("a@b.c"));
        assert!(is_valid_email("user+tag@example.com"));
    }

    #[test]
    fn test_is_valid_email_invalid() {
        assert!(!is_valid_email(""));
        assert!(!is_valid_email("user"));
        assert!(!is_valid_email("@."));
        assert!(!is_valid_email(".@"));
        assert!(!is_valid_email("user@"));
        assert!(!is_valid_email("@domain.com"));
        assert!(!is_valid_email("user@domain"));
        assert!(!is_valid_email("user@.com"));
        assert!(!is_valid_email("user@domain."));
        assert!(!is_valid_email("user@domain..com"));
    }

    #[test]
    fn test_is_valid_timezone_valid() {
        assert!(is_valid_timezone("UTC"));
        assert!(is_valid_timezone("America/New_York"));
        assert!(is_valid_timezone("Europe/London"));
        assert!(is_valid_timezone("Etc/GMT+5"));
        assert!(is_valid_timezone("US/Eastern"));
    }

    #[test]
    fn test_is_valid_timezone_invalid() {
        assert!(!is_valid_timezone(""));
        assert!(!is_valid_timezone("America/New York"));
        assert!(!is_valid_timezone("<script>"));
        assert!(!is_valid_timezone("a".repeat(65).as_str()));
    }

    #[test]
    fn test_validate_username_valid() {
        assert!(validate_username("ab").is_ok());
        assert!(validate_username("user_name").is_ok());
        assert!(validate_username("user-name").is_ok());
        assert!(validate_username("user.name").is_ok());
        assert!(validate_username("Admin123").is_ok());
    }

    #[test]
    fn test_validate_username_invalid() {
        assert!(validate_username("").is_err());
        assert!(validate_username("a").is_err());
        assert!(validate_username("a".repeat(61).as_str()).is_err());
        assert!(validate_username("user name").is_err());
        assert!(validate_username("user@name").is_err());
        assert!(validate_username("user<script>").is_err());
    }

    #[test]
    fn test_is_valid_slug_valid() {
        assert!(is_valid_slug("rust"));
        assert!(is_valid_slug("ai-data"));
        assert!(is_valid_slug("123"));
        assert!(is_valid_slug("a"));
        assert!(is_valid_slug("web-3-tools"));
        assert!(is_valid_slug(&"a".repeat(128)));
    }

    #[test]
    fn test_is_valid_slug_invalid() {
        assert!(!is_valid_slug(""));
        assert!(!is_valid_slug("-starts-with-dash"));
        assert!(!is_valid_slug("UPPERCASE"));
        assert!(!is_valid_slug("has spaces"));
        assert!(!is_valid_slug("under_score"));
        assert!(!is_valid_slug("special!char"));
        assert!(!is_valid_slug("Capitalized"));
        assert!(!is_valid_slug(&"a".repeat(129)));
    }

    // --- is_valid_machine_name tests ---

    #[test]
    fn valid_machine_name_accepts_alphanumeric_underscore() {
        assert!(is_valid_machine_name("my_plugin_name"));
        assert!(is_valid_machine_name("trovato_blog"));
        assert!(is_valid_machine_name("a"));
        assert!(is_valid_machine_name("abc123"));
        assert!(is_valid_machine_name("field_1_value"));
    }

    #[test]
    fn valid_machine_name_rejects_special_chars() {
        assert!(!is_valid_machine_name("my-plugin"));
        assert!(!is_valid_machine_name("my plugin"));
        assert!(!is_valid_machine_name("../traversal"));
        assert!(!is_valid_machine_name(""));
    }

    #[test]
    fn valid_machine_name_rejects_leading_digit() {
        assert!(!is_valid_machine_name("1field"));
        assert!(!is_valid_machine_name("9_start"));
    }

    #[test]
    fn valid_machine_name_rejects_leading_underscore() {
        assert!(!is_valid_machine_name("_private"));
    }

    #[test]
    fn valid_machine_name_rejects_uppercase() {
        assert!(!is_valid_machine_name("MyPlugin"));
        assert!(!is_valid_machine_name("ALLCAPS"));
        assert!(!is_valid_machine_name("mixedCase"));
    }

    // --- build_hreflang_links tests ---

    fn translation(language: &str, path: &str) -> TranslationLink {
        TranslationLink {
            language: language.to_string(),
            path: path.to_string(),
        }
    }

    #[test]
    fn hreflang_links_default_language_unprefixed() {
        let links = build_hreflang_links(
            &[translation("en", "/about"), translation("fr", "/fr/about")],
            "en",
        );
        // en (default) is the unprefixed address
        assert_eq!(links[0]["lang"], "en");
        assert_eq!(links[0]["href"], "/about");
        // fr carries its prefix
        assert_eq!(links[1]["lang"], "fr");
        assert_eq!(links[1]["href"], "/fr/about");
        // x-default points at the default language
        assert_eq!(links[2]["lang"], "x-default");
        assert_eq!(links[2]["href"], "/about");
    }

    #[test]
    fn hreflang_links_single_language() {
        let links = build_hreflang_links(&[translation("en", "/")], "en");
        assert_eq!(links.len(), 2); // en + x-default
        assert_eq!(links[0]["lang"], "en");
        assert_eq!(links[0]["href"], "/");
        assert_eq!(links[1]["lang"], "x-default");
        assert_eq!(links[1]["href"], "/");
    }

    #[test]
    fn hreflang_links_name_only_the_languages_the_page_exists_in() {
        // The site may know four languages; this page is written in three, and a
        // tag for the fourth would point a crawler at a 404.
        let links = build_hreflang_links(
            &[
                translation("en", "/contact"),
                translation("fr", "/fr/contact"),
                translation("de", "/de/contact"),
            ],
            "en",
        );
        assert_eq!(links.len(), 4); // 3 languages + x-default
        assert_eq!(links[1]["href"], "/fr/contact");
        assert_eq!(links[2]["href"], "/de/contact");
    }

    #[test]
    fn a_page_with_nothing_to_offer_gets_no_tags() {
        assert!(build_hreflang_links(&[], "en").is_empty());
    }

    #[test]
    fn x_default_falls_back_when_there_is_no_default_language_version() {
        let links = build_hreflang_links(&[translation("fr", "/fr/about")], "en");
        assert_eq!(links.last().unwrap()["lang"], "x-default");
        assert_eq!(links.last().unwrap()["href"], "/fr/about");
    }

    // --- permissions_or_deny_all: the chosen failure policy ---
    //
    // `admin_user_context` now loads from the database, so what it produces is
    // pinned in `tests/user_context_test.rs` against a real user and role.

    #[test]
    fn permission_load_success_passes_the_set_through_untouched() {
        let metrics = crate::metrics::Metrics::new();
        let loaded: HashSet<String> = ["access content".to_string()].into_iter().collect();

        let permissions = permissions_or_deny_all(Ok(loaded), &metrics, Uuid::now_v7());

        assert!(permissions.contains("access content"));
        assert_eq!(metrics.permission_load_failures.get(), 0);
    }

    #[test]
    fn permission_load_failure_denies_all_and_is_counted() {
        let metrics = crate::metrics::Metrics::new();

        let permissions = permissions_or_deny_all(
            Err(anyhow::anyhow!("connection closed")),
            &metrics,
            Uuid::now_v7(),
        );

        // Deny-all, not grant-all: the degraded request is safe.
        assert!(permissions.is_empty());
        // And it is observable, which is the whole point — an empty permission
        // set is otherwise indistinguishable from a working permission model.
        assert_eq!(metrics.permission_load_failures.get(), 1);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod page_id_tests {
    use super::PageId;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use axum::routing::get;
    use uuid::Uuid;

    async fn status_of(router: axum::Router, path: &str) -> StatusCode {
        tower::ServiceExt::oneshot(router, Request::get(path).body(Body::empty()).unwrap())
            .await
            .unwrap()
            .status()
    }

    /// A segment that does not parse is a page that does not exist; one
    /// that parses reaches the handler.
    #[tokio::test]
    async fn a_segment_that_does_not_parse_is_not_found() {
        let router = axum::Router::new().route(
            "/page/{id}",
            get(|PageId(_): PageId<Uuid>| async { "found" }),
        );
        assert_eq!(
            status_of(router.clone(), "/page/99").await,
            StatusCode::NOT_FOUND
        );
        let valid = format!("/page/{}", Uuid::nil());
        assert_eq!(status_of(router, &valid).await, StatusCode::OK);
    }

    /// A route whose captures do not match the extractor keeps `Path`'s
    /// `500`, so the mistake is not answered as a missing page.
    #[tokio::test]
    async fn a_route_without_the_captures_keeps_its_server_error() {
        let router = axum::Router::new().route(
            "/page/{id}",
            get(|PageId(_): PageId<(Uuid, Uuid)>| async { "found" }),
        );
        let valid = format!("/page/{}", Uuid::nil());
        assert_eq!(
            status_of(router, &valid).await,
            StatusCode::INTERNAL_SERVER_ERROR
        );
    }
}
