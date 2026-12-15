#![allow(clippy::unwrap_used, clippy::expect_used)]
//! B286: static files revalidate and compress.
//!
//! Fixed name Pagefind files carry an `ETag` and answer a matching
//! `If-None-Match` with a 304; content addressed ones are immutable for their
//! day; text types go out gzip when the browser accepts it, and Pagefind's
//! index files and WASM never do.
//!
//! Each test writes files with names of its own into the process's Pagefind
//! output directory and removes them when it ends.
//!
//! Requires Postgres and Redis (the shared `TestApp`); runs in CI.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, Request, StatusCode, header};
use common::{TestApp, defer_cleanup, run_test, shared_app};
use std::io::Read;
use uuid::Uuid;

/// Write `bytes` as `name` in the Pagefind output directory, removed at the end.
fn write_bundle_file(app: &TestApp, name: &str, bytes: &[u8]) {
    let path = app.state.runtime().pagefind_output_dir.join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, bytes).unwrap();
    defer_cleanup(move || async move {
        let _ = std::fs::remove_file(&path);
    });
}

async fn get(
    app: &TestApp,
    path: &str,
    extra: &[(&str, &str)],
) -> (StatusCode, HeaderMap, Vec<u8>) {
    let mut request = Request::get(path).header("x-forwarded-for", common::test_ip_for(""));
    for (name, value) in extra {
        request = request.header(*name, *value);
    }
    let response = app
        .request_with_cookies(request.body(Body::empty()).unwrap(), "")
        .await;
    let status = response.status();
    let headers = response.headers().clone();
    let body = to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap()
        .to_vec();
    (status, headers, body)
}

fn gunzip(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    flate2::read::GzDecoder::new(bytes)
        .read_to_end(&mut out)
        .expect("a valid gzip body");
    out
}

fn header_str(headers: &HeaderMap, name: header::HeaderName) -> &str {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
}

#[test]
fn a_fixed_name_pagefind_file_revalidates_with_a_304() {
    run_test(async {
        let app = shared_app().await;
        let name = format!("pagefind-b286-{}.js", Uuid::now_v7().simple());
        let body = "export const runtime = 1;\n".repeat(100);
        write_bundle_file(app, &name, body.as_bytes());
        let url = format!("/static/pagefind/{name}");

        let (status, headers, bytes) = get(app, &url, &[]).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(header_str(&headers, header::CACHE_CONTROL), "no-cache");
        let etag = header_str(&headers, header::ETAG).to_string();
        assert!(
            etag.starts_with('"') && etag.ends_with('"'),
            "strong ETag: {etag}"
        );
        assert!(headers.contains_key(header::LAST_MODIFIED), "Last-Modified");
        assert_eq!(bytes, body.as_bytes());

        let (status, headers, bytes) = get(app, &url, &[("if-none-match", &etag)]).await;
        assert_eq!(status, StatusCode::NOT_MODIFIED);
        assert!(bytes.is_empty(), "a 304 has no body");
        assert_eq!(header_str(&headers, header::ETAG), etag);

        // A changed file is a new tag, so the old one no longer matches.
        write_bundle_file(app, &name, b"export const runtime = 2;\n");
        let (status, headers, _) = get(app, &url, &[("if-none-match", &etag)]).await;
        assert_eq!(status, StatusCode::OK);
        assert_ne!(header_str(&headers, header::ETAG), etag);
    });
}

#[test]
fn a_content_addressed_pagefind_file_is_immutable_for_its_day() {
    run_test(async {
        let app = shared_app().await;
        let name = format!("fragment/b286{}.pf_fragment", Uuid::now_v7().simple());
        write_bundle_file(app, &name, b"fragment bytes");
        let (status, headers, _) = get(app, &format!("/static/pagefind/{name}"), &[]).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            header_str(&headers, header::CACHE_CONTROL),
            "public, max-age=86400, immutable"
        );
        assert!(headers.contains_key(header::ETAG));
    });
}

#[test]
fn scolta_js_is_gzipped_when_accepted_and_plain_otherwise() {
    run_test(async {
        let app = shared_app().await;
        let plain_file = std::fs::read(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../static/js/scolta.js"),
        )
        .unwrap();

        let (status, headers, body) =
            get(app, "/static/js/scolta.js", &[("accept-encoding", "gzip")]).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(header_str(&headers, header::CONTENT_ENCODING), "gzip");
        assert!(header_str(&headers, header::VARY).contains("Accept-Encoding"));
        assert!(body.len() < plain_file.len(), "smaller on the wire");
        assert_eq!(gunzip(&body), plain_file);
        // The tag names the bytes of the file, not the encoded body, so it
        // goes out weak, and a revalidation with it still gets a 304.
        let etag = header_str(&headers, header::ETAG).to_string();
        assert!(etag.starts_with("W/\""), "weak on an encoded body: {etag}");
        let (status, headers304, body) = get(
            app,
            "/static/js/scolta.js",
            &[("accept-encoding", "gzip"), ("if-none-match", &etag)],
        )
        .await;
        assert_eq!(status, StatusCode::NOT_MODIFIED);
        assert!(body.is_empty());
        assert_eq!(header_str(&headers304, header::ETAG), etag, "the 200's tag");
        assert!(header_str(&headers304, header::VARY).contains("Accept-Encoding"));

        let (status, headers, body) = get(app, "/static/js/scolta.js", &[]).await;
        assert_eq!(status, StatusCode::OK);
        assert!(!headers.contains_key(header::CONTENT_ENCODING));
        assert!(header_str(&headers, header::VARY).contains("Accept-Encoding"));
        assert!(
            header_str(&headers, header::ETAG).starts_with('"'),
            "strong"
        );
        assert_eq!(body, plain_file);
    });
}

#[test]
fn pagefind_index_files_and_wasm_are_never_compressed() {
    run_test(async {
        let app = shared_app().await;
        let id = Uuid::now_v7().simple();
        let big = vec![b'a'; 4096];
        for name in [
            format!("fragment/b286{id}.pf_fragment"),
            format!("index/b286{id}.pf_index"),
            format!("wasm.b286{id}.pagefind"),
        ] {
            write_bundle_file(app, &name, &big);
            let (status, headers, body) = get(
                app,
                &format!("/static/pagefind/{name}"),
                &[("accept-encoding", "gzip")],
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{name}");
            assert!(!headers.contains_key(header::CONTENT_ENCODING), "{name}");
            assert_eq!(body, big, "{name}");
        }
    });
}

#[test]
fn every_if_none_match_field_counts_and_a_quoted_comma_is_not_a_separator() {
    run_test(async {
        let app = shared_app().await;
        let url = "/static/js/scolta.js";
        let (_, headers, _) = get(app, url, &[]).await;
        let etag = header_str(&headers, header::ETAG).to_string();

        // A match in the second field is a match.
        let (status, _, body) = get(
            app,
            url,
            &[("if-none-match", "\"other\""), ("if-none-match", &etag)],
        )
        .await;
        assert_eq!(status, StatusCode::NOT_MODIFIED);
        assert!(body.is_empty());

        // One opaque tag that contains a comma and a `*` is not a wildcard.
        let (status, _, body) = get(app, url, &[("if-none-match", "\"a,*,b\"")]).await;
        assert_eq!(status, StatusCode::OK);
        assert!(!body.is_empty());
    });
}
