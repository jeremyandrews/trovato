//! Image style routes.
//!
//! On-demand image derivative generation route.

use crate::routes::routing::get;
use axum::{
    Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use tower_sessions::Session;

use crate::file::memory_stream;
use crate::routes::file::{
    range_not_satisfiable_response, requested_range, served_file_cache_control, stream_response,
};
use crate::state::AppState;

/// Public cache lifetime for a derivative anyone may fetch (one year).
const PUBLIC_MAX_AGE: u32 = 31_536_000;

/// Public cache lifetime for an unversioned derivative address (one day): it
/// follows its style's current version, so it must not be held for a year.
const LEGACY_MAX_AGE: u32 = 86_400;

/// Public cache lifetime for the redirect from an old version (five minutes).
const REDIRECT_MAX_AGE: u32 = 300;

/// Create the image style routes.
pub fn router() -> Router<AppState> {
    Router::new().route("/files/styles/{style_name}/{*path}", get(serve_derivative))
}

/// Validate an image path to prevent directory traversal attacks.
///
/// Uses component-by-component validation rather than substring matching
/// to prevent normalization bypass attacks.
fn validate_image_path(path: &str) -> bool {
    if path.is_empty() {
        return false;
    }
    // Reject null bytes
    if path.contains('\0') {
        return false;
    }
    // Reject absolute paths (Unix and Windows)
    if path.starts_with('/') || path.starts_with('\\') {
        return false;
    }
    if path.len() >= 2 && path.as_bytes()[1] == b':' {
        return false;
    }
    // Validate each path component individually
    for component in path.split(['/', '\\']) {
        if component == ".." || component == "." {
            return false;
        }
    }
    true
}

/// Whether `name` can be an image style's machine name: ASCII letters, digits,
/// `_` and `-`, nothing else (no `/`, `\`, `.` or `%`).
pub(crate) fn is_style_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// GET /files/styles/{segment}/{path}: serve or generate an image derivative.
///
/// `segment` is a style's name and the version of its effects,
/// `<style>.<version>` (`services::image_style::split_segment`), or, for the
/// addresses made before versions, the name alone. `path` names the original
/// upload (its storage URI after `local://`). Access is decided against that
/// original on every request, before anything is read, so a derivative is
/// servable exactly when its original is.
///
/// A version that is not the style's current one answers with a redirect to
/// the current address, so a page cached with an old address still shows the
/// image, and never its old bytes. The derivative is stored under its
/// versioned name, so an edited style never serves a file made before the
/// edit; the `image_style_sweep` cron task removes the old ones. Its
/// `Content-Type` is the format it is written in, which the style names or,
/// when it names none, the original's (`output_format`).
async fn serve_derivative(
    State(state): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Path((segment, file_path)): Path<(String, String)>,
) -> Response {
    // Invalid paths are 404 like a denied file, so a malformed spelling reveals
    // nothing the plain file route would not.
    // The style is one machine name, never a path: axum decodes `%2F` in the
    // segment, and a style of `w400/2026/11` would read a private original's
    // real derivative while the access check ran on a path with no file. The
    // original is held to the `/files/` route's own rules, so it can never be
    // another derivative (`styles/...`) or one of Trovato's working files.
    let parsed = crate::services::image_style::split_segment(&segment);
    let Some((style_name, asked_version)) = parsed.filter(|_| {
        validate_image_path(&file_path)
            && crate::routes::file::is_served_original_path(&file_path, state.files().hosted())
    }) else {
        return StatusCode::NOT_FOUND.into_response();
    };

    let Some(image_service) = state.image_styles() else {
        return crate::error::AppError::with_status(
            StatusCode::SERVICE_UNAVAILABLE,
            "Image styles not enabled",
        )
        .into_response();
    };

    let mut original_uri = format!("local://{file_path}");
    let viewer = crate::routes::item::get_user_context(&session, &state).await;
    let mut theme_image = false;
    // The original by its storage key, or by its public path on its own site
    // (S16), whose bytes and derivatives are under its storage key.
    let managed = match state.items().file_access_at(&file_path, &viewer).await {
        Ok(crate::content::FileAccess::Allowed {
            theme_image: is,
            uri,
            ..
        }) => {
            theme_image = is;
            original_uri = uri;
            true
        }
        Ok(crate::content::FileAccess::Unmanaged) => {
            // S16: a site's host serves only its own managed files.
            if crate::tenant_scope::on_site_host() {
                return StatusCode::NOT_FOUND.into_response();
            }
            // BG16 follow-up: a ported or hosted site with
            // `SERVE_UNMANAGED_FILES=false` never serves a derivative of an
            // original with no `file_managed` row, before storage is read.
            if !state.runtime().serve_unmanaged_files {
                return StatusCode::NOT_FOUND.into_response();
            }
            // No row: a deleted file's leftover derivatives must never become
            // public, so a derivative is served only while its original is
            // still stored, and never for a managed file spelled in other
            // letter case (one file on a case-insensitive directory).
            match crate::routes::file::unmanaged_is_servable(&state, &original_uri).await {
                Ok(true) => {}
                Ok(false) => return StatusCode::NOT_FOUND.into_response(),
                Err(e) => {
                    tracing::warn!(error = %format!("{e:#}"), path = %file_path, "failed to authorize derivative access");
                    return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                }
            }
            match state.files().storage().exists(&original_uri).await {
                Ok(true) => {}
                Ok(false) => return StatusCode::NOT_FOUND.into_response(),
                Err(e) => {
                    tracing::warn!(error = %format!("{e:#}"), path = %file_path, "failed to check original");
                    return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                }
            }
            false
        }
        Ok(crate::content::FileAccess::Denied) => return StatusCode::NOT_FOUND.into_response(),
        Err(e) => {
            tracing::warn!(error = %e, path = %file_path, "failed to authorize derivative access");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };

    // The style, from memory: a stored style, a width and format of an image
    // set, or a synthesised width (`w400`, `w400_avif`).
    let Some(style) = crate::services::image_style::resolve(style_name) else {
        // A set's width it no longer lists, asked for at a version: the
        // address an old page holds, sent to the nearest width the set makes.
        if asked_version.is_some()
            && let Some(url) = crate::services::image_set::nearest_url(style_name, &file_path)
        {
            return redirect(&state, &original_uri, &viewer, theme_image, &url).await;
        }
        return crate::error::AppError::with_status(StatusCode::NOT_FOUND, "Image style not found")
            .into_response();
    };
    if let Some(asked) = asked_version
        && asked != style.version
    {
        let current = crate::services::image_style::segment(style_name, &style.version);
        return redirect(
            &state,
            &original_uri,
            &viewer,
            theme_image,
            &format!(
                "/files/styles/{current}/{}",
                crate::services::image_style::encode_path(&file_path)
            ),
        )
        .await;
    }

    let format = crate::services::image_style::output_format(&style.effects, &file_path);
    // A versioned address never changes what it serves, so it is cached for
    // a year; an unversioned one (the addresses before versions, still
    // served for a release) follows the style's current version, so it is
    // cached for a day.
    let max_age = if asked_version.is_some() {
        PUBLIC_MAX_AGE
    } else {
        LEGACY_MAX_AGE
    };
    let mut cache_control =
        served_file_cache_control(&state, &original_uri, &viewer, theme_image, max_age).await;
    if asked_version.is_some() && cache_control.starts_with("public") {
        cache_control.push_str(", immutable");
    }
    let range = requested_range(&headers);
    let tag = crate::routes::file::file_tag_header(&state, &original_uri, &cache_control);
    let response_headers = || {
        let mut headers = vec![
            (header::CONTENT_TYPE, format.mime().to_string()),
            (header::CACHE_CONTROL, cache_control.clone()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_string()),
        ];
        headers.extend(tag.clone());
        headers
    };

    // A derivative made before, by any server, is in the file store beside
    // the originals (`styles/<style>.<version>/<path>`), so every server finds
    // it; one made with other effects is under another version, never read.
    let versioned = crate::services::image_style::segment(style_name, &style.version);
    let original_key = original_uri
        .strip_prefix("local://")
        .unwrap_or(&original_uri);
    let derivative_uri = crate::services::image_style::placed_derivative_uri(
        &versioned,
        original_key,
        state.files().hosted(),
    );
    match state
        .files()
        .storage()
        .read_stream(&derivative_uri, range)
        .await
    {
        Ok(stream) => {
            return stream_response(stream, range.is_some(), response_headers());
        }
        Err(e) if crate::file::is_range_not_satisfiable(&e).is_some() => {
            // The derivative exists; the requested range does not.
            #[allow(clippy::unwrap_used)]
            return range_not_satisfiable_response(
                crate::file::is_range_not_satisfiable(&e).unwrap(),
            );
        }
        Err(e) if crate::file::is_not_found(&e) => {
            // Not made yet, generate below
        }
        Err(e) => {
            tracing::debug!(error = %e, "failed to read cached derivative, regenerating");
            // Fall through to regeneration
        }
    }

    // Load original file from FileStorage
    let original = state.files().load_file_data(&original_uri).await;
    let original = match original {
        Ok(Some(data)) => data,
        Ok(None) => {
            return crate::error::AppError::with_status(
                StatusCode::NOT_FOUND,
                "Original file not found",
            )
            .into_response();
        }
        Err(e) => {
            tracing::warn!(error = %e, path = %file_path, "failed to load original file");
            return crate::error::AppError::with_status(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to load file",
            )
            .into_response();
        }
    };

    // A managed image stored before its dimensions were recorded gets them
    // now, so its pictures are drawn with a width and height from then on.
    if managed {
        state
            .files()
            .record_missing_dimensions(&original_uri, &original)
            .await;
    }

    // Acquire processing permit to limit concurrent CPU-intensive operations
    let Ok(_permit) = image_service.acquire_processing_permit().await else {
        return crate::error::AppError::with_status(
            StatusCode::SERVICE_UNAVAILABLE,
            "Image processing unavailable",
        )
        .into_response();
    };

    // Process through style effects on a blocking thread to avoid starving
    // the Tokio runtime with CPU-intensive image decoding/encoding.
    let svc = image_service.clone();
    let effects = style.effects.clone();
    let result =
        tokio::task::spawn_blocking(move || svc.process(&original, &effects, format)).await;

    let derivative = match result {
        Ok(Ok(data)) => {
            let stored = if managed {
                state
                    .files()
                    .store_managed_derivative(&original_uri, &derivative_uri, &data)
                    .await
            } else {
                state.files().storage().write(&derivative_uri, &data).await
            };
            if let Err(e) = stored {
                tracing::warn!(error = %format!("{e:#}"), "failed to store derivative");
            }
            data
        }
        Ok(Err(e)) => {
            tracing::warn!(error = %e, "failed to process image");
            return crate::error::AppError::with_status(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to process image",
            )
            .into_response();
        }
        Err(e) => {
            tracing::warn!(error = %e, "image processing task panicked");
            return crate::error::AppError::with_status(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to process image",
            )
            .into_response();
        }
    };

    // Served from the bytes just made, whether or not the write above
    // succeeded: a derivative this server cannot cache is still generated and
    // streamed to this request, exactly as before.
    match memory_stream(derivative, range) {
        Ok(stream) => stream_response(stream, range.is_some(), response_headers()),
        Err(e) =>
        {
            #[allow(clippy::unwrap_used)]
            range_not_satisfiable_response(crate::file::is_range_not_satisfiable(&e).unwrap())
        }
    }
}

/// A redirect to `url`, the current address of a derivative asked for at an
/// old one. Sent only after the access check passed, so it says nothing the
/// derivative itself would not; cached as briefly as the address may move
/// again.
async fn redirect(
    state: &AppState,
    original_uri: &str,
    viewer: &crate::tap::UserContext,
    theme_image: bool,
    url: &str,
) -> Response {
    let cache_control =
        served_file_cache_control(state, original_uri, viewer, theme_image, REDIRECT_MAX_AGE).await;
    let tag = crate::routes::file::file_tag_header(state, original_uri, &cache_control);
    let mut response = (
        StatusCode::FOUND,
        [
            (header::LOCATION, url.to_string()),
            (header::CACHE_CONTROL, cache_control),
        ],
    )
        .into_response();
    if let Some((name, tag)) = tag
        && let Ok(tag) = header::HeaderValue::from_str(&tag)
    {
        response.headers_mut().insert(name, tag);
    }
    response
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn style_names_are_machine_names_never_paths() {
        for ok in ["w400", "thumbnail", "large_2x", "hero-wide"] {
            assert!(is_style_name(ok), "{ok}");
        }
        for bad in [
            "",
            "w400/2026/11",
            "w400\\x",
            "..",
            "w400.jpg",
            "w%2F",
            &"a".repeat(65),
        ] {
            assert!(!is_style_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn path_validation_rejects_traversal() {
        assert!(!validate_image_path(""));
        assert!(!validate_image_path("../etc/passwd"));
        assert!(!validate_image_path("foo/../../etc/passwd"));
        assert!(!validate_image_path("/etc/passwd"));
        assert!(!validate_image_path("\\windows\\system32"));
        assert!(!validate_image_path("C:file.jpg"));
        assert!(!validate_image_path("foo\0bar.jpg"));
        assert!(!validate_image_path("./foo/bar.jpg"));
        assert!(!validate_image_path("foo/./bar.jpg"));
        assert!(!validate_image_path("foo\\..\\bar.jpg"));
    }

    #[test]
    fn path_validation_accepts_valid() {
        assert!(validate_image_path("photo.jpg"));
        assert!(validate_image_path("uploads/2024/photo.jpg"));
        assert!(validate_image_path("my-image_001.png"));
        // Filenames with dots are fine (component-based check allows this)
        assert!(validate_image_path("file..name.jpg"));
    }
}
