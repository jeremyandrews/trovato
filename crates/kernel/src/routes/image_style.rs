//! Image style routes.
//!
//! On-demand image derivative generation route.

use axum::{
    Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use tower_sessions::Session;

use crate::file::memory_stream;
use crate::routes::file::{
    range_not_satisfiable_response, requested_range, served_file_cache_control, stream_response,
};
use crate::state::AppState;

/// Public cache lifetime for a derivative anyone may fetch (one year).
const PUBLIC_MAX_AGE: u32 = 31_536_000;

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

/// GET /files/styles/{style_name}/{path} — serve or generate image derivative.
///
/// `path` names the original upload (its storage URI after `local://`). Access
/// is decided against that original on every request, before the disk cache is
/// read, so a derivative is servable exactly when its original is.
async fn serve_derivative(
    State(state): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Path((style_name, file_path)): Path<(String, String)>,
) -> Response {
    // Invalid paths are 404 like a denied file, so a malformed spelling reveals
    // nothing the plain file route would not.
    // The style is one machine name, never a path: axum decodes `%2F` in the
    // segment, and a style of `w400/2026/11` would read a private original's
    // real derivative while the access check ran on a path with no file. The
    // original is held to the `/files/` route's own rules, so it can never be
    // another derivative (`styles/...`) or one of Trovato's working files.
    if !validate_image_path(&file_path)
        || !crate::routes::file::is_original_upload_path(&file_path)
        || !is_style_name(&style_name)
    {
        return StatusCode::NOT_FOUND.into_response();
    }

    let Some(image_service) = state.image_styles() else {
        return crate::error::AppError::with_status(
            StatusCode::SERVICE_UNAVAILABLE,
            "Image styles not enabled",
        )
        .into_response();
    };

    let original_uri = format!("local://{file_path}");
    let viewer = crate::routes::item::get_user_context(&session, &state).await;
    let managed = match state.items().file_access(&original_uri, &viewer).await {
        Ok(crate::content::FileAccess::Allowed { .. }) => true,
        Ok(crate::content::FileAccess::Unmanaged) => {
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
    let cache_control =
        served_file_cache_control(&state, &original_uri, &viewer, PUBLIC_MAX_AGE).await;
    let range = requested_range(&headers);
    let response_headers = || {
        vec![
            (header::CONTENT_TYPE, guess_content_type(&file_path)),
            (header::CACHE_CONTROL, cache_control.clone()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_string()),
        ]
    };

    // A derivative made before, by any server, is in the file store beside
    // the originals (`styles/<style>/<path>`), so every server finds it.
    let derivative_uri = crate::services::image_style::derivative_uri(&style_name, &file_path);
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

    // Load style from DB — or synthesize a width-based auto-style (w400, w800, etc.)
    let style = match image_service.load_style(&style_name).await {
        Ok(Some(s)) => s,
        Ok(None) => {
            // Auto-generate width styles: w{N} scales to width N preserving aspect ratio
            if let Some(auto) = synthesize_width_style(&style_name) {
                auto
            } else {
                return crate::error::AppError::with_status(
                    StatusCode::NOT_FOUND,
                    "Image style not found",
                )
                .into_response();
            }
        }
        Err(e) => {
            tracing::warn!(error = %e, "failed to load image style");
            return crate::error::AppError::with_status(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to load style",
            )
            .into_response();
        }
    };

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
    let result = tokio::task::spawn_blocking(move || svc.process_image(&original, &style)).await;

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

/// Synthesize a width-based image style from a `w{N}` style name.
///
/// Returns `None` if the name doesn't match the `w{N}` pattern or the width
/// is out of range (1..=4096).
fn synthesize_width_style(style_name: &str) -> Option<crate::services::image_style::ImageStyle> {
    let width_str = style_name.strip_prefix('w')?;
    let width: u32 = width_str.parse().ok()?;
    if width == 0 || width > 4096 {
        return None;
    }

    Some(crate::services::image_style::ImageStyle {
        id: uuid::Uuid::nil(),
        name: style_name.to_string(),
        label: format!("Width {width}"),
        effects: serde_json::json!([{"type": "scale", "width": width}]),
        created: 0,
        changed: 0,
    })
}

/// Guess content type from file extension.
fn guess_content_type(path: &str) -> String {
    match path.rsplit('.').next() {
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("png") => "image/png",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("avif") => "image/avif",
        _ => "application/octet-stream",
    }
    .to_string()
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
    fn content_type_guessing() {
        assert_eq!(guess_content_type("photo.jpg"), "image/jpeg");
        assert_eq!(guess_content_type("photo.png"), "image/png");
        assert_eq!(guess_content_type("photo.webp"), "image/webp");
        assert_eq!(guess_content_type("file.txt"), "application/octet-stream");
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

    #[test]
    fn synthesize_width_style_valid() {
        let style = synthesize_width_style("w800").unwrap();
        assert_eq!(style.name, "w800");
        let effects: Vec<serde_json::Value> = serde_json::from_value(style.effects).unwrap();
        assert_eq!(effects.len(), 1);
        assert_eq!(effects[0]["type"], "scale");
        assert_eq!(effects[0]["width"], 800);
    }

    #[test]
    fn synthesize_width_style_rejects_invalid() {
        assert!(synthesize_width_style("thumbnail").is_none());
        assert!(synthesize_width_style("w0").is_none());
        assert!(synthesize_width_style("w9999").is_none());
        assert!(synthesize_width_style("wabc").is_none());
    }

    #[test]
    fn content_type_avif() {
        assert_eq!(guess_content_type("photo.avif"), "image/avif");
    }

    #[test]
    fn content_type_webp() {
        assert_eq!(guess_content_type("photo.webp"), "image/webp");
    }
}
