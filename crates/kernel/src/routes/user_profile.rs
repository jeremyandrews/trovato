//! Account pages: a user's public profile, and "My account" (B156).
//!
//! `/user/{id}` and `/users/{name}` show an account to whoever holds `access
//! user profiles` (or `administer users`), and to its own owner: the name as
//! the page title and "Member for", the History a Drupal account page has.
//! `/user` is the signed-in user's own page; the edit form stays at
//! `/user/profile`, linked from it as a tab.
//!
//! A viewer without the permission is refused before the answer can depend on
//! the account, so that refusal never tells an account apart from no account.
//! A blocked account
//! answers `403`, not `404`, to everyone but its owner and an administrator of
//! users: the login form (destination the requested page) to nobody signed in,
//! the plain access denied page to a signed in viewer. This is parity with
//! sites migrated from systems that answered `403` for a blocked account, and
//! it deliberately lets a viewer who may read profiles tell a blocked account
//! from a missing one, which still answers `404`.

use std::collections::HashSet;

use crate::routes::routing::get;
use axum::extract::{Path, RawQuery, State};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::{Extension, Router};
use tower_sessions::Session;

use crate::content::kind::PROFILE_TYPE;
use crate::display::load::Rendered;
use crate::middleware::RequestedPath;
use crate::middleware::language::ResolvedLanguage;
use crate::models::User;
use crate::state::AppState;
use crate::tap::UserContext;

use super::helpers::{
    get_user_context, inject_site_context, render_forbidden, render_login_required,
    render_not_found, render_server_error,
};

/// The permission that lets a visitor read other users' profiles.
pub const ACCESS_USER_PROFILES: &str = "access user profiles";

/// How a visitor asked for an account page: what its live page builder blocks,
/// if its fields hold any, are told of it ([`super::live_blocks::LivePage`]).
struct Asked<'a> {
    path: &'a str,
    query: Option<&'a str>,
    failed: Option<&'a super::live_blocks::FailedBlock<'a>>,
}

impl<'a> Asked<'a> {
    fn of(requested: &'a Option<Extension<RequestedPath>>, query: &'a RawQuery) -> Self {
        Self {
            path: requested
                .as_ref()
                .map_or("/user", |Extension(RequestedPath(path))| path),
            query: query.0.as_deref(),
            failed: None,
        }
    }
}

/// The page of the account `id` again, for the visitor of `session`, with the
/// live block form they sent from it that failed its checks: the page as they
/// see it now, or the answer it gives one who may not.
pub(super) async fn page_again(
    state: &AppState,
    session: &Session,
    language: &str,
    id: uuid::Uuid,
    path: &str,
    query: Option<&str>,
    failed: &super::live_blocks::FailedBlock<'_>,
) -> Response {
    let viewer = get_user_context(session, state).await;
    if let Err(refusal) = may_read_profiles(&viewer, Some(id)) {
        return refusal;
    }
    let target = state.users().find_by_id(id).await.ok().flatten();
    let asked = Asked {
        path,
        query,
        failed: Some(failed),
    };
    show(state, session, &viewer, target, language, &asked).await
}

/// GET /user: the signed-in user's own account page; the login form for
/// nobody, as Drupal's `/user` is.
async fn my_account(
    State(state): State<AppState>,
    session: Session,
    Extension(language): Extension<ResolvedLanguage>,
    requested: Option<Extension<RequestedPath>>,
    query: RawQuery,
) -> Response {
    match super::helpers::session_user(&state, &session).await {
        Some(me) => {
            let viewer = get_user_context(&session, &state).await;
            let asked = Asked::of(&requested, &query);
            render_account(&state, &session, &viewer, &me, &language.0, &asked).await
        }
        None => Redirect::to("/user/login").into_response(),
    }
}

/// GET /user/{id}: an account by its id.
async fn profile_by_id(
    State(state): State<AppState>,
    session: Session,
    Extension(language): Extension<ResolvedLanguage>,
    requested: Option<Extension<RequestedPath>>,
    query: RawQuery,
    Path(id): Path<String>,
) -> Response {
    let viewer = get_user_context(&session, &state).await;
    let Ok(id) = uuid::Uuid::parse_str(&id) else {
        return render_not_found();
    };
    if let Err(refusal) = may_read_profiles(&viewer, Some(id)) {
        return refusal;
    }
    let target = state.users().find_by_id(id).await.ok().flatten();
    let asked = Asked::of(&requested, &query);
    show(&state, &session, &viewer, target, &language.0, &asked).await
}

/// GET /users/{name}: an account by its name, Drupal's `users/[user:name]`.
async fn profile_by_name(
    State(state): State<AppState>,
    session: Session,
    Extension(language): Extension<ResolvedLanguage>,
    requested: Option<Extension<RequestedPath>>,
    query: RawQuery,
    Path(name): Path<String>,
) -> Response {
    let viewer = get_user_context(&session, &state).await;
    let target = state.users().find_by_name(&name).await.ok().flatten();
    // The permission is asked before the answer can depend on the account: a
    // viewer without it is refused whether or not the name exists.
    let own = target.as_ref().is_some_and(|t| viewer.is_author(t.id));
    if !own && let Err(refusal) = may_read_profiles(&viewer, None) {
        return refusal;
    }
    let asked = Asked::of(&requested, &query);
    show(&state, &session, &viewer, target, &language.0, &asked).await
}

/// Whether `viewer` may read profiles at all (their own always).
#[allow(clippy::result_large_err)]
fn may_read_profiles(viewer: &UserContext, target: Option<uuid::Uuid>) -> Result<(), Response> {
    if target.is_some_and(|t| viewer.is_author(t))
        || viewer.is_network_admin()
        || viewer.has_permission(ACCESS_USER_PROFILES)
        || viewer.has_permission("administer users")
    {
        Ok(())
    } else {
        Err(refuse(viewer))
    }
}

/// The refusal for `viewer`: the login form to nobody signed in, else a `403`.
fn refuse(viewer: &UserContext) -> Response {
    if viewer.authenticated {
        render_forbidden("You are not authorized to access this page.")
    } else {
        render_login_required()
    }
}

/// Whether `/user/{id}` shows `viewer` the account `id`: they may read
/// profiles, and the account is there, a person's, and not blocked (its owner
/// and an administrator of users read a blocked one). What another address
/// asks before it sends the viewer there.
pub(crate) async fn opens_for(state: &AppState, viewer: &UserContext, id: uuid::Uuid) -> bool {
    if may_read_profiles(viewer, Some(id)).is_err() {
        return false;
    }
    let target = state.users().find_by_id(id).await.ok().flatten();
    target.is_some_and(|t| !t.is_service() && may_open(viewer, &t))
}

/// Whether a viewer who may read profiles reads this account's: a blocked one
/// only as its owner or an administrator of users.
fn may_open(viewer: &UserContext, target: &User) -> bool {
    target.is_active() || viewer.is_author(target.id) || viewer.can("administer users")
}

/// The page for `target`, or 404 when there is none this viewer may see.
async fn show(
    state: &AppState,
    session: &Session,
    viewer: &UserContext,
    target: Option<User>,
    language: &str,
    asked: &Asked<'_>,
) -> Response {
    let Some(target) = target.filter(|t| !t.is_service()) else {
        return render_not_found();
    };
    if !may_open(viewer, &target) {
        return refuse(viewer);
    }
    render_account(state, session, viewer, &target, language, asked).await
}

/// What `target`'s profile says to `viewer`, through the type's `full` lens; `None`
/// when it says nothing to them.
///
/// Which fields those can be is known without a statement. So where a site opened none
/// to the viewer, and where the person has only the kernel's own, which are on no page,
/// nothing is read.
async fn rendered_profile(
    state: &AppState,
    session: &Session,
    viewer: &UserContext,
    target: &User,
    language: &str,
    asked: &Asked<'_>,
) -> Option<(String, Rendered)> {
    let mut definitions = state.content_types().get(PROFILE_TYPE)?.fields;
    definitions.retain(|f| crate::content::profile_kind::is_told_on_a_page(&f.field_name));
    if definitions.is_empty() {
        return None;
    }
    let shown: Option<HashSet<String>> = if viewer.is_author(target.id) {
        None
    } else {
        state.items().shown_profile_fields(viewer).await
    };
    if let Some(shown) = shown {
        definitions.retain(|f| shown.contains(&f.field_name));
    }
    if definitions.is_empty() {
        return None;
    }

    let id = crate::content::profile_kind::id_of(state.db(), target.id).await;
    let loaded = match id {
        Ok(Some(id)) => state.items().load_for_view(id, viewer).await,
        Ok(None) => Ok(None),
        Err(e) => Err(e),
    };
    let (mut item, outputs) = match loaded {
        Ok(Some(loaded)) => loaded,
        Ok(None) => {
            // Made later, it has something to say: a kept page goes with any item saved.
            crate::edge_cache::tags::record_items();
            return None;
        }
        Err(e) => {
            tracing::warn!(error = %e, user_id = %target.id, "the profile could not be read; the page shows none");
            return None;
        }
    };
    if language != state.default_language() {
        super::helpers::apply_translation_overlay(state.items(), &mut item, language).await;
    }
    // The overlay brings the words of every field there is one of.
    let names: Vec<String> = definitions.iter().map(|f| f.field_name.clone()).collect();
    let allowed = state
        .items()
        .accessible_fields_of(viewer, &item, &names, "view")
        .await;
    if let Some(fields) = item.fields.as_object_mut() {
        fields.retain(|name, _| allowed.contains(name));
    }
    definitions.retain(|f| allowed.contains(&f.field_name));
    if let Some(settled) =
        crate::display::link_targets::settled(state, viewer, &item.fields, &definitions, language)
            .await
    {
        item.fields = settled;
    }
    let page = super::live_blocks::LivePage {
        session,
        shown: super::live_blocks::Shown::Account(target.id),
        path: asked.path,
        query: asked.query,
        stage: None,
        failed: asked.failed,
    };
    let rendered = super::item::render_item_fields(
        state,
        viewer,
        crate::display::load::Request {
            id: Some(item.id),
            item_type: &item.item_type,
            title: &item.title,
            fields: &item.fields,
            definitions: &definitions,
            lens: crate::display::lens::FULL,
            language,
            stage: Some(item.stage_id),
            created: Some(item.created),
            changed: Some(item.changed),
            live: super::live_blocks::LiveMode::Page(&page),
        },
    )
    .await;
    // With what a plugin that names the kind adds, as an item's page shows it.
    let added = outputs.iter().map(|o| state.theme().render_view_output(o));
    let html: String = std::iter::once(rendered.tree.lens.html())
        .chain(added)
        .collect();
    (!html.trim().is_empty()).then_some((html, rendered))
}

/// Give the page what `profile`'s fields need in its head, and its root values.
fn insert_assets(state: &AppState, context: &mut tera::Context, profile: Rendered) {
    let looks: Vec<String> = profile.tree.stylesheets.iter().cloned().collect();
    let behaviours = crate::display::behaviour::scripts(&profile.tree.behaviours);
    for (stylesheets, scripts) in [
        (&profile.stylesheets, &behaviours),
        (&looks, &profile.scripts),
    ] {
        super::helpers::merge_page_assets(
            state.theme(),
            context,
            stylesheets,
            scripts,
            state.runtime().map_tiles.as_ref(),
        );
    }
    if let Some(root) = profile.page_root {
        context.insert("page_root", &root);
    }
}

/// Render the account page for `target` as `viewer` sees it.
async fn render_account(
    state: &AppState,
    session: &Session,
    viewer: &UserContext,
    target: &User,
    language: &str,
    asked: &Asked<'_>,
) -> Response {
    let own = viewer.is_author(target.id);
    let administers = viewer.can("administer users");
    let edit_url = if own {
        Some("/user/profile".to_string())
    } else if administers {
        Some(format!("/admin/people/{}/edit", target.id))
    } else {
        None
    };

    let mut context = tera::Context::new();
    context.insert(
        "account",
        &serde_json::json!({
            "id": target.id,
            "name": target.shown_name(),
            "member_for": member_for(target.created, chrono::Utc::now()),
            "created": target.created.timestamp(),
            "blocked": !target.is_active(),
        }),
    );
    // Boxed: a large future, which most of these pages never run.
    let profile = Box::pin(rendered_profile(
        state, session, viewer, target, language, asked,
    ))
    .await;
    if let Some((html, profile)) = profile {
        context.insert("profile", &html);
        insert_assets(state, &mut context, profile);
    }
    context.insert("own", &own);
    context.insert("edit_url", &edit_url);
    context.insert("view_url", &format!("/user/{}", target.id));
    inject_site_context(
        state,
        session,
        &mut context,
        &format!("/user/{}", target.id),
    )
    .await;

    match state.theme().tera().render("user/view.html", &context) {
        Ok(html) => Html(html).into_response(),
        Err(e) => {
            tracing::error!(error = %e, "failed to render the account page");
            render_server_error("The account page could not be displayed.")
        }
    }
}

/// How long an account has existed, as Drupal's "Member for" says it: the
/// two largest units, "3 years 2 months", "5 days 4 hours", or "1 minute".
pub fn member_for(
    created: chrono::DateTime<chrono::Utc>,
    now: chrono::DateTime<chrono::Utc>,
) -> String {
    let seconds = (now - created).num_seconds().max(0);
    const UNITS: [(&str, &str, i64); 7] = [
        ("year", "years", 365 * 86_400),
        ("month", "months", 30 * 86_400),
        ("week", "weeks", 7 * 86_400),
        ("day", "days", 86_400),
        ("hour", "hours", 3_600),
        ("minute", "minutes", 60),
        ("second", "seconds", 1),
    ];
    let mut left = seconds;
    let mut parts = Vec::new();
    for (one, many, size) in UNITS {
        let count = left / size;
        if count > 0 {
            parts.push(format!("{count} {}", if count == 1 { one } else { many }));
            left -= count * size;
            if parts.len() == 2 {
                break;
            }
        } else if !parts.is_empty() {
            break;
        }
    }
    if parts.is_empty() {
        "0 seconds".to_string()
    } else {
        parts.join(" ")
    }
}

/// The routes this module serves under `/user` (`super::account`).
pub(crate) const ACCOUNT_ROUTES: &[super::account::AccountRoute] = &[
    super::account::AccountRoute {
        path: "/user",
        param: super::account::Param::Any,
        methods: || get(my_account),
    },
    super::account::AccountRoute {
        path: "/user/{id}",
        param: super::account::Param::Uuid,
        methods: || get(profile_by_id),
    },
];

/// The account page routes.
pub fn router() -> Router<AppState> {
    super::account::serve(Router::new(), ACCOUNT_ROUTES)
        .route("/users/{name}", get(profile_by_name))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn member_for_names_the_two_largest_units() {
        let now = chrono::Utc
            .with_ymd_and_hms(2026, 11, 23, 12, 0, 0)
            .unwrap();
        let at = |y, m, d, h| chrono::Utc.with_ymd_and_hms(y, m, d, h, 0, 0).unwrap();
        // No level is skipped: twenty years and some days is "20 years".
        assert_eq!(member_for(at(2006, 11, 23, 12), now), "20 years");
        assert_eq!(member_for(at(2026, 9, 10, 12), now), "2 months 2 weeks");
        assert_eq!(member_for(at(2026, 11, 18, 8), now), "5 days 4 hours");
        assert_eq!(member_for(now, now), "0 seconds");
        assert_eq!(
            member_for(now - chrono::Duration::seconds(61), now),
            "1 minute 1 second"
        );
    }
}
