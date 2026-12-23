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

/// The day a versioned stylesheet or script, an image or a font is kept.
const ONE_DAY: &str = "public, max-age=86400";

/// Every `href` and `src` of `html` naming a stylesheet or script under
/// `/static/`, as the browser reads it.
fn asset_addresses(html: &str) -> Vec<String> {
    let mut found = Vec::new();
    for attribute in [" href=\"", " src=\""] {
        for rest in html.split(attribute).skip(1) {
            let address = rest[..rest.find('"').unwrap()].replace("&#x2F;", "/");
            let path = address.split('?').next().unwrap();
            if path.starts_with("/static/") && (path.ends_with(".css") || path.ends_with(".js")) {
                found.push(address);
            }
        }
    }
    found
}

/// The address the sign in page links `base.css` by.
async fn base_css_address(app: &TestApp) -> String {
    let (status, _, body) = get(app, "/user/login", &[]).await;
    assert_eq!(status, StatusCode::OK);
    let html = String::from_utf8(body).unwrap();
    asset_addresses(&html)
        .into_iter()
        .find(|address| address.starts_with("/static/css/base.css"))
        .expect("the page links base.css")
}

/// An app of this kernel serving `files` as its only static directory. The
/// directory is removed when the test ends.
async fn app_serving(files: &[(&str, &str)]) -> TestApp {
    let dir = tempfile::tempdir().unwrap();
    for (path, content) in files {
        let path = dir.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }
    let root = dir.path().to_path_buf();
    common::hold_until_cleanup(dir);
    Box::pin(TestApp::with_config(move |config| {
        config.runtime.static_dirs = vec![root];
    }))
    .await
}

/// BG30q: two builds of one kernel version whose `base.css` differs link it
/// by different addresses, so a browser holding the older one asks again;
/// two servers with the same files link it by the same one, whatever order
/// their disks list the files in and whatever their search index holds.
#[test]
fn a_changed_stylesheet_has_a_new_address_under_the_same_kernel_version() {
    run_test(async {
        let older = app_serving(&[
            ("css/base.css", "body { color: black }"),
            ("js/site-nav.js", "// nav"),
            ("js/a.js", "// a"),
        ])
        .await;
        let newer = app_serving(&[
            (
                "css/base.css",
                "body { color: black } .sticky-bar { position: fixed }",
            ),
            ("js/site-nav.js", "// nav"),
            ("js/a.js", "// a"),
        ])
        .await;
        let older_again = app_serving(&[
            ("js/a.js", "// a"),
            ("pagefind/pagefind.js", "// an index built while it ran"),
            ("js/site-nav.js", "// nav"),
            ("css/base.css", "body { color: black }"),
        ])
        .await;

        let first = base_css_address(&older).await;
        assert_ne!(first, base_css_address(&newer).await, "a changed file");
        assert_eq!(
            first,
            base_css_address(&older_again).await,
            "the same files"
        );
    });
}

/// BG30q: no page links a kernel stylesheet or script without a version.
#[test]
fn every_static_stylesheet_and_script_of_a_page_carries_a_version() {
    run_test(async {
        let app = shared_app().await;
        let (_, cookies) = common::owned_login(app, "bg30q", true).await;
        for path in [
            "/",
            "/user/login",
            "/search?q=house",
            "/admin",
            "/no-such-page-bg30q",
        ] {
            let request = Request::get(path)
                .header("accept", "text/html")
                .header("x-forwarded-for", common::test_ip_for(""));
            let response = app
                .request_with_cookies(request.body(Body::empty()).unwrap(), &cookies)
                .await;
            let body = to_bytes(response.into_body(), 8 * 1024 * 1024)
                .await
                .unwrap();
            let html = String::from_utf8(body.to_vec()).unwrap();
            let addresses = asset_addresses(&html);
            assert!(!addresses.is_empty(), "{path} links no asset: {html}");
            for address in addresses {
                assert!(address.contains("?v="), "{path} links {address}");
            }
        }
    });
}

/// BG30q: the same of every template, for the pages no test here draws.
#[test]
fn every_template_writes_a_version_on_its_static_stylesheets_and_scripts() {
    fn walk(dir: &std::path::Path, bare: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, bare);
            } else if path.extension().is_some_and(|e| e == "html") {
                let source = std::fs::read_to_string(&path).unwrap();
                for address in asset_addresses(&source) {
                    if !address.contains("?v=") {
                        bare.push(format!("{}: {address}", path.display()));
                    }
                }
            }
        }
    }
    let root = common::project_root();
    let mut bare = Vec::new();
    for dir in ["templates", "themes", "plugins"] {
        walk(&root.join(dir), &mut bare);
    }
    assert!(bare.is_empty(), "no version:\n{}", bare.join("\n"));
}

/// BG30q: the version the server holds now is kept a day; an address with
/// no version, or with another (the kernel's version number among them), is
/// checked on each use. An image keeps its day either way.
#[test]
fn only_the_current_version_of_a_stylesheet_or_script_is_kept_a_day() {
    run_test(async {
        let app = shared_app().await;
        let current = base_css_address(app).await;
        let version = current.split("?v=").nth(1).unwrap().to_string();
        let kernel = trovato_kernel::update_status::running_version();
        for path in ["/static/css/base.css", "/static/js/site-nav.js"] {
            for (query, expected) in [
                (format!("?v={version}"), ONE_DAY),
                (String::new(), "no-cache"),
                ("?v=0000000000000000".to_string(), "no-cache"),
                (format!("?v={kernel}"), "no-cache"),
                ("?v=".to_string(), "no-cache"),
            ] {
                let address = format!("{path}{query}");
                let (status, headers, _) = get(app, &address, &[]).await;
                assert_eq!(status, StatusCode::OK, "{address}");
                assert_eq!(
                    header_str(&headers, header::CACHE_CONTROL),
                    expected,
                    "{address}"
                );
            }
        }
        for image in [
            "/static/brand/favicon-32.png",
            "/static/brand/favicon-32.png?v=0000000000000000",
            "/static/brand/trovato-favicon.svg",
        ] {
            let (status, headers, _) = get(app, image, &[]).await;
            assert_eq!(status, StatusCode::OK, "{image}");
            assert_eq!(
                header_str(&headers, header::CACHE_CONTROL),
                ONE_DAY,
                "{image}"
            );
        }
    });
}

/// BG30q: whichever lifetime an address has, a browser that holds the file
/// gets a 304, with that same lifetime.
#[test]
fn a_held_stylesheet_is_a_304_with_or_without_the_version() {
    run_test(async {
        let app = shared_app().await;
        let current = base_css_address(app).await;
        for (address, lifetime) in [
            (current.as_str(), ONE_DAY),
            ("/static/css/base.css", "no-cache"),
            ("/static/css/base.css?v=0000000000000000", "no-cache"),
        ] {
            let (_, headers, _) = get(app, address, &[]).await;
            let etag = header_str(&headers, header::ETAG).to_string();
            let (status, headers, body) = get(app, address, &[("if-none-match", &etag)]).await;
            assert_eq!(status, StatusCode::NOT_MODIFIED, "{address}");
            assert!(body.is_empty(), "{address}");
            assert_eq!(header_str(&headers, header::ETAG), etag, "{address}");
            assert_eq!(
                header_str(&headers, header::CACHE_CONTROL),
                lifetime,
                "{address}"
            );
        }
    });
}
