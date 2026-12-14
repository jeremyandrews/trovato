#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! The stage screens render groups, not kinds (B430): a group kind
//! registered through the service's seam appears on the review, confirm,
//! result and discard pages, and its entry is discarded through its own
//! kind, with no route or template knowing it.
//!
//! The synthetic kind answers only for the one stage its test made, so it
//! changes no other test's review even when the registry is shared by every
//! test in the process.
//!
//! Named to sort after every other kernel test target, so adding it does not
//! move any existing kernel target to a different CI shard.
//!
//! Requires Postgres and Redis; runs in CI.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{TestApp, extract_cookies, run_test, shared_app};
use uuid::Uuid;

use trovato_kernel::models::stage::{CreateStage, Stage};
use trovato_kernel::stage::StageService;
use trovato_kernel::stage::groups::{GroupKind, ReviewEntry, register_group_kind};
use trovato_kernel::stage::review::{ItemChange, StageReview};
use trovato_kernel::tap::UserContext;

const BASE: &str = "/admin/content/stages";

/// A kind the kernel does not have: one widget on one stage, with a shadow
/// that goes with it when it is discarded.
struct Synthetic {
    stage: Uuid,
    discarded: AtomicBool,
}

#[async_trait::async_trait]
impl GroupKind for Synthetic {
    fn kind(&self) -> &str {
        "synthetic"
    }

    fn heading(&self) -> &str {
        "Synthetic changes"
    }

    fn entries(&self, review: &StageReview) -> Vec<ReviewEntry> {
        if review.stage_id != self.stage || self.discarded.load(Ordering::SeqCst) {
            return Vec::new();
        }
        vec![ReviewEntry::new(
            "synthetic:widget",
            "Synthetic widget",
            ItemChange::Changed,
        )]
    }

    fn claims(&self, key: &str) -> bool {
        key.starts_with("synthetic:")
    }

    async fn discard_preview(
        &self,
        _service: &StageService,
        _review: &StageReview,
        _key: &str,
    ) -> anyhow::Result<Vec<String>> {
        Ok(vec!["The synthetic shadow".to_string()])
    }

    async fn discard(
        &self,
        _service: &StageService,
        _stage_id: Uuid,
        _user: &UserContext,
        _key: &str,
    ) -> anyhow::Result<()> {
        self.discarded.store(true, Ordering::SeqCst);
        Ok(())
    }
}

async fn body_text(response: axum::response::Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).to_string()
}

fn cookies_after(cookies: &str, response: &axum::response::Response) -> String {
    let refreshed = extract_cookies(response);
    if refreshed.is_empty() {
        cookies.to_string()
    } else {
        refreshed
    }
}

async fn get_ok(app: &TestApp, cookies: &str, path: &str) -> (String, String) {
    let response = app
        .request_with_cookies(Request::get(path).body(Body::empty()).unwrap(), cookies)
        .await;
    let status = response.status();
    let cookies = cookies_after(cookies, &response);
    let body = body_text(response).await;
    assert_eq!(status, StatusCode::OK, "GET {path} should render: {body}");
    (cookies, body)
}

fn encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

async fn post_form(
    app: &TestApp,
    cookies: &str,
    path: &str,
    fields: &[(String, String)],
) -> axum::response::Response {
    let body = fields
        .iter()
        .map(|(k, v)| format!("{}={}", encode(k), encode(v)))
        .collect::<Vec<_>>()
        .join("&");
    app.request_with_cookies(
        Request::post(path)
            .header("content-type", "application/x-www-form-urlencoded")
            .body(Body::from(body))
            .unwrap(),
        cookies,
    )
    .await
}

/// The hidden fields of the pipeline form `form_id`.
fn hidden_fields(html: &str, form_id: &str) -> Vec<(String, String)> {
    let form = common::form_in(html, form_id)
        .unwrap_or_else(|| panic!("the page must carry the form {form_id}: {html}"));
    let mut out = Vec::new();
    let mut rest = form;
    while let Some(at) = rest.find("<input") {
        let tail = &rest[at..];
        let end = tail.find('>').map_or(tail.len(), |e| e + 1);
        let tag = &tail[..end];
        let value = |name: &str| {
            let needle = format!(" {name}=\"");
            tag.find(&needle).map(|i| {
                let from = i + needle.len();
                tag[from..from + tag[from..].find('"').unwrap()].to_string()
            })
        };
        if value("type").as_deref() == Some("hidden")
            && let (Some(name), Some(v)) = (value("name"), value("value"))
        {
            out.push((name, v.replace("&#x2F;", "/").replace("&amp;", "&")));
        }
        rest = &tail[end..];
    }
    out
}

fn location(response: &axum::response::Response) -> String {
    response
        .headers()
        .get("location")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string()
}

/// A synthetic group kind renders on the review, confirm, result and discard
/// pages, and is discarded through its own kind.
#[test]
fn a_registered_group_kind_renders_on_every_screen() {
    run_test(async {
        let app = shared_app().await;
        let suffix = Uuid::now_v7().simple().to_string()[24..].to_string();
        let stage = Stage::create(
            &app.db,
            CreateStage {
                label: format!("b430 seam {suffix}"),
                machine_name: format!("b430_seam_{suffix}"),
                description: None,
                visibility: None,
                is_default: None,
                weight: None,
            },
        )
        .await
        .expect("create stage");
        let stage_id = stage.id;
        let pool = app.db.clone();
        common::defer_cleanup(move || async move {
            for sql in [
                "DELETE FROM stage_publish WHERE stage_id = $1",
                "DELETE FROM category_tag WHERE id = $1 AND category_id = 'stages'",
            ] {
                sqlx::query(sql).bind(stage_id).execute(&pool).await.ok();
            }
        });
        let synthetic = Arc::new(Synthetic {
            stage: stage.id,
            discarded: AtomicBool::new(false),
        });
        register_group_kind(synthetic.clone());

        let name = format!("b430seam_{}", Uuid::now_v7().simple());
        app.create_test_admin(&name, "test-password-123", &format!("{name}@example.com"))
            .await;
        let pool = app.db.clone();
        let cleanup_name = name.clone();
        common::defer_cleanup(move || async move {
            sqlx::query("DELETE FROM users WHERE name = $1")
                .bind(cleanup_name)
                .execute(&pool)
                .await
                .ok();
        });
        let cookies = app.login(&name, "test-password-123").await;
        let review_path = format!("{BASE}/{}", stage.id);

        // Review.
        let (cookies, review) = get_ok(app, &cookies, &review_path).await;
        assert!(review.contains("Synthetic changes"), "{review}");
        assert!(review.contains("Synthetic widget"), "{review}");
        assert!(!review.contains("Nothing to publish"), "{review}");
        assert!(
            review.contains(&format!("{review_path}/discard/synthetic:widget")),
            "{review}"
        );

        // Confirm.
        let fields = hidden_fields(&review, "stage_review_form");
        let response = post_form(app, &cookies, &format!("{review_path}/confirm"), &fields).await;
        assert_eq!(response.status(), StatusCode::OK);
        let cookies = cookies_after(&cookies, &response);
        let confirm = body_text(response).await;
        assert!(confirm.contains("Synthetic changes"), "{confirm}");

        // Publish, and the result.
        let fields = hidden_fields(&confirm, "stage_publish_form");
        let response = post_form(app, &cookies, &format!("{review_path}/publish"), &fields).await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        let to = location(&response);
        assert!(to.starts_with(&format!("{review_path}/publishes/")), "{to}");
        let cookies = cookies_after(&cookies, &response);
        let (cookies, result) = get_ok(app, &cookies, &to).await;
        assert!(result.contains("Synthetic changes"), "{result}");
        assert!(result.contains("Synthetic widget"), "{result}");

        // Discard, through the kind.
        let discard_path = format!("{review_path}/discard/synthetic:widget");
        let (cookies, page) = get_ok(app, &cookies, &discard_path).await;
        assert!(page.contains("Synthetic widget"), "{page}");
        assert!(page.contains("The synthetic shadow"), "{page}");
        let fields = hidden_fields(&page, "stage_discard_form");
        let response = post_form(app, &cookies, &discard_path, &fields).await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert!(synthetic.discarded.load(Ordering::SeqCst));
        let cookies = cookies_after(&cookies, &response);
        let (_, after) = get_ok(app, &cookies, &review_path).await;
        assert!(!after.contains("Synthetic widget"), "{after}");
        assert!(after.contains("Nothing to publish"), "{after}");
    });
}
