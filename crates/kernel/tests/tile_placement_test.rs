// Test code: an unwrap or expect that fails is the failure report.
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Tile placements and their conditions (BG15 part 14): one tile item drawn in
//! any number of regions, each placement with conditions of its own that are
//! checked when it is saved.
//!
//! Nothing a visitor sees comes from a placement yet, so these tests draw the
//! regions of a page through `TileService::render_placed_regions` themselves.
//!
//! Every test works on a site of its own, removed with every row left on it
//! when the test ends.

mod common;

use std::collections::{BTreeMap, HashMap};

use common::own_site::{OwnSite, host_app};
use common::{defer_cleanup, run_test};
use serde_json::{Value, json};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::tile_placement::{
    self, CreatePlacement, MAX_PER_THEME, Placement, UpdatePlacement,
};
use trovato_kernel::models::{CreateItem, Item, UpdateItem};
use trovato_kernel::services::audit::AuditTrail;
use trovato_kernel::services::site_roles;
use trovato_kernel::services::tile::{TileAssets, TileRenderContext, viewer_roles};
use trovato_kernel::services::tile_placement::{PlacementError, TilePlacementService};
use trovato_kernel::tap::UserContext;
use trovato_kernel::theme::regions::{Region, standard};
use uuid::Uuid;

/// Whether the translation plugin is on, which every test of this process
/// shares and which chooses the statement that reads the tiles.
static TRANSLATION: common::SiteLock = common::SiteLock::new("tile_placement_translation");

/// Take the turn with the translation plugin, set back as it was afterwards.
async fn hold_translation() {
    TRANSLATION.hold().await;
    let app = host_app();
    common::ensure_translation_table(app);
    let was = app.state.is_plugin_enabled(TRANSLATION_PLUGIN);
    defer_cleanup(move || async move {
        host_app().state.set_plugin_enabled(TRANSLATION_PLUGIN, was);
    });
}

const TRANSLATION_PLUGIN: &str = "trovato_content_translation";

/// Who made this site's tiles: every permission, for the item service.
fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

/// A holder of the one permission that opens a site's tile screens.
fn placer() -> UserContext {
    UserContext::authenticated(Uuid::now_v7(), vec!["administer site tiles".to_string()])
}

fn text_tile(title: &str, body: &str, status: i16) -> CreateItem {
    CreateItem {
        item_type: "basic".to_string(),
        title: title.to_string(),
        author_id: Uuid::nil(),
        status: Some(status),
        promote: Some(0),
        sticky: Some(0),
        fields: Some(json!({ "body": { "value": body, "format": "filtered_html" } })),
        stage_id: Some(LIVE_STAGE_ID),
        language: Some("en".to_string()),
        log: Some("tile placement test".to_string()),
    }
}

/// A published text tile of `site`.
async fn tile(site: &OwnSite, title: &str, body: &str) -> Item {
    site.within(
        host_app()
            .state
            .items()
            .create(text_tile(title, body, 1), &admin()),
    )
    .await
    .expect("create a tile item")
}

/// A placement of `tile` in `region` for every theme, with no condition.
fn placement(name: &str, tile: Uuid, region: &str) -> CreatePlacement {
    CreatePlacement {
        machine_name: name.to_string(),
        tile_id: tile,
        theme: String::new(),
        region: region.to_string(),
        weight: 0,
        active: true,
        conditions: json!({}),
    }
}

async fn try_place(site: &OwnSite, input: CreatePlacement) -> Result<Placement, PlacementError> {
    site.within(host_app().state.tile_placements().create(&placer(), &input))
        .await
}

async fn place(site: &OwnSite, input: CreatePlacement) -> Placement {
    let name = input.machine_name.clone();
    try_place(site, input)
        .await
        .unwrap_or_else(|e| panic!("place {name}: {e:?}"))
}

async fn change(
    site: &OwnSite,
    id: Uuid,
    input: UpdatePlacement,
) -> Result<Placement, PlacementError> {
    site.within(
        host_app()
            .state
            .tile_placements()
            .update(&placer(), id, &input),
    )
    .await
}

/// The conditions an update refused, by name, with what was said.
fn problems<T: std::fmt::Debug>(refused: Result<T, PlacementError>) -> Vec<(String, String)> {
    match refused {
        Err(PlacementError::Invalid(problems)) => problems
            .iter()
            .map(|p| (p.field.to_string(), p.message.text(None, "en")))
            .collect(),
        other => panic!("expected field errors, got {other:?}"),
    }
}

/// The one page the regions are drawn on.
struct Page<'a> {
    theme: &'a str,
    path: &'a str,
    language: &'a str,
    viewer: UserContext,
    /// The type of the item the page shows.
    showing: Option<&'a str>,
}

impl Default for Page<'_> {
    fn default() -> Self {
        Self {
            theme: "stock",
            path: "/",
            language: "en",
            viewer: UserContext::anonymous(),
            showing: None,
        }
    }
}

/// Every region of the standard set drawn from `site`'s placements.
async fn draw(site: &OwnSite, page: Page<'_>) -> HashMap<String, String> {
    draw_regions(site, page, &standard()).await
}

async fn draw_regions(
    site: &OwnSite,
    page: Page<'_>,
    regions: &[Region],
) -> HashMap<String, String> {
    let app = host_app();
    let session = tower_sessions::Session::new(
        None,
        std::sync::Arc::new(tower_sessions::MemoryStore::default()),
        None,
    );
    let roles = viewer_roles(&page.viewer);
    let (root, menus, drawn_menus) = (json!({}), BTreeMap::new(), Default::default());
    let assets = TileAssets::default();
    let shown = page.showing.map(|item_type| Item {
        item_type: item_type.to_string(),
        ..blank_item()
    });
    let render = TileRenderContext {
        state: &app.state,
        session: &session,
        viewer: &page.viewer,
        language: page.language,
        roles: &roles,
        menus_by_name: &menus,
        standard_menus: &drawn_menus,
        page_root: &root,
        current_path: page.path,
        translations: None,
        current_item: shown.as_ref(),
        headings: None,
        sections: None,
        route_args: None,
        visitor_chat: false,
        assets: &assets,
    };
    site.within(
        app.state
            .tiles()
            .render_placed_regions(page.theme, regions, page.path, &render),
    )
    .await
    .expect("draw the regions")
}

/// An item held in memory only, as the one a page shows.
fn blank_item() -> Item {
    Item {
        id: Uuid::now_v7(),
        current_revision_id: None,
        item_type: String::new(),
        title: "Shown".to_string(),
        author_id: Uuid::nil(),
        status: 1,
        created: 0,
        changed: 0,
        promote: 0,
        sticky: 0,
        fields: json!({}),
        stage_id: LIVE_STAGE_ID,
        language: "en".to_string(),
        item_group_id: Uuid::nil(),
        retention_days: None,
        comment_mode: None,
        kind: 0,
    }
}

/// Whether the placement named `name` is drawn in any region.
fn shows(regions: &HashMap<String, String>, name: &str) -> bool {
    regions
        .values()
        .any(|html| html.contains(&format!("id=\"tile-{name}\"")))
}

/// The placements of `site`, by machine name.
async fn names(site: &OwnSite) -> Vec<String> {
    let mut names: Vec<String> = site
        .within(host_app().state.tile_placements().list())
        .await
        .expect("list the placements")
        .into_iter()
        .map(|p| p.machine_name)
        .collect();
    names.sort();
    names
}

/// A site with no tile: the ones of the standard menus every site is made with
/// are taken off it, so a test counts and draws its own alone.
async fn own_site(label: &str) -> OwnSite {
    let site = common::own_site::own_site(label).await;
    sqlx::query(common::tiles::REMOVE_OF_SITE)
        .bind(site.tenant)
        .execute(&host_app().db)
        .await
        .expect("remove the standard tiles");
    site
}

/// One tile item placed in two regions draws in both, each as its own
/// placement, and an edit of the tile shows in both.
#[test]
fn a_tile_placed_twice_draws_twice_and_an_edit_shows_in_both() {
    run_test(async {
        let site = own_site("bg15o-twice").await;
        let promo = tile(&site, "Promo", "<p>Before</p>").await;
        place(&site, placement("promo_side", promo.id, "sidebar")).await;
        place(&site, placement("promo_foot", promo.id, "footer")).await;

        let page = draw(&site, Page::default()).await;
        assert_eq!(page.len(), 2, "{page:?}");
        assert!(page["sidebar"].contains("id=\"tile-promo_side\""));
        assert!(page["footer"].contains("id=\"tile-promo_foot\""));
        for region in ["sidebar", "footer"] {
            assert!(page[region].contains("<p>Before</p>"), "{region}: {page:?}");
        }

        site.within(host_app().state.items().update(
            promo.id,
            UpdateItem {
                title: Some("Promo now".to_string()),
                status: None,
                promote: None,
                sticky: None,
                fields: Some(
                    json!({ "body": { "value": "<p>After</p>", "format": "filtered_html" } }),
                ),
                log: None,
                stage_id: None,
                author_id: None,
                created: None,
            },
            &admin(),
        ))
        .await
        .expect("edit the tile")
        .expect("the tile is there");
        let page = draw(&site, Page::default()).await;
        for region in ["sidebar", "footer"] {
            let html = &page[region];
            assert!(
                html.contains("<p>After</p>") && html.contains("Promo now"),
                "{region}: {html}"
            );
            assert!(!html.contains("Before"), "{region}: {html}");
        }
    });
}

/// A region draws its placements by weight, then by the tile's title.
#[test]
fn a_region_draws_by_weight_then_title() {
    run_test(async {
        let site = own_site("bg15o-order").await;
        for (name, title, weight) in [
            ("c", "Charlie", 0),
            ("a", "Alpha", 5),
            ("b", "Bravo", 0),
            ("z", "Zulu", -3),
        ] {
            let made = tile(&site, title, "<p>x</p>").await;
            place(
                &site,
                CreatePlacement {
                    weight,
                    ..placement(name, made.id, "sidebar")
                },
            )
            .await;
        }
        let html = draw(&site, Page::default())
            .await
            .remove("sidebar")
            .unwrap();
        let at = |name: &str| html.find(&format!("id=\"tile-{name}\"")).unwrap();
        assert!(
            at("z") < at("b") && at("b") < at("c") && at("c") < at("a"),
            "{html}"
        );
    });
}

/// Each condition with something wrong is refused under its own name, on a new
/// placement and on a change, and nothing is stored.
#[test]
fn a_wrong_condition_is_refused_by_its_name() {
    run_test(async {
        host_app().ensure_conference_type().await;
        let site = own_site("bg15o-refuse").await;
        let made = tile(&site, "Refused", "<p>x</p>").await;
        let kept = place(&site, placement("kept", made.id, "sidebar")).await;
        let many: Vec<String> = (0..=100).map(|n| format!("/p{n}")).collect();
        let long = format!("/{}", "a".repeat(255));
        assert_eq!(long.len(), 256);
        for (condition, conditions) in [
            (
                "roles",
                json!({ "roles": ["authenticated", "nobody_here"] }),
            ),
            ("item_types", json!({ "item_types": ["no_such_type"] })),
            // A tile type is an item type, and not one of kind content.
            ("item_types", json!({ "item_types": ["basic"] })),
            ("languages", json!({ "languages": ["en", "qq"] })),
            ("audience", json!({ "audience": "members" })),
            ("audience", json!({ "audience": ["anonymous"] })),
            ("audience", json!({ "audience": { "anonymous": null } })),
            ("paths", json!({ "paths": ["/news/{a,b"] })),
            ("paths", json!({ "paths": "/news" })),
            ("paths", json!({ "paths": [7] })),
            ("paths_exclude", json!({ "paths_exclude": ["/[z-a]"] })),
            ("paths", json!({ "paths": many })),
            ("paths_exclude", json!({ "paths_exclude": many })),
            ("paths", json!({ "paths": [long] })),
            ("paths_exclude", json!({ "paths_exclude": [long] })),
            // Small to write, and large once compiled.
            ("paths", json!({ "paths": ["?".repeat(255)] })),
            ("path", json!({ "path": ["/"] })),
            ("conditions", json!([])),
        ] {
            let refused = problems(
                try_place(
                    &site,
                    CreatePlacement {
                        conditions: conditions.clone(),
                        ..placement("refused", made.id, "sidebar")
                    },
                )
                .await,
            );
            assert_eq!(refused.len(), 1, "{conditions}: {refused:?}");
            // A key there is no condition for is named in the message.
            if condition == "path" {
                assert_eq!(refused[0].0, "conditions", "{refused:?}");
                assert!(refused[0].1.contains("path"), "{refused:?}");
            } else {
                assert_eq!(refused[0].0, condition, "{conditions}: {refused:?}");
            }
            let refused = problems(
                change(
                    &site,
                    kept.id,
                    UpdatePlacement {
                        conditions: Some(conditions.clone()),
                        ..Default::default()
                    },
                )
                .await,
            );
            assert_eq!(refused.len(), 1, "{conditions}: {refused:?}");
        }
        // Everything wrong is said at once.
        let refused = problems(
            try_place(
                &site,
                CreatePlacement {
                    conditions: json!({
                        "roles": ["nobody_here"], "item_types": ["basic"], "languages": ["qq"],
                        "paths": ["{"], "paths_exclude": ["]"],
                    }),
                    ..placement("refused", made.id, "sidebar")
                },
            )
            .await,
        );
        let fields: Vec<&str> = refused.iter().map(|(f, _)| f.as_str()).collect();
        assert_eq!(
            fields,
            ["paths", "paths_exclude", "roles", "item_types", "languages"]
        );
        assert_eq!(names(&site).await, ["kept"]);

        // The most there may be, and the longest: neither is refused.
        let longest = format!("/{}", "a".repeat(254));
        let most: Vec<String> = (0..99).map(|n| format!("/p{n}")).chain([longest]).collect();
        place(
            &site,
            CreatePlacement {
                conditions: json!({
                    "roles": ["anonymous", "authenticated"], "item_types": ["conference"],
                    "languages": ["en"], "audience": "anyone", "paths": most,
                    "paths_exclude": most,
                }),
                ..placement("accepted", made.id, "sidebar")
            },
        )
        .await;

        // A name said many times is one name, stored and counted once.
        let repeated = place(
            &site,
            CreatePlacement {
                conditions: json!({
                    "roles": vec!["authenticated"; 5000], "languages": ["en", "en"],
                    "item_types": ["conference", "conference"], "paths": vec!["/a"; 101],
                    "paths_exclude": ["/b", "/c", "/b"],
                }),
                ..placement("repeated", made.id, "sidebar")
            },
        )
        .await;
        let stored: Value =
            sqlx::query_scalar("SELECT conditions FROM tile_placement WHERE id = $1")
                .bind(repeated.id)
                .fetch_one(&host_app().db)
                .await
                .unwrap();
        assert_eq!(
            stored,
            json!({
                "roles": ["authenticated"], "languages": ["en"], "item_types": ["conference"],
                "paths": ["/a"], "paths_exclude": ["/b", "/c"],
            })
        );
    });
}

/// The names of a placement are checked too: its machine name, theme, region
/// and tile. A region no theme declares is well formed, and kept.
#[test]
fn a_placements_own_names_are_checked() {
    run_test(async {
        let site = own_site("bg15o-names").await;
        let made = tile(&site, "Named", "<p>x</p>").await;
        let content = site
            .within(async {
                host_app().ensure_conference_type().await;
                host_app()
                    .state
                    .items()
                    .create(
                        CreateItem {
                            item_type: "conference".to_string(),
                            fields: Some(common::with_conference_dates(json!({}))),
                            ..text_tile("A conference", "", 1)
                        },
                        &admin(),
                    )
                    .await
                    .expect("a conference")
            })
            .await;
        // The advice covers what is refused: a digit cannot come first.
        let digit = problems(try_place(&site, placement("1promo", made.id, "sidebar")).await);
        assert_eq!(digit[0].0, "machine_name");
        assert!(digit[0].1.contains("starting with a letter"), "{digit:?}");
        let longest = "n".repeat(128);
        let base = || placement("named", made.id, "sidebar");
        for (field, input) in [
            (
                "machine_name",
                CreatePlacement {
                    machine_name: "Not A Name".into(),
                    ..base()
                },
            ),
            (
                "machine_name",
                CreatePlacement {
                    machine_name: "n".repeat(129),
                    ..base()
                },
            ),
            (
                "theme",
                CreatePlacement {
                    theme: "../stock".into(),
                    ..base()
                },
            ),
            (
                "region",
                CreatePlacement {
                    region: "Side bar".into(),
                    ..base()
                },
            ),
            (
                "tile_id",
                CreatePlacement {
                    tile_id: Uuid::now_v7(),
                    ..base()
                },
            ),
            // An item, and no tile.
            (
                "tile_id",
                CreatePlacement {
                    tile_id: content.id,
                    ..base()
                },
            ),
        ] {
            let refused = problems(try_place(&site, input).await);
            assert_eq!(refused.len(), 1, "{refused:?}");
            assert_eq!(refused[0].0, field, "{refused:?}");
        }
        // A tile's machine name may be 128 long today, and every one fits.
        place(&site, placement(&longest, made.id, "sidebar")).await;
        let taken = problems(try_place(&site, placement(&longest, made.id, "footer")).await);
        assert_eq!(taken[0].0, "machine_name");
        place(&site, placement("promo", made.id, "promo_strip")).await;
        assert_eq!(names(&site).await, [longest, "promo".to_string()]);
    });
}

/// A role a placement names that was deleted later stands in the way of
/// nothing: another weight is saved, and so are the same conditions with one
/// added. The same name on a placement that does not hold it is refused.
#[test]
fn a_stored_name_that_is_gone_blocks_no_other_change() {
    run_test(async {
        let app = host_app();
        let site = own_site("bg15o-stored").await;
        let made = tile(&site, "Stored", "<p>x</p>").await;
        let audit = AuditTrail::disabled();
        let role = site_roles::create_site_role(&app.db, &audit, site.tenant, "press", "Press")
            .await
            .expect("make a role");
        let placed = place(
            &site,
            CreatePlacement {
                conditions: json!({ "roles": ["press"] }),
                ..placement("for_press", made.id, "sidebar")
            },
        )
        .await;
        site_roles::delete_site_role(&app.db, &audit, site.tenant, role.id)
            .await
            .expect("delete the role");

        let heavier = change(
            &site,
            placed.id,
            UpdatePlacement {
                weight: Some(9),
                ..Default::default()
            },
        )
        .await
        .expect("another weight");
        assert_eq!(heavier.weight, 9);
        assert_eq!(heavier.conditions, placed.conditions);
        let more = change(
            &site,
            placed.id,
            UpdatePlacement {
                conditions: Some(json!({ "roles": ["press"], "languages": ["en"] })),
                ..Default::default()
            },
        )
        .await
        .expect("the stored role with a language added");
        let more = more.conditions.expect("readable");
        assert_eq!(more.roles, ["press"]);
        assert_eq!(more.languages, ["en"]);

        // Held as a role is not held as anything else, nor on another
        // placement.
        let refused = problems(
            change(
                &site,
                placed.id,
                UpdatePlacement {
                    conditions: Some(json!({ "roles": ["press"], "item_types": ["press"] })),
                    ..Default::default()
                },
            )
            .await,
        );
        assert_eq!(refused[0].0, "item_types", "{refused:?}");
        let refused = problems(
            try_place(
                &site,
                CreatePlacement {
                    conditions: json!({ "roles": ["press"] }),
                    ..placement("other", made.id, "sidebar")
                },
            )
            .await,
        );
        assert_eq!(refused[0].0, "roles", "{refused:?}");
        // A role of another site's is not one of this site's.
        let other = own_site("bg15o-stored-b").await;
        site_roles::create_site_role(&app.db, &audit, other.tenant, "press", "Press")
            .await
            .expect("the other site's role");
        let refused = problems(
            try_place(
                &site,
                CreatePlacement {
                    conditions: json!({ "roles": ["press"] }),
                    ..placement("other", made.id, "sidebar")
                },
            )
            .await,
        );
        assert_eq!(refused[0].0, "roles", "{refused:?}");
    });
}

/// `paths` and `paths_exclude` are judged together, a language, an audience, a
/// role and an item type each hide a tile, every condition there is must hold,
/// and an empty list is no rule.
#[test]
fn every_condition_present_must_hold() {
    run_test(async {
        host_app().ensure_conference_type().await;
        let site = own_site("bg15o-judge").await;
        let made = tile(&site, "Judged", "<p>x</p>").await;
        for (name, conditions) in [
            (
                "news",
                json!({ "paths": ["/news/**"], "paths_exclude": ["/news/old/**"] }),
            ),
            ("not_admin", json!({ "paths_exclude": ["/admin/**"] })),
            ("english", json!({ "languages": ["en"] })),
            ("visitors", json!({ "audience": "anonymous" })),
            ("members", json!({ "audience": "authenticated" })),
            ("role", json!({ "roles": ["owner"] })),
            ("beside", json!({ "item_types": ["conference"] })),
            (
                "all",
                json!({
                    "audience": "authenticated", "roles": ["owner"], "languages": ["en"],
                    "item_types": ["conference"], "paths": ["/news/**"],
                    "paths_exclude": ["/news/old/**"],
                }),
            ),
            (
                "empty",
                json!({
                    "audience": "anyone", "roles": [], "languages": [], "item_types": [],
                    "paths": [], "paths_exclude": [],
                }),
            ),
        ] {
            place(
                &site,
                CreatePlacement {
                    conditions,
                    ..placement(name, made.id, "sidebar")
                },
            )
            .await;
        }
        let owner = || {
            UserContext::authenticated(Uuid::now_v7(), Vec::new())
                .with_roles(vec!["authenticated".to_string(), "owner".to_string()])
        };
        let member = || UserContext::authenticated(Uuid::now_v7(), Vec::new());
        let holds_all = || Page {
            path: "/news/today",
            viewer: owner(),
            showing: Some("conference"),
            ..Default::default()
        };
        for (page, expected) in [
            (
                Page::default(),
                vec!["not_admin", "english", "visitors", "empty"],
            ),
            (
                Page {
                    path: "/news/today",
                    ..Default::default()
                },
                vec!["news", "not_admin", "english", "visitors", "empty"],
            ),
            // On `main` an exclusion beside `paths` is never read.
            (
                Page {
                    path: "/news/old/1999",
                    ..Default::default()
                },
                vec!["not_admin", "english", "visitors", "empty"],
            ),
            (
                Page {
                    path: "/admin/people",
                    viewer: member(),
                    ..Default::default()
                },
                vec!["english", "members", "empty"],
            ),
            (
                Page {
                    language: "it",
                    ..Default::default()
                },
                vec!["not_admin", "visitors", "empty"],
            ),
            (
                holds_all(),
                vec![
                    "news",
                    "not_admin",
                    "english",
                    "members",
                    "role",
                    "beside",
                    "all",
                    "empty",
                ],
            ),
            // Each with one condition of `all` that does not hold.
            (
                Page {
                    path: "/news/old/1",
                    ..holds_all()
                },
                vec!["not_admin", "english", "members", "role", "beside", "empty"],
            ),
            (
                Page {
                    language: "it",
                    ..holds_all()
                },
                vec!["news", "not_admin", "members", "role", "beside", "empty"],
            ),
            (
                Page {
                    showing: Some("article"),
                    ..holds_all()
                },
                vec!["news", "not_admin", "english", "members", "role", "empty"],
            ),
            (
                Page {
                    viewer: member(),
                    ..holds_all()
                },
                vec!["news", "not_admin", "english", "members", "beside", "empty"],
            ),
        ] {
            let about = format!("{} {} {:?}", page.path, page.language, page.showing);
            let drawn = draw(&site, page).await;
            for name in [
                "news",
                "not_admin",
                "english",
                "visitors",
                "members",
                "role",
                "beside",
                "all",
                "empty",
            ] {
                assert_eq!(
                    shows(&drawn, name),
                    expected.contains(&name),
                    "{name} on {about}"
                );
            }
        }
    });
}

/// The whole path is matched against the whole pattern, percent decoded and
/// with its case, on the way a page is drawn. (The grammar itself is held by
/// the unit tests of `models::tile_conditions`.)
#[test]
fn a_page_is_matched_by_the_grammar() {
    run_test(async {
        let site = own_site("bg15o-globs").await;
        let made = tile(&site, "Globs", "<p>x</p>").await;
        let patterns = [
            ("star", "/blog/*"),
            ("deep", "/blog/**"),
            ("one", "/page?"),
            ("either", "/{news,blog}/*"),
            ("class", "/v[0-9]"),
            ("escaped", r"/page\[1\]"),
            ("accent", "/perché"),
        ];
        for (name, pattern) in patterns {
            place(
                &site,
                CreatePlacement {
                    conditions: json!({ "paths": [pattern] }),
                    ..placement(name, made.id, "sidebar")
                },
            )
            .await;
        }
        for (path, expected) in [
            ("/blog/x", vec!["star", "deep", "either"]),
            ("/blog/x/y", vec!["deep"]),
            ("/Blog/x", vec![]),
            ("/news/x", vec!["either"]),
            ("/page1", vec!["one"]),
            ("/page/", vec![]),
            ("/page12", vec![]),
            ("/page%5B1%5D", vec!["escaped"]),
            ("/v7", vec!["class"]),
            ("/vx", vec![]),
            ("/perch%C3%A9", vec!["accent"]),
            ("/en/blog/x", vec![]),
        ] {
            let drawn = draw(
                &site,
                Page {
                    path,
                    ..Default::default()
                },
            )
            .await;
            for (name, _) in patterns {
                assert_eq!(
                    shows(&drawn, name),
                    expected.contains(&name),
                    "{name} on {path}"
                );
            }
        }
    });
}

/// A placement of an unpublished tile, a disabled one and one in a region the
/// theme does not declare draw nothing, and all are kept.
#[test]
fn what_cannot_show_draws_nothing_and_is_kept() {
    run_test(async {
        let site = own_site("bg15o-hidden").await;
        let shown = tile(&site, "Shown", "<p>shown</p>").await;
        let draft = site
            .within(
                host_app()
                    .state
                    .items()
                    .create(text_tile("Draft", "<p>draft</p>", 0), &admin()),
            )
            .await
            .expect("an unpublished tile");
        place(&site, placement("draft", draft.id, "sidebar")).await;
        place(&site, placement("elsewhere", shown.id, "promo_strip")).await;
        let off = place(
            &site,
            CreatePlacement {
                active: false,
                ..placement("off", shown.id, "sidebar")
            },
        )
        .await;
        assert_eq!(draw(&site, Page::default()).await, HashMap::new());
        assert_eq!(names(&site).await, ["draft", "elsewhere", "off"]);

        // Each shows once what hid it is gone.
        change(
            &site,
            off.id,
            UpdatePlacement {
                active: Some(true),
                ..Default::default()
            },
        )
        .await
        .expect("enable it");
        assert!(shows(&draw(&site, Page::default()).await, "off"));
        let mut regions = standard();
        regions.push(Region {
            name: "promo_strip".to_string(),
            label: "Promo strip".to_string(),
            landmark: trovato_kernel::theme::regions::Landmark::Region,
        });
        let drawn = draw_regions(&site, Page::default(), &regions).await;
        assert!(drawn["promo_strip"].contains("id=\"tile-elsewhere\""));
    });
}

/// A placement for one theme draws only under it, and one for every theme
/// under each.
#[test]
fn a_placement_draws_under_its_theme() {
    run_test(async {
        let site = own_site("bg15o-theme").await;
        let made = tile(&site, "Themed", "<p>x</p>").await;
        place(&site, placement("every", made.id, "sidebar")).await;
        place(
            &site,
            CreatePlacement {
                theme: "lake".to_string(),
                ..placement("lake_only", made.id, "sidebar")
            },
        )
        .await;
        for (theme, lake_only) in [("stock", false), ("lake", true), ("", false)] {
            let drawn = draw(
                &site,
                Page {
                    theme,
                    ..Default::default()
                },
            )
            .await;
            assert!(shows(&drawn, "every"), "{theme}");
            assert_eq!(shows(&drawn, "lake_only"), lake_only, "{theme}");
        }
    });
}

/// A tile of another site is refused, by the service and by the database, and
/// no site reads, draws, changes or deletes another's placement.
#[test]
fn a_placement_never_reaches_another_site() {
    run_test(async {
        let app = host_app();
        let (a, b) = (own_site("bg15o-a").await, own_site("bg15o-b").await);
        let of_a = tile(&a, "Of A", "<p>A</p>").await;
        let of_b = tile(&b, "Of B", "<p>B</p>").await;
        let refused = problems(try_place(&b, placement("theirs", of_a.id, "sidebar")).await);
        assert_eq!(refused[0].0, "tile_id", "{refused:?}");

        let insert = "INSERT INTO tile_placement (id, tenant_id, machine_name, tile_id, region) \
                      VALUES ($1, $2, 'direct', $3, 'sidebar')";
        let direct = sqlx::query(insert)
            .bind(Uuid::now_v7())
            .bind(b.tenant)
            .bind(of_a.id)
            .execute(&app.db)
            .await
            .expect_err("the database takes another site's tile");
        assert_eq!(
            direct.as_database_error().and_then(|e| e.code()).as_deref(),
            Some("23503"),
            "{direct}"
        );
        let mine = place(&b, placement("mine", of_b.id, "sidebar")).await;
        for set in [
            "UPDATE tile_placement SET tile_id = $2 WHERE id = $1",
            "UPDATE tile_placement SET tenant_id = (SELECT tenant_id FROM item WHERE id = $2) \
             WHERE id = $1",
        ] {
            sqlx::query(set)
                .bind(mine.id)
                .bind(of_a.id)
                .execute(&app.db)
                .await
                .expect_err("a placement and its tile were put on two sites");
        }
        // Nor does a placed tile leave for another site on its own.
        sqlx::query("UPDATE item SET tenant_id = $2 WHERE id = $1")
            .bind(of_b.id)
            .bind(a.tenant)
            .execute(&app.db)
            .await
            .expect_err("a placed tile was moved to another site");
        let refused = problems(
            change(
                &b,
                mine.id,
                UpdatePlacement {
                    tile_id: Some(of_a.id),
                    ..Default::default()
                },
            )
            .await,
        );
        assert_eq!(refused[0].0, "tile_id", "{refused:?}");

        assert_eq!(names(&a).await, Vec::<String>::new());
        assert_eq!(draw(&a, Page::default()).await, HashMap::new());
        assert!(matches!(
            change(&a, mine.id, UpdatePlacement::default()).await,
            Err(PlacementError::NotFound)
        ));
        assert!(matches!(
            a.within(app.state.tile_placements().delete(&placer(), mine.id))
                .await,
            Err(PlacementError::NotFound)
        ));
        assert!(shows(&draw(&b, Page::default()).await, "mine"));
        // The two sites may use one machine name.
        place(&a, placement("mine", of_a.id, "sidebar")).await;
    });
}

/// A tile does not leave for another site in a transaction that cannot see it was
/// placed: one whose view of the database is older than the placement.
#[test]
fn a_tile_does_not_leave_its_site_behind_an_old_snapshot() {
    run_test(async {
        let app = host_app();
        let (a, b) = (own_site("bg15o-old-a").await, own_site("bg15o-old-b").await);
        for level in ["REPEATABLE READ", "SERIALIZABLE"] {
            let made = tile(&a, "Held", "<p>x</p>").await;
            let mut old = app
                .db
                .begin_with(sqlx::AssertSqlSafe(format!(
                    "BEGIN ISOLATION LEVEL {level}"
                )))
                .await
                .unwrap();
            let seen: i64 =
                sqlx::query_scalar("SELECT count(*) FROM tile_placement WHERE tile_id = $1")
                    .bind(made.id)
                    .fetch_one(&mut *old)
                    .await
                    .unwrap();
            assert_eq!(seen, 0);
            let name = format!("held_{}", made.id.simple());
            place(&a, placement(&name, made.id, "sidebar")).await;
            let moved = sqlx::query("UPDATE item SET tenant_id = $2 WHERE id = $1")
                .bind(made.id)
                .bind(b.tenant)
                .execute(&mut *old)
                .await;
            assert!(moved.is_err(), "{level}: a placed tile was moved");
            old.rollback().await.unwrap();
        }
    });
}

/// Who may place tiles is who may open the tile screens where the request is:
/// a holder of `administer site tiles` on a site's own host, of `administer
/// site` on the network's.
#[test]
fn only_who_may_open_the_tile_screens_may_place() {
    run_test(async {
        let app = host_app();
        let site = own_site("bg15o-who").await;
        let made = tile(&site, "Who", "<p>x</p>").await;
        let holder = |permission: &str| {
            UserContext::authenticated(Uuid::now_v7(), vec![permission.to_string()])
        };
        let service = app.state.tile_placements();
        let mine = place(&site, placement("mine", made.id, "sidebar")).await;
        for user in [
            holder("administer site"),
            holder("administer content"),
            UserContext::anonymous(),
        ] {
            let input = placement("denied", made.id, "sidebar");
            let created = site.within(service.create(&user, &input)).await;
            assert!(matches!(created, Err(PlacementError::Denied)));
            let changed = site
                .within(service.update(&user, mine.id, &UpdatePlacement::default()))
                .await;
            assert!(matches!(changed, Err(PlacementError::Denied)));
            let deleted = site.within(service.delete(&user, mine.id)).await;
            assert!(matches!(deleted, Err(PlacementError::Denied)));
        }
        // Outside a site's own host the network's permission is the one asked
        // for: the refusal is then of the tile, which is another site's.
        let input = placement("network", made.id, "sidebar");
        assert!(matches!(
            service
                .create(&holder("administer site tiles"), &input)
                .await,
            Err(PlacementError::Denied)
        ));
        let refused = problems(service.create(&holder("administer site"), &input).await);
        assert_eq!(refused[0].0, "tile_id", "{refused:?}");
        assert_eq!(names(&site).await, ["mine"]);
    });
}

/// `count` placements of `tile` for `theme`, written as rows.
async fn fill(conn: &mut sqlx::PgConnection, tenant: Uuid, tile: Uuid, theme: &str, count: i64) {
    sqlx::query(
        "INSERT INTO tile_placement (id, tenant_id, machine_name, tile_id, theme, region, weight) \
         SELECT gen_random_uuid(), $1, $3 || '_fill_' || n, $2, $3, \
                (ARRAY['header', 'sidebar', 'footer', 'content_top', 'hero'])[1 + n % 5], n \
         FROM generate_series(1, $4) n",
    )
    .bind(tenant)
    .bind(tile)
    .bind(theme)
    .bind(count)
    .execute(conn)
    .await
    .expect("write the placements");
}

/// A site has at most 500 placements for a theme, and for every theme: the
/// 501st is refused, also when two saves race for the last place, and what is
/// already there can still be changed.
#[test]
fn the_501st_placement_is_refused() {
    run_test(async {
        let app = host_app();
        let site = own_site("bg15o-bound").await;
        let made = tile(&site, "Bound", "<p>x</p>").await;
        assert_eq!(MAX_PER_THEME, 500);
        let mut conn = app.db.acquire().await.unwrap();
        fill(&mut conn, site.tenant, made.id, "", 499).await;
        fill(&mut conn, site.tenant, made.id, "lake", 499).await;
        drop(conn);
        for theme in ["", "lake"] {
            let last = |name: &str| CreatePlacement {
                theme: theme.to_string(),
                ..placement(&format!("{name}{theme}"), made.id, "sidebar")
            };
            let (one, two) =
                tokio::join!(try_place(&site, last("one")), try_place(&site, last("two")));
            let (won, lost) = match (one, two) {
                (Ok(won), lost @ Err(_)) | (lost @ Err(_), Ok(won)) => (won, lost),
                both => panic!("one of two saves takes the last place: {both:?}"),
            };
            assert_eq!(problems(lost)[0].0, "theme");
            change(
                &site,
                won.id,
                UpdatePlacement {
                    weight: Some(3),
                    region: Some("footer".to_string()),
                    ..Default::default()
                },
            )
            .await
            .expect("a full theme's placement is still changed");
        }
        // A third theme has its own 500, and a placement of it cannot move
        // into a full one.
        let third = place(
            &site,
            CreatePlacement {
                theme: "bolina".to_string(),
                ..placement("third", made.id, "sidebar")
            },
        )
        .await;
        let refused = problems(
            change(
                &site,
                third.id,
                UpdatePlacement {
                    theme: Some("lake".to_string()),
                    ..Default::default()
                },
            )
            .await,
        );
        assert_eq!(refused[0].0, "theme", "{refused:?}");
    });
}

/// Every node of an `EXPLAIN (FORMAT JSON)` plan.
fn nodes(plan: &Value) -> Vec<Value> {
    let mut all = vec![plan[0]["Plan"].clone()];
    let mut i = 0;
    while i < all.len() {
        if let Some(children) = all[i]["Plans"].as_array().cloned() {
            all.extend(children);
        }
        i += 1;
    }
    all
}

fn uses_index(plan: &Value, index: &str) -> bool {
    let nodes = nodes(plan);
    !nodes
        .iter()
        .any(|n| n["Node Type"] == "Seq Scan" && n["Relation Name"] == "tile_placement")
        && nodes.iter().any(|n| n["Index Name"] == index)
}

/// The read of a page's placements goes by `tile_placement_region` and the
/// cascade of a tile's deletion by `tile_placement_tile`, on a site with 500
/// placements for each of 21 themes. On a temporary copy of the table with its
/// indexes, which takes its name for this transaction: what other tests left in
/// the real one, dead rows too, would sway the planner.
#[test]
fn the_reads_and_the_cascade_use_their_indexes() {
    run_test(async {
        let (site, many, one) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        let mut tx = host_app().db.begin().await.unwrap();
        sqlx::query(
            "CREATE TEMPORARY TABLE tile_placement \
             (LIKE public.tile_placement INCLUDING ALL) ON COMMIT DROP",
        )
        .execute(&mut *tx)
        .await
        .expect("copy the table");
        fill(&mut tx, site, one, "one", 1).await;
        fill(&mut tx, site, many, "", 500).await;
        for n in 0..20 {
            fill(&mut tx, site, many, &format!("t{n}"), 500).await;
        }
        sqlx::query("ANALYZE tile_placement")
            .execute(&mut *tx)
            .await
            .unwrap();
        let read: Value = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "EXPLAIN (ANALYZE, FORMAT JSON) {}",
            tile_placement::PAGE_SQL
        )))
        .bind(site)
        .bind("stock")
        .bind(["header", "sidebar", "footer"].map(String::from).to_vec())
        .fetch_one(&mut *tx)
        .await
        .expect("explain the read");
        // A copied index is named for its columns.
        let region = "tile_placement_tenant_id_theme_region_weight_idx";
        assert!(uses_index(&read, region), "{read:#}");
        // The statement the foreign key runs.
        let cascade: Value = sqlx::query_scalar(
            "EXPLAIN (FORMAT JSON) DELETE FROM ONLY tile_placement WHERE $1 = tile_id",
        )
        .bind(one)
        .fetch_one(&mut *tx)
        .await
        .expect("explain the cascade");
        assert!(
            uses_index(&cascade, "tile_placement_tile_id_idx"),
            "{cascade:#}"
        );
        tx.rollback().await.unwrap();
    });
}

/// Deleting the tile item deletes its placements, and no other's; deleting the
/// site deletes its tiles and its placements.
#[test]
fn placements_go_with_their_tile_and_with_the_site() {
    run_test(async {
        let app = host_app();
        let site = own_site("bg15o-gone").await;
        let (gone, stays) = (
            tile(&site, "Gone", "<p>x</p>").await,
            tile(&site, "Stays", "<p>x</p>").await,
        );
        place(&site, placement("gone_a", gone.id, "sidebar")).await;
        place(&site, placement("gone_b", gone.id, "footer")).await;
        place(&site, placement("stays", stays.id, "sidebar")).await;
        assert!(
            site.within(app.state.items().delete(gone.id, &admin()))
                .await
                .expect("delete the tile")
        );
        assert_eq!(names(&site).await, ["stays"]);

        // `item.tenant_id` has no cascade, so whoever deletes a site deletes its
        // items first; the placements need no statement of their own.
        for sql in common::own_site::SITE_ROWS {
            assert!(!sql.contains("tile_placement"), "{sql}");
            let _ = sqlx::query(*sql).bind(site.tenant).execute(&app.db).await;
        }
        let left: (i64, i64, i64) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM tenant WHERE id = $1), \
                    (SELECT count(*) FROM item WHERE tenant_id = $1), \
                    (SELECT count(*) FROM tile_placement WHERE tenant_id = $1)",
        )
        .bind(site.tenant)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(left, (0, 0, 0), "the site, its tiles, its placements");
        // The site's own key takes them too, as every site's rows go with it.
        let cascades: bool = sqlx::query_scalar(
            "SELECT count(*) = 1 FROM pg_constraint WHERE conrelid = 'tile_placement'::regclass \
             AND confrelid = 'tenant'::regclass AND confdeltype = 'c'",
        )
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert!(cascades, "a placement goes with its site");
    });
}

/// Drawing the regions takes two statements at most, however many placements
/// and tiles there are, and one when no placement shows, with the
/// translation plugin on and off.
#[test]
fn a_page_reads_its_placements_in_two_statements() {
    use tracing_subscriber::layer::SubscriberExt;
    use trovato_kernel::telemetry::{RequestProfile, profile, query_listener::query_listener};
    static SUBSCRIBER: std::sync::Once = std::sync::Once::new();
    SUBSCRIBER.call_once(|| {
        tracing::subscriber::set_global_default(
            tracing_subscriber::registry().with(query_listener()),
        )
        .expect("this file installs the only subscriber");
    });
    run_test(async {
        let app = host_app();
        hold_translation().await;
        // A tile type of a site builder's own names its renderer in its
        // settings, which a page must not read one type at a time.
        let own_type = format!("bg15o_{}", &Uuid::now_v7().simple().to_string()[20..]);
        {
            let (db, name) = (app.db.clone(), own_type.clone());
            defer_cleanup(move || async move {
                let _ = sqlx::query("DELETE FROM item_type WHERE type = $1")
                    .bind(&name)
                    .execute(&db)
                    .await;
            });
        }
        let site = own_site("bg15o-count").await;
        let settings = json!({
            "has_page": false, "tile": { "renderer": "text" },
            "fields": [{ "field_name": "body", "field_type": "TextLong", "label": "Body",
                         "required": false, "cardinality": 1, "settings": {} }],
        });
        trovato_kernel::models::ItemType::create(
            &app.db,
            trovato_kernel::models::CreateItemType {
                type_name: own_type.clone(),
                label: own_type.clone(),
                description: None,
                has_title: Some(true),
                title_label: Some("Title".to_string()),
                plugin: "core".to_string(),
                settings: Some(settings),
                kind: "tile".to_string(),
            },
        )
        .await
        .expect("a tile type of its own");
        common::ship_type(&app.db, &own_type).await;
        let counted = async |site: &OwnSite, path: &str, translated: bool| {
            app.state.set_plugin_enabled(TRANSLATION_PLUGIN, translated);
            let request = std::sync::Arc::new(RequestProfile::new(None, true));
            let drawn = profile::scope(
                request.clone(),
                Box::pin(draw(
                    site,
                    Page {
                        path,
                        ..Default::default()
                    },
                )),
            )
            .await;
            let tiles: usize = drawn
                .values()
                .map(|html| html.matches("class=\"tile__content\"").count())
                .sum();
            (tiles, request.snapshot().statements)
        };
        let on_blog = |name: &str, tile: Uuid, region: &str| CreatePlacement {
            conditions: json!({ "paths": ["/blog/**"] }),
            ..placement(name, tile, region)
        };
        let first = tile(&site, "First", "<p>x</p>").await;
        let own = site
            .within(app.state.items().create(
                CreateItem {
                    item_type: own_type.clone(),
                    ..text_tile("Own", "<p>x</p>", 1)
                },
                &admin(),
            ))
            .await
            .expect("a tile of the new type");
        place(&site, on_blog("first", first.id, "sidebar")).await;
        place(&site, on_blog("own", own.id, "footer")).await;
        let few = [
            counted(&site, "/blog/x", false).await,
            counted(&site, "/blog/x", true).await,
        ];
        for n in 0..12 {
            let made = tile(&site, &format!("More {n}"), "<p>x</p>").await;
            for region in ["sidebar", "footer", "header"] {
                place(&site, on_blog(&format!("m{n}_{region}"), made.id, region)).await;
            }
        }
        for ((two, few), translated) in few.into_iter().zip([false, true]) {
            let (all, many) = counted(&site, "/blog/x", translated).await;
            assert_eq!((two, all), (2, 38));
            assert_eq!(few.len(), 2, "{few:#?}");
            assert_eq!(few, many);
            assert_eq!(few[1].contains("item_translation"), translated, "{few:#?}");
            let (none, unread) = counted(&site, "/elsewhere", translated).await;
            assert_eq!((none, unread.len()), (0, 1), "{unread:#?}");
        }
    });
}

/// A page in another language draws a tile's translation where it has one, in
/// the same two statements.
#[test]
fn a_tile_is_drawn_in_the_pages_language() {
    run_test(async {
        let app = host_app();
        hold_translation().await;
        // In this process alone: no row of the shared database says so.
        app.state.set_plugin_enabled(TRANSLATION_PLUGIN, true);
        let site = own_site("bg15o-lang").await;
        let made = tile(&site, "Welcome", "<p>Hello</p>").await;
        place(&site, placement("welcome", made.id, "sidebar")).await;
        in_italian(made.id, "Benvenuti", "<p>Ciao</p>").await;
        for (language, words) in [
            ("en", ["Welcome", "<p>Hello</p>"]),
            ("it", ["Benvenuti", "<p>Ciao</p>"]),
            ("fr", ["Welcome", "<p>Hello</p>"]),
        ] {
            let html = draw(
                &site,
                Page {
                    language,
                    ..Default::default()
                },
            )
            .await
            .remove("sidebar")
            .expect("it draws");
            for word in words {
                assert!(html.contains(word), "{language}: {html}");
            }
        }
    });
}

/// Store the Italian title and body of the tile `id`. It goes with the tile.
async fn in_italian(id: Uuid, title: &str, body: &str) {
    let db = &host_app().db;
    sqlx::query("INSERT INTO language (id, label) VALUES ('it', 'Italian') ON CONFLICT DO NOTHING")
        .execute(db)
        .await
        .expect("the language");
    sqlx::query("SELECT translation_into_item($1, 'it', $2, $3, 1, 1, false, 1)")
        .bind(id)
        .bind(title)
        .bind(json!({ "body": { "value": body, "format": "filtered_html" } }))
        .execute(db)
        .await
        .expect("store the translation");
}

/// A tile's field that is the same in every language is drawn as the tile has
/// it, whatever a translation still holds of it.
#[test]
fn a_shared_field_of_a_tile_is_drawn_as_the_tile_has_it() {
    run_test(async {
        let app = host_app();
        hold_translation().await;
        app.state.set_plugin_enabled(TRANSLATION_PLUGIN, true);
        let name = format!("bg167_{}", &Uuid::now_v7().simple().to_string()[20..]);
        let (db, owned) = (app.db.clone(), name.clone());
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM item_type WHERE type = $1")
                .bind(&owned)
                .execute(&db)
                .await;
            host_app().state.content_types().invalidate(&owned);
        });
        let site = own_site("bg167-tile").await;
        let settings = json!({
            "has_page": false, "tile": { "renderer": "text" },
            "fields": [{ "field_name": "body", "field_type": "TextLong", "label": "Body",
                         "settings": { "translatable": false } }],
        });
        trovato_kernel::models::ItemType::create(
            &app.db,
            trovato_kernel::models::CreateItemType {
                type_name: name.clone(),
                label: name.clone(),
                description: None,
                has_title: Some(true),
                title_label: None,
                plugin: "core".to_string(),
                settings: Some(settings),
                kind: "tile".to_string(),
            },
        )
        .await
        .expect("a tile type of its own");
        common::ship_type(&app.db, &name).await;
        app.state.content_types().reload_from_db().await.unwrap();
        let made = site
            .within(app.state.items().create(
                CreateItem {
                    item_type: name,
                    ..text_tile("Hours", "<p>Nine to five</p>", 1)
                },
                &admin(),
            ))
            .await
            .expect("a tile of the type");
        place(&site, placement("hours", made.id, "sidebar")).await;
        in_italian(made.id, "Orari", "<p>Vecchie parole</p>").await;
        let page = Page {
            language: "it",
            ..Default::default()
        };
        let html = &draw(&site, page).await["sidebar"];
        assert!(html.contains("Orari"), "{html}");
        assert!(html.contains("Nine to five"), "{html}");
        assert!(!html.contains("Vecchie parole"), "{html}");
    });
}

/// Every write is in the audit log under the name of who made it.
#[test]
fn each_write_is_in_the_audit_log() {
    run_test(async {
        let app = host_app();
        common::ensure_plugin_tables(app, "trovato_audit_log");
        let site = own_site("bg15o-audit").await;
        let made = tile(&site, "Audited", "<p>x</p>").await;
        // The site's own account: another's is the network's, whose name a
        // site's row does not have (`site_audit_test`).
        let owner = sqlx::query_scalar(
            "SELECT id FROM users WHERE tenant_id = $1 AND service_kind IS NULL",
        )
        .bind(site.tenant)
        .fetch_one(&app.db)
        .await
        .expect("the site's owner");
        let user = UserContext::authenticated(owner, vec!["administer site tiles".to_string()]);
        // The audit log is on for this service alone: on for the app, every other
        // test of this process would write to it and leave its rows there.
        let service = TilePlacementService::new(
            app.db.clone(),
            AuditTrail::new(
                app.db.clone(),
                trovato_kernel::client_addr::ClientIpStorage::Full,
                std::sync::Arc::new(parking_lot::RwLock::new(
                    ["trovato_audit_log".to_string()].into(),
                )),
            ),
        );
        let input = placement("audited", made.id, "sidebar");
        let placed = site.within(service.create(&user, &input)).await.unwrap();
        let (db, id) = (app.db.clone(), placed.id.to_string());
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM audit_log WHERE entity_id = $1")
                .bind(id)
                .execute(&db)
                .await;
        });
        let heavier = UpdatePlacement {
            weight: Some(2),
            ..Default::default()
        };
        site.within(service.update(&user, placed.id, &heavier))
            .await
            .unwrap();
        site.within(service.delete(&user, placed.id)).await.unwrap();
        let written: Vec<(String, Option<Uuid>, String)> = sqlx::query_as(
            "SELECT action, user_id, details->>'machine_name' FROM audit_log \
             WHERE entity_type = 'tile_placement' AND entity_id = $1 ORDER BY action",
        )
        .bind(placed.id.to_string())
        .fetch_all(&app.db)
        .await
        .expect("read the audit log");
        assert_eq!(
            written,
            ["create", "delete", "update"].map(|action| (
                action.to_string(),
                Some(user.id),
                "audited".to_string()
            ))
        );
    });
}

/// Conditions somebody wrote past the checks are never guessed at: the
/// placement is not drawn, the others are, and it can still be changed.
#[test]
fn a_placement_whose_conditions_cannot_be_read_is_not_drawn() {
    run_test(async {
        let app = host_app();
        let site = own_site("bg15o-unread").await;
        let made = tile(&site, "Unread", "<p>x</p>").await;
        let ids = [
            place(&site, placement("unknown_key", made.id, "sidebar"))
                .await
                .id,
            place(&site, placement("bad_glob", made.id, "sidebar"))
                .await
                .id,
            place(&site, placement("bad_exclusion", made.id, "sidebar"))
                .await
                .id,
        ];
        place(&site, placement("fine", made.id, "sidebar")).await;
        for (id, conditions) in ids.iter().zip([
            json!({ "role": ["owner"] }),
            json!({ "paths": ["/{"] }),
            json!({ "paths_exclude": ["/{"] }),
        ]) {
            sqlx::query("UPDATE tile_placement SET conditions = $2 WHERE id = $1")
                .bind(id)
                .bind(conditions)
                .execute(&app.db)
                .await
                .unwrap();
        }
        let drawn = draw(&site, Page::default()).await;
        for name in ["unknown_key", "bad_glob", "bad_exclusion"] {
            assert!(!shows(&drawn, name), "{name}");
        }
        assert!(shows(&drawn, "fine"));
        assert_eq!(names(&site).await.len(), 4);
        for id in ids {
            change(
                &site,
                id,
                UpdatePlacement {
                    conditions: Some(json!({})),
                    ..Default::default()
                },
            )
            .await
            .expect("set right");
        }
        assert_eq!(
            draw(&site, Page::default()).await["sidebar"]
                .matches("class=\"tile__content\"")
                .count(),
            4
        );
    });
}
