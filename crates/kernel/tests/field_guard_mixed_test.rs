#![allow(clippy::unwrap_used, clippy::expect_used)]
//! B663 where comments and profiles meet (BG11 parts 10 and 14): a gather lists both
//! beside other content, or joins one to the other, and a plugin that guards fields
//! fails about one of them alone, about both, or is missing. Neither what holds of the
//! fields of comments nor what holds of those of profiles opens what the other closes,
//! and neither closes the site's other content.
//!
//! Requires Postgres and Redis.

mod common;
#[path = "field_guard_site/mod.rs"]
mod field_guard_site;
#[path = "field_guard_site/profiles.rs"]
mod guarded_profiles;

use common::{TestApp, run_test};
use field_guard_site::{OPEN, PRIVATE, PUBLIC, SECRET, Site, TYPE};
use field_guard_site::{break_guard, holds_no_field, page, visitor};
use guarded_profiles::{TOWN, open_profiles, person};
use serde_json::{Value, json};
use uuid::Uuid;

/// A comment type whose name has no `z`, and one whose name has: the guard may fail about
/// the second alone ([`field_guard_site`]).
const SAID: &str = "said_note";
const ZZ_SAID: &str = "zz_said_note";
/// A field of the profiles alone, whose name has a `z` too.
const ZOO: &str = "field_zoo";

/// A note, a comment of one person on it, and that person's profile, each with [`OPEN`]
/// in the field [`PUBLIC`] and [`SECRET`] in [`PRIVATE`].
struct Mixed {
    /// The person, and their cookies.
    who: (Uuid, String),
    note: Uuid,
    comment: Uuid,
    profile: Uuid,
}

/// The site of these tests, which has comments.
async fn mixed_site(label: &str) -> (Site, TestApp) {
    let site = Site::guarded(label).await;
    let comments = "trovato_comments";
    let idle = field_guard_site::manifest(comments, "", "");
    site.write(comments, &idle, r#"(module (memory (export "memory") 1))"#);
    site.enable(comments).await;
    sqlx::query(
        "UPDATE item_type SET settings = settings || '{\"comment_mode\": \"open\"}' WHERE type = $1",
    )
    .bind(TYPE)
    .execute(site.pool())
    .await
    .unwrap();
    let app = Box::pin(site.start()).await;
    open_profiles(&app).await;
    (site, app)
}

/// A field of the profiles that everybody who may see one sees.
async fn open_field(app: &TestApp, name: &str) {
    let types = app.state.content_types();
    let added = types.add_field("profile", name, name, "text").await;
    added.expect("a field of a profile");
    types
        .set_field_setting("profile", name, "visibility", json!("public"))
        .await
        .expect("its visibility");
}

/// Make them, the comment of the type `said`.
async fn mixed(app: &TestApp, said: &str) -> Mixed {
    let types = app.state.content_types();
    open_field(app, PUBLIC).await;
    types
        .create_comment_type(said, said, None)
        .await
        .expect("a comment type");
    for name in [PUBLIC, PRIVATE] {
        types
            .add_field(said, name, name, "text")
            .await
            .expect("a field of a comment");
    }
    let note = field_guard_site::make_note(app, "A note").await;
    let (who, profile, _, cookies) = person(app, "mixed").await;
    let comment = common::comments::Seed::new(note, who, "Said aloud")
        .store(&app.db)
        .await;
    let held = json!({ PUBLIC: OPEN, PRIVATE: SECRET });
    sqlx::query("UPDATE item SET author_id = $2 WHERE id = $1")
        .bind(note)
        .bind(who)
        .execute(&app.db)
        .await
        .unwrap();
    for (id, item_type) in [(note, TYPE), (comment, said), (profile, "profile")] {
        sqlx::query("UPDATE item SET type = $2, fields = fields || $3 WHERE id = $1")
            .bind(id)
            .bind(item_type)
            .bind(&held)
            .execute(&app.db)
            .await
            .unwrap();
        app.state.items().invalidate(id);
    }
    Mixed {
        who: (who, cookies),
        note,
        comment,
        profile,
    }
}

/// The gathers of these tests, of everything `made` holds: by nothing, by one value its
/// maker chose, by what its reader asks for, in the order of a field, by what may be any
/// field, by a comment's own text, and by a field of the profiles alone. They name
/// the media too, of which there are none: a list of comments beside other kinds has
/// them where each row is checked by itself, as one with media is.
async fn gathers(app: &TestApp, made: &Mixed) {
    let all = [made.note, made.comment, made.profile];
    let field = format!("fields.{PUBLIC}");
    let by = |field: &str, operator: &str, value: Value| json!({ "field": field, "operator": operator, "value": value });
    let mut asked = by(&field, "equals", json!(""));
    asked["exposed"] = json!(true);
    let order = |field: &str| json!({ "sorts": [{ "field": field, "direction": "asc" }] });
    let joined = |local: &str, foreign: &str| {
        json!({ "name": "beside", "target_table": "item", "join_type": "left",
                "local_field": local, "foreign_field": foreign })
    };
    let beside = json!([{ "field_name": "id" },
        { "field_name": field, "table_alias": "beside", "label": "words" },
        { "field_name": "fields", "table_alias": "beside", "label": "whole" }]);
    for (id, more) in [
        ("plain", json!({})),
        (
            "fixed",
            json!({ "filters": [by(&field, "equals", json!(OPEN))] }),
        ),
        ("asked", json!({ "filters": [asked] })),
        ("ordered", order(&field)),
        ("by_any", order("fields")),
        (
            "spoken",
            json!({ "kinds": ["comment", "profile", "media"],
                    "filters": [by("fields.body", "contains", json!("aloud"))] }),
        ),
        ("by_zoo", order(&format!("fields.{ZOO}"))),
        ("profiles", json!({ "kinds": ["profile"] })),
        ("comments", json!({ "kinds": ["comment"] })),
        (
            "profiles_beside",
            json!({ "kinds": ["profile"], "fields": beside,
                    "relationships": [joined("author_id", "author_id")] }),
        ),
        (
            "comments_beside",
            json!({ "kinds": ["comment"], "fields": beside,
                    "relationships": [joined("author_id", "author_id")] }),
        ),
    ] {
        let mut definition = json!({
            "base_table": "item", "kinds": ["content", "comment", "profile", "media"],
            "filters": [], "stage_aware": true,
            "fields": [{ "field_name": "id" }, { "field_name": field, "label": "Open" },
                       { "field_name": format!("fields.{PRIVATE}"), "label": "Private" },
                       { "field_name": "fields" }],
        });
        for (key, value) in more.as_object().unwrap() {
            definition[key] = value.clone();
        }
        let filters = definition["filters"].as_array_mut().unwrap();
        filters.push(by("id", "in", json!(all)));
        let query = serde_json::from_value(json!({
            "query_id": id, "label": id, "definition": definition, "plugin": "core",
            "display": { "items_per_page": 10 }, "created": 0, "changed": 0,
        }))
        .unwrap();
        app.state.gather().register_query(query).await.unwrap();
    }
}

/// What the gather `path` answers a visitor whose plugins are asked anew: its text and
/// the items it lists, sorted, one twice that it lists twice.
async fn answer(app: &TestApp, path: &str) -> (String, Vec<Uuid>) {
    app.state.items().flush_field_access_cache();
    let text = page(app, &format!("/api/v1/query/{path}"), "").await;
    let said: Value = serde_json::from_str(&text).unwrap();
    let rows = said["data"].as_array().unwrap().iter();
    let mut ids: Vec<Uuid> = rows
        .map(|row| row["id"].as_str().unwrap().parse().unwrap())
        .collect();
    assert_eq!(said["total"], json!(ids.len()), "{path}: {text}");
    ids.sort_unstable();
    (text, ids)
}

/// The rows a background export of the gather `id` has for a visitor, outside any request:
/// a guard that fails there closes what it was asked about and nothing more.
async fn exported(app: &TestApp, id: &str) -> Vec<Value> {
    app.state.items().flush_field_access_cache();
    let gathers = app.state.gather();
    let query = gathers.get_query(id).unwrap();
    let mut viewer = visitor();
    viewer.permissions.push("access user profiles".to_string());
    let context = trovato_kernel::gather::QueryContext {
        viewer: Some(viewer),
        ..Default::default()
    };
    let plan = gathers.prepare_export(&query.definition, &context).await;
    let plan = plan.unwrap_or_else(|e| panic!("{id}: {e:?}"));
    gathers.export_window(&plan, None, 10).await.unwrap().rows
}

fn sorted<const N: usize>(mut ids: [Uuid; N]) -> Vec<Uuid> {
    ids.sort_unstable();
    ids.to_vec()
}

async fn restarted(site: &Site, app: TestApp, made: &Mixed) -> TestApp {
    drop(app);
    break_guard(site);
    let app = Box::pin(site.start()).await;
    gathers(&app, made).await;
    app
}

/// The guard fails about the comments alone: the profiles of the same list are closed with
/// them, and a list of profiles that reaches no comment is as it was. Content that no
/// guard said anything about is still listed, without its fields.
#[test]
fn a_guard_that_fails_about_comments_closes_the_profiles_beside_them() {
    run_test(async {
        let (site, app) = mixed_site("b663_mixed_comments").await;
        let made = mixed(&app, ZZ_SAID).await;
        gathers(&app, &made).await;
        let all = sorted([made.note, made.comment, made.profile]);
        for path in ["plain", "fixed", "ordered", "by_any"] {
            let (text, rows) = answer(&app, &format!("{path}/execute")).await;
            assert_eq!(rows, all, "the control, {path}: {text}");
            assert!(text.contains(OPEN) && !text.contains(SECRET), "{text}");
        }
        assert_eq!(exported(&app, "fixed").await.len(), 3, "the control");

        site.guard_mode("zz").await;
        // An order by a field is none while every field is closed.
        for path in ["plain", "ordered", "by_any"] {
            let (text, rows) = answer(&app, &format!("{path}/execute")).await;
            assert_eq!(rows, all, "{path}: each is still listed: {text}");
            holds_no_field(path, &text);
        }
        let (text, rows) = answer(&app, "fixed/execute").await;
        assert_eq!(rows, [made.note], "by a value of theirs: {text}");
        holds_no_field("a list by a value", &text);
        let hit = answer(&app, &format!("asked/execute?fields.{PUBLIC}={OPEN}")).await;
        let miss = answer(&app, &format!("asked/execute?fields.{PUBLIC}=Nothing")).await;
        assert_eq!(hit.1, miss.1, "what a reader asks for tells nothing");
        let rows = exported(&app, "fixed").await;
        let comment = json!(made.comment);
        assert!(
            rows.len() == 2 && rows.iter().all(|row| row["id"] != comment),
            "an export: {rows:?}"
        );
        let (text, rows) = answer(&app, "profiles/execute").await;
        assert_eq!(rows, [made.profile]);
        assert!(text.contains(OPEN), "a list of profiles alone: {text}");

        let app = Box::pin(restarted(&site, app, &made)).await;
        let (text, rows) = answer(&app, "fixed/execute").await;
        assert_eq!(rows, [made.note], "the guard is missing: {text}");
        holds_no_field("a list while the guard is missing", &text);
        let rows = exported(&app, "fixed").await;
        assert_eq!(rows.len(), 1, "an export: {rows:?}");
        holds_no_field("an export", &json!(rows).to_string());
    });
}

/// The guard fails about the profiles alone: a comment beside them is listed by its own
/// words, its fields are closed with theirs, and a list of comments is as it was.
#[test]
fn a_guard_that_fails_about_profiles_closes_no_comment_of_its_own_words() {
    run_test(async {
        let (site, app) = mixed_site("b663_mixed_profiles").await;
        open_field(&app, ZOO).await;
        let made = mixed(&app, SAID).await;
        gathers(&app, &made).await;
        let (text, rows) = answer(&app, "by_any/execute").await;
        assert_eq!(rows.len(), 3, "the control: {text}");
        let (text, rows) = answer(&app, "spoken/execute").await;
        assert_eq!(rows, [made.comment], "the control: {text}");
        assert!(text.contains(OPEN), "the control: {text}");

        site.guard_mode("zz").await;
        let (text, rows) = answer(&app, "by_zoo/execute").await;
        assert_eq!(rows, sorted([made.note, made.comment]), "{text}");
        holds_no_field("in the order of a field of profiles", &text);
        // A comment type hides a field here, so an order by any of them is none, and
        // no profile is left out for it.
        let (text, rows) = answer(&app, "by_any/execute").await;
        assert_eq!(rows.len(), 3, "{text}");
        assert!(!text.contains(SECRET), "{text}");
        let (text, rows) = answer(&app, "spoken/execute").await;
        assert_eq!(rows, [made.comment], "by its own words: {text}");
        let (text, rows) = answer(&app, "comments/execute").await;
        assert_eq!(rows, [made.comment]);
        assert!(text.contains(OPEN), "a list of comments alone: {text}");

        let app = Box::pin(restarted(&site, app, &made)).await;
        let (text, rows) = answer(&app, "spoken/execute").await;
        assert_eq!(rows, [made.comment], "the guard is missing: {text}");
        holds_no_field("a comment while the guard is missing", &text);
    });
}

/// A join gives nothing of either: a comment leads to no profile, whoever fails, and both
/// lead to the content beside them, whose fields are closed while the guard fails about
/// what was asked with them.
#[test]
fn a_join_of_comments_and_profiles_opens_neither() {
    run_test(async {
        let (site, app) = mixed_site("b663_mixed_join").await;
        let made = mixed(&app, ZZ_SAID).await;
        gathers(&app, &made).await;
        let (text, rows) = answer(&app, "profiles_beside/execute").await;
        assert_eq!(rows, [made.profile], "the control: {text}");
        assert!(text.contains(OPEN), "the control: {text}");
        assert!(!text.contains(SECRET) && !text.contains(TOWN), "{text}");
        for mode in ["ok", "zz", "trap"] {
            site.guard_mode(mode).await;
            let (text, rows) = answer(&app, "comments_beside/execute").await;
            assert_eq!(rows, [made.comment], "{mode}: {text}");
            assert!(
                !text.contains(TOWN) && !text.contains(SECRET),
                "{mode}: a comment leads to a profile: {text}"
            );
            if mode != "ok" {
                let (text, rows) = answer(&app, "profiles_beside/execute").await;
                assert_eq!(rows, [made.profile], "{mode}: {text}");
                holds_no_field(mode, &text);
            }
        }
    });
}

/// A person's export has the fields of their profile and those of their comments they may
/// see, and says what it leaves out of either while the guard is missing.
#[test]
fn an_export_has_the_fields_of_a_profile_and_of_comments() {
    run_test(async {
        let (site, app) = mixed_site("b663_mixed_export").await;
        let made = mixed(&app, SAID).await;
        let (who, cookies) = &made.who;
        let export = async |app: &TestApp| -> Value {
            let limit = app.state.rate_limiter();
            limit.reset("data_export", &who.to_string()).await.unwrap();
            let text = page(app, "/user/data-export.json", cookies).await;
            serde_json::from_str(&text).unwrap()
        };
        let of_profile = |export: &Value| export["profile_fields"].to_string();
        let whole = export(&app).await;
        let comments = whole["comments"].to_string();
        assert!(of_profile(&whole).contains(OPEN), "{whole}");
        assert!(comments.contains(OPEN), "{whole}");
        assert!(!comments.contains(SECRET), "{whole}");

        drop(app);
        break_guard(&site);
        let app = Box::pin(site.start()).await;
        let cut = export(&app).await;
        let (profile, comments) = (of_profile(&cut), cut["comments"].to_string());
        holds_no_field("the profile", &profile);
        holds_no_field("the comments", &comments);
        assert!(comments.contains("Said aloud"), "{cut}");
        let left_out = cut["not_included"].to_string();
        for words in ["your profile", "fields of your comments"] {
            assert!(left_out.contains(words), "{words}: {left_out}");
        }
    });
}
