#![allow(clippy::unwrap_used, clippy::expect_used)]
//! An operator's site verbs (BG52c): a site's group types imported from its
//! own content types, the role grants a site holds listed and taken back,
//! and a site's items listed, all from the command line.
//!
//! 1. A `grouptype` record imported with `--site` finds its item type among
//!    the site's own types (`site_item_type`) before the network's; a site
//!    without the type is refused with the message a network import gives,
//!    and an import with no site reads the network's types only.
//! 2. `trovato site role list` shows exactly what `site role add` granted;
//!    `add` and `remove --permission` print how many grants they changed, so
//!    a rerun prints 0; a seeded or implicit role is never deleted.
//! 3. `trovato site item list` lists one site's items only, pages by keyset
//!    with no repeat and no gap, and filters by type and status.
//!
//! The import runs in process inside the site's scope, as `trovato import
//! --site` does; the role and item verbs run the `trovato` binary. Every
//! site, type, role, alias and item a test makes is removed by a cleanup
//! registered where it is made.
//!
//! Requires Postgres + Redis (the shared `TestApp`).

mod common;

use std::collections::BTreeSet;
use std::process::Stdio;

use common::{TestApp, defer_cleanup, run_test, shared_app};
use serde_json::{Value, json};
use tokio::process::Command;
use trovato_kernel::import;
use trovato_kernel::models::item_type::CreateItemType;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{CreateItem, CreateUrlAlias, Item, ItemType, UrlAlias};
use trovato_kernel::tenant_scope::{self, Scope};
use uuid::Uuid;

fn suffix() -> String {
    Uuid::now_v7().simple().to_string()[20..].to_string()
}

fn database_url() -> String {
    trovato_test_utils::env::load_dotenv();
    std::env::var("DATABASE_URL").expect("DATABASE_URL must be set")
}

fn site_scope(tenant: Uuid) -> Scope {
    Scope {
        tenant,
        network_host: false,
    }
}

/// A site made through the production service, with an owner account of
/// its own, removed with every row it holds when the test ends: its machine
/// name and id.
async fn seed_site(app: &TestApp, label: &str) -> (String, Uuid) {
    let machine = format!("{label}-{}", suffix());
    {
        let (db, machine) = (app.db.clone(), machine.clone());
        defer_cleanup(move || async move {
            let tenant: Option<Uuid> =
                sqlx::query_scalar("SELECT id FROM tenant WHERE machine_name = $1")
                    .bind(&machine)
                    .fetch_optional(&db)
                    .await
                    .ok()
                    .flatten();
            let Some(tenant) = tenant else { return };
            for sql in [
                "DELETE FROM url_alias WHERE tenant_id = $1",
                "UPDATE item SET current_revision_id = NULL WHERE tenant_id = $1",
                "DELETE FROM item_revision WHERE tenant_id = $1",
                "DELETE FROM item WHERE tenant_id = $1",
                "DELETE FROM group_type WHERE tenant_id = $1",
                "DELETE FROM site_item_type WHERE tenant_id = $1",
                "DELETE FROM user_tenant_role WHERE tenant_id = $1",
                "DELETE FROM user_tenant WHERE tenant_id = $1",
                "DELETE FROM role_permissions WHERE role_id IN (SELECT id FROM roles WHERE tenant_id = $1)",
                "DELETE FROM roles WHERE tenant_id = $1",
                "DELETE FROM users WHERE tenant_id = $1",
                "DELETE FROM tenant_domain WHERE tenant_id = $1",
                "DELETE FROM site_config WHERE tenant_id = $1",
                "DELETE FROM tenant WHERE id = $1",
            ] {
                if let Err(e) = sqlx::query(sql).bind(tenant).execute(&db).await {
                    panic!("cleanup of site {machine} failed at {sql}: {e}");
                }
            }
            trovato_kernel::cache::generation::bump(
                trovato_kernel::cache::generation::CacheKind::TenantDomains,
            );
        });
    }
    let owner = format!("bg52c_owner_{}", suffix());
    let created = trovato_kernel::services::tenant_service::create_site_with_new_owner(
        &app.db,
        label,
        &machine,
        &owner,
        &format!("{owner}@bg52c-site-cli.invalid"),
        None,
        None,
        None,
    )
    .await
    .expect("create site");
    (machine, created.tenant.id)
}

/// A content type of the site `tenant`'s own (`site_item_type`), made as the
/// site's content types screen makes one; the site's cleanup removes it.
async fn site_type(app: &TestApp, tenant: Uuid, name: &str) {
    tenant_scope::scope(
        site_scope(tenant),
        ItemType::create(
            &app.db,
            CreateItemType {
                type_name: name.to_string(),
                label: name.to_string(),
                description: None,
                has_title: Some(true),
                title_label: None,
                plugin: "core".to_string(),
                settings: Some(json!({ "fields": [] })),
            },
        ),
    )
    .await
    .expect("a site content type");
}

/// Import `lines` as `trovato import` does: into the site `scope` names
/// (`--site`), or with no scope at all.
async fn run_import(app: &TestApp, scope: Option<Scope>, lines: &[Value]) -> anyhow::Result<()> {
    let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
    let run = import::import(&app.state, text.as_bytes(), false);
    match scope {
        Some(scope) => tenant_scope::scope(scope, run).await.map(|_| ()),
        None => run.await.map(|_| ()),
    }
}

fn group_type_line(name: &str) -> Value {
    json!({ "type": "grouptype", "machine_name": name, "label": format!("Club {name}") })
}

/// `trovato <args>`, with the clean environment the other command tests
/// use: whether it succeeded, its stdout, and its stderr.
async fn trovato(args: &[&str]) -> (bool, String, String) {
    let work = tempfile::tempdir().expect("a work directory");
    let root = common::project_root();
    let out = Command::new(env!("CARGO_BIN_EXE_trovato"))
        .env_clear()
        .current_dir(work.path())
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("DATABASE_URL", database_url())
        .env("REDIS_URL", trovato_test_utils::env::redis_url())
        .env("DATABASE_MAX_CONNECTIONS", "5")
        .env("RUST_LOG", "warn")
        .env("TEMPLATES_DIR", root.join("templates"))
        .env("STATIC_DIR", root.join("static"))
        .env("UPLOADS_DIR", work.path().join("uploads"))
        .env("THEMES_DIR", work.path().join("themes"))
        .env("COOKIE_SECURE", "never")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .output()
        .await
        .expect("run trovato");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// `trovato <args>`, which must succeed: its stdout.
async fn trovato_ok(args: &[&str]) -> String {
    let (ok, stdout, stderr) = trovato(args).await;
    assert!(ok, "trovato {args:?} failed:\n{stdout}\n{stderr}");
    stdout
}

/// The number on the line `<key>: <n>` of `stdout`.
fn count(stdout: &str, key: &str) -> u64 {
    let prefix = format!("{key}: ");
    stdout
        .lines()
        .find_map(|l| l.strip_prefix(&prefix))
        .unwrap_or_else(|| panic!("no `{key}:` line in:\n{stdout}"))
        .trim()
        .parse()
        .unwrap_or_else(|e| panic!("`{key}:` is not a count ({e}) in:\n{stdout}"))
}

/// The grants `trovato site role list <site> <role> --json` shows for the
/// role, sorted.
async fn listed_grants(site: &str, role: &str) -> Vec<String> {
    let out = trovato_ok(&["site", "role", "list", site, role, "--json"]).await;
    let roles: Value = serde_json::from_str(&out).expect("role list --json is JSON");
    let roles = roles.as_array().expect("an array of roles");
    assert_eq!(roles.len(), 1, "one role asked for, one listed: {out}");
    assert_eq!(roles[0]["role"], role, "{out}");
    roles[0]["permissions"]
        .as_array()
        .expect("permissions")
        .iter()
        .map(|p| p.as_str().expect("a permission name").to_string())
        .collect()
}

/// A group type record imported into a site whose own content type has its
/// name imports, and is stored on that site; the same record into a site
/// without the type, or with no site, is refused as before.
#[test]
fn a_site_group_type_imports_from_the_site_own_content_type() {
    run_test(async {
        let app = shared_app().await;
        let (_, with_type) = seed_site(app, "bg52c-gt-a").await;
        let (_, without) = seed_site(app, "bg52c-gt-b").await;
        let name = format!("bg52c_club_{}", suffix());
        site_type(app, with_type, &name).await;

        // No other site and not the network: the site's own type.
        let err = run_import(app, Some(site_scope(without)), &[group_type_line(&name)])
            .await
            .expect_err("a site without the type is refused");
        assert!(
            format!("{err:#}").contains("needs an item type of the same name"),
            "the existing message: {err:#}"
        );
        let err = run_import(app, None, &[group_type_line(&name)])
            .await
            .expect_err("with no site the network's types alone are read");
        assert!(
            format!("{err:#}").contains("needs an item type of the same name"),
            "the existing message: {err:#}"
        );

        run_import(app, Some(site_scope(with_type)), &[group_type_line(&name)])
            .await
            .expect("the site's own type is the group type's item type");
        let stored: Vec<Option<Uuid>> =
            sqlx::query_scalar("SELECT tenant_id FROM group_type WHERE machine_name = $1")
                .bind(&name)
                .fetch_all(&app.db)
                .await
                .expect("read the group type");
        assert_eq!(stored, vec![Some(with_type)], "stored on the site, once");

        // A rerun changes nothing and is still accepted.
        run_import(app, Some(site_scope(with_type)), &[group_type_line(&name)])
            .await
            .expect("a rerun");
    });
}

/// `site role add` prints how many grants it added, `site role list` shows
/// exactly those, `site role remove --permission` prints how many it took
/// back, and each prints 0 on a rerun. A role the site added is deleted; a
/// seeded or implicit one is refused.
#[test]
fn site_role_grants_are_listed_counted_and_taken_back() {
    run_test(async {
        let app = shared_app().await;
        let (site, tenant) = seed_site(app, "bg52c-roles").await;
        let role = "bg52c editor";
        let grants = ["access content", "post comments"];

        let add: Vec<&str> = ["site", "role", "add", &site, role]
            .into_iter()
            .chain(grants.iter().flat_map(|p| ["--permission", *p]))
            .collect();
        assert_eq!(count(&trovato_ok(&add).await, "grants added"), 2);
        assert_eq!(count(&trovato_ok(&add).await, "grants added"), 0);
        assert_eq!(listed_grants(&site, role).await, grants);

        // The plain list: one grant a line, sorted, every role of the site.
        let plain = trovato_ok(&["site", "role", "list", &site]).await;
        let lines: Vec<&str> = plain.lines().collect();
        let mut sorted = lines.clone();
        sorted.sort();
        assert_eq!(lines, sorted, "sorted:\n{plain}");
        for p in grants {
            assert!(lines.contains(&format!("{role}\t{p}").as_str()), "{plain}");
        }
        assert!(
            lines.iter().any(|l| l.starts_with("owner\t")),
            "the seeded roles are listed too:\n{plain}"
        );
        let stored: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM role_permissions p JOIN roles r ON r.id = p.role_id \
             WHERE r.tenant_id = $1",
        )
        .bind(tenant)
        .fetch_one(&app.db)
        .await
        .expect("count the site's grants");
        let listed_json: Value =
            serde_json::from_str(&trovato_ok(&["site", "role", "list", &site, "--json"]).await)
                .expect("JSON");
        let listed: usize = listed_json
            .as_array()
            .expect("roles")
            .iter()
            .map(|r| r["permissions"].as_array().expect("permissions").len())
            .sum();
        assert_eq!(listed as i64, stored, "every grant the site holds, no more");

        let remove: Vec<&str> = ["site", "role", "remove", &site, role]
            .into_iter()
            .chain(grants.iter().flat_map(|p| ["--permission", *p]))
            .collect();
        assert_eq!(count(&trovato_ok(&remove).await, "grants removed"), 2);
        assert_eq!(count(&trovato_ok(&remove).await, "grants removed"), 0);
        assert!(listed_grants(&site, role).await.is_empty());

        for seeded in [
            "owner",
            "author",
            "moderator",
            "anonymous user",
            "authenticated user",
        ] {
            let (ok, stdout, stderr) = trovato(&["site", "role", "remove", &site, seeded]).await;
            assert!(!ok, "{seeded} must not be deleted:\n{stdout}");
            assert!(
                stderr.contains("every site has"),
                "the refusal says why for {seeded}:\n{stderr}"
            );
        }
        let still: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM roles WHERE tenant_id = $1 AND local_name = ANY($2)",
        )
        .bind(tenant)
        .bind(vec![
            "owner",
            "author",
            "moderator",
            "anonymous user",
            "authenticated user",
        ])
        .fetch_one(&app.db)
        .await
        .expect("count the seeded roles");
        assert_eq!(still, 5);

        trovato_ok(&["site", "role", "remove", &site, role]).await;
        let gone: Value =
            serde_json::from_str(&trovato_ok(&["site", "role", "list", &site, "--json"]).await)
                .expect("JSON");
        assert!(
            gone.as_array()
                .expect("roles")
                .iter()
                .all(|r| r["role"] != role),
            "the deleted role is gone: {gone}"
        );
        let (ok, _, _) = trovato(&["site", "role", "remove", &site, role]).await;
        assert!(!ok, "a role the site no longer has cannot be deleted again");
    });
}

/// `site item list` lists one site's items and never another's, pages by
/// keyset with no repeat and no gap, and filters by type and status.
#[test]
fn site_item_list_is_the_site_own_paged_and_filtered() {
    run_test(async {
        let app = shared_app().await;
        let (site_a, a) = seed_site(app, "bg52c-items-a").await;
        let (_, b) = seed_site(app, "bg52c-items-b").await;
        let own_type = format!("bg52c_note_{}", suffix());
        site_type(app, a, &own_type).await;

        let make = |tenant: Uuid, item_type: String, status: i16, n: usize| async move {
            tenant_scope::scope(
                site_scope(tenant),
                Item::create(
                    &app.db,
                    CreateItem {
                        item_type,
                        title: format!("bg52c item {n}"),
                        author_id: Uuid::nil(),
                        status: Some(status),
                        promote: None,
                        sticky: None,
                        fields: Some(json!({})),
                        stage_id: Some(LIVE_STAGE_ID),
                        language: None,
                        log: None,
                    },
                ),
            )
            .await
            .expect("an item")
            .id
        };
        let mut pages = Vec::new();
        for n in 0..5 {
            pages.push(make(a, "page".to_string(), i16::from(n < 3), n).await);
        }
        let notes = [
            make(a, own_type.clone(), 1, 5).await,
            make(a, own_type.clone(), 0, 6).await,
        ];
        let other = make(b, "page".to_string(), 1, 7).await;
        let alias = format!("/bg52c-{}", suffix());
        tenant_scope::scope(
            site_scope(a),
            UrlAlias::create(
                &app.db,
                CreateUrlAlias {
                    source: format!("/item/{}", pages[0]),
                    alias: alias.clone(),
                    language: None,
                    stage_id: None,
                },
            ),
        )
        .await
        .expect("an alias");

        // Every page of two, in order, until a short page.
        let mut seen: Vec<Value> = Vec::new();
        let mut after: Option<String> = None;
        loop {
            let mut args = vec!["site", "item", "list", &site_a, "--limit", "2", "--json"];
            if let Some(after) = &after {
                args.extend(["--after", after.as_str()]);
            }
            let page: Value =
                serde_json::from_str(&trovato_ok(&args).await).expect("item list --json is JSON");
            let page = page.as_array().expect("an array of items").clone();
            assert!(page.len() <= 2, "a page holds at most --limit");
            let full = page.len() == 2;
            if let Some(last) = page.last() {
                after = Some(last["id"].as_str().expect("an id").to_string());
            }
            seen.extend(page);
            if !full {
                break;
            }
        }
        let ids: Vec<Uuid> = seen
            .iter()
            .map(|i| i["id"].as_str().unwrap().parse().unwrap())
            .collect();
        let unique: BTreeSet<Uuid> = ids.iter().copied().collect();
        assert_eq!(unique.len(), ids.len(), "no item repeats across pages");
        let stored: BTreeSet<Uuid> = sqlx::query_scalar("SELECT id FROM item WHERE tenant_id = $1")
            .bind(a)
            .fetch_all(&app.db)
            .await
            .expect("site A's items")
            .into_iter()
            .collect();
        assert_eq!(unique, stored, "every item of site A, none missing");
        for id in pages.iter().chain(&notes) {
            assert!(unique.contains(id), "{id} listed");
        }
        assert!(!unique.contains(&other), "site B's item never appears");
        let first = seen
            .iter()
            .find(|i| i["id"] == pages[0].to_string())
            .expect("the aliased item");
        assert_eq!(first["alias"], alias.as_str());
        assert_eq!(first["type"], "page");
        assert_eq!(first["status"], 1);
        assert_eq!(first["title"], "bg52c item 0");
        assert!(first["changed"].as_i64().is_some(), "{first}");

        // Filters.
        let listed = |args: Vec<String>| async move {
            let mut full = vec!["site".to_string(), "item".into(), "list".into()];
            full.extend(args);
            full.push("--json".into());
            let refs: Vec<&str> = full.iter().map(String::as_str).collect();
            let out: Value = serde_json::from_str(&trovato_ok(&refs).await).expect("JSON");
            out.as_array()
                .expect("items")
                .iter()
                .map(|i| i["id"].as_str().unwrap().parse::<Uuid>().unwrap())
                .collect::<BTreeSet<Uuid>>()
        };
        assert_eq!(
            listed(vec![site_a.clone(), "--type".into(), own_type.clone()]).await,
            notes.iter().copied().collect(),
            "--type"
        );
        assert_eq!(
            listed(vec![
                site_a.clone(),
                "--status".into(),
                "unpublished".into()
            ])
            .await,
            [pages[3], pages[4], notes[1]].into_iter().collect(),
            "--status unpublished"
        );
        assert_eq!(
            listed(vec![
                site_a.clone(),
                "--type".into(),
                "page".into(),
                "--status".into(),
                "1".into()
            ])
            .await,
            pages[..3].iter().copied().collect(),
            "--type and --status together"
        );

        // Text output: one item a line, the id first.
        let text = trovato_ok(&["site", "item", "list", &site_a]).await;
        assert_eq!(text.lines().count(), stored.len(), "{text}");
        assert!(
            text.lines()
                .any(|l| l.starts_with(&pages[0].to_string()) && l.contains(&alias)),
            "{text}"
        );
        let (ok, _, _) = trovato(&["site", "item", "list", &site_a, "--limit", "1001"]).await;
        assert!(!ok, "--limit is at most 1000");
    });
}
