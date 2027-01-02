#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! Every site has its own stages (BG57s9).
//!
//! Live is one stage for everyone. Every other stage is one site's, the main site
//! included: a site's owner makes them, works in them, publishes and undoes as an
//! operator does on the main site, and no other site sees any of it. Another
//! site's stage answers as one that does not exist.
//!
//! Two sites and the main site on a scratch database of this process, and a site of its own
//! for a test that says what all of a site has. Stages are made with the screens, and read
//! with the tools.
//!
//! Requires Postgres and Redis.

mod common;
#[path = "common/menu_sites.rs"]
mod menu_sites;

use std::collections::BTreeMap;
use std::io::BufReader;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::run_test;
use menu_sites::{
    BASE_DOMAIN, Browser, NETWORK_HOST, PASSWORD, Site, app, call, fewest, saved, scope_of,
    seed_site, suffix,
};
use serde_json::{Value, json};
use tokio::sync::OnceCell;
use trovato_kernel::cache::generation::{self, CacheKind};
use trovato_kernel::config_storage::{DirectConfigStorage, yaml as config_yaml};
use trovato_kernel::import::import;
use trovato_kernel::models::role::well_known::AUTHENTICATED_ROLE_ID;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::services::site_roles;
use trovato_kernel::tenant_scope;
use trovato_kernel::tools::ToolError;
use uuid::Uuid;

const STAGES: &str = "/admin/structure/stages";
const REVIEWS: &str = "/admin/content/stages";
const STAGE_FORM: &str = "stage_form";
const DELETE_FORM: &str = "stage_delete_form";
const THREE: [&str; 3] = ["administer site stages", "use stages", "publish stages"];

/// Held for reading by every test, and for writing by the four that measure what all sites
/// share, while they measure: the other sites' rows, the counters that empty every site's
/// caches, a page kept of every site, and the statements of a page. What they need is made
/// before.
static BESIDE: tokio::sync::RwLock<()> = tokio::sync::RwLock::const_new(());

/// [`run_test`] on a server that looks often for what it is to empty, so that
/// [`emptied`] is soon true.
fn run(test: impl Future<Output = ()>) {
    run_test(async {
        generation::set_poll_interval_for_tests(std::time::Duration::from_millis(20));
        test.await;
    });
}

/// Until this server has emptied what the writes so far told it to.
async fn emptied() {
    assert!(generation::settled(std::time::Duration::from_secs(10)).await);
}

// ---------------------------------------------------------------------------
// A site and whoever runs it
// ---------------------------------------------------------------------------

/// A site, the main one included, and its owner.
struct Place {
    tenant: Uuid,
    owner: Uuid,
    host: String,
    /// What the owner signs in as.
    name: String,
    /// The owner at a browser of this test's own, signed in when first asked.
    browser: OnceCell<Browser>,
}

impl Place {
    fn of(site: &Site) -> Self {
        Self {
            tenant: site.tenant,
            owner: site.owner,
            host: site.host.clone(),
            name: "owner".to_string(),
            browser: OnceCell::new(),
        }
    }

    /// A site no other test has.
    async fn new(label: &str) -> Self {
        Self::of(&seed_site(label).await)
    }

    /// Site A of every test that minds only what it makes itself.
    async fn a() -> Self {
        static A: OnceCell<Site> = OnceCell::const_new();
        Self::of(A.get_or_init(|| seed_site("shared-a")).await)
    }

    /// Site B of the same.
    async fn b() -> Self {
        static B: OnceCell<Site> = OnceCell::const_new();
        Self::of(B.get_or_init(|| seed_site("shared-b")).await)
    }

    async fn main() -> Self {
        static ADMIN: OnceCell<(String, Uuid)> = OnceCell::const_new();
        let (name, owner) = ADMIN
            .get_or_init(|| async {
                let name = format!("bg57s9-{}", suffix());
                app()
                    .create_test_admin(&name, PASSWORD, &format!("{name}@{BASE_DOMAIN}"))
                    .await;
                let id = common::user_id_of(app(), &name).await;
                (name, id)
            })
            .await
            .clone();
        Self {
            tenant: DEFAULT_TENANT_ID,
            owner,
            host: NETWORK_HOST.to_string(),
            name,
            browser: OnceCell::new(),
        }
    }

    async fn browser(&self) -> &Browser {
        self.browser
            .get_or_init(|| Browser::sign_in(&self.host, &self.name))
            .await
    }

    async fn tool(&self, name: &str, input: Value) -> Result<Value, ToolError> {
        call(self.tenant, self.owner, name, input).await
    }

    /// The stages the site lists: id by machine name.
    async fn stages(&self) -> BTreeMap<String, Uuid> {
        let listed = self
            .tool("stage_list", json!({}))
            .await
            .unwrap_or_else(|e| panic!("list the stages: {e}"));
        listed["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| {
                (
                    s["machine_name"].as_str().unwrap().to_string(),
                    serde_json::from_value(s["id"].clone()).unwrap(),
                )
            })
            .collect()
    }

    /// Make a stage on the screen: its id.
    async fn make(&self, name: &str, more: &[(&str, &str)]) -> Uuid {
        let label = title_case(name);
        let mut values = vec![
            ("machine_name", name),
            ("label", label.as_str()),
            ("description", ""),
            ("visibility", "internal"),
            ("weight", "0"),
        ];
        values.retain(|(field, _)| more.iter().all(|(other, _)| other != field));
        values.extend_from_slice(more);
        saved(
            &self
                .browser()
                .await
                .submit(&format!("{STAGES}/add"), STAGE_FORM, &values)
                .await,
        );
        self.stages().await[name]
    }

    /// A stage like any other, under a name no other test uses.
    async fn stage(&self) -> Uuid {
        self.make(&format!("incoming_{}", suffix()), &[]).await
    }

    /// Change a stage on the screen.
    async fn edit(&self, stage: Uuid, values: &[(&str, &str)]) -> menu_sites::Answer {
        self.browser()
            .await
            .submit(&format!("{STAGES}/{stage}/edit"), STAGE_FORM, values)
            .await
    }

    /// A request with a JSON body, or none.
    async fn json(&self, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        let token = if method == "GET" {
            String::new()
        } else {
            let html = self.browser().await.page("/user/profile").await;
            let at = html.find("csrf-token").expect("csrf-token meta tag");
            let start = html[at..].find("content=\"").unwrap() + at + 9;
            html[start..start + html[start..].find('"').unwrap()].to_string()
        };
        let response = app()
            .request_with_cookies(
                Request::builder()
                    .method(method)
                    .uri(path)
                    .header(header::HOST, &self.host)
                    .header("content-type", "application/json")
                    .header("x-csrf-token", token)
                    .body(body.map_or_else(Body::empty, |b| Body::from(b.to_string())))
                    .unwrap(),
                &self.browser().await.cookies,
            )
            .await;
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
            .await
            .unwrap();
        (
            status,
            serde_json::from_slice(&bytes)
                .unwrap_or_else(|_| json!(String::from_utf8_lossy(&bytes))),
        )
    }

    async fn switch(&self, stage: Uuid) -> StatusCode {
        self.json(
            "POST",
            "/admin/stage/switch",
            Some(json!({ "stage_id": stage.to_string() })),
        )
        .await
        .0
    }

    /// Review and publish as an editor would: the publish's id. Whoever reads a page of it
    /// next waits for [`emptied`].
    async fn publish(&self, stage: Uuid) -> Uuid {
        let (status, review) = self
            .json("GET", &format!("/api/v1/stages/{stage}/review"), None)
            .await;
        assert_eq!(status, StatusCode::OK, "review: {review}");
        let (status, done) = self
            .json(
                "POST",
                &format!("/api/v1/stages/{stage}/publish"),
                Some(json!({ "fingerprint": review["fingerprint"], "overwrite": [] })),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "publish: {done}");
        serde_json::from_value(done["publish_id"].clone()).expect("a publish record")
    }

    async fn undo(&self, publish: Uuid) -> Uuid {
        let path = format!("/api/v1/stage-publishes/{publish}/undo");
        let (status, review) = self
            .json("POST", &path, Some(json!({ "review": true })))
            .await;
        assert_eq!(status, StatusCode::OK, "undo review: {review}");
        let (status, done) = self
            .json(
                "POST",
                &path,
                Some(json!({ "fingerprint": review["fingerprint"] })),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "undo: {done}");
        serde_json::from_value(done["publish_id"].clone()).expect("a publish record")
    }

    /// Save a page with the add form: its id and stage.
    async fn save_by_form(&self, title: &str) -> (Uuid, Uuid) {
        let (status, body) = self
            .json(
                "POST",
                "/item/add/page",
                Some(json!({ "title": title, "status": 1 })),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "save {title}: {body}");
        self.stored(title).await
    }

    async fn stored(&self, title: &str) -> (Uuid, Uuid) {
        sqlx::query_as("SELECT id, stage_id FROM item WHERE tenant_id = $1 AND title = $2")
            .bind(self.tenant)
            .bind(title)
            .fetch_one(&app().db)
            .await
            .unwrap_or_else(|e| panic!("the page {title}: {e}"))
    }
}

fn title_case(name: &str) -> String {
    let mut letters = name.chars();
    letters
        .next()
        .map(|c| c.to_uppercase().collect::<String>() + letters.as_str())
        .unwrap_or_default()
}

/// `body` with `id` as the word ID.
fn shown(body: &str, id: Uuid) -> String {
    body.replace(&id.to_string(), "ID")
}

/// What an answer says of `id`, without the request's own id.
fn said(answer: &Value, id: Uuid) -> String {
    let mut answer = answer.clone();
    if let Some(answer) = answer.as_object_mut() {
        answer.remove("request_id");
    }
    shown(&answer.to_string(), id)
}

/// What a page says, without the tokens in its head and bar.
fn main_part(html: &str) -> &str {
    html.find("<main").map_or(html, |at| &html[at..])
}

fn a_body(text: &str) -> Value {
    json!({ "body": { "value": format!("<p>{text}</p>"), "format": "filtered_html" } })
}

// ---------------------------------------------------------------------------
// What a stage holds
// ---------------------------------------------------------------------------

/// One of each thing a stage holds, on `place`.
struct Work {
    changed: Uuid,
    created: Uuid,
    deleted: Uuid,
    /// What the addresses end in.
    tag: String,
    word: String,
}

async fn item(place: &Place, stage: Uuid, title: &str, body: &str) -> Uuid {
    item_as(Uuid::now_v7(), place, stage, title, body).await
}

async fn item_as(id: Uuid, place: &Place, stage: Uuid, title: &str, body: &str) -> Uuid {
    sqlx::query(
        "INSERT INTO item (id, type, title, author_id, status, created, changed, fields, stage_id, \
                           language, item_group_id, tenant_id) \
         VALUES ($1, 'page', $2, $3, 1, 1000, 1000, $4, $5, 'en', $1, $6)",
    )
    .bind(id)
    .bind(title)
    .bind(place.owner)
    .bind(a_body(body))
    .bind(stage)
    .bind(place.tenant)
    .execute(&app().db)
    .await
    .expect("store an item");
    let revision = version(place, id, None, title, body).await;
    sqlx::query("UPDATE item SET current_revision_id = $2 WHERE id = $1")
        .bind(id)
        .bind(revision)
        .execute(&app().db)
        .await
        .expect("point the item at its version");
    id
}

async fn version(place: &Place, item: Uuid, stage: Option<Uuid>, title: &str, body: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, \
                                    stage_id, tenant_id) \
         VALUES ($1, $2, $3, $4, 1, $5, 1000, $6, $7)",
    )
    .bind(id)
    .bind(item)
    .bind(place.owner)
    .bind(title)
    .bind(a_body(body))
    .bind(stage)
    .bind(place.tenant)
    .execute(&app().db)
    .await
    .expect("store a version");
    id
}

async fn alias(place: &Place, stage: Uuid, source: &str, address: &str) -> Uuid {
    alias_as(Uuid::now_v7(), place, stage, source, address).await
}

async fn alias_as(id: Uuid, place: &Place, stage: Uuid, source: &str, address: &str) -> Uuid {
    sqlx::query(
        "INSERT INTO url_alias (id, source, alias, language, stage_id, created, tenant_id) \
         VALUES ($1, $2, $3, 'en', $4, 1000, $5)",
    )
    .bind(id)
    .bind(source)
    .bind(address)
    .bind(stage)
    .bind(place.tenant)
    .execute(&app().db)
    .await
    .expect("store an address");
    id
}

async fn link(place: &Place, stage: Uuid, path: &str, title: &str) -> Uuid {
    link_as(Uuid::now_v7(), place, stage, path, title).await
}

async fn link_as(id: Uuid, place: &Place, stage: Uuid, path: &str, title: &str) -> Uuid {
    let link = common::menu_links::Link {
        id,
        stage_id: stage,
        created: 1000,
        changed: 1000,
        ..common::menu_links::Link::new(place.tenant, "main", path, title)
    };
    common::menu_links::put(&app().db, &[link]).await;
    id
}

async fn deletion(stage: Uuid, kind: &str, id: Uuid) {
    sqlx::query(
        "INSERT INTO stage_deletion (stage_id, entity_type, entity_id, deleted_at) \
         VALUES ($1, $2, $3, 1000)",
    )
    .bind(stage)
    .bind(kind)
    .bind(id.to_string())
    .execute(&app().db)
    .await
    .expect("record a deletion");
}

async fn fill(place: &Place, stage: Uuid, word: &str) -> Work {
    let tag = suffix();
    let changed = item(place, LIVE_STAGE_ID, "Changed before", "as it was").await;
    let pending = version(place, changed, Some(stage), "Changed after", word).await;
    sqlx::query(
        "INSERT INTO stage_item_revision (stage_id, item_id, revision_id, base_revision_id, \
                                          staged_by, staged_at) \
         SELECT $1, id, $2, current_revision_id, $3, 1001 FROM item WHERE id = $4",
    )
    .bind(stage)
    .bind(pending)
    .bind(place.owner)
    .bind(changed)
    .execute(&app().db)
    .await
    .expect("stage the change");
    let old = alias(
        place,
        LIVE_STAGE_ID,
        &format!("/item/{changed}"),
        &format!("/old-{tag}"),
    )
    .await;
    deletion(stage, "url_alias", old).await;
    alias(
        place,
        stage,
        &format!("/item/{changed}"),
        &format!("/new-{tag}"),
    )
    .await;

    let created = item(place, stage, "Created", word).await;
    alias(
        place,
        stage,
        &format!("/item/{created}"),
        &format!("/created-{tag}"),
    )
    .await;
    link(
        place,
        stage,
        &format!("/item/{created}"),
        &format!("Link {word}"),
    )
    .await;

    let deleted = item(place, LIVE_STAGE_ID, "Deleted", "going").await;
    alias(
        place,
        LIVE_STAGE_ID,
        &format!("/item/{deleted}"),
        &format!("/deleted-{tag}"),
    )
    .await;
    link(
        place,
        LIVE_STAGE_ID,
        &format!("/item/{deleted}"),
        "Going link",
    )
    .await;
    deletion(stage, "item", deleted).await;
    app().state.clear_local_caches().await;
    Work {
        changed,
        created,
        deleted,
        tag,
        word: word.to_string(),
    }
}

/// What Live holds of `work`, in words that are the same on every site.
async fn live(work: &Work) -> Vec<String> {
    let ids = [
        (work.changed, "changed"),
        (work.created, "created"),
        (work.deleted, "deleted"),
    ];
    let mut told: Vec<String> = Vec::new();
    for (id, name) in ids {
        let rows: Vec<(String, Value, i16)> = sqlx::query_as(
            "SELECT r.title, r.fields, r.status FROM item i \
             JOIN item_revision r ON r.id = i.current_revision_id \
             WHERE i.id = $1 AND i.stage_id = $2",
        )
        .bind(id)
        .bind(LIVE_STAGE_ID)
        .fetch_all(&app().db)
        .await
        .unwrap();
        for (title, fields, status) in rows {
            told.push(format!("item {name}: {title} {fields} {status}"));
        }
        let source = format!("/item/{id}");
        let addresses: Vec<String> = sqlx::query_scalar(
            "SELECT alias FROM url_alias WHERE source = $1 AND stage_id = $2 ORDER BY alias",
        )
        .bind(&source)
        .bind(LIVE_STAGE_ID)
        .fetch_all(&app().db)
        .await
        .unwrap();
        told.extend(addresses.iter().map(|a| format!("alias {name}: {a}")));
        let links: Vec<String> = sqlx::query_scalar(common::menu_links::sql(
            "SELECT title FROM {links} l WHERE l.path = $1 AND l.stage_id = $2 ORDER BY title",
        ))
        .bind(&source)
        .bind(LIVE_STAGE_ID)
        .fetch_all(&app().db)
        .await
        .unwrap();
        told.extend(links.iter().map(|l| format!("link {name}: {l}")));
    }
    told.iter().map(|t| t.replace(&work.tag, "*")).collect()
}

/// Every row that names a stage or a site's content, of everyone but `tenant`.
async fn rows_of_others(tenant: Uuid) -> String {
    sqlx::query_scalar(
        "SELECT md5(COALESCE(string_agg(x, '|' ORDER BY x), '')) FROM ( \
            SELECT to_jsonb(i)::text AS x FROM item i WHERE tenant_id <> $1 \
            UNION ALL SELECT to_jsonb(a)::text FROM url_alias a WHERE tenant_id <> $1 \
            UNION ALL SELECT to_jsonb(r)::text FROM item_revision r WHERE tenant_id <> $1 \
            UNION ALL SELECT to_jsonb(t)::text || to_jsonb(c)::text FROM category_tag t \
                JOIN stage_config c ON c.tag_id = t.id WHERE t.tenant_id <> $1 \
            UNION ALL SELECT to_jsonb(p)::text FROM stage_item_revision p \
                JOIN item i ON i.id = p.item_id WHERE i.tenant_id <> $1) s",
    )
    .bind(tenant)
    .fetch_one(&app().db)
    .await
    .expect("read the other sites' rows")
}

// ---------------------------------------------------------------------------
// A site's stages are its own
// ---------------------------------------------------------------------------

#[test]
fn two_sites_give_their_stages_the_same_names() {
    run(async {
        let _beside = BESIDE.read().await;
        let (a, b) = tokio::join!(Place::new("names-a"), Place::new("names-b"));
        for place in [&a, &b] {
            place.make("incoming", &[("weight", "-5")]).await;
            place.make("curated", &[("weight", "-4")]).await;
        }
        let (of_a, of_b) = (a.stages().await, b.stages().await);
        for stages in [&of_a, &of_b] {
            assert_eq!(
                stages.keys().map(String::as_str).collect::<Vec<_>>(),
                ["curated", "incoming", "live"]
            );
            assert_eq!(stages["live"], LIVE_STAGE_ID);
        }
        assert_ne!(of_a["incoming"], of_b["incoming"]);
        let mains = Place::main().await.stages().await;
        for (name, stage) in of_a.iter().chain(&of_b).filter(|(name, _)| *name != "live") {
            assert!(
                mains.values().all(|main| main != stage),
                "the main site has {name} of a site"
            );
        }

        // A second of the same name is refused on the one site, in its words.
        let again = a
            .browser()
            .await
            .submit(
                &format!("{STAGES}/add"),
                STAGE_FORM,
                &[
                    ("machine_name", "incoming"),
                    ("label", "Again"),
                    ("visibility", "internal"),
                    ("weight", "0"),
                ],
            )
            .await;
        assert_eq!(again.status, StatusCode::OK);
        assert!(again.body.contains("already exists"), "{}", again.body);

        // Renamed, reordered and deleted on the one, unchanged on the other.
        let before = b.browser().await.page(STAGES).await;
        saved(
            &a.edit(
                of_a["incoming"],
                &[
                    ("machine_name", "arrivals"),
                    ("label", "Arrivals"),
                    ("description", "What came in"),
                    ("visibility", "accessible"),
                    ("weight", "9"),
                ],
            )
            .await,
        );
        saved(
            &a.browser()
                .await
                .submit(
                    &format!("{STAGES}/{}/delete", of_a["curated"]),
                    DELETE_FORM,
                    &[],
                )
                .await,
        );
        assert_eq!(
            a.stages().await.keys().collect::<Vec<_>>(),
            ["arrivals", "live"]
        );
        let page = a.browser().await.page(STAGES).await;
        assert!(
            page.contains("Arrivals") && page.contains("arrivals"),
            "{page}"
        );
        assert_eq!(b.stages().await, of_b);
        let after = b.browser().await.page(STAGES).await;
        for (word, there) in [("Incoming", true), ("Curated", true), ("Arrivals", false)] {
            assert_eq!(before.contains(word), there, "{word}");
            assert_eq!(after.contains(word), there, "{word}");
        }
        // No page says a name the kernel generated.
        for html in [&page, &after] {
            assert!(!html.contains("s_0"), "{html}");
            let generated: Vec<String> = sqlx::query_scalar(
                "SELECT machine_name FROM stage_config c JOIN category_tag t ON t.id = c.tag_id \
                 WHERE t.tenant_id <> $1",
            )
            .bind(DEFAULT_TENANT_ID)
            .fetch_all(&app().db)
            .await
            .unwrap();
            assert!(!generated.is_empty());
            assert!(generated.iter().all(|name| !html.contains(name.as_str())));
        }
    });
}

// ---------------------------------------------------------------------------
// The same work gives the same result
// ---------------------------------------------------------------------------

/// What happens to one of each kind a stage holds, step by step, in words that are the
/// same on every site.
async fn story(place: &Place) -> Vec<String> {
    let stage = place.stage().await;
    let work = fill(place, stage, "stagedword").await;
    let mut told = vec![format!("before: {:?}", live(&work).await)];

    // Preview: the owner reads each staged version, and is told where.
    for (id, name) in [(work.changed, "changed"), (work.created, "created")] {
        let answer = place
            .browser()
            .await
            .get(&format!("/item/{id}?stage={stage}"))
            .await;
        told.push(format!(
            "preview {name}: {} staged {} banner {}",
            answer.status,
            answer.body.contains(&work.word),
            answer.body.contains(&title_case("previewing"))
                || answer.body.contains("Switch to Live"),
        ));
    }
    let list = place.browser().await.page(REVIEWS).await;
    told.push(format!(
        "list names it: {}",
        list.contains(&format!("{REVIEWS}/{stage}"))
    ));
    let page = place
        .browser()
        .await
        .page(&format!("{REVIEWS}/{stage}"))
        .await;
    for word in [
        "Created",
        "Changed after",
        "Deleted",
        "Link stagedword",
        "Publish",
        &format!("/new-{}", work.tag),
    ] {
        told.push(format!(
            "review says {}: {}",
            word.replace(&work.tag, "*"),
            page.contains(word)
        ));
    }

    // One entry discarded, and nothing of Live.
    let extra = item(place, stage, "Discarded", "extraword").await;
    let (status, done) = place
        .json(
            "POST",
            &format!("/api/v1/stages/{stage}/discard"),
            Some(json!({ "entity": format!("item:{extra}") })),
        )
        .await;
    told.push(format!(
        "discard: {status} {}",
        done["items"].as_array().map_or(0, Vec::len)
    ));
    told.push(format!("after discard: {:?}", live(&work).await));

    let publish = place.publish(stage).await;
    told.push(format!("after publish: {:?}", live(&work).await));
    let result = place
        .browser()
        .await
        .get(&format!("{REVIEWS}/{stage}/publishes/{publish}"))
        .await;
    told.push(format!("result: {}", result.status));
    let undone = place.undo(publish).await;
    told.push(format!("after undo: {:?}", live(&work).await));
    place.undo(undone).await;
    told.push(format!("after undo of the undo: {:?}", live(&work).await));
    told
}

#[test]
fn the_same_steps_give_the_same_result_on_a_site_as_on_the_main_site() {
    run(async {
        let _beside = BESIDE.read().await;
        let main = Place::main().await;
        let a = Place::a().await;
        let (on_main, on_site) = tokio::join!(story(&main), story(&a));
        assert_eq!(on_site, on_main);
        let all = on_main.join("\n");
        for word in [
            "preview created: 200 OK staged true",
            "preview changed: 200 OK staged true",
            "review says Created: true",
            "discard: 200 OK",
        ] {
            assert!(all.contains(word), "premise: {word} in {all}");
        }
        assert_ne!(
            on_main[0].split_once(": ").unwrap().1,
            on_main
                .iter()
                .find_map(|l| l.strip_prefix("after publish: "))
                .unwrap(),
            "premise: the publish changes Live"
        );
    });
}

/// Saved with the item's own forms, in the stage the owner switched to.
#[test]
fn an_owner_saves_into_the_stage_they_switched_to() {
    run(async {
        let _beside = BESIDE.read().await;
        let a = Place::a().await;
        let name = format!("switched_{}", suffix());
        let stage = a.make(&name, &[]).await;
        assert_eq!(a.switch(stage).await, StatusCode::OK);
        let dashboard = a.browser().await.page("/admin").await;
        assert!(
            dashboard.contains(&title_case(&name)),
            "the toolbar names the stage"
        );
        assert!(
            dashboard.contains(&format!("{REVIEWS}/{stage}")),
            "and links its review: {dashboard}"
        );
        // An edit in a stage is that stage's, and Live keeps what it has until it is
        // published.
        let (id, on) = a.save_by_form("As it was").await;
        assert_eq!(on, LIVE_STAGE_ID);
        let (status, body) = a
            .json(
                "POST",
                &format!("/item/{id}/edit"),
                Some(json!({ "title": "Edited in the stage", "status": 1 })),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let visitor = Browser::anonymous(&a.host);
        let path = format!("/item/{id}");
        let (live, mine) = (
            visitor.page(&path).await,
            a.browser().await.page(&path).await,
        );
        assert!(live.contains("As it was") && !live.contains("Edited in the stage"));
        assert!(mine.contains("Edited in the stage"), "{mine}");
        a.publish(stage).await;
        emptied().await;
        assert!(visitor.page(&path).await.contains("Edited in the stage"));
    });
}

// ---------------------------------------------------------------------------
// Who sees it
// ---------------------------------------------------------------------------

#[test]
fn staged_content_reaches_nobody_without_use_stages() {
    run(async {
        let _beside = BESIDE.read().await;
        let site = seed_site("leak-a").await;
        let other = Place::b().await;
        let a = Place::of(&site);
        let stage = a.make("incoming", &[]).await;
        let word = format!("leak{}", suffix());
        let work = fill(&a, stage, &word).await;
        let visitor = Browser::anonymous(&site.host);
        let (_, member) = site.member("reader", &[]).await;
        let (_, publisher) = site.member("lister", &["access content overview"]).await;

        let paths = [
            format!("/item/{}", work.changed),
            format!("/item/{}?stage={stage}", work.changed),
            format!("/item/{}", work.created),
            format!("/item/{}?stage={stage}", work.created),
            format!("/created-{}", work.tag),
            format!("/created-{}?stage={stage}", work.tag),
            format!("/new-{}", work.tag),
            format!("/old-{}", work.tag),
            format!("/search?q={word}"),
            format!("/search?q={word}&stage={stage}"),
            "/".to_string(),
            format!("/?stage={stage}"),
            "/feed".to_string(),
            "/sitemap.xml".to_string(),
        ];
        // Twice: what the first pass and the owner's own read put in a cache is what the
        // second is given.
        for pass in ["cold", "after the owner previewed"] {
            for path in &paths {
                for (who, browser) in [
                    ("a visitor", &visitor),
                    ("a member", &member),
                    ("a lister", &publisher),
                ] {
                    let answer = browser.get(path).await;
                    // A search page repeats the word it was asked for.
                    let said = answer
                        .body
                        .replace(&format!("?q={word}"), "")
                        .replace(&format!("value=\"{word}\""), "");
                    assert!(
                        !said.contains(&format!("<p>{word}"))
                            && !said.contains(&format!("Link {word}"))
                            && !said.contains("Changed after"),
                        "{pass}: {who} reads staged text at {path}: {}",
                        answer.body
                    );
                }
            }
            for path in &paths {
                a.browser().await.get(path).await;
            }
            assert!(
                a.browser()
                    .await
                    .page(&format!("/item/{}?stage={stage}", work.created))
                    .await
                    .contains(&word),
                "premise: the owner does read it"
            );
        }
        // Nor the owner of another site.
        for path in &paths {
            let answer = other.browser().await.get(path).await;
            assert!(!answer.body.contains(&format!("<p>{word}")), "{path}");
        }
        let indexed: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM item WHERE id = $1 AND search_vector IS NOT NULL \
             AND stage_id = $2",
        )
        .bind(work.created)
        .bind(LIVE_STAGE_ID)
        .fetch_one(&app().db)
        .await
        .unwrap();
        assert_eq!(indexed, 0);
    });
}

/// And a deleted site takes its stages and what is in them.
#[test]
fn publishing_on_a_site_and_deleting_it_touch_no_other() {
    run(async {
        let beside = BESIDE.read().await;
        let (a, b) = (Place::new("apart").await, Place::b().await);
        let (on_a, on_b) = (a.make("incoming", &[]).await, b.stage().await);
        fill(&a, on_a, "worda").await;
        let theirs = fill(&b, on_b, "wordb").await;
        let b_review = b
            .json("GET", &format!("/api/v1/stages/{on_b}/review"), None)
            .await
            .1;
        let gone = Place::new("gone").await;
        let of_gone = gone.make("incoming", &[("is_default", "1")]).await;
        let staged = item(&gone, of_gone, "Only in the stage", "goes").await;
        alias(
            &gone,
            of_gone,
            &format!("/item/{staged}"),
            &format!("/goes-{}", suffix()),
        )
        .await;
        link(&gone, of_gone, &format!("/item/{staged}"), "Goes too").await;
        // Nothing else may write while the other sites' rows are compared.
        drop(beside);
        let _alone = BESIDE.write().await;
        let before = rows_of_others(a.tenant).await;
        let records = || async {
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM stage_publish WHERE stage_id = $1")
                .bind(on_b)
                .fetch_one(&app().db)
                .await
                .unwrap()
        };
        let publish = a.publish(on_a).await;
        a.undo(publish).await;
        assert_eq!(rows_of_others(a.tenant).await, before);
        assert_eq!(records().await, 0);
        let now = b
            .json("GET", &format!("/api/v1/stages/{on_b}/review"), None)
            .await
            .1;
        assert_eq!(now["fingerprint"], b_review["fingerprint"]);

        let before = rows_of_others(gone.tenant).await;
        let mut tx = app().db.begin().await.unwrap();
        for sql in [
            "DELETE FROM tool_invocation WHERE user_id IN (SELECT id FROM users WHERE tenant_id = $1)",
            "DELETE FROM tool_proposal WHERE user_id IN (SELECT id FROM users WHERE tenant_id = $1)",
            "DELETE FROM security_audit_log WHERE actor_id IN (SELECT id FROM users WHERE tenant_id = $1)",
            "UPDATE item SET author_id = '00000000-0000-0000-0000-000000000000' WHERE tenant_id = $1",
            "DELETE FROM user_tenant_role WHERE tenant_id = $1",
            "DELETE FROM user_tenant WHERE tenant_id = $1",
            "DELETE FROM site_config WHERE tenant_id = $1",
            "DELETE FROM roles WHERE tenant_id = $1",
            "DELETE FROM tenant WHERE id = $1",
        ] {
            sqlx::query(sql)
                .bind(gone.tenant)
                .execute(&mut *tx)
                .await
                .unwrap_or_else(|e| panic!("{sql}: {e}"));
        }
        tx.commit().await.unwrap();
        let left: i64 = sqlx::query_scalar(
            "SELECT (SELECT count(*) FROM category_tag WHERE tenant_id = $1 OR id = $2) \
                  + (SELECT count(*) FROM stage_config WHERE tag_id = $2) \
                  + (SELECT count(*) FROM item WHERE tenant_id = $1) \
                  + (SELECT count(*) FROM url_alias WHERE tenant_id = $1)",
        )
        .bind(gone.tenant)
        .bind(of_gone)
        .fetch_one(&app().db)
        .await
        .unwrap();
        assert_eq!(left, 0);
        assert_eq!(rows_of_others(gone.tenant).await, before);

        b.publish(on_b).await;
        assert!(
            live(&theirs).await.iter().any(|l| l.contains("wordb")),
            "and the other site publishes its own after"
        );
    });
}

/// Until somebody waits for what `pid` holds.
async fn until_waited_for(pid: i32) {
    for _ in 0..3000 {
        let waiting: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pg_stat_activity \
             WHERE datname = current_database() AND $1 = ANY (pg_blocking_pids(pid)))",
        )
        .bind(pid)
        .fetch_one(&app().db)
        .await
        .unwrap();
        if waiting {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("nobody waits for what {pid} holds");
}

/// A transaction with its server process, to hold something others wait for.
async fn holder() -> (sqlx::Transaction<'static, sqlx::Postgres>, i32) {
    let mut tx = app().db.begin().await.unwrap();
    let pid = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    (tx, pid)
}

/// Long enough for any answer that waits for nobody.
const AT_ONCE: std::time::Duration = std::time::Duration::from_secs(60);

#[test]
fn a_publish_waits_for_no_other_sites_publish() {
    run(async {
        let _beside = BESIDE.read().await;
        let (a, b, main) = (Place::a().await, Place::b().await, Place::main().await);
        let (on_a, on_b) = (a.stage().await, b.stage().await);
        let on_main = main.stage().await;
        let held = item(&a, on_a, "Of site A", "plain").await;
        item(&b, on_b, "Of site B", "plain").await;
        item(&main, on_main, "Of the main site", "plain").await;

        // A's publish waits for a row of A's own.
        let (mut hold, pid) = holder().await;
        sqlx::query("SELECT 1 FROM item WHERE id = $1 FOR UPDATE")
            .bind(held)
            .execute(&mut *hold)
            .await
            .unwrap();
        let (_, others) = tokio::join!(a.publish(on_a), async {
            until_waited_for(pid).await;
            let others = tokio::time::timeout(AT_ONCE, async {
                b.publish(on_b).await;
                main.publish(on_main).await;
            })
            .await;
            hold.rollback().await.unwrap();
            others
        });
        others.expect("the other sites publish while site A's publish waits");

        // The release before takes this lock for the main site's publishes, the only
        // ones it runs.
        let again = item(&main, on_main, "Of the main site, again", "plain").await;
        item(&a, on_a, "Of site A, again", "plain").await;
        let (mut hold, pid) = holder().await;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtext('stage_publish'))")
            .execute(&mut *hold)
            .await
            .unwrap();
        let (_, others) = tokio::join!(main.publish(on_main), async {
            until_waited_for(pid).await;
            let others = tokio::time::timeout(AT_ONCE, a.publish(on_a)).await;
            hold.rollback().await.unwrap();
            others
        });
        others.expect("a site publishes beside the release before");
        let stage: Uuid = sqlx::query_scalar("SELECT stage_id FROM item WHERE id = $1")
            .bind(again)
            .fetch_one(&app().db)
            .await
            .unwrap();
        assert_eq!(stage, LIVE_STAGE_ID);
    });
}

#[test]
fn a_discard_waits_for_no_other_sites_rows() {
    run(async {
        let _beside = BESIDE.read().await;
        // The rows of B that are held are nobody else's.
        let (a, b) = (Place::a().await, Place::new("discard-b").await);
        let on_a = a.stage().await;
        let of_b = item(&b, LIVE_STAGE_ID, "Of site B", "plain").await;
        link(
            &b,
            LIVE_STAGE_ID,
            &format!("/item/{of_b}"),
            "To a page of B",
        )
        .await;
        let (mut hold, _) = holder().await;
        for lock in [
            "SELECT 1 FROM item WHERE id = $1 FOR UPDATE",
            "SELECT 1 FROM menu m JOIN item i ON i.id = $1 AND m.tenant_id = i.tenant_id \
             FOR UPDATE OF m",
        ] {
            let held = sqlx::query(lock)
                .bind(of_b)
                .execute(&mut *hold)
                .await
                .unwrap();
            assert!(held.rows_affected() > 0, "premise: {lock}");
        }
        for what in ["revision", "item", "menu_link", "deletion:item"] {
            let ask = async |id: Uuid| {
                let (status, body) = tokio::time::timeout(
                    AT_ONCE / 4,
                    a.json(
                        "POST",
                        &format!("/api/v1/stages/{on_a}/discard"),
                        Some(json!({ "entity": format!("{what}:{id}") })),
                    ),
                )
                .await
                .unwrap_or_else(|_| panic!("{what}: a discard waits for another site's rows"));
                (status, said(&body, id))
            };
            let nobodys = ask(Uuid::now_v7()).await;
            assert_eq!(nobodys.0, StatusCode::NOT_FOUND, "{what}");
            assert_eq!(ask(of_b).await, nobodys, "{what}");
        }
        hold.rollback().await.unwrap();
    });
}

/// The counters that empty a kind of cache for every site, once what this process sent is in.
async fn emptied_for_all() -> Vec<(CacheKind, Option<i64>)> {
    emptied().await;
    let redis = app().state.redis();
    let mut now = Vec::new();
    for kind in [CacheKind::Items, CacheKind::Categories, CacheKind::Menus] {
        now.push((kind, generation::current(redis, kind).await));
    }
    now
}

/// Which of those kinds `work` empties for every site. Other test processes count in the
/// same Redis, so it runs again until each kind was seen untouched once: one that `work`
/// empties itself never is. What it is to empty is believed after three times more.
async fn empties_for_all(expected: &[&str], mut work: impl AsyncFnMut()) -> Vec<&'static str> {
    let mut left = vec![CacheKind::Items, CacheKind::Categories, CacheKind::Menus];
    let mut as_expected = 0;
    let mut after = emptied_for_all().await;
    for _ in 0..300 {
        let before = after;
        work().await;
        after = emptied_for_all().await;
        left.retain(|kind| {
            before
                .iter()
                .zip(&after)
                .any(|(b, a)| b.0 == *kind && b.1 != a.1)
        });
        let now: Vec<&str> = left.iter().map(|kind| kind.as_str()).collect();
        if now == expected {
            as_expected += 1;
        }
        if left.is_empty() || as_expected > 3 {
            break;
        }
    }
    left.iter().map(|kind| kind.as_str()).collect()
}

/// Work in a site's stage, and its publishes. A menu shows a link by the page it leads to, so
/// a publish that puts that page on Live, or changes it there, empties the menus. Any other
/// publish of a site leaves them.
#[test]
fn work_in_a_sites_stage_empties_no_other_sites_caches() {
    run(async {
        let beside = BESIDE.read().await;
        let a = Place::a().await;
        let stage = a.stage().await;
        let live = item(&a, LIVE_STAGE_ID, "On Live", "plain").await;
        let linked = item(&a, LIVE_STAGE_ID, "On Live", "plain").await;
        link(&a, LIVE_STAGE_ID, &format!("/item/{linked}"), "On Live").await;
        let passing = format!("passing_{}", suffix());
        // It counts what this process empties for every site.
        drop(beside);
        let _alone = BESIDE.write().await;
        let made = empties_for_all(&[], async || {
            let stage = a.make(&passing, &[]).await;
            a.edit(
                stage,
                &[
                    ("machine_name", passing.as_str()),
                    ("label", "Arriving"),
                    ("description", ""),
                    ("visibility", "internal"),
                    ("weight", "0"),
                ],
            )
            .await;
            saved(
                &a.browser()
                    .await
                    .submit(&format!("{STAGES}/{stage}/delete"), DELETE_FORM, &[])
                    .await,
            );
        })
        .await;
        assert!(
            made.is_empty(),
            "a stage made, changed and deleted: {made:?}"
        );

        let discard = async |entity: String| {
            let (status, body) = a
                .json(
                    "POST",
                    &format!("/api/v1/stages/{stage}/discard"),
                    Some(json!({ "entity": entity })),
                )
                .await;
            assert_eq!(status, StatusCode::OK, "{body}");
        };
        let discarded = empties_for_all(&[], async || {
            let page = item(&a, stage, "Staged", "plain").await;
            let pending = version(&a, live, Some(stage), "On Live", "changed").await;
            sqlx::query(
                "INSERT INTO stage_item_revision (stage_id, item_id, revision_id, staged_at) \
                 VALUES ($1, $2, $3, 1000)",
            )
            .bind(stage)
            .bind(live)
            .bind(pending)
            .execute(&app().db)
            .await
            .unwrap();
            discard(format!("item:{page}")).await;
            discard(format!("revision:{live}")).await;
        })
        .await;
        assert!(
            discarded.is_empty(),
            "an item and a change discarded: {discarded:?}"
        );

        // What a menu may show still empties the menus, which know no site.
        let links = empties_for_all(&["menus"], async || {
            let shown = link(&a, stage, "/somewhere", "Staged link").await;
            discard(format!("menu_link:{shown}")).await;
        })
        .await;
        assert_eq!(links, ["menus"], "a menu link discarded");

        let plain = empties_for_all(&[], async || {
            item(&a, stage, "No link leads here", "plain").await;
            a.publish(stage).await;
        })
        .await;
        assert!(plain.is_empty(), "a page no link leads to: {plain:?}");

        let led = empties_for_all(&["menus"], async || {
            let page = item(&a, stage, "A link leads here", "plain").await;
            link(&a, LIVE_STAGE_ID, &format!("/item/{page}"), "A link").await;
            a.publish(stage).await;
        })
        .await;
        assert_eq!(led, ["menus"], "a page that comes to Live");

        let changed = empties_for_all(&["menus"], async || {
            let pending = version(&a, linked, Some(stage), "Called otherwise", "changed").await;
            sqlx::query(
                "INSERT INTO stage_item_revision (stage_id, item_id, revision_id, \
                                                  base_revision_id, staged_at) \
                 SELECT $1, id, $3, current_revision_id, 1000 FROM item WHERE id = $2",
            )
            .bind(stage)
            .bind(linked)
            .bind(pending)
            .execute(&app().db)
            .await
            .unwrap();
            a.publish(stage).await;
        })
        .await;
        assert_eq!(changed, ["menus"], "a page that changes on Live");
    });
}

/// A listing of the whole network on the main site is a page that other sites' content is
/// on: a site's publish ends the copy that is kept of it, as a save on the site does.
#[test]
fn a_sites_publish_reaches_a_network_wide_listing() {
    run(async {
        let beside = BESIDE.read().await;
        let a = Place::a().await;
        let stage = a.stage().await;
        let (id, word) = (format!("s9_wide_{}", suffix()), format!("wide{}", suffix()));
        let wide = serde_json::from_value(json!({
            "query_id": id, "label": "Everybody", "description": null,
            "definition": {
                "base_table": "item", "item_type": "page", "network_wide": true,
                "filters": [{ "field": "title", "operator": "contains", "value": word }],
            },
            "display": { "items_per_page": 50 }, "plugin": "admin",
        }))
        .expect("a gather");
        tenant_scope::scope(
            scope_of(DEFAULT_TENANT_ID),
            app().state.gather().register_query(wide),
        )
        .await
        .expect("make the listing");
        let database: String = sqlx::query_scalar("SELECT current_database()")
            .fetch_one(&app().db)
            .await
            .unwrap();
        let server = common::TestApp::with_config(move |config| {
            let (server, _) = config.database_url.rsplit_once('/').expect("a database");
            config.database_url = format!("{server}/{database}");
            config.database_max_connections = 4;
            config.runtime.tenant_resolution = trovato_kernel::middleware::TenantResolution::Host;
            config.runtime.network_host = Some(NETWORK_HOST.to_string());
            config.runtime.base_domain = Some(BASE_DOMAIN.to_string());
            config.runtime.page_cache.ttl_secs = 900;
        })
        .await;
        let get = async || {
            let response = server
                .request(
                    Request::get(format!("/it/gather/{id}"))
                        .header(header::HOST, NETWORK_HOST)
                        .header("accept", "text/html")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await;
            let kept = response
                .headers()
                .get("x-trovato-page-cache")
                .map(|v| v.to_str().unwrap().to_string());
            let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
                .await
                .unwrap();
            (kept, String::from_utf8_lossy(&bytes).into_owned())
        };
        let title = format!("{word} of a site");
        item(&a, stage, &title, "plain").await;
        // Nobody else's save may end the copy that the publish is to end.
        drop(beside);
        let _alone = BESIDE.write().await;
        emptied().await;
        trovato_kernel::edge_cache::drain_now(&server.state).await;
        // Another test process may purge between the two.
        let mut shown = get().await;
        for _ in 0..50 {
            if shown.0.as_deref() == Some("hit") {
                break;
            }
            shown = get().await;
        }
        assert_eq!(shown.0.as_deref(), Some("hit"), "{}", shown.1);
        assert!(!shown.1.contains(&title), "{}", shown.1);

        a.publish(stage).await;
        emptied().await;
        trovato_kernel::edge_cache::drain_now(&server.state).await;
        let shown = get().await;
        assert!(shown.1.contains(&title), "{:?} {}", shown.0, shown.1);
        server.db.close().await;
    });
}

/// `trovato stage prune-publishes` deletes old records of every site, and with `--site`
/// that site's alone.
#[test]
fn old_publish_records_go_for_every_site_or_for_the_one_named() {
    run(async {
        let _beside = BESIDE.read().await;
        let (a, b) = (Place::a().await, Place::b().await);
        let mut ids = Vec::new();
        for place in [&a, &b] {
            let stage = place.stage().await;
            for n in 0..2 {
                item(place, stage, &format!("Old {n}"), "plain").await;
                ids.push(place.publish(stage).await);
            }
        }
        let (old_a, new_a, old_b, new_b) = (ids[0], ids[1], ids[2], ids[3]);
        sqlx::query("UPDATE stage_publish SET started = 1, finished = 1 WHERE id = ANY($1)")
            .bind([old_a, old_b])
            .execute(&app().db)
            .await
            .unwrap();
        let left = async || -> Vec<Uuid> {
            let held: Vec<Uuid> =
                sqlx::query_scalar("SELECT id FROM stage_publish WHERE id = ANY($1)")
                    .bind(&ids)
                    .fetch_all(&app().db)
                    .await
                    .unwrap();
            ids.iter().copied().filter(|id| held.contains(id)).collect()
        };
        let stages = app().state.stage();
        tenant_scope::scope(scope_of(a.tenant), stages.prune_publishes(30))
            .await
            .unwrap();
        assert_eq!(left().await, [new_a, old_b, new_b], "of the site named");
        stages.prune_publishes(30).await.unwrap();
        assert_eq!(left().await, [new_a, new_b], "of every site");
    });
}

/// The main site's `workflow.editorial` names stages by machine name. On a site it goes on
/// for the stages the upgrade copied from the network, and not for one the site made.
#[test]
fn the_main_sites_workflow_moves_nothing_through_a_stage_a_site_made() {
    run(async {
        // The workflow is one setting of the install. No other test moves an item to a stage
        // it may move one to.
        let _beside = BESIDE.read().await;
        let site = seed_site("flow").await;
        let a = Place::of(&site);
        let main = Place::main().await;
        let network = format!("flow_{}", suffix());
        let on_main = main.make(&network, &[]).await;
        let own = a.make("incoming", &[]).await;
        let copied = a.make(&network, &[]).await;
        sqlx::query("UPDATE site_stage SET copied_from = $2 WHERE tag_id = $1")
            .bind(copied)
            .bind(on_main)
            .execute(&app().db)
            .await
            .unwrap();
        let (member, _) = site
            .member(
                "editor",
                &["use stages", "edit any content", "access content"],
            )
            .await;
        trovato_kernel::models::SiteConfig::set(
            &app().db,
            "workflow.editorial",
            json!({ "transitions": [
                { "from": "incoming", "to": "live", "permission": "edit any content", "label": "Go" },
                { "from": "live", "to": "incoming", "permission": "edit any content", "label": "Back" },
                { "from": network, "to": "live", "permission": "edit any content", "label": "Go" },
                { "from": "incoming", "to": network, "permission": "edit any content", "label": "On" },
            ]}),
        )
        .await
        .unwrap();
        let mut moved = Vec::new();
        for (from, to) in [
            (own, LIVE_STAGE_ID),
            (LIVE_STAGE_ID, own),
            (own, copied),
            (copied, LIVE_STAGE_ID),
        ] {
            let id = item(&a, from, "Going on", "plain").await;
            let answer = call(
                a.tenant,
                member,
                "item_update",
                json!({ "id": id, "stage_id": to }),
            )
            .await;
            let on: Uuid = sqlx::query_scalar("SELECT stage_id FROM item WHERE id = $1")
                .bind(id)
                .fetch_one(&app().db)
                .await
                .unwrap();
            assert_eq!(answer.is_ok(), on == to, "{answer:?}");
            moved.push(on == to);
        }
        sqlx::query("DELETE FROM site_config WHERE key = 'workflow.editorial'")
            .execute(&app().db)
            .await
            .unwrap();
        assert_eq!(moved, [false, false, false, true]);
    });
}

/// A deletion waits on a site's stage for a row that is gone, and another site has a row
/// of that id since: loaded with its ids, say.
#[test]
fn a_publish_deletes_nothing_of_another_site() {
    run(async {
        let _beside = BESIDE.read().await;
        let (a, b) = (Place::a().await, Place::b().await);
        let on_a = a.stage().await;
        let (page, second, entry) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        deletion(on_a, "item", page).await;
        deletion(on_a, "url_alias", second).await;
        deletion(on_a, "menu_link", entry).await;
        item_as(page, &b, LIVE_STAGE_ID, "Title of site B", "plain").await;
        let own_address = format!("/id-{}", suffix());
        let address = alias(&b, LIVE_STAGE_ID, &format!("/item/{page}"), &own_address).await;
        let alone = item(&b, LIVE_STAGE_ID, "Another title of B", "plain").await;
        let of_it = format!("/id-{}", suffix());
        alias_as(second, &b, LIVE_STAGE_ID, &format!("/item/{alone}"), &of_it).await;
        link_as(entry, &b, LIVE_STAGE_ID, "/somewhere", "Link of site B").await;
        let (_, review) = a
            .json("GET", &format!("/api/v1/stages/{on_a}/review"), None)
            .await;
        for theirs in [
            "Title of site B",
            "Link of site B",
            own_address.as_str(),
            of_it.as_str(),
        ] {
            assert!(
                !review.to_string().contains(theirs),
                "{theirs} in the review"
            );
        }
        a.publish(on_a).await;
        let left: i64 = sqlx::query_scalar(
            "SELECT (SELECT count(*) FROM item WHERE id = ANY($1)) \
                  + (SELECT count(*) FROM url_alias WHERE id = ANY($1))",
        )
        .bind(vec![page, alone, entry, address, second])
        .fetch_one(&app().db)
        .await
        .unwrap();
        assert_eq!(left, 5, "site B keeps what it has");
        let waiting: i64 =
            sqlx::query_scalar("SELECT count(*) FROM stage_deletion WHERE stage_id = $1")
                .bind(on_a)
                .fetch_one(&app().db)
                .await
                .unwrap();
        assert_eq!(waiting, 0, "and the records are done with");
    });
}

// ---------------------------------------------------------------------------
// Another site's stage is no stage
// ---------------------------------------------------------------------------

#[test]
fn another_sites_stage_answers_as_one_that_does_not_exist() {
    run(async {
        let _beside = BESIDE.read().await;
        let (a, b) = (Place::a().await, Place::new("other-b").await);
        let main = Place::main().await;
        let of_b = b.make("incoming", &[]).await;
        let work = fill(&b, of_b, "otherword").await;
        let of_main = main.stage().await;
        let own = a.stage().await;
        let on_a = item(&a, LIVE_STAGE_ID, "Of site A", "plain").await;
        // One of the other site's publishes, for the undo addresses.
        let b_second = b.make("second", &[]).await;
        fill(&b, b_second, "secondword").await;
        let publish = b.publish(b_second).await;
        let nobody = Uuid::now_v7();

        for stage in [of_b, of_main] {
            // Every screen.
            for path in [
                format!("{STAGES}/ID/edit"),
                format!("{STAGES}/ID/delete"),
                format!("{REVIEWS}/ID"),
                format!("{REVIEWS}/ID/compare/item:{}", work.changed),
                format!("{REVIEWS}/ID/discard/item:{}", work.created),
                format!("{REVIEWS}/ID/publishes/{publish}"),
                format!("{REVIEWS}/ID/publishes/{publish}/undo"),
                "/?stage=ID".to_string(),
                format!("/item/{on_a}?stage=ID"),
                format!("/item/{on_a}/edit?stage=ID"),
            ] {
                let theirs = a
                    .browser()
                    .await
                    .get(&path.replace("ID", &stage.to_string()))
                    .await;
                let missing = a
                    .browser()
                    .await
                    .get(&path.replace("ID", &nobody.to_string()))
                    .await;
                assert_eq!(theirs.status, missing.status, "{path}");
                assert!(!theirs.body.contains("otherword"), "{path}");
                if missing.status != StatusCode::OK {
                    assert_eq!(
                        main_part(&shown(&theirs.body, stage)),
                        main_part(&shown(&missing.body, nobody)),
                        "{path}"
                    );
                }
            }
            // A bulk action answers with its batch, which moves nothing.
            let mut batches = Vec::new();
            for id in [stage, nobody] {
                let (status, mut batch) = a
                    .json(
                        "POST",
                        "/api/v1/tools/item_bulk",
                        Some(json!({ "action": "move_to_stage", "ids": [on_a], "stage": id })),
                    )
                    .await;
                let batch_id = batch["batch_id"].take();
                let path = format!("/api/v1/batch/{}", batch_id.as_str().unwrap());
                let (_, progress) = a.json("GET", &path, None).await;
                assert!(progress["result"].is_object(), "{progress}");
                let said = shown(&progress["result"].to_string(), id);
                batches.push((status, batch, said));
                let on: Uuid = sqlx::query_scalar("SELECT stage_id FROM item WHERE id = $1")
                    .bind(on_a)
                    .fetch_one(&app().db)
                    .await
                    .unwrap();
                assert_eq!(on, LIVE_STAGE_ID);
            }
            assert_eq!(batches[0], batches[1]);
            // Every address of the API and the switcher.
            for (method, path, body) in [
                ("GET", "/api/v1/stages/ID/review", None),
                (
                    "POST",
                    "/api/v1/stages/ID/publish",
                    Some(json!({ "fingerprint": "x", "overwrite": [] })),
                ),
                (
                    "POST",
                    "/api/v1/stages/ID/discard",
                    Some(json!({ "entity": format!("item:{}", work.created) })),
                ),
                (
                    "POST",
                    "/admin/stage/switch",
                    Some(json!({ "stage_id": "ID" })),
                ),
                (
                    "POST",
                    "/api/v1/tools/item_create",
                    Some(
                        json!({ "content_type": "page", "title": "Into ID", "fields": {},
                                 "stage_id": "ID" }),
                    ),
                ),
                (
                    "POST",
                    "/api/v1/tools/stage_review",
                    Some(json!({ "stage": "ID" })),
                ),
            ] {
                let ask = |id: Uuid| {
                    let id = id.to_string();
                    let body = body
                        .as_ref()
                        .map(|b| serde_json::from_str(&b.to_string().replace("ID", &id)).unwrap());
                    let path = path.replace("ID", &id);
                    let a = &a;
                    async move { a.json(method, &path, body).await }
                };
                let theirs = ask(stage).await;
                let missing = ask(nobody).await;
                assert_eq!(
                    theirs.0, missing.0,
                    "{method} {path}: {} {}",
                    theirs.1, missing.1
                );
                assert!(!theirs.0.is_success(), "{method} {path}: {}", theirs.1);
                assert_eq!(
                    said(&theirs.1, stage),
                    said(&missing.1, nobody),
                    "{method} {path}"
                );
            }
        }
        // The other site's publish, as one that never was.
        for (method, tail, body) in [
            ("GET", "undo-review", None),
            ("POST", "undo", Some(json!({ "review": true }))),
            ("POST", "undo", Some(json!({ "fingerprint": "x" }))),
        ] {
            let theirs = a
                .json(
                    method,
                    &format!("/api/v1/stage-publishes/{publish}/{tail}"),
                    body.clone(),
                )
                .await;
            let missing = a
                .json(
                    method,
                    &format!("/api/v1/stage-publishes/{nobody}/{tail}"),
                    body,
                )
                .await;
            assert_eq!(theirs.0, missing.0, "{method} {tail}");
            assert!(!theirs.0.is_success(), "{method} {tail}: {}", theirs.1);
            assert_eq!(said(&theirs.1, publish), said(&missing.1, nobody));
        }
        // By its own stage's address too, and by name: a name is the site's own.
        let wrong = a
            .browser()
            .await
            .get(&format!("{REVIEWS}/{own}/publishes/{publish}"))
            .await;
        assert_eq!(wrong.status, StatusCode::NOT_FOUND);
        assert!(!a.stages().await.contains_key("second"));
        assert!(
            a.tool("stage_review", json!({ "stage": "second" }))
                .await
                .is_err()
        );
        // The main site lists and opens none of a site's.
        assert!(!main.stages().await.values().any(|id| *id == of_b));
        assert_eq!(
            main.browser()
                .await
                .get(&format!("{REVIEWS}/{of_b}"))
                .await
                .status,
            StatusCode::NOT_FOUND
        );
        assert!(
            live(&work).await.iter().all(|l| !l.contains("otherword")),
            "and nothing of it was published"
        );
        assert_eq!(b.stages().await.len(), 3);
    });
}

/// Past every check of the kernel, the database refuses it.
#[test]
fn the_database_refuses_a_row_that_names_another_sites_stage() {
    run(async {
        let _beside = BESIDE.read().await;
        let (a, b) = (Place::a().await, Place::b().await);
        let main = Place::main().await;
        let stages = [b.stage().await, main.stage().await];
        let own = a.stage().await;
        let page = item(&a, LIVE_STAGE_ID, "Of site A", "plain").await;
        let version_of_it = version(&a, page, Some(own), "Of site A", "pending").await;
        let address = alias(
            &a,
            LIVE_STAGE_ID,
            &format!("/item/{page}"),
            &format!("/db-{}", suffix()),
        )
        .await;
        let config: Uuid = {
            let id = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO config_revision (id, entity_type, entity_id, data, created, tenant_id) \
                 VALUES ($1, 'variable', 'bg57s9', '{}', 1, $2)",
            )
            .bind(id)
            .bind(a.tenant)
            .execute(&app().db)
            .await
            .expect("store a version of a setting");
            id
        };
        // A record outlives its stage. Not an old one: another test deletes those.
        let record = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO stage_publish (id, stage_id, stage_label, started, finished, \
                 fingerprint, resolution, plan, counts, items, groups, tenant_id) \
             VALUES ($1, $2, 'gone', $4, $4, 'f', '{}', '{}', '{}', '[]', '[]', $3)",
        )
        .bind(record)
        .bind(Uuid::now_v7())
        .bind(a.tenant)
        .bind(chrono::Utc::now().timestamp())
        .execute(&app().db)
        .await
        .expect("a record of a stage that is gone");
        for (table, sql, id) in [
            (
                "item",
                "INSERT INTO item (id, type, title, author_id, status, created, changed, fields, stage_id, language, item_group_id, tenant_id) SELECT gen_random_uuid(), type, 'x', author_id, 1, 1, 1, '{}', $1, 'en', gen_random_uuid(), tenant_id FROM item WHERE id = $2",
                page,
            ),
            (
                "item moved",
                "UPDATE item SET stage_id = $1 WHERE id = $2",
                page,
            ),
            (
                "url_alias",
                "INSERT INTO url_alias (id, source, alias, language, stage_id, created, tenant_id) SELECT gen_random_uuid(), source, alias, language, $1, 1, tenant_id FROM url_alias WHERE id = $2",
                address,
            ),
            (
                "url_alias moved",
                "UPDATE url_alias SET stage_id = $1 WHERE id = $2",
                address,
            ),
            (
                "item_revision",
                "INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, stage_id, tenant_id) SELECT gen_random_uuid(), id, author_id, 'x', 1, '{}', 1, $1, tenant_id FROM item WHERE id = $2",
                page,
            ),
            (
                "item_reference",
                "INSERT INTO item_reference (stage_id, source_id, field, target_id, source_live_published, tenant_id) SELECT $1, id, 'field_x', id, false, tenant_id FROM item WHERE id = $2",
                page,
            ),
            (
                "item_unique",
                "INSERT INTO item_unique (stage_id, item_id, tenant_id, item_type, field, value_key) SELECT $1, id, tenant_id, type, 'field_x', 'x' FROM item WHERE id = $2",
                page,
            ),
            (
                "stage_item_revision",
                "INSERT INTO stage_item_revision (stage_id, item_id, revision_id, staged_at) SELECT $1, item_id, id, 1 FROM item_revision WHERE id = $2",
                version_of_it,
            ),
            (
                "stage_deletion item",
                "INSERT INTO stage_deletion (stage_id, entity_type, entity_id, deleted_at) VALUES ($1, 'item', $2::text, 1)",
                page,
            ),
            (
                "stage_deletion url_alias",
                "INSERT INTO stage_deletion (stage_id, entity_type, entity_id, deleted_at) VALUES ($1, 'url_alias', $2::text, 1)",
                address,
            ),
            (
                "config_stage_association",
                "INSERT INTO config_stage_association (stage_id, entity_type, entity_id, target_revision_id) VALUES ($1, 'variable', 'bg57s9', $2)",
                config,
            ),
            (
                "stage_publish",
                "INSERT INTO stage_publish (id, stage_id, stage_label, started, finished, fingerprint, resolution, plan, counts, items, groups, tenant_id) SELECT gen_random_uuid(), $1, 'x', 1, 1, 'f', '{}', '{}', '{}', '[]', '[]', tenant_id FROM item WHERE id = $2",
                page,
            ),
            (
                "stage_publish changed",
                "UPDATE stage_publish SET stage_id = $1 WHERE id = $2",
                record,
            ),
            (
                "stage_publish undone in",
                "UPDATE stage_publish SET undo_stage_id = $1 WHERE id = $2",
                record,
            ),
            (
                "file_managed",
                "INSERT INTO file_managed (id, owner_id, filename, uri, filemime, filesize, status, created, changed, media_stage_id, tenant_id) SELECT gen_random_uuid(), author_id, 'x', 'local://bg57s9/' || gen_random_uuid(), 'text/plain', 1, 1, 1, 1, $1, tenant_id FROM item WHERE id = $2",
                page,
            ),
        ] {
            // The statement is sound: on the site's own stage it goes through.
            let mut tx = app().db.begin().await.unwrap();
            sqlx::query(sql)
                .bind(own)
                .bind(id)
                .execute(&mut *tx)
                .await
                .unwrap_or_else(|e| panic!("premise: {table} on its own stage: {e}"));
            tx.rollback().await.unwrap();
            for stage in stages {
                let refused = sqlx::query(sql)
                    .bind(stage)
                    .bind(id)
                    .execute(&app().db)
                    .await
                    .expect_err(table);
                assert_eq!(
                    refused.as_database_error().and_then(|e| e.constraint()),
                    Some("stage_of_its_own_site"),
                    "{table}: {refused}"
                );
            }
        }
    });
}

// ---------------------------------------------------------------------------
// The default
// ---------------------------------------------------------------------------

/// And Live is everyone's: a site can take it as its default and change nothing of it.
#[test]
fn a_sites_default_is_where_its_own_new_content_goes() {
    run(async {
        // The main site's default moves here: no other test makes content there without
        // naming a stage.
        let _beside = BESIDE.read().await;
        let (a, b) = tokio::join!(Place::new("default-a"), Place::new("default-b"));
        let main = Place::main().await;
        let of_a = a.make("incoming", &[("is_default", "1")]).await;
        let of_main = main
            .make(&format!("first_{}", suffix()), &[("is_default", "1")])
            .await;
        // Side by side: an import waits for the other servers to empty their caches.
        let imported = async |place: &Place, name: &str, expected: Uuid| {
            let title = format!("{name} imported {}", suffix());
            let record = json!({
                "type": "item", "id": Uuid::now_v7(), "item_type": "page", "title": title,
                "author_id": place.owner, "status": 1, "created": 1_388_534_400,
                "changed": 1_388_534_400, "fields": {}
            });
            tenant_scope::scope(
                scope_of(place.tenant),
                import(
                    &app().state,
                    BufReader::new(std::io::Cursor::new(format!("{record}\n"))),
                    false,
                ),
            )
            .await
            .unwrap_or_else(|e| panic!("{name} by an import: {e:#}"));
            assert_eq!(
                place.stored(&title).await.1,
                expected,
                "{name} by an import"
            );
        };
        let others = async {
            for (place, name, expected) in [
                (&a, "A", of_a),
                (&b, "B", LIVE_STAGE_ID),
                (&main, "Main", of_main),
            ] {
                let tag = suffix();
                assert_eq!(
                    place.save_by_form(&format!("{name} form {tag}")).await.1,
                    expected,
                    "{name} by the form"
                );
                let title = format!("{name} tool {tag}");
                let (status, made) = place
                    .json(
                        "POST",
                        "/api/v1/tools/item_create",
                        Some(json!({ "content_type": "page", "title": title, "fields": {} })),
                    )
                    .await;
                assert!(status.is_success(), "{name} by the API: {made}");
                assert_eq!(place.stored(&title).await.1, expected, "{name} by the API");
                let title = format!("{name} called {tag}");
                place
                    .tool(
                        "item_create",
                        json!({ "content_type": "page", "title": title, "fields": {} }),
                    )
                    .await
                    .unwrap_or_else(|e| panic!("{name} by the tool: {e}"));
                assert_eq!(place.stored(&title).await.1, expected, "{name} by the tool");
            }
        };
        tokio::join!(
            others,
            imported(&a, "A", of_a),
            imported(&b, "B", LIVE_STAGE_ID),
            imported(&main, "Main", of_main),
        );
        let read = || async {
            sqlx::query_scalar::<_, String>(
                "SELECT to_jsonb(t)::text || to_jsonb(c)::text FROM category_tag t \
                 JOIN stage_config c ON c.tag_id = t.id WHERE t.id = $1",
            )
            .bind(LIVE_STAGE_ID)
            .fetch_one(&app().db)
            .await
            .unwrap()
        };
        let before = read().await;
        // One default a site: the next takes the place of the first, there alone.
        let second = a.make("curated", &[("is_default", "1")]).await;
        assert_eq!(a.save_by_form("In the second").await.1, second);
        assert_eq!(b.save_by_form("Still on Live").await.1, LIVE_STAGE_ID);
        assert_eq!(main.save_by_form("Still the main one's").await.1, of_main);
        // What a stage is the default of is not deleted.
        let refused = a
            .browser()
            .await
            .get(&format!("{STAGES}/{second}/delete"))
            .await;
        if refused.status == StatusCode::OK && common::form_in(&refused.body, DELETE_FORM).is_some()
        {
            a.browser()
                .await
                .submit(&format!("{STAGES}/{second}/delete"), DELETE_FORM, &[])
                .await;
        }
        assert!(a.stages().await.contains_key("curated"));

        // Nothing of Live is the site's to change.
        let refused = a
            .edit(
                LIVE_STAGE_ID,
                &[
                    ("machine_name", "live"),
                    ("label", "Ours"),
                    ("description", ""),
                    ("visibility", "public"),
                    ("weight", "0"),
                ],
            )
            .await;
        assert_ne!(refused.status, StatusCode::SEE_OTHER, "{}", refused.body);
        assert_eq!(read().await, before);
        let delete = a
            .browser()
            .await
            .get(&format!("{STAGES}/{LIVE_STAGE_ID}/delete"))
            .await;
        if delete.status == StatusCode::OK && common::form_in(&delete.body, DELETE_FORM).is_some() {
            let gone = a
                .browser()
                .await
                .submit(
                    &format!("{STAGES}/{LIVE_STAGE_ID}/delete"),
                    DELETE_FORM,
                    &[],
                )
                .await;
            assert!(!gone.body.contains("has been deleted"), "{}", gone.body);
        }
        assert_eq!(read().await, before);

        // Live is the default again when the owner says so.
        saved(&a.edit(LIVE_STAGE_ID, &[("is_default", "1")]).await);
        assert_eq!(read().await, before);
        assert_eq!(a.save_by_form("On Live").await.1, LIVE_STAGE_ID);

        // Back to Live for the tests after this one.
        sqlx::query(
            "WITH off AS (UPDATE stage_config SET is_default = false WHERE tag_id = $1 RETURNING 1) \
             SELECT 1 FROM off",
        )
        .bind(of_main)
        .execute(&app().db)
        .await
        .unwrap();
        sqlx::query("UPDATE stage_config SET is_default = true WHERE tag_id = $1")
            .bind(LIVE_STAGE_ID)
            .execute(&app().db)
            .await
            .unwrap();
        app().state.clear_local_caches().await;
    });
}

// ---------------------------------------------------------------------------
// Who may
// ---------------------------------------------------------------------------

#[test]
fn the_owner_role_has_the_three_and_gives_them() {
    run(async {
        let _beside = BESIDE.read().await;
        let site = seed_site("who-a").await;
        let a = Place::of(&site);
        let held: Vec<String> = sqlx::query_scalar(
            "SELECT r.machine_name || ': ' || p.permission FROM role_permissions p \
             JOIN roles r ON r.id = p.role_id \
             WHERE r.tenant_id = $1 AND p.permission = ANY ($2) ORDER BY 1",
        )
        .bind(site.tenant)
        .bind(THREE)
        .fetch_all(&app().db)
        .await
        .unwrap();
        assert_eq!(
            held,
            [
                "owner: administer site stages",
                "owner: publish stages",
                "owner: use stages"
            ],
            "the owner role has all three and no other role has any"
        );
        let stage = a.make("incoming", &[]).await;

        // The owner gives any of them, and each opens what it says and no more.
        for permission in THREE {
            site_roles::add_role(
                &app().db,
                &site.machine,
                &format!("gives_{}", permission.replace(' ', "_")),
                &["access content", permission],
            )
            .await
            .unwrap_or_else(|e| panic!("a site role holds {permission}: {e:#}"));
        }
        let (_, manager) = site.member("manager", &["administer site stages"]).await;
        let (_, user) = site.member("user", &["use stages"]).await;
        let (_, publisher) = site.member("publisher", &["publish stages"]).await;
        let (_, plain) = site.member("plain", &[]).await;
        let status = |browser: &Browser, path: String| {
            let browser = Browser {
                host: browser.host.clone(),
                cookies: browser.cookies.clone(),
                on: browser.on,
            };
            async move { browser.get(&path).await.status }
        };
        for (who, browser, manages, publishes) in [
            ("manager", &manager, true, false),
            ("user", &user, false, false),
            ("publisher", &publisher, false, true),
            ("plain", &plain, false, false),
        ] {
            for path in [
                STAGES.to_string(),
                format!("{STAGES}/add"),
                format!("{STAGES}/{stage}/edit"),
            ] {
                let expected = if manages {
                    StatusCode::OK
                } else {
                    StatusCode::FORBIDDEN
                };
                assert_eq!(
                    status(browser, path.clone()).await,
                    expected,
                    "{who} {path}"
                );
            }
            let expected = if publishes {
                StatusCode::OK
            } else {
                StatusCode::FORBIDDEN
            };
            assert_eq!(
                status(browser, format!("{REVIEWS}/{stage}")).await,
                expected,
                "{who} reviews"
            );
        }

        // A role of the network gives nothing here, whatever it holds.
        let name = format!("net-{}", suffix());
        app()
            .create_test_user(&name, PASSWORD, &format!("{name}@{BASE_DOMAIN}"))
            .await;
        let id = common::user_id_of(app(), &name).await;
        common::grant_via_role(
            app(),
            id,
            &[
                "use stages",
                "publish stages",
                "administer site",
                "administer site stages",
            ],
        )
        .await;
        app().put_account_on_host(&name, &site.host).await;
        let network = Browser::sign_in(&site.host, &name).await;
        for path in [
            STAGES.to_string(),
            format!("{STAGES}/{stage}/edit"),
            REVIEWS.to_string(),
            format!("{REVIEWS}/{stage}"),
        ] {
            assert_eq!(
                network.get(&path).await.status,
                StatusCode::FORBIDDEN,
                "{path}"
            );
        }
    });
}

/// A new site of a network whose signed in accounts hold them gives them to nobody.
#[test]
fn a_new_sites_other_roles_have_none_of_them() {
    run(async {
        // In a transaction that is rolled back: nothing else sees the grants.
        let _beside = BESIDE.read().await;
        let mut db = app().db.begin().await.unwrap();
        let tenant = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO role_permissions (role_id, permission) \
             SELECT r.id, p FROM roles r, unnest($1::text[]) p \
             WHERE r.id = $2 ON CONFLICT DO NOTHING",
        )
        .bind(THREE)
        .bind(AUTHENTICATED_ROLE_ID)
        .execute(&mut *db)
        .await
        .unwrap();
        sqlx::query("INSERT INTO tenant (id, name, machine_name) VALUES ($1, $2, $2)")
            .bind(tenant)
            .bind(format!("bg57s9-new-{}", suffix()))
            .execute(&mut *db)
            .await
            .unwrap();
        let roles: i64 = sqlx::query_scalar("SELECT count(*) FROM roles WHERE tenant_id = $1")
            .bind(tenant)
            .fetch_one(&mut *db)
            .await
            .unwrap();
        assert!(roles >= 2, "premise: the site has the two every site has");
        let others: Vec<String> = sqlx::query_scalar(
            "SELECT r.machine_name || ': ' || p.permission FROM role_permissions p \
             JOIN roles r ON r.id = p.role_id \
             WHERE r.tenant_id = $1 AND p.permission = ANY ($2) AND r.machine_name <> 'owner'",
        )
        .bind(tenant)
        .bind(THREE)
        .fetch_all(&mut *db)
        .await
        .unwrap();
        db.rollback().await.unwrap();
        assert!(others.is_empty(), "{others:?}");
    });
}

// ---------------------------------------------------------------------------
// Configuration files
// ---------------------------------------------------------------------------

async fn export(place: &Place) -> tempfile::TempDir {
    export_of(place, "stage.").await
}

/// The files of an export whose names begin with `kind`.
async fn export_of(place: &Place, kind: &str) -> tempfile::TempDir {
    let whole = tempfile::tempdir().unwrap();
    let storage = DirectConfigStorage::new(app().db.clone());
    tenant_scope::scope(
        scope_of(place.tenant),
        config_yaml::export_config(&storage, &app().db, whole.path(), false),
    )
    .await
    .unwrap_or_else(|e| panic!("export: {e:#}"));
    let stages = tempfile::tempdir().unwrap();
    for entry in std::fs::read_dir(whole.path()).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if name.starts_with(kind) {
            std::fs::copy(&path, stages.path().join(name)).unwrap();
        }
    }
    stages
}

async fn load(place: &Place, dir: &std::path::Path) -> String {
    let storage = DirectConfigStorage::new(app().db.clone());
    let report = tenant_scope::scope(
        scope_of(place.tenant),
        config_yaml::import_config(&storage, &app().db, dir, false),
    )
    .await
    .map(|r| format!("{r:?}"))
    .unwrap_or_else(|e| panic!("import: {e:#}"));
    app().state.clear_local_caches().await;
    report
}

#[test]
fn configuration_files_carry_each_sites_own_stages() {
    run(async {
        let _beside = BESIDE.read().await;
        let (a, b, c) = tokio::join!(
            Place::new("files-a"),
            Place::new("files-b"),
            Place::new("files-c")
        );
        let of_a = a
            .make("incoming", &[("description", "Of A"), ("is_default", "1")])
            .await;
        b.make("incoming", &[("description", "Of B")]).await;

        let files = export(&a).await;
        let read = |dir: &std::path::Path| -> String {
            let mut texts: Vec<String> = std::fs::read_dir(dir)
                .unwrap()
                .map(|e| std::fs::read_to_string(e.unwrap().path()).unwrap())
                .collect();
            texts.sort();
            texts.join("---\n")
        };
        let text = read(files.path());
        assert!(text.contains("machine_name: incoming"), "{text}");
        assert!(text.contains("Of A") && !text.contains("Of B"), "{text}");

        // Into the site it came from: nothing changes, also the second time.
        let before = a.stages().await;
        load(&a, files.path()).await;
        load(&a, files.path()).await;
        assert_eq!(a.stages().await, before);
        assert_eq!(read(export(&a).await.path()), text);

        // Into another: a stage of its own, and into one that has the name, that one.
        load(&c, files.path()).await;
        load(&c, files.path()).await;
        let of_c = c.stages().await;
        assert_eq!(of_c.len(), 2, "{of_c:?}");
        assert_ne!(of_c["incoming"], of_a);
        assert_eq!(
            c.save_by_form("By C").await.1,
            of_c["incoming"],
            "its default too"
        );
        let of_b = b.stages().await["incoming"];
        load(&b, files.path()).await;
        assert_eq!(b.stages().await["incoming"], of_b);
        assert!(
            b.browser()
                .await
                .page(&format!("{STAGES}/{of_b}/edit"))
                .await
                .contains("Of A")
        );
        assert_eq!(a.stages().await, before);
        // The main site, where other tests make stages meanwhile, got none of them.
        let on_main: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM category_tag \
             WHERE category_id = 'stages' AND tenant_id = $1 AND description = 'Of A'",
        )
        .bind(DEFAULT_TENANT_ID)
        .fetch_one(&app().db)
        .await
        .unwrap();
        assert_eq!(on_main, 0);
    });
}

/// The main site's files may hold other sites' rows: an export of 0.108.0 has every site's
/// menu links, in the network's stages. Such a row stays in its site's copy of the stage,
/// and where there is none the set is refused with nothing written.
#[test]
fn the_main_sites_files_keep_another_sites_row_in_its_own_stage() {
    run(async {
        let _beside = BESIDE.read().await;
        let main = Place::main().await;
        let a = Place::a().await;
        let (copied, other) = (main.stage().await, main.stage().await);
        let own = a.stage().await;
        sqlx::query("UPDATE site_stage SET copied_from = $2 WHERE tag_id = $1")
            .bind(own)
            .bind(copied)
            .execute(&app().db)
            .await
            .unwrap();
        let shown = link(&a, own, "/somewhere", "Of a site").await;
        let address = alias(
            &main,
            LIVE_STAGE_ID,
            "/somewhere",
            &format!("/to-{}", suffix()),
        )
        .await;

        // What the export of then had of the two.
        let set = tempfile::tempdir().unwrap();
        let file_of = |dir: &std::path::Path, id: Uuid| {
            std::fs::read_dir(dir)
                .unwrap()
                .map(|e| e.unwrap().path())
                .find(|p| p.to_string_lossy().contains(&id.to_string()))
                .unwrap_or_else(|| panic!("no file of {id}"))
        };
        for (place, id) in [(&a, shown), (&main, address)] {
            let files = export_of(place, "").await;
            let file = file_of(files.path(), id);
            std::fs::copy(&file, set.path().join(file.file_name().unwrap())).unwrap();
        }
        let of_link = file_of(set.path(), shown);
        let text = std::fs::read_to_string(&of_link).unwrap();
        assert!(text.contains(&own.to_string()), "{text}");
        let forget = async || {
            sqlx::query("DELETE FROM url_alias WHERE id = $1")
                .bind(address)
                .execute(&app().db)
                .await
                .unwrap();
        };
        let written = async || -> bool {
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM url_alias WHERE id = $1)")
                .bind(address)
                .fetch_one(&app().db)
                .await
                .unwrap()
        };
        let import_it = async || {
            let storage = DirectConfigStorage::new(app().db.clone());
            tenant_scope::scope(
                scope_of(DEFAULT_TENANT_ID),
                config_yaml::import_config(&storage, &app().db, set.path(), false),
            )
            .await
            .map(|_| ())
        };

        std::fs::write(&of_link, text.replace(&own.to_string(), &other.to_string())).unwrap();
        forget().await;
        assert!(
            import_it().await.is_err(),
            "the site has no copy of that one"
        );
        assert!(!written().await, "a refused set writes nothing");

        std::fs::write(
            &of_link,
            text.replace(&own.to_string(), &copied.to_string())
                .replace("Of a site", "From the file"),
        )
        .unwrap();
        import_it().await.expect("the set imports");
        assert!(written().await);
        let now: (String, Uuid, Uuid) =
            sqlx::query_as("SELECT title, stage_id, tenant_id FROM item WHERE id = $1")
                .bind(shown)
                .fetch_one(&app().db)
                .await
                .unwrap();
        assert_eq!(now, ("From the file".to_string(), own, a.tenant));
    });
}

// ---------------------------------------------------------------------------
// What a page costs
// ---------------------------------------------------------------------------

#[test]
fn a_page_costs_the_same_however_many_stages_there_are() {
    run(async {
        let beside = BESIDE.read().await;
        let site = seed_site("cost-a").await;
        let (a, b) = (Place::of(&site), Place::b().await);
        let page = item(&a, LIVE_STAGE_ID, "Counted", "plain").await;
        let path = format!("/item/{page}");
        let visitor = Browser::anonymous(&site.host);
        let (_, member) = site.member("counted", &[]).await;
        tokio::join!(a.browser(), b.browser());
        drop(beside);
        let _alone = BESIDE.write().await;
        let (_, none) = fewest(&visitor, &path).await;
        let (_, signed_in) = fewest(&member, &path).await;
        for n in 0..10 {
            let name = format!("stage_{n}");
            tokio::join!(a.make(&name, &[]), b.make(&name, &[]));
        }
        assert_eq!(fewest(&visitor, &path).await.1, none);
        assert_eq!(fewest(&member, &path).await.1, signed_in);
    });
}
