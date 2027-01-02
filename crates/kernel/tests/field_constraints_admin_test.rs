#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Field rules set in the admin, and admin edits that stay (design
//! "Everything is an item", part 3, and "Editable types").
//!
//! A site builder sets a field's constraints (length, range, pattern,
//! allowed values) on the field form and the type's title constraints and
//! rules across fields on the type form, without code. Those settings round
//! trip through config export and import and are enforced on every write
//! path. A plugin's declaration is merged at every boot setting by setting
//! against the declaration it made last (`settings.declared`), so an
//! administrator's change survives a restart and a plugin update still
//! reaches what nobody changed. A config import lists what it would replace
//! in its dry run and never deletes a field that holds values.
//!
//! The reboot tests drive the real `trovato_blog` plugin through the real
//! writer (`sync_from_plugins`). Build the plugins first
//! (`./scripts/ci-build-plugins.sh`).
//!
//! Requires Postgres + Redis.

mod common;

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::{TestApp, extract_cookies, run_test, shared_app, test_ip_for};
use serde_json::{Value, json};
use trovato_kernel::config_storage::yaml::{export_config, import_config};
use trovato_kernel::config_storage::{
    ConfigEntity, ConfigFilter, ConfigStorage, DirectConfigStorage, entity_types,
};
use trovato_kernel::content::ContentTypeRegistry;
use trovato_kernel::plugin::{PluginConfig, PluginRuntime};
use trovato_kernel::tap::{TapDispatcher, TapRegistry};
use trovato_kernel::tenant_scope::{self, Scope};
use uuid::Uuid;

/// The password of every account this file signs in.
const PASSWORD: &str = "fca-test-password-1";

// =============================================================================
// The probe type and the admin session
// =============================================================================

/// The probe type's fields: text, number, dates and a long text, with no
/// constraint and no rule yet.
fn probe_fields() -> Value {
    json!([
        { "field_name": "code", "field_type": { "Text": { "max_length": null } },
          "label": "Code" },
        { "field_name": "rank", "field_type": "Integer", "label": "Rank" },
        { "field_name": "opens", "field_type": "Date", "label": "Opens" },
        { "field_name": "closes", "field_type": "Date", "label": "Closes" },
        { "field_name": "topic", "field_type": { "Text": { "max_length": null } },
          "label": "Topic" },
        { "field_name": "detail", "field_type": { "Text": { "max_length": null } },
          "label": "Detail" }
    ])
}

/// A probe type of the network's, removed with every item of it when the
/// test ends.
async fn probe_type(app: &TestApp) -> String {
    let name = format!("fca_{}", &Uuid::now_v7().simple().to_string()[20..]);
    sqlx::query(
        "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
         VALUES ($1, $1, 'field rules admin probe', true, 'Title', 'core', '{}')",
    )
    .bind(&name)
    .execute(&app.db)
    .await
    .expect("seed type");
    forget_type_on_exit(&app.db, &name);
    app.cleanup_content_type_on_exit(&name);
    app.state
        .content_types()
        .replace(&name, &name, None, json!({ "fields": probe_fields() }))
        .await
        .expect("register the probe type");
    name
}

/// Remove every item of `item_type` from `pool` when the test ends.
fn forget_type_on_exit(pool: &sqlx::PgPool, item_type: &str) {
    let pool = pool.clone();
    let item_type = item_type.to_string();
    common::defer_cleanup(move || async move {
        let ids: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM item WHERE type = $1")
            .bind(&item_type)
            .fetch_all(&pool)
            .await
            .unwrap_or_default();
        for id in ids {
            for sql in [
                "DELETE FROM stage_item_revision WHERE item_id = $1",
                "UPDATE item SET current_revision_id = NULL WHERE id = $1",
                "DELETE FROM item_revision WHERE item_id = $1",
                "DELETE FROM item WHERE id = $1",
            ] {
                let _ = sqlx::query(sql).bind(id).execute(&pool).await;
            }
            let _ = sqlx::query("DELETE FROM url_alias WHERE source = $1")
                .bind(format!("/item/{id}"))
                .execute(&pool)
                .await;
        }
        let _ = sqlx::query("DELETE FROM item_type WHERE type = $1")
            .bind(&item_type)
            .execute(&pool)
            .await;
    });
}

/// An administrator, signed in, deleted again when the test ends.
async fn admin_session(app: &TestApp, prefix: &str) -> (String, String) {
    let name = common::username(prefix);
    let cookies = app
        .create_and_login_admin(&name, PASSWORD, &format!("{name}@test.local"))
        .await;
    let id = common::user_id_of(app, &name).await;
    let pool = app.db.clone();
    common::defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM tool_invocation WHERE user_id = $1",
            "DELETE FROM users WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(id).execute(&pool).await;
        }
    });
    (name, cookies)
}

async fn body_string(response: axum::response::Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    String::from_utf8_lossy(&bytes).to_string()
}

/// GET `path` as the signed in `cookies`, on `host` when given.
async fn get_page(
    app: &TestApp,
    host: Option<&str>,
    cookies: &str,
    bucket: &str,
    path: &str,
) -> (StatusCode, String) {
    let mut request = Request::get(path).header("x-forwarded-for", test_ip_for(bucket));
    if let Some(host) = host {
        request = request.header(header::HOST, host);
    }
    let response = app
        .request_with_cookies(request.body(Body::empty()).unwrap(), cookies)
        .await;
    let status = response.status();
    (status, body_string(response).await)
}

/// POST the urlencoded `body` to `path`: the status, the `Location` and the
/// page.
async fn post_form(
    app: &TestApp,
    host: Option<&str>,
    cookies: &str,
    bucket: &str,
    path: &str,
    body: String,
) -> (StatusCode, Option<String>, String) {
    let mut request = Request::post(path)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .header("x-forwarded-for", test_ip_for(bucket));
    if let Some(host) = host {
        request = request.header(header::HOST, host);
    }
    let response = app
        .request_with_cookies(request.body(Body::from(body)).unwrap(), cookies)
        .await;
    let status = response.status();
    let location = response
        .headers()
        .get(header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    (status, location, body_string(response).await)
}

/// `pairs` urlencoded, after the form's own token and build id.
fn encoded(start: String, pairs: &[(&str, &str)]) -> String {
    let mut body = start;
    for (name, value) in pairs {
        body.push('&');
        body.push_str(&urlencoding::encode(name));
        body.push('=');
        body.push_str(&urlencoding::encode(value));
    }
    body
}

/// Open the form `form_id` at `path` and post `pairs` with it.
async fn submit(
    app: &TestApp,
    host: Option<&str>,
    cookies: &str,
    bucket: &str,
    path: &str,
    form_id: &str,
    pairs: &[(&str, &str)],
) -> (StatusCode, Option<String>, String) {
    let (status, html) = get_page(app, host, cookies, bucket, path).await;
    assert_eq!(status, StatusCode::OK, "GET {path}: {html}");
    let body = encoded(common::form_fields(&html, form_id), pairs);
    post_form(app, host, cookies, bucket, path, body).await
}

/// The field edit form of `field` of `item_type`, posted with `pairs`.
async fn submit_field(
    app: &TestApp,
    cookies: &str,
    bucket: &str,
    item_type: &str,
    field: &str,
    pairs: &[(&str, &str)],
) -> (StatusCode, Option<String>, String) {
    submit(
        app,
        None,
        cookies,
        bucket,
        &format!("/admin/structure/types/{item_type}/fields/{field}/edit"),
        "field_edit_form",
        pairs,
    )
    .await
}

/// What the type form posts for a type labelled `label`, beside its rules.
fn type_form_pairs<'a>(label: &'a str, machine_name: &'a str) -> Vec<(&'a str, &'a str)> {
    vec![
        ("label", label),
        ("machine_name", machine_name),
        ("description", ""),
        ("title_label", "Title"),
        ("preview_mode", "optional"),
        ("comment_mode", "open"),
        ("comment_threading", "threaded"),
        ("comment_order", "oldest"),
        ("comment_per_page", "50"),
        ("has_page", "1"),
        ("published_default", "1"),
        ("sitemap", "1"),
        ("sitemap_exclude_field", ""),
        ("moderation_workflow", "editorial"),
        ("allow_anonymous_release", "1"),
        ("_menus_shown", "1"),
    ]
}

/// The stored row of the type `item_type` as the main site reads it: label,
/// description and settings.
async fn stored(pool: &sqlx::PgPool, item_type: &str) -> (String, Option<String>, Value) {
    sqlx::query_as("SELECT label, description, settings FROM item_type_of(NULL, $1)")
        .bind(item_type)
        .fetch_one(pool)
        .await
        .unwrap_or_else(|e| panic!("read the type {item_type}: {e}"))
}

/// The stored definition of `field` in `settings`.
fn field_of<'a>(settings: &'a Value, field: &str) -> &'a Value {
    settings["fields"]
        .as_array()
        .and_then(|fields| fields.iter().find(|f| f["field_name"] == field))
        .unwrap_or_else(|| panic!("no field {field} in {settings}"))
}

/// The value of the input named `name` on `html`.
fn input_value(html: &str, name: &str) -> Option<String> {
    common::input_value_in(html, name)
}

/// Whether `html` shows a refusal beside the control named `name`: the
/// control is marked invalid and its message follows it.
fn refused_beside(html: &str, name: &str) -> bool {
    html.contains(&format!(r#"id="{name}-error""#)) && html.contains(&format!(r#"name="{name}""#))
}

/// POST JSON to an item route with the CSRF token of the form at
/// `form_path`.
async fn json_write(
    app: &TestApp,
    cookies: &str,
    bucket: &str,
    form_path: &str,
    post_path: &str,
    body: Value,
) -> (StatusCode, Value) {
    let (status, html) = get_page(app, None, cookies, bucket, form_path).await;
    assert_eq!(status, StatusCode::OK, "{html}");
    let csrf = input_value(&html, "_token").expect("csrf token");
    let response = app
        .request_with_cookies(
            Request::post(post_path)
                .header(header::CONTENT_TYPE, "application/json")
                .header("X-CSRF-Token", &csrf)
                .header("x-forwarded-for", test_ip_for(bucket))
                .body(Body::from(body.to_string()))
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    let text = body_string(response).await;
    (
        status,
        serde_json::from_str(&text).unwrap_or(Value::String(text)),
    )
}

/// The `(field, code)` of every detail of a 422 body.
fn codes(body: &Value) -> Vec<(String, String)> {
    body["details"]
        .as_array()
        .unwrap_or_else(|| panic!("a 422 lists its details: {body}"))
        .iter()
        .map(|d| {
            (
                d["field"].as_str().unwrap_or_default().to_string(),
                d["code"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect()
}

async fn count_titled(pool: &sqlx::PgPool, title: &str) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM item WHERE title = $1")
        .bind(title)
        .fetch_one(pool)
        .await
        .unwrap()
}

// =============================================================================
// Export of one type, through the real export
// =============================================================================

/// The kernel's storage seen through one item type: `export_config` writes
/// that type alone, so a test exports what it made and nothing another test
/// is making beside it.
struct OneType {
    inner: DirectConfigStorage,
    item_type: String,
}

#[async_trait]
impl ConfigStorage for OneType {
    async fn load(&self, entity_type: &str, id: &str) -> anyhow::Result<Option<ConfigEntity>> {
        self.inner.load(entity_type, id).await
    }

    async fn save(&self, entity: &ConfigEntity) -> anyhow::Result<()> {
        self.inner.save(entity).await
    }

    async fn delete(&self, entity_type: &str, id: &str) -> anyhow::Result<bool> {
        self.inner.delete(entity_type, id).await
    }

    async fn list(
        &self,
        entity_type: &str,
        _filter: Option<&ConfigFilter>,
    ) -> anyhow::Result<Vec<ConfigEntity>> {
        if entity_type != entity_types::ITEM_TYPE {
            return Ok(Vec::new());
        }
        Ok(self
            .inner
            .load(entity_type, &self.item_type)
            .await?
            .into_iter()
            .collect())
    }
}

// =============================================================================
// Constraints and rules set in the admin
// =============================================================================

/// One value a constraint or a rule refuses: the fields the JSON API posts,
/// the refusal it gives (field, code), the item form's controls and the
/// form's message.
type Refusal = (
    Value,
    (&'static str, &'static str),
    Vec<(&'static str, &'static str)>,
    &'static str,
);

/// `max_length`, a range, a pattern and one rule of each kind, set on the
/// field and type forms, are stored, exported, imported into a clean site
/// unchanged, and enforced through the item form and the JSON API. A rule
/// row is added and removed by submitting the form. On `main` the field
/// form keeps none of the constraints and the type form has no rules.
#[test]
fn constraints_and_rules_set_in_the_admin_round_trip_and_are_enforced() {
    run_test(async {
        let app = shared_app().await;
        let item_type = probe_type(app).await;
        let (bucket, cookies) = admin_session(app, "fca-set").await;

        let (status, location, html) = submit_field(
            app,
            &cookies,
            &bucket,
            &item_type,
            "code",
            &[
                ("label", "Code"),
                ("cardinality", "1"),
                ("max_length", "5"),
                ("pattern", "[a-z]+"),
                ("op", ""),
            ],
        )
        .await;
        assert!(status.is_redirection(), "code saved: {status} {html}");
        assert!(location.is_some());
        let (status, _, html) = submit_field(
            app,
            &cookies,
            &bucket,
            &item_type,
            "rank",
            &[
                ("label", "Rank"),
                ("cardinality", "1"),
                ("min", "1"),
                ("max", "10"),
                ("op", ""),
            ],
        )
        .await;
        assert!(status.is_redirection(), "rank saved: {status} {html}");

        // A rule row is added and removed by submitting, with no script.
        let edit = format!("/admin/structure/types/{item_type}/edit");
        let mut pairs = type_form_pairs(&item_type, &item_type);
        pairs.extend([("new_rule_kind", "compare"), ("add_rule", "")]);
        let (status, _, html) = submit(
            app,
            None,
            &cookies,
            &bucket,
            &edit,
            "content_type_form",
            &pairs,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "adding a row shows the form again");
        assert!(html.contains(r#"name="rule_0_left""#), "{html}");
        let body = encoded(
            common::form_fields(&html, "content_type_form"),
            &[
                type_form_pairs(&item_type, &item_type),
                vec![
                    ("rule_0_kind", "compare"),
                    ("rule_0_left", "opens"),
                    ("rule_0_op", "lt"),
                    ("rule_0_right", "closes"),
                    ("remove_rule_0", ""),
                ],
            ]
            .concat(),
        );
        let (status, _, html) = post_form(app, None, &cookies, &bucket, &edit, body).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "removing a row shows the form again"
        );
        assert!(!html.contains(r#"name="rule_0_left""#), "{html}");

        let mut pairs = type_form_pairs(&item_type, &item_type);
        pairs.extend([
            ("title_max_length", "40"),
            ("rule_0_kind", "at_least_one"),
            ("rule_0_names[]", "code"),
            ("rule_0_names[]", "detail"),
            ("rule_1_kind", "compare"),
            ("rule_1_left", "opens"),
            ("rule_1_op", "lt"),
            ("rule_1_right", "closes"),
            ("rule_2_kind", "required_when"),
            ("rule_2_field", "detail"),
            ("rule_2_when_field", "topic"),
            ("rule_2_when", "equals"),
            ("rule_2_equals", "other"),
            ("op", ""),
        ]);
        let (status, _, html) = submit(
            app,
            None,
            &cookies,
            &bucket,
            &edit,
            "content_type_form",
            &pairs,
        )
        .await;
        assert!(status.is_redirection(), "rules saved: {status} {html}");

        let (_, _, settings) = stored(&app.db, &item_type).await;
        assert_eq!(
            field_of(&settings, "code")["settings"]["constraints"],
            json!({ "max_length": 5, "pattern": "[a-z]+" })
        );
        assert_eq!(
            field_of(&settings, "rank")["settings"]["constraints"],
            json!({ "min": 1, "max": 10 })
        );
        let rules = json!([
            { "at_least_one": ["code", "detail"] },
            { "compare": { "left": "opens", "op": "lt", "right": "closes" } },
            { "required_when": { "field": "detail",
                                 "when": { "field": "topic", "equals": "other" } } }
        ]);
        assert_eq!(settings["rules"], rules);
        assert_eq!(settings["title_constraints"], json!({ "max_length": 40 }));

        // Each value a constraint or a rule refuses: the fields the JSON API
        // posts, the refusal it gives (field, code), the form's controls and
        // the form's message.
        let cases: Vec<Refusal> = vec![
            (
                json!({ "code": "toolong", "rank": 3 }),
                ("code", "max_length"),
                vec![("code", "toolong"), ("rank", "3")],
                "Code must be at most 5 characters.",
            ),
            (
                json!({ "code": "ABC", "rank": 3 }),
                ("code", "pattern"),
                vec![("code", "ABC"), ("rank", "3")],
                "Code is not in the required format.",
            ),
            (
                json!({ "code": "ok", "rank": 11 }),
                ("rank", "max"),
                vec![("code", "ok"), ("rank", "11")],
                "Rank must be at most 10.",
            ),
            (
                json!({ "rank": 3 }),
                ("code", "at_least_one"),
                vec![("rank", "3")],
                "Enter at least one of Code or Detail.",
            ),
            (
                json!({ "code": "ok", "opens": "2027-06-02", "closes": "2027-06-01" }),
                ("opens", "compare"),
                vec![
                    ("code", "ok"),
                    ("opens", "2027-06-02"),
                    ("closes", "2027-06-01"),
                ],
                "Opens must be before Closes.",
            ),
            (
                json!({ "code": "ok", "topic": "other" }),
                ("detail", "required_when"),
                vec![("code", "ok"), ("topic", "other")],
                "Detail is required when Topic is other.",
            ),
        ];

        // Enforced through the JSON API.
        // Short: the type's titles are at most 40 characters now.
        let marker = Uuid::now_v7().simple().to_string()[24..].to_string();
        let add = format!("/item/add/{item_type}");
        for (fields, expected, _, _) in &cases {
            let title = format!("fca api {marker} {}", expected.1);
            let (status, body) = json_write(
                app,
                &cookies,
                &bucket,
                &add,
                &add,
                json!({ "title": title, "status": 1, "fields": fields }),
            )
            .await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{fields}: {body}");
            assert_eq!(
                codes(&body),
                vec![(expected.0.to_string(), expected.1.to_string())],
                "{fields}"
            );
            assert_eq!(count_titled(&app.db, &title).await, 0);
        }

        // Enforced through the item form, each with its own message.
        let form_path = format!("/admin/content/add/{item_type}");
        for (n, (_, _, pairs, message)) in cases.iter().enumerate() {
            let title = format!("fca form {marker} {n}");
            let (status, html) = get_page(app, None, &cookies, &bucket, &form_path).await;
            assert_eq!(status, StatusCode::OK);
            let body = encoded(
                format!(
                    "_token={}&_form_build_id={}",
                    urlencoding::encode(&input_value(&html, "_token").unwrap()),
                    urlencoding::encode(&input_value(&html, "_form_build_id").unwrap())
                ),
                &[
                    vec![("title", title.as_str()), ("status", "1")],
                    pairs.clone(),
                ]
                .concat(),
            );
            let (status, _, html) = post_form(app, None, &cookies, &bucket, &form_path, body).await;
            assert!(!status.is_redirection(), "the form saved it: {message}");
            assert!(html.contains(message), "{message}: {html}");
            assert_eq!(count_titled(&app.db, &title).await, 0);
        }

        // Exported through the real export, imported into a clean site: the
        // same constraints and rules, and no bookkeeping in the file.
        let dir = tempfile::tempdir().unwrap();
        let one = OneType {
            inner: DirectConfigStorage::new(app.db.clone()),
            item_type: item_type.clone(),
        };
        export_config(&one, &app.db, dir.path(), false)
            .await
            .expect("export the type");
        let file = dir.path().join(format!("item_type.{item_type}.yml"));
        let yaml = std::fs::read_to_string(&file).expect("the type's file");
        assert!(!yaml.contains("declared"), "{yaml}");
        let clean = common::migrated_db::migrated_scratch_file_copy("fca_clean").await;
        import_config(
            &DirectConfigStorage::new(clean.pool().clone()),
            clean.pool(),
            dir.path(),
            false,
        )
        .await
        .expect("import into a clean site");
        let (_, _, imported) = stored(clean.pool(), &item_type).await;
        for field in ["code", "rank"] {
            assert_eq!(
                field_of(&imported, field)["settings"]["constraints"],
                field_of(&settings, field)["settings"]["constraints"],
                "{field}"
            );
        }
        assert_eq!(imported["rules"], rules);
        assert_eq!(imported["title_constraints"], settings["title_constraints"]);

        // Enforced on the clean site: its own registry reads the imported
        // type, and the kernel's one judgement of a write (every write path
        // calls it) refuses each value as the first site did.
        let registry = ContentTypeRegistry::new(
            clean.pool().clone(),
            Duration::from_secs(60),
            Default::default(),
        );
        registry
            .reload_from_db()
            .await
            .expect("load the imported type");
        let def = registry
            .get(&item_type)
            .expect("the imported type is loaded");
        let type_rules = registry.rules_of(&item_type).await.expect("its rules");
        for (fields, expected, _, _) in &cases {
            let refused = trovato_kernel::content::item_checks::check_write(
                &def.fields,
                &type_rules,
                Some(fields),
                None,
                trovato_kernel::content::item_checks::Titles {
                    input: "fca clean",
                    stored: None,
                    status: Some(1),
                    stored_status: None,
                },
                &std::collections::HashMap::new(),
                &trovato_kernel::content::field_kinds::FieldKinds::default(),
            );
            let codes: Vec<(String, String)> = refused
                .iter()
                .map(|e| (e.field.clone(), e.code.to_string()))
                .collect();
            assert_eq!(
                codes,
                vec![(expected.0.to_string(), expected.1.to_string())],
                "on the clean site: {fields}"
            );
        }
        clean.drop_at_exit();
    });
}

/// An invalid pattern, a minimum above its maximum and a rule naming a field
/// the type does not have are refused on the form, each beside its own
/// control, and the form shows what was typed. Nothing is stored.
#[test]
fn bad_definitions_are_refused_beside_their_control_with_what_was_typed_kept() {
    run_test(async {
        let app = shared_app().await;
        let item_type = probe_type(app).await;
        let (bucket, cookies) = admin_session(app, "fca-bad").await;

        let (status, _, html) = submit_field(
            app,
            &cookies,
            &bucket,
            &item_type,
            "code",
            &[
                ("label", "Code"),
                ("cardinality", "1"),
                ("pattern", "([a-z"),
                ("op", ""),
            ],
        )
        .await;
        assert_eq!(status, StatusCode::OK, "a bad pattern is not saved");
        assert!(refused_beside(&html, "pattern"), "{html}");
        assert_eq!(input_value(&html, "pattern").as_deref(), Some("([a-z"));

        let (status, _, html) = submit_field(
            app,
            &cookies,
            &bucket,
            &item_type,
            "rank",
            &[
                ("label", "Rank"),
                ("cardinality", "1"),
                ("min", "10"),
                ("max", "1"),
                ("op", ""),
            ],
        )
        .await;
        assert_eq!(status, StatusCode::OK, "an inverted range is not saved");
        assert!(refused_beside(&html, "min"), "{html}");
        assert_eq!(input_value(&html, "min").as_deref(), Some("10"));
        assert_eq!(input_value(&html, "max").as_deref(), Some("1"));

        let mut pairs = type_form_pairs(&item_type, &item_type);
        pairs.extend([
            ("rule_0_kind", "compare"),
            ("rule_0_left", "opens"),
            ("rule_0_op", "lt"),
            ("rule_0_right", "nosuch"),
            ("op", ""),
        ]);
        let (status, _, html) = submit(
            app,
            None,
            &cookies,
            &bucket,
            &format!("/admin/structure/types/{item_type}/edit"),
            "content_type_form",
            &pairs,
        )
        .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "a rule naming no field is not saved"
        );
        assert!(refused_beside(&html, "rule_0_right"), "{html}");
        assert!(
            html.contains(r#"<option value="nosuch" selected>"#),
            "the field typed is shown: {html}"
        );

        let (_, _, settings) = stored(&app.db, &item_type).await;
        assert!(
            field_of(&settings, "code")["settings"]
                .get("constraints")
                .is_none_or(Value::is_null)
        );
        assert!(
            field_of(&settings, "rank")["settings"]
                .get("constraints")
                .is_none_or(Value::is_null)
        );
        assert!(settings.get("rules").is_none_or(Value::is_null));
    });
}

/// A constraint that items already stored break is set, with the count of
/// those items on the form; such an item, its value left alone, still saves.
#[test]
fn a_constraint_stored_items_break_is_set_with_their_count() {
    run_test(async {
        let app = shared_app().await;
        let item_type = probe_type(app).await;
        let (bucket, cookies) = admin_session(app, "fca-old").await;
        let author = common::user_id_of(app, &bucket).await;
        let mut ids = Vec::new();
        for code in ["muchtoolong", "alsotoolong", "ok"] {
            let item = app
                .state
                .items()
                .create(
                    trovato_kernel::models::CreateItem {
                        item_type: item_type.clone(),
                        title: format!("fca old {code}"),
                        author_id: author,
                        status: Some(1),
                        promote: None,
                        sticky: None,
                        fields: Some(json!({ "code": code })),
                        stage_id: None,
                        language: None,
                        log: None,
                    },
                    &trovato_kernel::tap::UserContext::administrator(
                        author,
                        vec!["administer site".to_string()],
                    ),
                )
                .await
                .expect("an item saved before the constraint");
            ids.push(item.id);
        }

        let (status, location, _) = submit_field(
            app,
            &cookies,
            &bucket,
            &item_type,
            "code",
            &[
                ("label", "Code"),
                ("cardinality", "1"),
                ("max_length", "5"),
                ("op", ""),
            ],
        )
        .await;
        assert!(status.is_redirection(), "the constraint is set");
        let (_, html) = get_page(app, None, &cookies, &bucket, location.as_deref().unwrap()).await;
        assert!(
            html.contains("2 items already hold a value this field now refuses"),
            "{html}"
        );

        // An edit leaving the old value alone saves.
        let (status, body) = json_write(
            app,
            &cookies,
            &bucket,
            &format!("/item/{}/edit", ids[0]),
            &format!("/item/{}/edit", ids[0]),
            json!({ "title": "fca old retitled" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");

        // A title rule stored titles break is set the same way, with their
        // count on the type's own form: "fca old retitled" and "fca old
        // alsotoolong" are longer than 12 characters, "fca old ok" is not.
        let edit = format!("/admin/structure/types/{item_type}/edit");
        let title_rule = |max: &'static str| {
            let mut pairs = type_form_pairs(&item_type, &item_type);
            pairs.extend([("title_max_length", max), ("op", "")]);
            pairs
        };
        let (status, location, html) = submit(
            app,
            None,
            &cookies,
            &bucket,
            &edit,
            "content_type_form",
            &title_rule("12"),
        )
        .await;
        assert!(status.is_redirection(), "the title rule is set: {html}");
        assert_eq!(location.as_deref(), Some(edit.as_str()));
        let (_, html) = get_page(app, None, &cookies, &bucket, &edit).await;
        assert!(
            html.contains("2 items already have a title these title rules refuse"),
            "{html}"
        );
        // Loosened, it counts nothing and says nothing.
        let (status, location, _) = submit(
            app,
            None,
            &cookies,
            &bucket,
            &edit,
            "content_type_form",
            &title_rule("200"),
        )
        .await;
        assert!(status.is_redirection());
        assert_eq!(location.as_deref(), Some("/admin/structure/types"));
    });
}

/// What only a translation breaks is counted too, as its item and once with it:
/// a value and a title a page shows, not those of a translation that was
/// removed, nor what it still holds of a field that is the same in every
/// language.
#[test]
fn a_constraint_a_translation_breaks_counts_its_item() {
    run_test(async {
        let app = shared_app().await;
        let item_type = probe_type(app).await;
        let (bucket, cookies) = admin_session(app, "fca-words").await;
        for (code, words, title, status) in [
            ("ok", "troppolungo", "una traduzione lunga", 1_i16),
            ("muchtoolong", "tropplungo", "tenu", 1),
            ("ok", "troppolungo", "una traduzione lunga", 0),
            ("ok", "no", "tenu", 1),
        ] {
            let held = json!({ "code": code, "rank": 1 });
            let item = item_holding(&app.db, &item_type, held).await;
            translation_holding(&app.db, item, json!({ "code": words, "rank": 50 })).await;
            sqlx::query("UPDATE item SET title = $2, status = $3 WHERE host_id = $1 AND kind = 8")
                .bind(item)
                .bind(title)
                .bind(status)
                .execute(&app.db)
                .await
                .expect("title the translation");
        }

        let set = async |field: &str, pairs: &[(&str, &str)]| -> String {
            let (status, location, html) =
                submit_field(app, &cookies, &bucket, &item_type, field, pairs).await;
            assert!(status.is_redirection(), "{field} is set: {html}");
            get_page(app, None, &cookies, &bucket, location.as_deref().unwrap())
                .await
                .1
        };
        let code = [
            ("label", "Code"),
            ("cardinality", "1"),
            ("max_length", "5"),
            ("op", ""),
        ];
        let html = set("code", &code).await;
        assert!(
            html.contains("2 items already hold a value this field now refuses"),
            "{html}"
        );
        let rank = [
            ("label", "Rank"),
            ("cardinality", "1"),
            ("max", "10"),
            ("op", ""),
        ];
        let html = set("rank", &rank).await;
        assert!(!html.contains("this field now refuses"), "{html}");

        let edit = format!("/admin/structure/types/{item_type}/edit");
        let mut pairs = type_form_pairs(&item_type, &item_type);
        pairs.extend([("title_max_length", "12"), ("op", "")]);
        let (status, _, html) = submit(
            app,
            None,
            &cookies,
            &bucket,
            &edit,
            "content_type_form",
            &pairs,
        )
        .await;
        assert!(status.is_redirection(), "the title rule is set: {html}");
        let (_, html) = get_page(app, None, &cookies, &bucket, &edit).await;
        assert!(
            html.contains("1 item already has a title these title rules refuse"),
            "{html}"
        );
    });
}

// =============================================================================
// A plugin's declaration, merged setting by setting at every boot
// =============================================================================

/// The plugin whose type the reboot tests use: `blog`, with a required long
/// text `field_body` labelled "Body" and `field_tags` labelled "Tags".
const PLUGIN: &str = "trovato_blog";
const BLOG: &str = "blog";

/// The tests that rewrite `blog` take turns with every other that does, in
/// every process on the database, and put it back inside their turn.
static BLOG_TYPE: common::SiteLock = common::SiteLock::new("type:blog");

static DISPATCHER: OnceLock<Arc<TapDispatcher>> = OnceLock::new();

fn plugins_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins")
}

fn dispatcher() -> Arc<TapDispatcher> {
    DISPATCHER
        .get_or_init(|| {
            let mut runtime = PluginRuntime::new(&PluginConfig::default()).expect("create runtime");
            runtime
                .load_plugin(&plugins_dir().join(PLUGIN))
                .unwrap_or_else(|e| {
                    panic!("failed to load '{PLUGIN}': {e:#}; run ./scripts/ci-build-plugins.sh")
                });
            let runtime = Arc::new(runtime);
            let registry = Arc::new(TapRegistry::from_plugins(&runtime));
            Arc::new(TapDispatcher::new(runtime, registry))
        })
        .clone()
}

/// A boot: a new registry registers every type the plugin declares.
async fn reboot(app: &TestApp) {
    ContentTypeRegistry::new(app.db.clone(), Duration::from_secs(60), Default::default())
        .sync_from_plugins(&dispatcher())
        .await
        .expect("sync content types from plugins");
}

/// Take the turn with `blog`, put it back as it is when the test ends, and
/// boot once so the row holds the plugin's declaration.
async fn blog_turn(app: &TestApp) {
    BLOG_TYPE.hold().await;
    app.restore_content_type_on_exit(BLOG).await;
    reboot(app).await;
}

/// Rewrite the stored `blog` row with `edit`, as a past boot or an
/// administrator left it.
async fn rewrite_blog(app: &TestApp, edit: impl FnOnce(&mut String, &mut Value, &mut Value)) {
    let (mut label, description, mut settings) = stored(&app.db, BLOG).await;
    let mut description = Value::from(description);
    edit(&mut label, &mut description, &mut settings);
    sqlx::query("UPDATE item_type SET label = $2, description = $3, settings = $4 WHERE type = $1")
        .bind(BLOG)
        .bind(&label)
        .bind(description.as_str())
        .bind(&settings)
        .execute(&app.db)
        .await
        .expect("rewrite blog");
}

/// The stored definition of `field` of `blog`, to change in place.
fn blog_field<'a>(settings: &'a mut Value, field: &str) -> &'a mut Value {
    settings["fields"]
        .as_array_mut()
        .and_then(|fields| fields.iter_mut().find(|f| f["field_name"] == field))
        .unwrap_or_else(|| panic!("blog has no {field}"))
}

/// A field definition as a plugin declared it: the stored one without the
/// record of the declaration.
fn as_declared(field: &Value) -> Value {
    let mut declared = field.clone();
    if let Some(settings) = declared["settings"].as_object_mut() {
        settings.remove("declared");
    }
    declared
}

/// An administrator's change to a plugin field's label, `required` and a
/// constraint, and to the type's label and description, made on the admin
/// forms, survive the next boot. On `main` the boot put the plugin's back.
#[test]
fn admin_edits_to_a_plugin_type_and_field_survive_a_reboot() {
    run_test(async {
        let app = shared_app().await;
        blog_turn(app).await;
        app.state
            .content_types()
            .reload_from_db()
            .await
            .expect("reload");
        let (bucket, cookies) = admin_session(app, "fca-reboot").await;

        let (status, _, html) = submit_field(
            app,
            &cookies,
            &bucket,
            BLOG,
            "field_body",
            &[
                ("label", "Story"),
                ("cardinality", "1"),
                ("editor", "rich_text"),
                ("max_length", "5000"),
                ("op", ""),
            ],
        )
        .await;
        assert!(status.is_redirection(), "field saved: {status} {html}");
        let mut pairs = type_form_pairs("Journal", BLOG);
        pairs.retain(|(name, _)| *name != "description");
        pairs.extend([("description", "Written by the site"), ("op", "")]);
        let (status, _, html) = submit(
            app,
            None,
            &cookies,
            &bucket,
            &format!("/admin/structure/types/{BLOG}/edit"),
            "content_type_form",
            &pairs,
        )
        .await;
        assert!(status.is_redirection(), "type saved: {status} {html}");

        reboot(app).await;
        reboot(app).await;

        let (label, description, settings) = stored(&app.db, BLOG).await;
        assert_eq!(label, "Journal");
        assert_eq!(description.as_deref(), Some("Written by the site"));
        let body = field_of(&settings, "field_body");
        assert_eq!(body["label"], "Story");
        assert_eq!(body["required"], false);
        assert_eq!(body["settings"]["constraints"]["max_length"], 5000);
        assert_eq!(field_of(&settings, "field_tags")["label"], "Tags");
    });
}

/// A plugin update reaches every setting nobody changed, beside an
/// administrator's change to another setting of the same field: the
/// administrator's label stays and the plugin's new `required` arrives, and
/// the type label nobody changed takes the plugin's new one.
#[test]
fn a_plugin_update_reaches_what_nobody_changed_and_keeps_an_admins_change() {
    run_test(async {
        let app = shared_app().await;
        blog_turn(app).await;
        // As an older plugin version left the row, with one change of an
        // administrator's since: the plugin declared `field_body` optional
        // and the type "Blog", `field_tags` "Old tags", and an administrator
        // relabelled `field_body` "Story".
        rewrite_blog(app, |label, _, settings| {
            *label = "Blog".to_string();
            settings["declared"]["label"] = json!("Blog");
            let body = blog_field(settings, "field_body");
            let mut old = as_declared(body);
            old["required"] = json!(false);
            body["required"] = json!(false);
            body["label"] = json!("Story");
            body["settings"]["declared"] = old;
            let tags = blog_field(settings, "field_tags");
            let mut old = as_declared(tags);
            old["label"] = json!("Old tags");
            tags["label"] = json!("Old tags");
            tags["settings"]["declared"] = old;
        })
        .await;

        reboot(app).await;

        let (label, _, settings) = stored(&app.db, BLOG).await;
        assert_eq!(label, "Blog Post", "the type label nobody changed");
        let body = field_of(&settings, "field_body");
        assert_eq!(body["label"], "Story", "the administrator's label");
        assert_eq!(body["required"], true, "the plugin's new required");
        assert_eq!(field_of(&settings, "field_tags")["label"], "Tags");
    });
}

/// The first boot after the upgrade has no record of what the plugin
/// declared: a setting that differs from the plugin's is taken as an
/// administrator's and kept, on the type and on a field, and a second boot
/// keeps it too.
#[test]
fn the_first_boot_keeps_every_setting_that_differs_from_the_plugin() {
    run_test(async {
        let app = shared_app().await;
        blog_turn(app).await;
        rewrite_blog(app, |label, description, settings| {
            *label = "Journal".to_string();
            *description = json!("Written by the site");
            if let Some(settings) = settings.as_object_mut() {
                settings.remove("declared");
            }
            for field in ["field_body", "field_tags"] {
                let stored = blog_field(settings, field);
                if let Some(field_settings) = stored["settings"].as_object_mut() {
                    field_settings.remove("declared");
                }
            }
            let body = blog_field(settings, "field_body");
            body["label"] = json!("Story");
            body["required"] = json!(false);
        })
        .await;

        reboot(app).await;
        reboot(app).await;

        let (label, description, settings) = stored(&app.db, BLOG).await;
        assert_eq!(label, "Journal");
        assert_eq!(description.as_deref(), Some("Written by the site"));
        let body = field_of(&settings, "field_body");
        assert_eq!(body["label"], "Story");
        assert_eq!(body["required"], false);
        assert_eq!(field_of(&settings, "field_tags")["label"], "Tags");
    });
}

/// A plugin type exported after a boot carries no record of the plugin's
/// declaration in its file, though the row holds one; imported with changed
/// values, the type keeps the stored record, and the next boot keeps the
/// imported values as an administrator's.
#[test]
fn an_exported_plugin_type_has_no_record_and_its_imported_values_survive_a_reboot() {
    run_test(async {
        let app = shared_app().await;
        blog_turn(app).await;
        let (_, _, before) = stored(&app.db, BLOG).await;
        assert!(before.get("declared").is_some(), "the boot left no record");
        assert!(
            field_of(&before, "field_body")["settings"]
                .get("declared")
                .is_some(),
            "the boot left no field record"
        );

        let dir = tempfile::tempdir().unwrap();
        let one = OneType {
            inner: DirectConfigStorage::new(app.db.clone()),
            item_type: BLOG.to_string(),
        };
        export_config(&one, &app.db, dir.path(), false)
            .await
            .expect("export blog");
        let file = dir.path().join(format!("item_type.{BLOG}.yml"));
        let yaml = std::fs::read_to_string(&file).expect("blog's file");
        assert!(!yaml.contains("declared"), "{yaml}");

        let mut doc: Value = serde_yml::from_str(&yaml).expect("blog's file reads");
        doc["label"] = json!("Imported journal");
        for field in doc["settings"]["fields"].as_array_mut().unwrap() {
            if field["field_name"] == "field_body" {
                field["label"] = json!("Imported story");
                field["required"] = json!(false);
            }
        }
        std::fs::write(&file, serde_yml::to_string(&doc).unwrap()).unwrap();
        import_config(
            &DirectConfigStorage::new(app.db.clone()),
            &app.db,
            dir.path(),
            false,
        )
        .await
        .expect("import blog");
        let (_, _, imported) = stored(&app.db, BLOG).await;
        assert_eq!(
            imported["declared"], before["declared"],
            "the type's record"
        );
        assert_eq!(
            field_of(&imported, "field_body")["settings"]["declared"],
            field_of(&before, "field_body")["settings"]["declared"],
            "the field's record"
        );

        reboot(app).await;

        let (label, _, settings) = stored(&app.db, BLOG).await;
        assert_eq!(label, "Imported journal");
        let body = field_of(&settings, "field_body");
        assert_eq!(body["label"], "Imported story");
        assert_eq!(body["required"], false);
        assert_eq!(field_of(&settings, "field_tags")["label"], "Tags");
    });
}

/// A field the plugin stops declaring stays on the type, and the plugin page
/// names it.
#[test]
fn a_field_the_plugin_stops_declaring_stays_and_the_plugin_page_says_so() {
    run_test(async {
        let app = shared_app().await;
        blog_turn(app).await;
        // A field an older plugin version declared.
        rewrite_blog(app, |_, _, settings| {
            let mut gone = as_declared(blog_field(settings, "field_tags"));
            gone["field_name"] = json!("field_teaser");
            gone["label"] = json!("Teaser");
            gone["field_type"] = json!({ "Text": { "max_length": null } });
            let mut stored = gone.clone();
            stored["settings"] = json!({ "declared": gone });
            settings["fields"].as_array_mut().unwrap().push(stored);
        })
        .await;

        reboot(app).await;

        let (_, _, settings) = stored(&app.db, BLOG).await;
        assert_eq!(field_of(&settings, "field_teaser")["label"], "Teaser");
        let (_, cookies) = admin_session(app, "fca-gone").await;
        let (status, html) = get_page(app, None, &cookies, "fca-gone", "/admin/plugins").await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            html.contains(r#"data-undeclared-field="blog.field_teaser""#),
            "the plugin page does not name the field; blog holds {settings}"
        );
    });
}

// =============================================================================
// Config import: the dry run lists, and an import never deletes content
// =============================================================================

/// The stored type the import tests start from, on `pool`: `code` with
/// `max_length` 5 and `legacy`.
fn stored_type(name: &str) -> trovato_kernel::models::ItemType {
    trovato_kernel::models::ItemType {
        type_name: name.to_string(),
        label: "Import probe".to_string(),
        description: Some("import probe".to_string()),
        has_title: true,
        title_label: Some("Title".to_string()),
        plugin: "core".to_string(),
        settings: json!({ "fields": [
            { "field_name": "code", "field_type": { "Text": { "max_length": null } },
              "label": "Code", "required": false, "cardinality": 1,
              "settings": { "constraints": { "max_length": 5 } }, "personal_data": false },
            { "field_name": "legacy", "field_type": { "Text": { "max_length": null } },
              "label": "Legacy", "required": false, "cardinality": 1,
              "settings": {}, "personal_data": false }
        ] }),
        kind: "content".to_string(),
    }
}

/// The file the import tests import: label "Renamed probe", `code` with
/// `max_length` 8, and no `legacy`.
fn changed_file(name: &str) -> String {
    format!(
        "type: {name}\nlabel: Renamed probe\ndescription: import probe\nhas_title: true\n\
         title_label: Title\nplugin: core\nkind: content\nsettings:\n  fields:\n  \
         - field_name: code\n    field_type:\n      Text:\n        max_length: null\n    \
         label: Code\n    required: false\n    cardinality: 1\n    settings:\n      \
         constraints:\n        max_length: 8\n    personal_data: false\n"
    )
}

/// An item of `item_type` on `pool` holding `fields`.
async fn item_holding(pool: &sqlx::PgPool, item_type: &str, fields: Value) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO item (id, type, title, author_id, status, created, changed, fields, stage_id) \
         VALUES ($1, $2, 'held', $3, 1, 1, 1, $4, $5)",
    )
    .bind(id)
    .bind(item_type)
    .bind(Uuid::nil())
    .bind(&fields)
    .bind(trovato_kernel::models::stage::LIVE_STAGE_ID)
    .execute(pool)
    .await
    .expect("an item of the probe type");
    id
}

/// The French translation of `item`, holding `fields` as the kernel stores them.
async fn translation_holding(pool: &sqlx::PgPool, item: Uuid, fields: Value) {
    sqlx::query("INSERT INTO language (id, label) VALUES ('fr', 'French') ON CONFLICT DO NOTHING")
        .execute(pool)
        .await
        .expect("the site's second language");
    sqlx::query("SELECT translation_into_item($1, 'fr', 'tenu', $2, 1, 1, false, 1)")
        .bind(item)
        .bind(fields)
        .execute(pool)
        .await
        .expect("a translation of the item");
}

/// Run the `trovato` binary against `database_url`: its exit code and
/// everything it printed.
async fn cli(database_url: &str, args: &[&str]) -> (Option<i32>, String) {
    let work = tempfile::tempdir().expect("a work directory");
    let root = common::project_root();
    let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_trovato"))
        .env_clear()
        .current_dir(work.path())
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("DATABASE_URL", database_url)
        .env("REDIS_URL", trovato_test_utils::env::redis_url())
        .env("DATABASE_MAX_CONNECTIONS", "3")
        .env("RUST_LOG", "warn")
        .env("TEMPLATES_DIR", root.join("templates"))
        .env("STATIC_DIR", root.join("static"))
        .env("UPLOADS_DIR", work.path().join("uploads"))
        .env("THEMES_DIR", work.path().join("themes"))
        .env("PLUGINS_DIR", work.path().join("plugins"))
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .await
        .expect("run trovato");
    (
        out.status.code(),
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
    )
}

/// `trovato config import --dry-run` lists, per type, a changed label, a
/// changed constraint and a removed field, and writes nothing. On `main` it
/// printed a count of entities.
#[test]
fn a_dry_run_lists_what_the_import_would_replace_and_writes_nothing() {
    run_test(async {
        let db = common::migrated_db::migrated_scratch_file_copy("fca_dry").await;
        let name = "fca_dry_probe";
        DirectConfigStorage::new(db.pool().clone())
            .save(&ConfigEntity::ItemType(stored_type(name)))
            .await
            .expect("store the probe type");
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(format!("item_type.{name}.yml")),
            changed_file(name),
        )
        .unwrap();

        let (code, out) = cli(
            &db.url(),
            &[
                "config",
                "import",
                dir.path().to_str().unwrap(),
                "--dry-run",
            ],
        )
        .await;
        assert_eq!(code, Some(0), "{out}");
        let lines: Vec<&str> = out.lines().filter(|l| l.contains(name)).collect();
        let has = |words: &[&str]| lines.iter().any(|l| words.iter().all(|w| l.contains(w)));
        assert!(
            has(&["label", "Import probe", "Renamed probe"]),
            "the label: {out}"
        );
        assert!(
            has(&["code", "max_length", "5", "8"]),
            "the constraint: {out}"
        );
        assert!(has(&["legacy", "removed"]), "the removed field: {out}");

        let (label, _, settings) = stored(db.pool(), name).await;
        db.drop_at_exit();
        assert_eq!(label, "Import probe", "a dry run wrote the label");
        assert_eq!(
            field_of(&settings, "code")["settings"]["constraints"]["max_length"],
            5
        );
        assert_eq!(field_of(&settings, "legacy")["label"], "Legacy");
    });
}

/// An import that would drop a field holding values stops before writing
/// anything, naming the type, the field and how many items hold it, values
/// in an open stage revision included; with the field empty everywhere the
/// same import goes through. On `main` the field was dropped.
#[test]
fn an_import_never_drops_a_field_holding_values() {
    run_test(async {
        let db = common::migrated_db::migrated_scratch_file_copy("fca_drop").await;
        let pool = db.pool().clone();
        let storage = DirectConfigStorage::new(pool.clone());
        let name = "fca_drop_probe";
        storage
            .save(&ConfigEntity::ItemType(stored_type(name)))
            .await
            .expect("store the probe type");
        let live = item_holding(&pool, name, json!({ "code": "a", "legacy": "kept" })).await;
        // A second value only in a stage's open revision of an item.
        let staged = item_holding(&pool, name, json!({ "code": "b" })).await;
        let stage = trovato_kernel::models::stage::Stage::create(
            &pool,
            trovato_kernel::models::stage::CreateStage {
                label: "fca stage".to_string(),
                machine_name: "fca_stage".to_string(),
                description: None,
                visibility: None,
                is_default: None,
                weight: None,
            },
        )
        .await
        .expect("a stage")
        .id;
        let revision = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, stage_id) \
             VALUES ($1, $2, $3, 'held', 1, $4, 1, $5)",
        )
        .bind(revision)
        .bind(staged)
        .bind(Uuid::nil())
        .bind(json!({ "code": "b", "legacy": "staged" }))
        .bind(stage)
        .execute(&pool)
        .await
        .expect("a stage revision");
        sqlx::query(
            "INSERT INTO stage_item_revision (stage_id, item_id, revision_id, staged_at) \
             VALUES ($1, $2, $3, 1)",
        )
        .bind(stage)
        .bind(staged)
        .bind(revision)
        .execute(&pool)
        .await
        .expect("the stage's open revision");

        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(format!("item_type.{name}.yml")),
            changed_file(name),
        )
        .unwrap();
        // A second file of the set, which must not be written either.
        std::fs::write(
            dir.path().join("category.fca_drop_topics.yml"),
            "id: fca_drop_topics\nlabel: Topics\ndescription: null\nhierarchy: 0\nweight: 0\n",
        )
        .unwrap();

        let err = import_config(&storage, &pool, dir.path(), false)
            .await
            .expect_err("an import dropping a field with values stops");
        let message = format!("{err:#}");
        assert!(message.contains(name), "{message}");
        assert!(message.contains("legacy"), "{message}");
        assert!(message.contains("2 items"), "{message}");
        let (label, _, settings) = stored(&pool, name).await;
        assert_eq!(label, "Import probe", "the refused import wrote the type");
        assert_eq!(field_of(&settings, "legacy")["label"], "Legacy");
        let topics: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM category WHERE id = $1")
            .bind("fca_drop_topics")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(topics, 0, "the refused import wrote another file");

        // Emptied everywhere, the field may go.
        sqlx::query("UPDATE item SET fields = fields - 'legacy' WHERE id = $1")
            .bind(live)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM stage_item_revision WHERE stage_id = $1")
            .bind(stage)
            .execute(&pool)
            .await
            .unwrap();
        import_config(&storage, &pool, dir.path(), false)
            .await
            .expect("an import dropping an empty field goes through");
        let (label, _, settings) = stored(&pool, name).await;
        db.drop_at_exit();
        assert_eq!(label, "Renamed probe");
        assert!(
            settings["fields"]
                .as_array()
                .unwrap()
                .iter()
                .all(|f| f["field_name"] != "legacy")
        );
    });
}

/// A value held only in a translation counts, and a value the kernel judges
/// empty does not: a long text wrapper around nothing, blank text and a list
/// of empty values hold nothing, so a field holding only those may go.
#[test]
fn an_import_counts_translated_values_and_judges_empty_as_the_kernel_does() {
    run_test(async {
        let db = common::migrated_db::migrated_scratch_file_copy("fca_translated").await;
        let pool = db.pool().clone();
        let storage = DirectConfigStorage::new(pool.clone());
        let name = "fca_translated_probe";
        storage
            .save(&ConfigEntity::ItemType(stored_type(name)))
            .await
            .expect("store the probe type");
        for empty in [
            json!({ "value": "", "format": "basic_html" }),
            json!("   "),
            json!(["", null]),
        ] {
            item_holding(&pool, name, json!({ "code": "a", "legacy": empty })).await;
        }
        let translated = item_holding(&pool, name, json!({ "code": "b" })).await;
        translation_holding(
            &pool,
            translated,
            json!({ "code": "b", "legacy": "traduit" }),
        )
        .await;

        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(format!("item_type.{name}.yml")),
            changed_file(name),
        )
        .unwrap();
        let err = import_config(&storage, &pool, dir.path(), false)
            .await
            .expect_err("a translated value stops the import");
        let message = format!("{err:#}");
        assert!(message.contains("legacy"), "{message}");
        assert!(message.contains("1 item holds"), "{message}");
        let (label, _, _) = stored(&pool, name).await;
        assert_eq!(label, "Import probe", "the refused import wrote the type");

        sqlx::query("UPDATE item SET status = 0 WHERE host_id = $1 AND kind = 8")
            .bind(translated)
            .execute(&pool)
            .await
            .unwrap();
        import_config(&storage, &pool, dir.path(), false)
            .await
            .expect("only empty values left: the field may go");
        let (label, _, _) = stored(&pool, name).await;
        db.drop_at_exit();
        assert_eq!(label, "Renamed probe");
    });
}

/// The title a translation has of a link is a value of the field, though it is
/// stored apart from the link, and so is a value of the translation of an item
/// on a stage. Each item counts once, a title that is blank holds nothing, and
/// the words of a removed translation do not count.
#[test]
fn a_links_translated_title_and_a_translation_on_a_stage_count() {
    run_test(async {
        use trovato_kernel::content::type_import::count_holding_in;
        use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
        let db = common::migrated_db::migrated_scratch_file_copy("fca_link").await;
        let pool = db.pool().clone();
        let name = "fca_link_probe";
        let mut stored = stored_type(name);
        stored.settings = json!({ "fields": [
            { "field_name": "booking", "field_type": "Link", "label": "Booking" },
            { "field_name": "legacy", "field_type": "TextLong", "label": "Legacy" }
        ] });
        DirectConfigStorage::new(pool.clone())
            .save(&ConfigEntity::ItemType(stored))
            .await
            .expect("store the probe type");
        let held = async || -> Vec<i64> {
            let fields = ["booking".to_string(), "legacy".to_string()];
            count_holding_in(&pool, DEFAULT_TENANT_ID, name, &fields)
                .await
                .unwrap()
                .into_values()
                .collect()
        };
        let link = json!({ "booking": { "uri": "/book", "title": "Book" } });
        let empty_link = async |item: Uuid| {
            sqlx::query("UPDATE item SET fields = '{}' WHERE id = $1")
                .bind(item)
                .execute(&pool)
                .await
                .unwrap();
        };
        let titled = item_holding(&pool, name, link.clone()).await;
        let words = json!({ "booking": { "uri": "/book", "title": "Réserver" } });
        translation_holding(&pool, titled, words).await;
        assert_eq!(held().await, [1, 0], "the item and its translation are one");
        empty_link(titled).await;
        assert_eq!(held().await, [1, 0], "the title alone");
        let blank = item_holding(&pool, name, link).await;
        translation_holding(
            &pool,
            blank,
            json!({ "booking": { "uri": "/book", "title": "" } }),
        )
        .await;
        empty_link(blank).await;
        assert_eq!(held().await, [1, 0], "a blank title holds nothing");
        sqlx::query("UPDATE item SET status = 0 WHERE host_id = $1 AND kind = 8")
            .bind(titled)
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(held().await, [0, 0], "removed");

        let stage = trovato_kernel::models::stage::Stage::create(
            &pool,
            trovato_kernel::models::stage::CreateStage {
                label: "Spring".to_string(),
                machine_name: "spring".to_string(),
                description: None,
                visibility: None,
                is_default: None,
                weight: None,
            },
        )
        .await
        .expect("a stage");
        let staged = item_holding(&pool, name, json!({})).await;
        sqlx::query("UPDATE item SET stage_id = $1 WHERE id = $2")
            .bind(stage.id)
            .bind(staged)
            .execute(&pool)
            .await
            .unwrap();
        translation_holding(&pool, staged, json!({ "legacy": "tenu" })).await;
        let counted = held().await;
        db.drop_at_exit();
        assert_eq!(counted, [0, 1], "on a stage");
    });
}

/// The type's write waits for a value being written to one of its items, and
/// then refuses to drop the field: the count and the write see the same
/// values, so a removal never commits over a value that arrived between
/// them.
#[test]
fn the_type_write_waits_for_a_value_being_written_and_then_keeps_its_field() {
    run_test(async {
        let db = common::migrated_db::migrated_scratch_file_copy("fca_race").await;
        let pool = db.pool().clone();
        let name = "fca_race_probe";
        DirectConfigStorage::new(pool.clone())
            .save(&ConfigEntity::ItemType(stored_type(name)))
            .await
            .expect("store the probe type");
        let item = item_holding(&pool, name, json!({ "code": "a" })).await;

        // A writer fills the field and has not committed yet.
        let mut writer = pool.begin().await.unwrap();
        sqlx::query("UPDATE item SET fields = fields || '{\"legacy\": \"late\"}' WHERE id = $1")
            .bind(item)
            .execute(&mut *writer)
            .await
            .unwrap();
        let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *writer)
            .await
            .unwrap();

        let mut without_legacy = stored_type(name);
        without_legacy.label = "Renamed probe".to_string();
        without_legacy.settings["fields"]
            .as_array_mut()
            .unwrap()
            .retain(|f| f["field_name"] != "legacy");
        let import = tokio::spawn({
            let pool = pool.clone();
            async move {
                DirectConfigStorage::new(pool)
                    .save(&ConfigEntity::ItemType(without_legacy))
                    .await
            }
        });
        // Until the type's write waits on the writer, or ends without
        // waiting. `pg_blocking_pids` sees every session's locks, while the
        // wait columns of `pg_stat_activity` are blank for another role's
        // session: in CI the app role acts as its owner role, and the loop
        // never saw the write wait.
        loop {
            let waiting: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM pg_stat_activity \
                 WHERE $1 = ANY(pg_blocking_pids(pid)))",
            )
            .bind(holder)
            .fetch_one(&pool)
            .await
            .unwrap();
            if waiting || import.is_finished() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        writer.commit().await.unwrap();

        let result = import.await.expect("the import task");
        let message = format!("{:#}", result.expect_err("the late value keeps its field"));
        assert!(message.contains("legacy"), "{message}");
        assert!(message.contains("1 item holds"), "{message}");
        let (label, _, settings) = stored(&pool, name).await;
        db.drop_at_exit();
        assert_eq!(label, "Import probe", "the refused write changed the type");
        assert_eq!(field_of(&settings, "legacy")["label"], "Legacy");
    });
}

// =============================================================================
// A site owner's own types
// =============================================================================

/// The scope of a request on `tenant`'s own host.
fn scope_of(tenant: Uuid) -> Scope {
    Scope {
        tenant,
        network_host: false,
    }
}

/// A site's own type with `topic` and `detail`, removed when the test ends.
async fn own_type(app: &TestApp, tenant: Uuid, name: &str) {
    tenant_scope::scope(
        scope_of(tenant),
        app.state.content_types().create(
            name,
            "Site probe",
            None,
            json!({ "fields": [
                { "field_name": "topic", "field_type": { "Text": { "max_length": null } },
                  "label": "Topic" },
                { "field_name": "detail", "field_type": { "Text": { "max_length": null } },
                  "label": "Detail" }
            ] }),
        ),
    )
    .await
    .expect("create the site's own type");
    let (db, name) = (app.db.clone(), name.to_string());
    common::defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM site_item_type WHERE tenant_id = $1 AND type = $2")
            .bind(tenant)
            .bind(&name)
            .execute(&db)
            .await;
    });
}

/// The settings of `tenant`'s own type `name`.
async fn own_settings(app: &TestApp, tenant: Uuid, name: &str) -> Value {
    sqlx::query_scalar("SELECT settings FROM site_item_type WHERE tenant_id = $1 AND type = $2")
        .bind(tenant)
        .bind(name)
        .fetch_one(&app.db)
        .await
        .expect("the site's type")
}

/// The owner of the site `tenant`, signed in on `host`.
async fn owner_on(app: &TestApp, tenant: Uuid, host: &str) -> String {
    let name = common::username("fca_owner");
    app.create_test_user(&name, PASSWORD, &format!("{name}@own-site.invalid"))
        .await;
    let user = trovato_kernel::models::User::find_by_name(&app.db, &name)
        .await
        .expect("load the owner")
        .expect("the owner exists");
    let (db, id) = (app.db.clone(), user.id);
    common::defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(&db)
            .await;
    });
    let machine: String = sqlx::query_scalar("SELECT machine_name FROM tenant WHERE id = $1")
        .bind(tenant)
        .fetch_one(&app.db)
        .await
        .expect("the site's machine name");
    app.put_account_on_tenant(user.id, tenant).await;
    trovato_kernel::services::site_roles::add_member(
        &app.db,
        &machine,
        &name,
        &[trovato_kernel::services::site_roles::OWNER],
    )
    .await
    .expect("make the owner");
    app.state.permissions().invalidate_all();
    app.put_account_on_host(&name, host).await;
    app.state.lockout().clear_all(&name).await.ok();
    let ip = test_ip_for(&name);
    app.state.rate_limiter().reset("login", &ip).await.ok();
    let response = app
        .request(
            Request::post("/user/login/json")
                .header(header::HOST, host)
                .header(header::CONTENT_TYPE, "application/json")
                .header("x-forwarded-for", &ip)
                .body(Body::from(
                    json!({ "username": name, "password": PASSWORD }).to_string(),
                ))
                .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK, "the owner signs in");
    extract_cookies(&response)
}

/// A site's owner sets rules on the site's own type through the type form,
/// and reaches neither another site's type nor a network type with it.
#[test]
fn an_owner_edits_rules_on_their_own_sites_type_and_no_other() {
    run_test(async {
        let app = common::own_site::host_app();
        let a = common::own_site::own_site("fca-a").await;
        let b = common::own_site::own_site("fca-b").await;
        let name = format!("fca_site_{}", &Uuid::now_v7().simple().to_string()[24..]);
        own_type(app, a.tenant, &name).await;
        own_type(app, b.tenant, &name).await;
        let cookies = owner_on(app, a.tenant, &a.host).await;
        let bucket = "fca-site-owner";
        let edit = format!("/admin/structure/types/{name}/edit");

        let mut pairs = type_form_pairs("Site probe", &name);
        pairs.extend([
            ("rule_0_kind", "required_when"),
            ("rule_0_field", "detail"),
            ("rule_0_when_field", "topic"),
            ("rule_0_when", "not_empty"),
            ("op", ""),
        ]);
        let (status, _, html) = submit(
            app,
            Some(&a.host),
            &cookies,
            bucket,
            &edit,
            "content_type_form",
            &pairs,
        )
        .await;
        assert!(status.is_redirection(), "the owner saves: {status} {html}");
        assert_eq!(
            own_settings(app, a.tenant, &name).await["rules"],
            json!([{ "required_when": { "field": "detail",
                                         "when": { "field": "topic", "not_empty": true } } }])
        );
        assert!(
            own_settings(app, b.tenant, &name)
                .await
                .get("rules")
                .is_none_or(Value::is_null),
            "B's type took A's rule"
        );

        // On B's host the owner of A holds nothing, and on A's host a type
        // the kernel ships is A's to edit, for A alone.
        let (status, _) = get_page(app, Some(&b.host), &cookies, bucket, &edit).await;
        assert_ne!(status, StatusCode::OK, "A's owner opened B's type");
        let (status, html) = get_page(
            app,
            Some(&a.host),
            &cookies,
            bucket,
            "/admin/structure/types/page/edit",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{html}");
    });
}

/// A rule the rows cannot show (a `required_when` with several conditions,
/// as the stock Image type has) is shown as stored in a read only box, which
/// the template prints as data, and a save of the type form keeps it.
#[test]
fn a_rule_kept_as_written_is_shown_as_data_and_survives_a_save() {
    run_test(async {
        let app = shared_app().await;
        let item_type = probe_type(app).await;
        let rule = json!({ "required_when": { "field": "detail", "when": [
            { "field": "topic", "equals": "other" },
            { "field": "status", "equals": "1" }
        ] } });
        let mut settings = json!({ "fields": probe_fields() });
        settings["rules"] = json!([rule.clone()]);
        app.state
            .content_types()
            .replace(&item_type, &item_type, None, settings)
            .await
            .expect("a type with a rule of several conditions");
        let (bucket, cookies) = admin_session(app, "fca-kept").await;
        let edit = format!("/admin/structure/types/{item_type}/edit");

        let (status, html) = get_page(app, None, &cookies, &bucket, &edit).await;
        assert_eq!(status, StatusCode::OK);
        let at = html
            .find(r#"name="rule_0_json""#)
            .expect("the kept rule has its box");
        let start = html[..at].rfind('<').unwrap();
        assert!(
            html[start..].starts_with("<textarea"),
            "{}",
            &html[start..at]
        );
        assert!(html[at..].contains("readonly"), "the box is read only");
        let stored: Value = serde_json::from_str(&html_unescape(&textarea_text(&html[at..])))
            .expect("the box holds the rule as JSON");
        assert_eq!(stored, rule);

        let body = encoded(
            common::form_fields(&html, "content_type_form"),
            &[
                type_form_pairs(&item_type, &item_type),
                vec![
                    ("rule_0_kind", "kept"),
                    ("rule_0_json", &rule.to_string()),
                    ("op", ""),
                ],
            ]
            .concat(),
        );
        let (status, _, html) = post_form(app, None, &cookies, &bucket, &edit, body).await;
        assert!(status.is_redirection(), "saved: {status} {html}");
        let (_, _, settings) = stored_settings(app, &item_type).await;
        assert_eq!(settings["rules"], json!([rule]));
    });
}

/// The text of the textarea whose tag starts `tag`.
fn textarea_text(tag: &str) -> String {
    let open = tag.find('>').expect("the textarea tag ends") + 1;
    let close = tag[open..]
        .find("</textarea>")
        .expect("the textarea closes")
        + open;
    tag[open..close].to_string()
}

/// `text` with the entities Tera writes read back.
fn html_unescape(text: &str) -> String {
    text.replace("&quot;", "\"")
        .replace("&#x27;", "'")
        .replace("&#x2F;", "/")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

/// [`stored`] on the shared app's database.
async fn stored_settings(app: &TestApp, item_type: &str) -> (String, Option<String>, Value) {
    stored(&app.db, item_type).await
}

/// A site's owner makes a field unique while the type every site reads is being checked
/// for the same: the page says that the site's values are checked, and they are.
#[test]
fn an_owner_who_makes_a_shared_types_field_unique_gets_the_sites_own_check() {
    run_test(async {
        let app = common::own_site::host_app();
        let site = common::own_site::own_site("fca-unique").await;
        let name = probe_type(app).await;
        let held = item_holding(&app.db, &name, json!({ "topic": "main" })).await;
        // Stored as the page stores them, so its save changes nothing but what it asks.
        let fields: Vec<trovato_sdk::types::FieldDefinition> =
            serde_json::from_value(probe_fields()).unwrap();
        sqlx::query("UPDATE item_type SET settings = $2 WHERE type = $1")
            .bind(&name)
            .bind(json!({ "fields": fields }))
            .execute(&app.db)
            .await
            .unwrap();
        let mut tx = app.db.begin().await.unwrap();
        for sql in [
            "SELECT set_config('trovato.unique_check', 'keep', true) WHERE $1 <> ''",
            "UPDATE item_type SET template = FALSE WHERE type = $1",
            "INSERT INTO item (id, tenant_id, type, title, author_id, status, created, changed, \
                               fields, language) \
             SELECT gen_random_uuid(), t.id, $1, 'one', '00000000-0000-0000-0000-000000000000', \
                    1, 1, 1, '{\"topic\": \"one\"}', 'en' FROM tenant t WHERE t.id = $2",
            "UPDATE item_type SET settings = item_unique_set(settings, 'topic', 'true') \
             WHERE type = $1",
        ] {
            let query = sqlx::query(sql).bind(&name);
            let query = if sql.contains("$2") {
                query.bind(site.tenant)
            } else {
                query
            };
            query
                .execute(&mut *tx)
                .await
                .expect("check the shared type");
        }
        // No check walks past it, so both are there until the test has looked.
        let mut holds = app.db.begin().await.unwrap();
        sqlx::query("SELECT 1 FROM item WHERE id = $1 OR type = $2 FOR UPDATE")
            .bind(held)
            .bind(&name)
            .execute(&mut *holds)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        app.state.content_types().reload_from_db().await.unwrap();

        let cookies = owner_on(app, site.tenant, &site.host).await;
        let (bucket, path) = (
            "fca-unique-owner",
            format!("/admin/structure/types/{name}/fields/topic/edit"),
        );
        let (status, to, html) = submit(
            app,
            Some(&site.host),
            &cookies,
            bucket,
            &path,
            "field_edit_form",
            &[
                ("label", "Topic"),
                ("cardinality", "1"),
                ("unique_offered", "1"),
                ("unique", "1"),
            ],
        )
        .await;
        assert!(status.is_redirection(), "{status} {html}");
        assert_eq!(
            to.as_deref(),
            Some(path.as_str()),
            "the page with the check"
        );
        let own: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM item_unique_check WHERE item_type = $1 AND tenant_id = $2",
        )
        .bind(&name)
        .bind(site.tenant)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(own, 1, "the site's own check");
        let (_, html) = get_page(app, Some(&site.host), &cookies, bucket, &path).await;
        assert!(html.contains("Its values are being checked"), "{html}");
        assert!(
            html.contains("Cancel the check"),
            "the site's to cancel: {html}"
        );
        holds.rollback().await.unwrap();
    });
}
