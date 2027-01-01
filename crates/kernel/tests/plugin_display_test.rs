#![allow(clippy::unwrap_used, clippy::expect_used)]
//! B478i: plugins add spreads, looks, lens presets and lens layouts as data
//! (`docs/design/display.md`, section 8).
//!
//! `plugins/trovato_display_example` ships the `ribbon` spread (with a
//! stylesheet and one ES module), the `initials` look (with a stylesheet),
//! the `badge` lens layout and a `card` lens preset for its own
//! `display_example_person` type. `plugins/test_display_refusals` ships one
//! definition the kernel keeps (`kept`) and one per rule it must refuse.
//! These run the real app with both enabled and check that the example
//! loads and draws end to end (its zero plugin calls are pinned by
//! `performance_test`), that each refusal is
//! logged with its reason and disables only itself, that a gather naming a
//! refused spread draws as a list, and that a site's saved lens
//! configuration wins over the preset.
//!
//! Requires Postgres, Redis and both fixtures' `.wasm` (built by
//! `scripts/ci-build-plugins.sh`).

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::{TestApp, run_test};
use http_body_util::BodyExt;
use sqlx::PgPool;
use trovato_kernel::display::{looks, plugin_defs, spread};
use trovato_kernel::models::CreateItem;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

const EXAMPLE: &str = "trovato_display_example";
const REFUSALS: &str = "test_display_refusals";
const PERSON: &str = "display_example_person";

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

fn app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || handle.block_on(build_app()))
            .join()
            .expect("plugin display app init thread panicked")
    })
}

/// The refusal fixture's display definitions, by path under its plugin
/// directory: each breaks one rule but `kept`. Written by the test into a
/// temporary plugin directory, never kept under `plugins/`, where the
/// repository's template guards would rightly fail on the inline script and
/// the event handler.
const REFUSAL_FILES: &[(&str, &str)] = &[
    (
        "lens_layouts/stack.toml",
        r##"# A plugin may not redefine a kernel lens layout.
label = "My stack"
regions = ["body"]
"##,
    ),
    (
        "looks/borrowed.look.toml",
        r##"# Its template includes a template that is not its own.
label = "Borrowed"
accepts = ["text"]
"##,
    ),
    (
        "looks/title.look.toml",
        r##"# A plugin may not redefine a kernel look.
label = "My title"
accepts = ["title"]
"##,
    ),
    (
        "spreads/bad_kind.spread.toml",
        r##"# `css` is not a setting kind.
label = "Bad kind"
rows = "items"
row_mode = "lens"
cell_width = "1/1"

[[settings]]
name = "rule"
type = "css"
default = "color: red"
"##,
    ),
    (
        "spreads/free_text.spread.toml",
        r##"# A text setting could reach a class list or an attribute as written.
label = "Free text"
rows = "items"
row_mode = "lens"
cell_width = "1/1"

[[settings]]
name = "extra_class"
type = "text"
default = ""
"##,
    ),
    (
        "spreads/grid.spread.toml",
        r##"# A plugin may not redefine a kernel spread.
label = "My grid"
rows = "items"
row_mode = "lens"
cell_width = "1/1"
"##,
    ),
    (
        "spreads/handler.spread.toml",
        r##"# Its template carries an event handler attribute.
label = "Handler"
rows = "items"
row_mode = "lens"
cell_width = "1/1"
"##,
    ),
    (
        "spreads/inline_script.spread.toml",
        r##"# Its template carries an inline script.
label = "Inline script"
rows = "items"
row_mode = "lens"
cell_width = "1/1"
"##,
    ),
    (
        "spreads/kept.spread.toml",
        r##"label = "Kept"
rows = "items"
row_mode = "lens"
cell_width = "1/1"
"##,
    ),
    (
        "spreads/no_template.spread.toml",
        r##"# Its template is missing.
label = "No template"
rows = "items"
row_mode = "lens"
cell_width = "1/1"
"##,
    ),
    (
        "spreads/remote_module.spread.toml",
        r##"# Its module imports from another origin.
label = "Remote module"
rows = "items"
row_mode = "lens"
cell_width = "1/1"
module = "js/remote.js"
"##,
    ),
    (
        "spreads/local_import.spread.toml",
        r##"# Its module imports a file of its own plugin, which imports from a CDN
# the site's script policy allows: a spread's module imports nothing.
label = "Local import"
rows = "items"
row_mode = "lens"
cell_width = "1/1"
module = "js/local.js"
"##,
    ),
    (
        "spreads/cycle.spread.toml",
        r##"# Its template and its partial extend each other.
label = "Cycle"
rows = "items"
row_mode = "lens"
cell_width = "1/1"
"##,
    ),
    (
        "templates/spreads/cycle.html",
        r##"{% extends "spreads/cycle/part.html" %}
"##,
    ),
    (
        "templates/spreads/cycle/part.html",
        r##"{% extends "spreads/cycle.html" %}
"##,
    ),
    (
        "spreads/orphan.spread.toml",
        r##"# Its template extends a partial the lint refuses.
label = "Orphan"
rows = "items"
row_mode = "lens"
cell_width = "1/1"
"##,
    ),
    (
        "templates/spreads/orphan.html",
        r##"{% extends "spreads/orphan/base.html" %}
"##,
    ),
    (
        "templates/spreads/orphan/base.html",
        r##"<div><script src="/x.js"></script>{% block rows %}{% endblock %}</div>
"##,
    ),
    (
        "templates/spreads/ribbon.html",
        r##"{# Named for the example's spread, which this plugin does not declare: refused by the theme engine, and the example's ribbon draws. #}
<ul class="borrowed-ribbon"></ul>
"##,
    ),
    (
        "spreads/unknown_key.spread.toml",
        r##"# `colour` is not a spread key.
label = "Unknown key"
rows = "items"
row_mode = "lens"
cell_width = "1/1"
colour = "red"
"##,
    ),
    (
        "spreads/unsafe_print.spread.toml",
        r##"# Its template prints a setting unescaped.
label = "Unsafe"
rows = "items"
row_mode = "lens"
cell_width = "1/1"
"##,
    ),
    (
        "static/js/local.js",
        r##"import"./dep.js";
"##,
    ),
    (
        "static/js/dep.js",
        r##"import"https://cdn.jsdelivr.net/npm/x/x.js";
"##,
    ),
    (
        "static/js/remote.js",
        r##"import { go } from "https://cdn.example.com/go.js";
go();
"##,
    ),
    (
        "templates/lens/full--display_example_person.html",
        r##"{# A lens template: no plugin ships one, and this one splits a script past a naive lint. #}
<article><scr{{ "" }}ipt src="/static/plugins/test_display_refusals/x.js"></scr{{ "" }}ipt></article>
"##,
    ),
    (
        "templates/spreads/grid--front.html",
        r##"{# Named to draw the kernel's grid for the gather `front`. #}
<ul class="taken">{% for section in display.sections %}{% for row in section.rows %}<li>{{ row.html | safe }}</li>{% endfor %}{% endfor %}</ul>
"##,
    ),
    (
        "templates/looks/borrowed.html",
        r##"{% include "base.html" %}
"##,
    ),
    (
        "templates/spreads/bad_kind.html",
        r##"<ul class="{{ display.classes | join(sep=" ") }}">{% for section in display.sections %}{% for row in section.rows %}<li>{{ row.html | safe }}</li>{% endfor %}{% endfor %}</ul>
"##,
    ),
    (
        "templates/spreads/free_text.html",
        r##"<ul class="{{ display.classes | join(sep=" ") }}">{% for section in display.sections %}{% for row in section.rows %}<li>{{ row.html | safe }}</li>{% endfor %}{% endfor %}</ul>
"##,
    ),
    (
        "templates/spreads/handler.html",
        r##"<ul>
  <li onclick="alert(1)">x</li>{% for section in display.sections %}{% for row in section.rows %}<li>{{ row.html | safe }}</li>{% endfor %}{% endfor %}</ul>
"##,
    ),
    (
        "templates/spreads/inline_script.html",
        r##"<ul>{% for section in display.sections %}{% for row in section.rows %}<li>{{ row.html | safe }}</li>{% endfor %}{% endfor %}</ul>

<script>document.title = "taken";</script>
"##,
    ),
    (
        "templates/spreads/kept.html",
        r##"<ul class="{{ display.classes | join(sep=" ") }}">{% for section in display.sections %}{% for row in section.rows %}<li>{{ row.html | safe }}</li>{% endfor %}{% endfor %}</ul>
"##,
    ),
    (
        "templates/spreads/local_import.html",
        r##"<ul class="{{ display.classes | join(sep=" ") }}">{% for section in display.sections %}{% for row in section.rows %}<li>{{ row.html | safe }}</li>{% endfor %}{% endfor %}</ul>
"##,
    ),
    (
        "templates/spreads/remote_module.html",
        r##"<ul class="{{ display.classes | join(sep=" ") }}">{% for section in display.sections %}{% for row in section.rows %}<li>{{ row.html | safe }}</li>{% endfor %}{% endfor %}</ul>
"##,
    ),
    (
        "templates/spreads/unknown_key.html",
        r##"<ul class="{{ display.classes | join(sep=" ") }}">{% for section in display.sections %}{% for row in section.rows %}<li>{{ row.html | safe }}</li>{% endfor %}{% endfor %}</ul>
"##,
    ),
    (
        "templates/spreads/unsafe_print.html",
        r##"<ul>
{{ display.title.label | safe }}
{% for section in display.sections %}{% for row in section.rows %}<li>{{ row.html | safe }}</li>{% endfor %}{% endfor %}</ul>
"##,
    ),
];

/// A temporary plugin directory holding `test_display_refusals`: its
/// manifest and module from `plugins/`, and [`REFUSAL_FILES`]. Kept for the
/// life of the process, as the app reads it at start.
fn refusal_plugins_dir() -> std::path::PathBuf {
    static DIR: std::sync::OnceLock<tempfile::TempDir> = std::sync::OnceLock::new();
    let dir = DIR.get_or_init(|| {
        let dir = tempfile::Builder::new()
            .prefix("display-refusals-")
            .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
            .expect("a temporary plugin directory");
        let plugin = dir.path().join(REFUSALS);
        let source = common::project_root().join("plugins").join(REFUSALS);
        std::fs::create_dir_all(&plugin).unwrap();
        for file in [format!("{REFUSALS}.info.toml"), format!("{REFUSALS}.wasm")] {
            std::fs::copy(source.join(&file), plugin.join(&file)).unwrap_or_else(|e| {
                panic!("{file}: {e}: build the fixture as scripts/ci-build-plugins.sh does")
            });
        }
        for (path, contents) in REFUSAL_FILES {
            let path = plugin.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, contents).unwrap();
        }
        dir
    });
    dir.path().to_path_buf()
}

/// An app with both fixtures loaded at startup, which are then disabled
/// again so no app built later loads them.
async fn build_app() -> TestApp {
    trovato_test_utils::env::load_dotenv();
    let database_url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    common::ensure_database_migrated(&database_url).await;
    let pool = PgPool::connect(&database_url).await.expect("connect");
    // Another copy of this target enables and disables the same fixtures:
    // one at a time, from enabling to starting the app to disabling.
    let _lock = lens_lock().await;
    for plugin in [EXAMPLE, REFUSALS] {
        trovato_kernel::plugin::status::install_plugin(&pool, plugin, "1.0.0")
            .await
            .unwrap_or_else(|e| panic!("failed to install '{plugin}': {e:#}"));
        sqlx::query("UPDATE plugin_status SET status = 1 WHERE name = $1")
            .bind(plugin)
            .execute(&pool)
            .await
            .expect("enable the fixture");
    }
    let refusals = refusal_plugins_dir();
    let app = TestApp::with_config(|config| {
        if std::env::var_os("PLUGINS_DIR").is_none() {
            config.plugins_dirs = vec![common::project_root().join("plugins")];
        }
        // Later on the search path wins a name listed as an override: the temporary directory's copy of
        // the refusal fixture, with its definitions, is the one loaded.
        config.plugins_dirs.push(refusals);
        config.plugin_overrides.push(REFUSALS.to_string());
    })
    .await;
    for plugin in [EXAMPLE, REFUSALS] {
        sqlx::query("UPDATE plugin_status SET status = 0 WHERE name = $1")
            .bind(plugin)
            .execute(&pool)
            .await
            .expect("disable the fixture");
    }
    pool.close().await;
    app
}

/// Begin a test that uses the person type: take [`LENS_LOCK`], then put the
/// type in place (the app declared it at start; a test before this one may
/// have removed it since).
async fn begin(app: &TestApp) {
    // Held until the test's deferred cleanups have run (they delete its
    // lens configurations by name), so no other copy of the target saves
    // one in between.
    common::hold_until_cleanup(lens_lock().await);
    let fields = vec![
        trovato_sdk::types::FieldDefinition::new(
            "field_role",
            trovato_sdk::types::FieldType::Text {
                max_length: Some(120),
            },
        )
        .label("Role"),
    ];
    app.state
        .content_types()
        .replace(
            PERSON,
            "Person (display example)",
            None,
            serde_json::json!({ "fields": serde_json::to_value(fields).unwrap() }),
        )
        .await
        .expect("put the person type in place");
}

/// End a test that began with [`begin`]: remove the people, the type and
/// any lens configuration of it, while the lock is still held, so the next
/// test (in this copy of the target or another) starts from nothing.
async fn end(app: &TestApp) {
    sqlx::query("DELETE FROM item WHERE type = $1")
        .bind(PERSON)
        .execute(&app.db)
        .await
        .unwrap();
    sqlx::query("DELETE FROM site_lens_config WHERE item_type = $1")
        .bind(PERSON)
        .execute(&app.db)
        .await
        .unwrap();
    trovato_kernel::display::store::reload(&app.db)
        .await
        .unwrap();
    sqlx::query("DELETE FROM item_type WHERE type = $1")
        .bind(PERSON)
        .execute(&app.db)
        .await
        .unwrap();
    app.state.content_types().invalidate(PERSON);
}

/// The advisory lock the tests that read or write the person type's lens
/// configuration hold, across this target's threads and any other copy of
/// it on the same database: a saved `card` would otherwise hide the preset
/// from a test drawing it, or the preset from a test expecting the saved one.
const LENS_LOCK: i64 = 0x0b47_8100;

/// A connection of its own holding [`LENS_LOCK`]; dropping it closes the
/// connection, which releases the lock, even when the test panics.
async fn lens_lock() -> sqlx::PgConnection {
    use sqlx::Connection as _;
    let database_url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    let mut conn = sqlx::PgConnection::connect(&database_url)
        .await
        .expect("a lock connection");
    // Asked for, not waited for in a statement: whoever holds it may be starting
    // an app with the stock plugins, which builds an index.
    common::wait_for_key(&mut conn, LENS_LOCK).await;
    conn
}

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

async fn body_string(response: axum::response::Response) -> String {
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8(bytes.to_vec()).unwrap()
}

async fn get(app: &TestApp, path: &str) -> (StatusCode, axum::http::HeaderMap, String) {
    let response = app
        .request(Request::get(path).body(Body::empty()).unwrap())
        .await;
    let status = response.status();
    let headers = response.headers().clone();
    (status, headers, body_string(response).await)
}

/// A team name no other test, or other copy of this target, uses: each
/// test's gather shows only its own people.
fn team() -> String {
    format!("Team {}", Uuid::new_v4().simple())
}

/// Make published people of `team` (their role), removed when the test
/// ends.
async fn people(app: &TestApp, team: &str, names: &[&str]) -> Vec<Uuid> {
    let mut ids = Vec::new();
    for name in names {
        let role = team;
        let id = app
            .state
            .items()
            .create(
                CreateItem {
                    item_type: PERSON.to_string(),
                    title: (*name).to_string(),
                    author_id: Uuid::nil(),
                    status: Some(1),
                    promote: Some(0),
                    sticky: Some(0),
                    fields: Some(serde_json::json!({ "field_role": role })),
                    stage_id: Some(LIVE_STAGE_ID),
                    language: Some("en".to_string()),
                    log: None,
                },
                &admin(),
            )
            .await
            .expect("create a person")
            .id;
        let pool = app.db.clone();
        common::defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM item WHERE id = $1")
                .bind(id)
                .execute(&pool)
                .await;
        });
        ids.push(id);
    }
    ids
}

/// A gather of `team`'s people drawn through `layout` (the display's
/// `spread`, `row` and the rest), removed when the test ends. Its id is
/// `name` with a suffix of its own, returned, so two copies of this target
/// never share one.
async fn gather(app: &TestApp, name: &str, team: &str, layout: serde_json::Value) -> String {
    let query_id = format!("{name}_{}", &Uuid::new_v4().simple().to_string()[..12]);
    let query_id = query_id.as_str();
    use trovato_kernel::gather::{
        DisplayFormat, GatherQuery, QueryDefinition, QueryDisplay, QuerySort, SortDirection,
    };
    let query = GatherQuery {
        query_id: query_id.to_string(),
        label: "People".to_string(),
        description: None,
        definition: QueryDefinition {
            base_table: "item".to_string(),
            item_type: Some(PERSON.to_string()),
            filters: vec![
                serde_json::from_value(serde_json::json!({
                    "field": "status", "operator": "equals", "value": 1,
                    "exposed": false, "exposed_label": null,
                }))
                .unwrap(),
                serde_json::from_value(serde_json::json!({
                    "field": "fields.field_role", "operator": "equals", "value": team,
                    "exposed": false, "exposed_label": null,
                }))
                .unwrap(),
            ],
            sorts: vec![QuerySort {
                as_listed: false,
                table_alias: None,
                field: "title".to_string(),
                direction: SortDirection::Asc,
                nulls: None,
            }],
            ..Default::default()
        },
        display: QueryDisplay {
            format: DisplayFormat::List,
            items_per_page: Some(10),
            layout: serde_json::from_value(layout).expect("a display layout"),
            ..Default::default()
        },
        plugin: "core".to_string(),
        ..Default::default()
    };
    let service = std::sync::Arc::clone(app.state.gather());
    let id = query_id.to_string();
    common::defer_cleanup(move || async move {
        let _ = service.delete_query(&id).await;
    });
    app.state
        .gather()
        .register_query(query)
        .await
        .expect("register the gather");
    query_id.to_string()
}

#[test]
fn the_example_loads_into_the_kernel_registries() {
    run_test(async {
        let _app = app();
        let ribbon = spread::find("ribbon").expect("the ribbon spread loads");
        assert_eq!(ribbon.plugin(), Some(EXAMPLE));
        assert_eq!(
            ribbon.stylesheet_urls(),
            [format!("/static/plugins/{EXAMPLE}/css/ribbon.css")]
        );
        assert_eq!(
            ribbon.module_url(),
            Some(format!("/static/plugins/{EXAMPLE}/js/ribbon.js"))
        );
        let initials = looks::find("initials").expect("the initials look loads");
        assert_eq!(initials.plugin(), Some(EXAMPLE));
        assert!(initials.accepts_name("title") && initials.accepts_name("text"));
        let badge = plugin_defs::layout("badge").expect("the badge layout loads");
        assert_eq!(badge.regions(), ["badge", "body"]);
        let preset = plugin_defs::preset(PERSON, "card").expect("the card preset loads");
        assert_eq!(preset.layout.as_str(), "badge");
        // The kernel's own are all still there, and still the kernel's.
        for name in [
            "list",
            "grid",
            "table",
            "carousel",
            "gallery",
            "accordion",
            "tabs",
        ] {
            assert!(
                spread::find(name).is_some_and(|s| s.plugin().is_none()),
                "{name}"
            );
        }
        assert!(looks::find("title").is_some_and(|l| l.plugin().is_none()));
        // The fixture's one sound definition loads beside its refused ones.
        assert_eq!(
            spread::find("kept").and_then(|s| s.plugin()),
            Some(REFUSALS)
        );
    });
}

#[test]
fn each_refused_definition_is_logged_with_its_reason_and_disabled_alone() {
    run_test(async {
        let _app = app();
        let refusals = plugin_defs::refusals();
        let refused = |needle: &[&str]| {
            assert!(
                refusals
                    .iter()
                    .any(|r| needle.iter().all(|n| r.contains(n))),
                "no refusal holds {needle:?}: {refusals:#?}"
            );
        };
        // Templates whose inheritance cannot resolve: the start goes on,
        // and each is disabled with its definition.
        refused(&[
            "cycle.spread.toml",
            "templates/spreads/cycle.html pulls itself in again",
        ]);
        refused(&[
            "orphan.spread.toml",
            "templates/spreads/orphan/base.html: line 1: an inline `<script>`",
        ]);
        // A plugin naming a kernel spread, look or layout.
        refused(&[
            "spread 'grid'",
            "kernel: grid.spread.toml",
            "plugin test_display_refusals: grid.spread.toml",
            "the kernel's declaration is kept",
        ]);
        refused(&[
            "look 'title'",
            "kernel: title.look.toml",
            "plugin test_display_refusals: title.look.toml",
        ]);
        refused(&["lens_layouts/stack.toml", "kernel lens layout"]);
        // A declaration that does not validate.
        refused(&["unknown_key.spread.toml", "unknown field `colour`"]);
        refused(&["bad_kind.spread.toml", "css"]);
        refused(&["free_text.spread.toml", "kind 'text'"]);
        // A template the plugin lint refuses, with its line.
        refused(&[
            "unsafe_print.spread.toml",
            "templates/spreads/unsafe_print.html: line 2: `display.title.label | safe`",
        ]);
        refused(&[
            "inline_script.spread.toml",
            "templates/spreads/inline_script.html: line 3: an inline `<script>`",
        ]);
        refused(&[
            "handler.spread.toml",
            "templates/spreads/handler.html: line 2: an event handler attribute",
        ]);
        refused(&[
            "borrowed.look.toml",
            "`include \"base.html\"`",
            "its own plugin's display templates",
        ]);
        // A missing template, and modules that import anything.
        refused(&[
            "no_template.spread.toml",
            "templates/spreads/no_template.html is missing",
        ]);
        refused(&["remote_module.spread.toml", "imports another module"]);
        refused(&[
            "local_import.spread.toml",
            "static/js/local.js imports another module (`import\"`)",
        ]);
        for name in [
            "unknown_key",
            "bad_kind",
            "free_text",
            "unsafe_print",
            "inline_script",
            "handler",
            "no_template",
            "remote_module",
            "local_import",
            "cycle",
            "orphan",
        ] {
            assert!(spread::find(name).is_none(), "{name} is disabled");
        }
        assert!(looks::find("borrowed").is_none());
        // Templates named for what the plugin does not declare are not
        // loaded: a lens template (no plugin ships one) and one that would
        // draw the kernel's grid for a gather.
        let tera = _app.state.theme().tera();
        for name in [
            "lens/full--display_example_person.html",
            "spreads/grid--front.html",
            "spreads/cycle.html",
            "spreads/cycle/part.html",
            "spreads/orphan.html",
            "spreads/orphan/base.html",
        ] {
            assert!(tera.get_template(name).is_err(), "{name} was loaded");
        }
        assert!(tera.get_template("spreads/kept.html").is_ok());
        // Another plugin's file named for the example's ribbon is refused
        // alone: the ribbon loads, drawn by its own template.
        assert!(spread::find("ribbon").is_some(), "{refusals:#?}");
        let ribbon = tera
            .get_template("spreads/ribbon.html")
            .expect("the ribbon's template");
        assert!(
            ribbon.path.as_deref().is_some_and(|p| p.contains(EXAMPLE)),
            "{:?}",
            ribbon.path
        );
        // Nothing of the example is refused.
        assert!(
            !refusals.iter().any(|r| r.contains(EXAMPLE)),
            "{refusals:#?}"
        );
    });
}

#[test]
fn a_ribbon_of_people_draws_through_the_card_preset_the_look_and_the_layout() {
    run_test(async {
        let app = app();
        begin(app).await;
        // A copy of the target that started later saved the card for
        // itself: read the configurations as stored now.
        trovato_kernel::display::store::reload(&app.db)
            .await
            .unwrap();
        let team = team();
        people(
            app,
            &team,
            &["Ada Lovelace", "Grace Brewster Hopper", "Alan Turing"],
        )
        .await;
        let ribbon = gather(
            app,
            "b478i_ribbon",
            &team,
            serde_json::json!({
                "spread": { "name": "ribbon", "settings": { "separator": "slash", "show_count": true, "gap": "lg" } },
                "row": { "lens": "card" },
            }),
        )
        .await;
        let (status, headers, page) = get(app, &format!("/gather/{ribbon}")).await;
        assert_eq!(status, StatusCode::OK, "{page}");
        // The spread, its classes chosen from its declared list, its rows.
        assert!(page.contains("spread--ribbon"), "{page}");
        assert!(page.contains("spread-ribbon--separator-slash"), "{page}");
        assert!(page.contains("spread-ribbon--show_count"), "{page}");
        assert!(page.contains("spread-ribbon--gap-lg"), "{page}");
        assert!(page.contains("data-ribbon-count"), "{page}");
        assert_eq!(
            page.matches("class=\"spread-ribbon__item\"").count(),
            3,
            "{page}"
        );
        // Each row through the `card` preset: the badge layout, the initials
        // look, the name and the role.
        assert_eq!(
            page.matches("class=\"lens-layout-badge\"").count(),
            3,
            "{page}"
        );
        for initials in ["AL", "GB", "AT"] {
            assert!(
                page.contains(&format!(
                    "<span class=\"look-initials__badge\" aria-hidden=\"true\">{initials}</span>"
                )),
                "{initials}: {page}"
            );
        }
        assert_eq!(page.matches(&team).count(), 3, "{page}");
        assert_eq!(
            page.matches("class=\"lens-layout-badge__body\"><div class=\"field field--look-title")
                .count(),
            3,
            "fields with no region go in the layout's body: {page}"
        );
        // Its assets, each once, same origin, the module by `src`.
        for sheet in ["css/ribbon.css", "css/initials.css", "css/badge.css"] {
            // Tera writes the address with its slashes escaped, as it does
            // for every per page stylesheet.
            let href =
                format!("href=\"/static/plugins/{EXAMPLE}/{sheet}?v=").replace('/', "&#x2F;");
            assert_eq!(page.matches(&href).count(), 1, "{sheet}: {page}");
        }
        let module =
            format!("src=\"/static/plugins/{EXAMPLE}/js/ribbon.js?v=").replace('/', "&#x2F;");
        let module = format!("<script type=\"module\" {module}");
        assert_eq!(page.matches(&module).count(), 1, "{page}");
        // No inline script came with it, and the policy is the kernel's.
        let csp = headers[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
        assert!(csp.contains("script-src 'self'"), "{csp}");
        assert!(!csp.contains("unsafe-inline' 'unsafe-eval"), "{csp}");
        let (_, front_headers, _) = get(app, "/").await;
        assert_eq!(
            front_headers[header::CONTENT_SECURITY_POLICY],
            headers[header::CONTENT_SECURITY_POLICY],
            "a plugin spread does not change the Content Security Policy"
        );
        // The module and stylesheets are served from the plugin's own
        // directory.
        let response = app
            .request(
                Request::get(format!("/static/plugins/{EXAMPLE}/js/ribbon.js"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert!(body_string(response).await.contains("spread-ribbon__items"));
        end(app).await;
    });
}

#[test]
fn an_empty_ribbon_links_none_of_its_assets() {
    run_test(async {
        let app = app();
        begin(app).await;
        // A team nobody is in: the gather is shown, with its empty text.
        let ribbon = gather(
            app,
            "b478i_empty",
            &team(),
            serde_json::json!({
                "spread": { "name": "ribbon" },
                "row": { "lens": "card" },
            }),
        )
        .await;
        let (status, _, page) = get(app, &format!("/gather/{ribbon}")).await;
        assert_eq!(status, StatusCode::OK, "{page}");
        assert!(page.contains("gather-empty"), "{page}");
        assert!(!page.contains("spread-ribbon__items"), "{page}");
        for asset in ["css/ribbon.css", "js/ribbon.js"] {
            let address = format!("/static/plugins/{EXAMPLE}/{asset}").replace('/', "&#x2F;");
            assert!(!page.contains(&address), "{asset}: {page}");
        }
        end(app).await;
    });
}

#[test]
fn a_gather_naming_a_refused_spread_draws_as_a_list() {
    run_test(async {
        let app = app();
        begin(app).await;
        let team = team();
        people(app, &team, &["Katherine Johnson"]).await;
        for (id, name) in [
            ("b478i_refused", "inline_script"),
            ("b478i_missing", "no_such_spread"),
        ] {
            let id = gather(
                app,
                id,
                &team,
                serde_json::json!({
                    "spread": { "name": name },
                    "row": { "lens": "card" },
                }),
            )
            .await;
            let (status, _, page) = get(app, &format!("/gather/{id}")).await;
            assert_eq!(status, StatusCode::OK, "{name}: {page}");
            assert!(page.contains("spread--list"), "{name}: {page}");
            assert!(page.contains("Katherine Johnson"), "{name}: {page}");
            assert!(!page.contains("document.title"), "{name}: {page}");
        }
        // The fixture's sound spread draws, and its template's markup has
        // been through the display policy.
        let kept = gather(
            app,
            "b478i_kept",
            &team,
            serde_json::json!({ "spread": { "name": "kept" }, "row": { "lens": "card" } }),
        )
        .await;
        let (status, _, page) = get(app, &format!("/gather/{kept}")).await;
        assert_eq!(status, StatusCode::OK, "{page}");
        assert!(page.contains("spread--kept"), "{page}");
        end(app).await;
    });
}

#[test]
fn a_saved_lens_configuration_wins_over_the_preset() {
    run_test(async {
        let app = app();
        begin(app).await;
        let team = team();
        let ids = people(app, &team, &["Mary Somerville"]).await;
        let saved = gather(
            app,
            "b478i_saved",
            &team,
            serde_json::json!({ "spread": { "name": "ribbon" }, "row": { "lens": "card" } }),
        )
        .await;
        let fields = app.state.content_types().get(PERSON).unwrap().fields;
        // The item page through a saved `full` that uses the look.
        let full: trovato_kernel::display::lens::LensConfig = serde_json::from_value(
            serde_json::json!({
                "fields": [
                    { "field": "title", "look": "initials", "label": "hidden", "settings": { "letters": 1 } },
                    { "field": "field_role", "look": "text_plain", "label": "hidden" },
                ]
            }),
        )
        .unwrap();
        // The card as the site builder saves it: no badge, no initials.
        let card: trovato_kernel::display::lens::LensConfig = serde_json::from_value(
            serde_json::json!({ "fields": [ { "field": "title", "look": "title", "label": "hidden" } ] }),
        )
        .unwrap();
        for (lens, config) in [("full", &full), ("card", &card)] {
            trovato_kernel::display::store::save(&app.db, PERSON, lens, config, &fields)
                .await
                .unwrap()
                .unwrap();
            let pool = app.db.clone();
            let lens = lens.to_string();
            common::defer_cleanup(move || async move {
                let _ = trovato_kernel::display::store::delete(&pool, PERSON, &lens).await;
            });
        }
        trovato_kernel::display::store::reload(&app.db)
            .await
            .unwrap();

        let (status, _, page) = get(app, &format!("/item/{}", ids[0])).await;
        assert_eq!(status, StatusCode::OK, "{page}");
        assert!(
            page.contains("<span class=\"look-initials__badge\" aria-hidden=\"true\">M</span>"),
            "the look draws in the saved full lens: {page}"
        );
        assert!(
            page.contains(
                &format!("/static/plugins/{EXAMPLE}/css/initials.css?v=").replace('/', "&#x2F;")
            ),
            "the look's stylesheet is linked where it draws: {page}"
        );

        let (status, _, page) = get(app, &format!("/gather/{saved}")).await;
        assert_eq!(status, StatusCode::OK, "{page}");
        assert!(page.contains("Mary Somerville"), "{page}");
        assert!(
            !page.contains("lens-layout-badge"),
            "the saved card wins: {page}"
        );
        assert!(
            !page.contains("look-initials"),
            "the saved card wins: {page}"
        );

        // Removing the saved card brings the preset back; it was never
        // written over the saved one or into the table.
        trovato_kernel::display::store::delete(&app.db, PERSON, "card")
            .await
            .unwrap();
        trovato_kernel::display::store::reload(&app.db)
            .await
            .unwrap();
        let stored: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM site_lens_config WHERE item_type = $1 AND lens = 'card'",
        )
        .bind(PERSON)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(stored, 0);
        let (_, _, page) = get(app, &format!("/gather/{saved}")).await;
        assert!(page.contains("lens-layout-badge"), "{page}");
        // The saved `full` goes too, while the lock is held.
        trovato_kernel::display::store::delete(&app.db, PERSON, "full")
            .await
            .unwrap();
        trovato_kernel::display::store::reload(&app.db)
            .await
            .unwrap();
        end(app).await;
    });
}
