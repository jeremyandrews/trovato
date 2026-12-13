#![allow(clippy::unwrap_used, clippy::expect_used)]
//! B402: configuration, not the principal's kind, decides whether a write is
//! accepted. A walk over every registered route.
//!
//! The routes are read from the source (`.route("path", get(..).post(..))`
//! under `src/routes`), since the router does not list its own. Every write
//! method (POST, PUT, PATCH, DELETE) of every route is sent:
//!
//! 1. by an anonymous client (with a CSRF token, so the permission check and
//!    not the token check is what answers), while the anonymous role holds no
//!    write permission;
//! 2. by the holder of a token scoped `content:read` whose user's roles grant
//!    every write permission there is.
//!
//! Neither may be accepted: a 401, 403, 404 or 405, a redirect to sign in, or
//! (for the few routes a visitor may legitimately post to, the sign in and
//! recovery forms) a refusal by validation.
//!
//! A second pass grants the anonymous role one write permission at a time (the
//! whole classification when it is small, else a sample of 20 or more) and
//! walks again. A route whose answer changed because of the grant must be one
//! that mentions the permission's subject in its source file; every other
//! route answers as before.
//!
//! Requires Postgres and Redis.

mod common;

use std::collections::{BTreeMap, BTreeSet};

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, run_test, shared_app};
use trovato_kernel::auth_scope::{Scope, TokenGrant};
use trovato_kernel::models::Role;
use trovato_kernel::models::api_token::ApiToken;
use trovato_kernel::models::role::well_known::ANONYMOUS_ROLE_ID;
use uuid::Uuid;

const WRITE_METHODS: &[&str] = &["post", "put", "patch", "delete"];

/// Write permissions the walk grants one at a time: the kernel's own, in the
/// shapes the classification names. Per content type permissions use `page`.
const WRITE_PERMISSIONS: &[&str] = &[
    "create content",
    "create page content",
    "edit own content",
    "edit any content",
    "edit own page content",
    "edit any page content",
    "delete own content",
    "delete any content",
    "delete own page content",
    "delete any page content",
    "post comments",
    "edit own comments",
    "edit any comment",
    "delete own comments",
    "delete any comment",
    "administer site",
    "administer users",
    "administer content types",
    "administer taxonomy",
    "administer files",
    "administer comments",
    "administer content",
    "administer permissions",
    "administer plugins",
    "administer blocks",
    "administer menus",
    "administer stages",
    "use editorial transition",
    "publish content",
    "use filtered_html",
    "use full_html",
];

/// Routes a visitor may post to by design: the forms that make an account or
/// recover one, and the endpoints that authenticate themselves some other way
/// (a signed webhook, the cron key). Their bodies here are empty, so the
/// row count check, not the status, is what proves they changed nothing.
const PUBLIC_WRITES: &[&str] = &[
    "/user/login",
    "/user/register",
    "/user/logout",
    "/user/password",
    "/user/reset",
    "/user/recover",
    "/user/webauthn",
    "/webauthn",
    "/install",
    "/mail/webhook",
    "/webhook",
    "/cron",
    "/contact",
    "/lockout",
    "/csp-report",
    "/api/v1/auth",
    "/mcp",
];

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Write {
    method: String,
    path: String,
    file: String,
}

/// Every `.route("path", get(..).post(..))` under `src`, one entry per write
/// method.
fn registered_writes() -> (Vec<Write>, usize) {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    let mut stack = vec![root];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == "rs") {
                files.push(path);
            }
        }
    }
    files.sort();
    let mut writes = BTreeSet::new();
    let mut routes = BTreeSet::new();
    for file in files {
        let text = std::fs::read_to_string(&file).unwrap();
        let name = file.file_name().unwrap().to_string_lossy().into_owned();
        let mut rest = text.as_str();
        while let Some(at) = rest.find(".route(") {
            rest = &rest[at + ".route(".len()..];
            let Some(open) = rest.find('"') else { break };
            // Only a literal path directly after the paren.
            if !rest[..open].trim().is_empty() {
                continue;
            }
            let Some(close) = rest[open + 1..].find('"') else {
                break;
            };
            let path = rest[open + 1..open + 1 + close].to_string();
            // The call ends at its matching paren.
            let mut depth = 1usize;
            let after_path = open + 1 + close + 1;
            let mut end = rest.len();
            for (i, c) in rest[after_path..].char_indices() {
                let i = after_path + i;
                match c {
                    '(' => depth += 1,
                    ')' => {
                        depth -= 1;
                        if depth == 0 {
                            end = i;
                            break;
                        }
                    }
                    _ => {}
                }
            }
            let call = &rest[after_path..end];
            routes.insert(path.clone());
            for method in WRITE_METHODS {
                let has = call.starts_with(&format!(",{method}("))
                    || call.contains(&format!(", {method}("))
                    || call.contains(&format!("\n{method}("))
                    || call.contains(&format!(".{method}("))
                    || call.contains(&format!("\n            {method}("));
                if has {
                    writes.insert(Write {
                        method: method.to_uppercase(),
                        path: path.clone(),
                        file: name.clone(),
                    });
                }
            }
        }
    }
    (writes.into_iter().collect(), routes.len())
}

fn concrete(path: &str) -> String {
    let mut out = String::new();
    let mut rest = path;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let close = rest[open..].find('}').map_or(rest.len(), |c| open + c + 1);
        let name = &rest[open + 1..close.saturating_sub(1)];
        out.push_str(if name.starts_with('*') {
            "x"
        } else {
            "00000000-0000-0000-0000-000000000001"
        });
        rest = &rest[close..];
    }
    out.push_str(rest);
    out
}

fn is_public(path: &str) -> bool {
    PUBLIC_WRITES.iter().any(|p| path.starts_with(p))
}

/// What a write was answered with: the status and, for a redirect, where to.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Answer {
    status: StatusCode,
    location: Option<String>,
}

impl Answer {
    /// Refused outright: not signed in, not allowed, no such thing, no such
    /// method, or sent to sign in. A 400 or 422 is the body extractor turning
    /// the empty body away before any handler ran: nothing was changed, so it
    /// counts as not accepted (a write that was accepted answers 2xx or a
    /// redirect onward).
    fn refused(&self) -> bool {
        matches!(
            self.status.as_u16(),
            400 | 401 | 403 | 404 | 405 | 415 | 422 | 429
        ) || (self.status.is_redirection()
            && self
                .location
                .as_deref()
                .is_some_and(|l| l.contains("login") || l.contains("denied")))
    }
}

async fn csrf_for(app: &TestApp, ip: &str) -> (String, String) {
    let response = app
        .request(
            Request::get("/user/recover")
                .header("x-forwarded-for", ip)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    let cookies = common::extract_cookies(&response);
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    let html = String::from_utf8_lossy(&bytes);
    let marker = "name=\"csrf-token\" content=\"";
    let start = html.find(marker).expect("the page holds a token") + marker.len();
    let end = start + html[start..].find('"').unwrap();
    (cookies, html[start..end].to_string())
}

async fn send(app: &TestApp, write: &Write, bearer: Option<&str>) -> Answer {
    let ip = format!(
        "10.90.{}.{}",
        Uuid::new_v4().as_u128() % 250,
        Uuid::new_v4().as_u128() % 250
    );
    let mut builder = Request::builder()
        .method(write.method.as_str())
        .uri(concrete(&write.path))
        .header("x-forwarded-for", &ip)
        .header(header::CONTENT_TYPE, "application/json");
    let mut cookies = String::new();
    match bearer {
        Some(raw) => builder = builder.header(header::AUTHORIZATION, format!("Bearer {raw}")),
        None => {
            let (c, token) = csrf_for(app, &ip).await;
            cookies = c;
            builder = builder.header("x-csrf-token", token);
        }
    }
    let response = app
        .request_with_cookies(builder.body(Body::from("{}")).unwrap(), &cookies)
        .await;
    Answer {
        status: response.status(),
        location: response
            .headers()
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string),
    }
}

async fn walk(
    app: &TestApp,
    writes: &[Write],
    bearer: Option<&str>,
) -> BTreeMap<(String, String), Answer> {
    let mut out = BTreeMap::new();
    for write in writes {
        let answer = send(app, write, bearer).await;
        out.insert((write.method.clone(), write.path.clone()), answer);
    }
    out
}

fn assert_all_refused(who: &str, writes: &[Write], answers: &BTreeMap<(String, String), Answer>) {
    let accepted: Vec<String> = writes
        .iter()
        .filter(|w| !is_public(&w.path))
        .filter_map(|w| {
            let a = &answers[&(w.method.clone(), w.path.clone())];
            (!a.refused())
                .then(|| format!("{} {} -> {} {:?}", w.method, w.path, a.status, a.location))
        })
        .collect();
    assert!(
        accepted.is_empty(),
        "{who}: {} write routes were not refused:\n{}",
        accepted.len(),
        accepted.join("\n")
    );
}

/// The words of a permission that name what it is about, lower case.
fn subject_of(permission: &str) -> Vec<&str> {
    const NOT_SUBJECT: &[&str] = &[
        "create",
        "edit",
        "delete",
        "post",
        "administer",
        "use",
        "any",
        "own",
        "publish",
        "page",
    ];
    permission
        .split(' ')
        .filter(|w| !NOT_SUBJECT.contains(w))
        .collect()
}

#[test]
fn configuration_not_principal_kind_decides_every_write_route() {
    run_test(async {
        let app = shared_app().await;
        let (writes, route_count) = registered_writes();
        assert!(
            writes.len() > 100,
            "the source scan found only {} write routes",
            writes.len()
        );
        println!(
            "walked {} routes, {} write methods",
            route_count,
            writes.len()
        );

        // Nothing the anonymous role holds may be a write for pass one.
        let held = Role::get_permissions(&app.db, ANONYMOUS_ROLE_ID)
            .await
            .unwrap();
        let declared = BTreeSet::new();
        let held_writes: Vec<&String> = held
            .iter()
            .filter(|p| trovato_kernel::permission_model::is_write_permission(p, &declared))
            .collect();
        assert!(
            held_writes.is_empty(),
            "the anonymous role holds writes: {held_writes:?}"
        );

        // Pass one, anonymous.
        let baseline = walk(app, &writes, None).await;
        assert_all_refused("anonymous", &writes, &baseline);

        // Pass one, a read only token whose user's roles grant every write.
        let (user, _cookies) = common::user_holding(app, "b402-walker", WRITE_PERMISSIONS).await;
        let (row, raw) = ApiToken::create(
            &app.db,
            user,
            "b402 walk",
            &TokenGrant::new(&[Scope::ContentRead]),
        )
        .await
        .expect("mint a read token");
        let pool = app.db.clone();
        let token_id = row.id;
        common::defer_cleanup(move || async move {
            let _ = ApiToken::delete(&pool, token_id, user).await;
        });
        common::settle_cache_generations().await;
        let with_token = walk(app, &writes, Some(&raw)).await;
        assert_all_refused("read only token", &writes, &with_token);

        // Pass two: one grant at a time.
        let sample: Vec<&str> = WRITE_PERMISSIONS
            .iter()
            .copied()
            .filter(|p| !held.contains(&(*p).to_string()))
            .collect();
        assert!(sample.len() >= 20, "the grant sample has {}", sample.len());
        let mut sources: BTreeMap<String, String> = BTreeMap::new();
        for w in &writes {
            sources.entry(w.file.clone()).or_insert_with(|| {
                let mut found = String::new();
                for entry in walkdir_rs() {
                    if entry
                        .file_name()
                        .is_some_and(|n| n.to_string_lossy() == w.file)
                    {
                        found = std::fs::read_to_string(&entry).unwrap().to_lowercase();
                    }
                }
                found
            });
        }
        for permission in sample {
            let pool = app.db.clone();
            let name = permission.to_string();
            let permissions = app.state.permissions().clone();
            common::defer_cleanup(move || async move {
                let _ = Role::remove_permission(&pool, ANONYMOUS_ROLE_ID, &name).await;
                permissions.invalidate_all();
            });
            Role::add_permission(&app.db, ANONYMOUS_ROLE_ID, permission)
                .await
                .expect("grant the anonymous role");
            app.state.permissions().invalidate_all();
            common::settle_cache_generations().await;
            let granted = walk(app, &writes, None).await;
            Role::remove_permission(&app.db, ANONYMOUS_ROLE_ID, permission)
                .await
                .expect("take the grant away");
            app.state.permissions().invalidate_all();

            let subject = subject_of(permission);
            for w in writes.iter().filter(|w| !is_public(&w.path)) {
                let key = (w.method.clone(), w.path.clone());
                if granted[&key] == baseline[&key] {
                    continue;
                }
                let source = &sources[&w.file];
                assert!(
                    subject.iter().any(|s| source.contains(s)),
                    "granting anonymous `{permission}` changed {} {} ({:?} -> {:?}), \
                     a route that has nothing to do with it",
                    w.method,
                    w.path,
                    baseline[&key],
                    granted[&key],
                );
            }
        }
        common::settle_cache_generations().await;
    });
}

fn walkdir_rs() -> Vec<std::path::PathBuf> {
    let mut files = Vec::new();
    let mut stack = vec![std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src")];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == "rs") {
                files.push(path);
            }
        }
    }
    files
}
