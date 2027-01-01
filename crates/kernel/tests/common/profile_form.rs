//! The form of `/user/profile`, for `profile_form_test` and `profile_form_refused_test`,
//! through `#[path]`: what it holds, and a post of it.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use axum::http::StatusCode;

use super::common;
use super::profile_site::{Person, ProfileSite, values_of};

pub const PAGE: &str = "/user/profile";
pub const FORM: &str = "user_profile_form";
pub const SAVED: &str = "Profile updated successfully.";

/// What `person`'s account holds of what the form writes.
pub async fn account(site: &ProfileSite, person: &Person) -> (String, String, Option<String>) {
    sqlx::query_as("SELECT name, display_name, timezone FROM users WHERE id = $1")
        .bind(person.id)
        .fetch_one(&site.app.db)
        .await
        .unwrap()
}

pub async fn save(site: &ProfileSite, person: &Person, changes: &[(&str, &str)]) -> String {
    let (status, _, html) = site
        .submit(&person.cookies, PAGE, FORM, PAGE, changes)
        .await;
    assert_eq!(status, StatusCode::OK, "{html}");
    html
}

/// The value the form on `html` holds for `name`.
pub fn holds(html: &str, name: &str) -> Option<String> {
    let form = common::form_in(html, FORM).expect("the profile form");
    let found = values_of(form).into_iter().find(|(n, _)| n == name);
    found.map(|(_, value)| value)
}

/// The error shown beside the field `name`.
pub fn error_beside<'a>(html: &'a str, name: &str) -> Option<&'a str> {
    let marker = html
        .find(&format!(r#"id="error-{name}""#))
        .or_else(|| html.find(&format!(r#"id="error-edit-{name}""#)))?;
    let text = &html[marker..];
    let start = text.find('>')? + 1;
    Some(&text[start..text.find("</div>")?])
}

pub async fn text(response: axum::response::Response) -> String {
    let body = axum::body::to_bytes(response.into_body(), 16 << 20)
        .await
        .unwrap();
    String::from_utf8_lossy(&body).into_owned()
}

/// Post `sent` and no more, with the token and the state of the form on `html`.
pub async fn post_only(
    site: &ProfileSite,
    person: &Person,
    html: &str,
    sent: &[(&str, &str)],
) -> String {
    let form = common::form_in(html, FORM).expect("the profile form");
    let mut all = vec![
        ("_token", common::input_value_in(form, "_token").unwrap()),
        (
            "_form_build_id",
            common::input_value_in(form, "_form_build_id").unwrap(),
        ),
    ];
    all.extend(sent.iter().map(|(n, v)| (*n, (*v).to_string())));
    let body: Vec<String> = all
        .iter()
        .map(|(n, v)| format!("{}={}", urlencoding::encode(n), urlencoding::encode(v)))
        .collect();
    let request = axum::http::Request::post(PAGE)
        .header("host", &site.site.host)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(axum::body::Body::from(body.join("&")))
        .unwrap();
    text(
        site.app
            .request_with_cookies(request, &person.cookies)
            .await,
    )
    .await
}
