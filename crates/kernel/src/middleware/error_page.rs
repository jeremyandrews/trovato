//! One error page: the outer layer every kernel error response passes through.
//!
//! A handler, a helper or [`AppError`] says *that* a response is an error by
//! attaching an [`ErrorPage`] marker to it: the status and a message safe to
//! show. It does not decide what the error looks like. [`render_error_pages`]
//! does, once, from what the caller asked for:
//!
//! - a caller whose `Accept` names `text/html` (a browser) gets the site's
//!   themed `error.html`, with `error--{status}.html` tried first, inside the
//!   normal page wrapper (`page--admin.html` on an admin path), and a link to
//!   `/` or `/admin`. Nobody signed in (`401`) is shown the same page as
//!   `403` "Access denied", with the login form on it carrying the page asked
//!   for as its destination: the HTML half of the refusal rule;
//! - every other caller gets the [`AppError`] JSON body.
//!
//! Status codes and other headers are kept. A response that is already JSON
//! keeps its body for a JSON caller.
//!
//! Axum's own refusals (a body that does not parse, a method not allowed, a
//! wrong content type) carry no marker; they are plain text or empty. An
//! error response that is plain text or empty and carries no marker is treated
//! as one, with its text as the message, so it takes the same two forms. A
//! plugin's own response body is marked [`PluginBody`] and left alone.
//!
//! If the themed page cannot be rendered (the theme itself is what failed),
//! [`fallback_page`] is the one built-in page that remains.

use axum::body::{Body, to_bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::Response;
use tower_sessions::Session;

use crate::error::AppError;
use crate::state::AppState;

/// The marker that makes a response an error page.
///
/// Attached by the four page helpers in `routes::helpers`, by
/// [`AppError`]'s `IntoResponse`, and by [`render_error_pages`] itself for an
/// unmarked plain-text error. `message` is shown to the caller.
#[derive(Debug, Clone)]
pub struct ErrorPage {
    /// The status the error answers with.
    pub status: StatusCode,
    /// A message safe to show the caller.
    pub message: String,
}

/// The message of an [`ErrorPage`] as an interface sentence with placeholders,
/// for a marker whose `message` was filled in English with values
/// (`AppError::RateLimited`'s "Retry after 60s."): the themed page translates
/// `source` into the page's language and fills it from `args`, where the
/// message alone could only be shown as written.
#[derive(Debug, Clone)]
pub struct ErrorPageText {
    /// The English sentence, the msgid, with `{name}` placeholders.
    pub source: &'static str,
    /// The value of each placeholder: data, never looked up.
    pub args: Vec<(String, String)>,
}

/// Marks a response whose body a plugin wrote, which this layer never rewrites.
#[derive(Debug, Clone, Copy)]
pub struct PluginBody;

/// Attach an [`ErrorPage`] marker to `response`, keeping its status.
pub fn mark(mut response: Response, message: impl Into<String>) -> Response {
    let status = response.status();
    response.extensions_mut().insert(ErrorPage {
        status,
        message: message.into(),
    });
    response
}

/// The error-page layer. See the module documentation.
pub async fn render_error_pages(
    State(state): State<AppState>,
    session: Session,
    request: Request,
    next: Next,
) -> Response {
    let wants_html = accepts_html(request.headers());
    // What negotiating the language of a request refused before
    // `negotiate_language` saw it needs (`record_language_of_refused`).
    let asked = wants_html.then(|| (request.uri().clone(), request.headers().clone()));
    let path = request.uri().path().to_string();
    // Where the login form on an access-denied page sends the visitor once
    // they are signed in: the page they asked for, query and all. Only a GET
    // is a page to return to; a refused POST has nothing to replay.
    let destination = (request.method() == axum::http::Method::GET)
        .then(|| {
            request
                .uri()
                .path_and_query()
                .map(|pq| pq.as_str().to_string())
        })
        .flatten();

    let response = next.run(request).await;
    if !response.status().is_client_error() && !response.status().is_server_error() {
        return response;
    }
    if response.extensions().get::<PluginBody>().is_some()
        || response
            .extensions()
            .get::<crate::services::ai_switch::AiDisabled>()
            .is_some()
    {
        return response;
    }

    let (marker, response) = match response.extensions().get::<ErrorPage>().cloned() {
        Some(marker) => (marker, response),
        None => match unmarked_error(response).await {
            Ok(found) => found,
            Err(untouched) => return untouched,
        },
    };

    if wants_html {
        // Nobody signed in is refused as a page that needs a sign in should
        // refuse them: `403` "Access denied", with the login form on the page.
        // It was a redirect to `/user/login`, which lost the page asked for and
        // answered a crawler or an old link `200`.
        let page_text = response.extensions().get::<ErrorPageText>().cloned();
        let (response, marker, page_text) = if marker.status == StatusCode::UNAUTHORIZED {
            let (mut parts, body) = response.into_parts();
            parts.status = StatusCode::FORBIDDEN;
            parts.headers.remove(header::WWW_AUTHENTICATE);
            let marker = ErrorPage {
                status: StatusCode::FORBIDDEN,
                message: crate::routes::helpers::LOGIN_REQUIRED_MESSAGE.to_string(),
            };
            (Response::from_parts(parts, body), marker, None)
        } else {
            (response, marker, page_text)
        };
        // A refusal from a layer outside language negotiation (the rate
        // limit, maintenance) has no language recorded: choose it the same
        // way, so the page is in the language of every other page there.
        if let Some((uri, headers)) = &asked {
            crate::middleware::language::record_language_of_refused(&state, &session, uri, headers)
                .await;
        }
        let html = themed_page(
            &state,
            &session,
            &path,
            destination.as_deref(),
            &marker,
            page_text.as_ref(),
        )
        .await
        .unwrap_or_else(|| {
            fallback_page(
                &marker,
                home_for(&path),
                &state.theme().asset_address(STYLESHEET),
            )
        });
        return replace_body(response, "text/html; charset=utf-8", html);
    }

    if is_json(response.headers()) {
        return response;
    }
    let body = serde_json::to_string(&AppError::with_status(marker.status, &marker.message).body())
        .unwrap_or_default();
    replace_body(response, "application/json", body)
}

/// Whether the caller asked for HTML: a browser names `text/html` in `Accept`.
/// `*/*` alone (curl, `fetch` by default) is not a request for a page.
fn accepts_html(headers: &HeaderMap) -> bool {
    headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|accept| accept.contains("text/html"))
}

fn is_json(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.starts_with("application/json"))
}

/// An error response nobody marked: plain text or empty becomes a marker with
/// its text as the message; anything else (a JSON or HTML body someone wrote
/// on purpose) is handed back untouched.
async fn unmarked_error(response: Response) -> Result<(ErrorPage, Response), Response> {
    let content_type = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let plain = match content_type.as_deref() {
        None => true,
        Some(ct) => ct.starts_with("text/plain"),
    };
    if !plain {
        return Err(response);
    }
    let (parts, body) = response.into_parts();
    let bytes = to_bytes(body, 64 * 1024).await.unwrap_or_default();
    let text = String::from_utf8_lossy(&bytes).trim().to_string();
    let message = if text.is_empty() {
        parts
            .status
            .canonical_reason()
            .unwrap_or("Error")
            .to_string()
    } else {
        text
    };
    let marker = ErrorPage {
        status: parts.status,
        message,
    };
    Ok((marker, Response::from_parts(parts, Body::empty())))
}

/// `response` with a new body and content type; status and every other header
/// (`Retry-After`, `WWW-Authenticate`, `Set-Cookie`) kept.
fn replace_body(response: Response, content_type: &'static str, body: String) -> Response {
    let (mut parts, _) = response.into_parts();
    parts.headers.remove(header::CONTENT_LENGTH);
    parts
        .headers
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    Response::from_parts(parts, Body::from(body))
}

/// Where an error page sends a person: the admin dashboard from an admin path,
/// the front page from everywhere else.
fn home_for(path: &str) -> (&'static str, &'static str) {
    if crate::theme::ThemeEngine::is_admin_path(path) {
        ("/admin", "Return to the administration")
    } else {
        ("/", "Go to the home page")
    }
}

/// The page's heading for a status.
fn title_for(status: StatusCode) -> &'static str {
    match status.as_u16() {
        400 => "That request could not be used",
        403 => "Access denied",
        404 => "Page not found",
        405 => "That is not allowed here",
        409 => "That conflicts with something else",
        413 => "That is too large",
        429 => "Too many requests",
        s if s >= 500 => "Something went wrong",
        _ => status.canonical_reason().unwrap_or("Error"),
    }
}

/// The error page in the site's theme, or `None` when the theme cannot render
/// it.
async fn themed_page(
    state: &AppState,
    session: &Session,
    path: &str,
    destination: Option<&str>,
    marker: &ErrorPage,
    page_text: Option<&ErrorPageText>,
) -> Option<String> {
    let viewer = crate::routes::helpers::get_user_context(session, state).await;
    let (home, home_label) = home_for(path);
    let title = title_for(marker.status);

    let mut context = tera::Context::new();
    context.insert("status", &marker.status.as_u16());
    context.insert("home", home);
    // An access-denied page offers nobody signed in the login form, posting to
    // `/user/login` with the page they asked for as its destination.
    // The form is the login page's own (`user_login`), built through the
    // forms pipeline, so the one route that takes it checks it the one way.
    if marker.status == StatusCode::FORBIDDEN && !viewer.authenticated {
        let mut form = crate::routes::auth::build_login_form(destination);
        form = form
            .attribute("class", "error-page__login login-form")
            .element("op", crate::form::FormElement::submit("Log in").weight(100));
        form.elements.remove("remember_me");
        match crate::routes::admin_form::render_as(state, session, &viewer, form, &[]).await {
            Ok(html) => context.insert("login_form", &html),
            Err(_) => tracing::warn!("the access-denied page's login form could not be built"),
        }
    }
    let admin_path = crate::theme::ThemeEngine::is_admin_path(path);
    context.insert("admin_path", &admin_path);
    // A page that was not found offers the site search, outside the admin:
    // the search form, through the forms pipeline (a GET form, so building
    // it saves nothing).
    if marker.status == StatusCode::NOT_FOUND && !admin_path {
        let form = crate::routes::search::search_form(
            crate::form::FormElement::input("search").title("Search this site"),
        )
        .attribute("class", "error-page__search")
        .attribute("role", "search");
        match crate::routes::admin_form::render_as(state, session, &viewer, form, &[]).await {
            Ok(html) => context.insert("search_form", &html),
            Err(_) => tracing::warn!("the page-not-found page's search form could not be built"),
        }
    }
    crate::routes::helpers::inject_site_context_for(state, session, &viewer, &mut context, path)
        .await;
    let shell = if admin_path {
        Some(crate::routes::admin_nav::insert_context(state, &viewer, path, &mut context).await)
    } else {
        None
    };

    // The heading, the message and the link in the page's language: the
    // viewer's admin language on an admin path, the request's elsewhere. A
    // message is its English source, so one a handler assembled with
    // `format!` has no translation and shows as written.
    let lang = match &shell {
        Some(shell) => shell.lang.clone(),
        None => crate::i18n::current_language().unwrap_or_else(|| state.default_language()),
    };
    let text = |source: &str| {
        crate::i18n::translate(
            state.locale().map(|l| l.as_ref()),
            &lang,
            &crate::i18n::Message::new(source),
            &[],
        )
    };
    let title = text(title);
    context.insert("error_title", &title);
    context.insert(
        "message",
        &match page_text {
            Some(page_text) => crate::i18n::translate(
                state.locale().map(|l| l.as_ref()),
                &lang,
                &crate::i18n::Message::new(page_text.source),
                &page_text.args,
            ),
            // A bare error's only text is HTTP's reason phrase ("Not
            // Found"), which is no interface string a catalog holds: the
            // page's heading says it, in the page's language.
            None if marker.message == title_for(marker.status)
                || marker.status.canonical_reason() == Some(marker.message.as_str()) =>
            {
                title.clone()
            }
            None => text(&marker.message),
        },
    );
    context.insert("home_label", &text(home_label));

    let specific = format!("error--{}", marker.status.as_u16());
    let theme = state.theme();
    let template = theme.resolve_template(&[specific.as_str(), "error"])?;
    // On an admin path, in the viewer's admin language, with the heading
    // copied into the title (`AdminShell::render`).
    let in_shell = |f: &mut dyn FnMut() -> anyhow::Result<String>| -> anyhow::Result<String> {
        match &shell {
            Some(shell) => shell
                .scope(f)
                .map(|html| crate::routes::admin_nav::finish_page(&html)),
            None => f(),
        }
    };
    let content = match in_shell(&mut || Ok(theme.tera().render(&template, &context)?)) {
        Ok(html) => html,
        Err(e) => {
            tracing::error!(error = %e, template = %template, "failed to render the error page");
            return None;
        }
    };
    match in_shell(&mut || theme.render_page(path, &title, &content, &mut context.clone())) {
        Ok(html) => Some(html),
        Err(e) => {
            tracing::error!(error = %e, "failed to render the error page wrapper");
            None
        }
    }
}

/// The sheet [`fallback_page`] links.
pub const STYLESHEET: &str = "/static/css/base.css";

/// The one built-in error page, for when the theme itself cannot render,
/// linking `stylesheet` ([`STYLESHEET`], with its version where the caller
/// has the server's state).
pub fn fallback_page(
    marker: &ErrorPage,
    (home, home_label): (&str, &str),
    stylesheet: &str,
) -> String {
    let title = title_for(marker.status);
    format!(
        r#"<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8"><title>{title}</title>
<link rel="stylesheet" href="{stylesheet}"></head>
<body>
<main class="error-fallback">
<h1>{title}</h1>
<p>{message}</p>
<p><a href="{home}">{home_label}</a></p>
</main>
</body></html>"#,
        message = crate::routes::helpers::html_escape(&marker.message),
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn only_a_browser_accept_asks_for_html() {
        let mut headers = HeaderMap::new();
        assert!(!accepts_html(&headers));
        headers.insert(header::ACCEPT, HeaderValue::from_static("*/*"));
        assert!(!accepts_html(&headers));
        headers.insert(
            header::ACCEPT,
            HeaderValue::from_static("text/html,application/xhtml+xml,*/*;q=0.8"),
        );
        assert!(accepts_html(&headers));
    }

    #[test]
    fn the_fallback_links_home_and_never_to_script() {
        let marker = ErrorPage {
            status: StatusCode::NOT_FOUND,
            message: "<b>gone</b>".to_string(),
        };
        let page = fallback_page(&marker, home_for("/admin/content"), STYLESHEET);
        assert!(page.contains(r#"href="/admin""#), "{page}");
        assert!(!page.contains("javascript:"), "{page}");
        assert!(page.contains(r#"class="error-fallback""#), "{page}");
        assert!(page.contains("/static/css/base.css"), "{page}");
        assert!(!page.contains("style="), "{page}");
        assert!(
            page.contains("&lt;b&gt;gone"),
            "the message is escaped: {page}"
        );
        let page = fallback_page(&marker, home_for("/blog/x"), STYLESHEET);
        assert!(page.contains(r#"href="/""#), "{page}");
    }
}
