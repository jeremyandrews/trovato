#![allow(if check().await.is_some_and(|c| c.state() == State::Duplicates)lippy::unwrap_used, clippy::expect_used)]
//! Setting who sees a field of a site's profiles: on the field's form, and by a
//! config file (BG11 part 14). What nobody opened is the person's own.
//!
//! Requires Postgres and Redis.

mod common;
#[path = "common/profile_site.rs"]
mod profile_site;

use std::path::Path;

use axum::http::StatusCode;
use common::run_test;
use profile_site::{ProfileSite, TOWN, said, values_of};
use serde_json::{Value, json};
use trovato_kernel::config_storage::DirectConfigStorage;
use trovato_kernel::config_storage::yaml::{export_config, import_config};

const FIELDS: &str = "/admin/structure/types/profile/fields";
const EDIT_FORM: &str = "field_edit_form";

fn edit(name: &str) -> String {
    format!("{FIELDS}/{name}/edit")
}

/// The visibility stored of each field of the site's profiles.
async fn stored(site: &ProfileSite) -> Value {
    let settings: Value = sqlx::query_scalar("SELECT settings FROM item_type_of($1, 'profile')")
        .bind(site.site.tenant)
        .fetch_one(&site.app.db)
        .await
        .unwrap();
    let mut found = json!({});
    for field in settings["fields"].as_array().unwrap() {
        found[field["field_name"].as_str().unwrap()] = field["settings"]["visibility"].clone();
    }
    found
}

/// The choice the form on `html` holds, if it offers one.
fn choice(html: &str) -> Option<String> {
    let form = common::form_in(html, EDIT_FORM).expect("the field's form");
    let found = values_of(form).into_iter().find(|(n, _)| n == "visibility");
    found.map(|(_, value)| value)
}

#[test]
fn a_site_sets_who_sees_a_field_on_its_form() {
    run_test(async {
        let site = ProfileSite::plain("pfadmin").await;
        let owner = site.owner().await;
        let types = site.app.state.content_types();
        site.within(types.add_field("profile", "field_town", "Town", "text"))
            .await
            .unwrap();
        let ada = site.newcomer("pfadmin").await;
        site.tell(&ada, json!({ "field_town": TOWN })).await;
        let page = format!("/user/{}", ada.id);

        // The screen that deletes it says that nobody is shown what stays stored.
        for limited in [false, true] {
            if limited {
                let only = json!({ "settings": { "access": { "view": true } } });
                site.redefine("field_town", only).await;
            }
            let ask = format!("{FIELDS}/field_town/delete");
            let (_, _, html) = site.get(&owner.cookies, &ask).await;
            assert!(html.contains("nobody is shown them"), "{limited}: {html}");
            assert!(
                !html.contains("everybody who may see the item"),
                "{limited}: {html}"
            );
            assert_eq!(html.contains("that limit goes with it"), limited, "{html}");
        }
        site.redefine("field_town", json!({ "settings": {} })).await;

        let (status, _, html) = site.get(&owner.cookies, &edit("field_town")).await;
        assert_eq!(status, StatusCode::OK, "{html}");
        assert_eq!(choice(&html).as_deref(), Some("private"), "{html}");
        assert_eq!(said(&site.get("", &page).await.2), [""; 0]);
        for (to, seen) in [("public", true), ("members", false), ("private", false)] {
            let at = edit("field_town");
            let (status, _, html) = site
                .submit(&owner.cookies, &at, EDIT_FORM, &at, &[("visibility", to)])
                .await;
            assert!(status.is_redirection(), "{to}: {html}");
            assert_eq!(stored(&site).await["field_town"], to);
            let (_, _, html) = site.get(&owner.cookies, &at).await;
            assert_eq!(choice(&html).as_deref(), Some(to));
            let (_, _, list) = site.get(&owner.cookies, FIELDS).await;
            assert!(list.contains("Who sees it"), "{list}");
            assert_eq!(
                said(&site.get("", &page).await.2).len(),
                usize::from(seen),
                "{to}"
            );
        }
        // A word that is none of the three is refused, and what was typed stays.
        let at = edit("field_town");
        let typed = [("visibility", "everybody"), ("label", "Home town")];
        let (status, _, html) = site
            .submit(&owner.cookies, &at, EDIT_FORM, &at, &typed)
            .await;
        assert_eq!(status, StatusCode::OK, "{html}");
        assert!(html.contains("Choose who sees this field"), "{html}");
        assert!(html.contains("Home town"), "{html}");
        assert_eq!(stored(&site).await["field_town"], "private");
        // A post that leaves the choice out changes nothing of it.
        site.show_to("field_town", json!("members")).await.unwrap();
        let (_, _, html) = site.get(&owner.cookies, &at).await;
        let form = common::form_in(&html, EDIT_FORM).unwrap();
        let body: Vec<String> = values_of(form)
            .iter()
            .filter(|(n, _)| n != "visibility")
            .map(|(n, v)| format!("{}={}", urlencoding::encode(n), urlencoding::encode(v)))
            .collect();
        let request = axum::http::Request::post(at.as_str())
            .header("host", &site.site.host)
            .header("content-type", "application/x-www-form-urlencoded")
            .body(axum::body::Body::from(body.join("&")))
            .unwrap();
        let response = site.app.request_with_cookies(request, &owner.cookies).await;
        assert!(response.status().is_redirection());
        assert_eq!(stored(&site).await["field_town"], "members");
    });
}

/// No profile is searched, so its fields have no search weights to set: no screen offers
/// them, and one that is stored all the same brings no word of a profile, nor of its
/// translation, into the search, whoever sees the field.
#[test]
fn a_search_weight_brings_no_profile_into_the_search() {
    run_test(async {
        let site = ProfileSite::shared("pfweight").await;
        let ada = site.person("pfweight").await;
        let owner = site.owner().await;
        let (_, _, list) = site.get(&owner.cookies, FIELDS).await;
        assert!(list.contains("/field_town/edit"), "{list}");
        let search = "/admin/structure/types/profile/search";
        assert!(!list.contains(search), "{list}");
        let (status, _, page) = site.get(&owner.cookies, search).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{page}");

        let engine = site.app.state.search();
        for name in ["field_town", "field_phone", "field_diary", "notify_email"] {
            site.within(engine.configure_field("profile", name, 'A'))
                .await
                .unwrap();
        }
        site.tell(&ada, json!({ "field_town": TOWN, "field_diary": TOWN }))
            .await;
        let words = json!({ "field_town": TOWN });
        common::translate(&site.app.db, ada.profile, "it", TOWN, words).await;
        site.within(engine.reindex_own_type("profile"))
            .await
            .unwrap();
        let (rows, silent, queued): (i64, bool, i64) = sqlx::query_as(
            "SELECT count(*), bool_and(COALESCE(search_vector, ''::tsvector) = ''::tsvector), \
                    (SELECT count(*) FROM search_index_queue q JOIN item i ON i.id = q.item_id \
                     WHERE $1 IN (i.id, i.host_id)) \
             FROM item WHERE $1 IN (id, host_id)",
        )
        .bind(ada.profile)
        .fetch_one(&site.app.db)
        .await
        .unwrap();
        assert_eq!((rows, silent, queued), (2, true, 0));
        for viewer in [
            profile_site::visitor(),
            ada.context(),
            profile_site::manager(),
        ] {
            let found = site
                .within(async {
                    let items = site.app.state.items();
                    let sees = items
                        .search_visibility(&viewer, &[trovato_kernel::models::stage::LIVE_STAGE_ID])
                        .await;
                    engine.search_unrecorded(TOWN, &sees, 50, 0).await
                })
                .await
                .unwrap();
            assert_eq!(found.total, 0, "{viewer:?}");
        }
    });
}

/// How an account is told of things is its own, whoever asks: the form of such a field
/// says so and offers no choice, and a post that names one is refused with a reason.
#[test]
fn the_kernels_own_fields_offer_no_choice() {
    run_test(async {
        let site = ProfileSite::shared_plain("pfown").await;
        let owner = site.owner().await;
        let at = edit("notify_email");
        let (status, _, html) = site.get(&owner.cookies, &at).await;
        assert_eq!(status, StatusCode::OK, "{html}");
        assert_eq!(choice(&html), None, "{html}");
        assert!(
            html.contains("Only the person and who administers accounts"),
            "{html}"
        );
        for (changes, stays) in [
            (vec![("visibility", "public")], "notify_email"),
            (vec![("cardinality", "3")], "notify_email"),
        ] {
            let (status, _, html) = site
                .submit(&owner.cookies, &at, EDIT_FORM, &at, &changes)
                .await;
            assert!(
                status.is_redirection() || status == StatusCode::OK,
                "{status} is no answer to {changes:?}: {html}"
            );
            assert_eq!(stored(&site).await[stays], "private", "{changes:?}");
        }
        // Nor can one go: no list offers it, and the screen that would ask is not there.
        // What a role is given about it stays.
        let (_, _, list) = site.get(&owner.cookies, FIELDS).await;
        assert!(list.contains("/fields/notify_email/edit"), "{list}");
        assert!(!list.contains("/fields/notify_email/delete"), "{list}");
        assert!(!list.contains("/fields/quiet_hours_end/delete"), "{list}");
        let types = site.app.state.content_types();
        site.within(types.add_field("profile", "field_town", "Town", "text"))
            .await
            .unwrap();
        let (_, _, list) = site.get(&owner.cookies, FIELDS).await;
        assert!(list.contains("/fields/field_town/delete"), "{list}");
        let gone = format!("{FIELDS}/notify_email/delete");
        let (status, _, html) = site.get(&owner.cookies, &gone).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{html}");
        // Content has no such choice.
        let (status, _, html) = site
            .get(
                &owner.cookies,
                "/admin/structure/types/page/fields/body/edit",
            )
            .await;
        if status == StatusCode::OK {
            assert_eq!(choice(&html), None);
        }
        let types = site.app.state.content_types();
        let odd = site
            .within(types.set_field_setting(
                "profile",
                "notify_email",
                "visibility",
                json!("public"),
            ))
            .await;
        assert!(odd.is_err());
    });
}

async fn export(site: &ProfileSite, dir: &Path) {
    let storage = DirectConfigStorage::new(site.app.db.clone());
    site.within(export_config(&storage, &site.app.db, dir, false))
        .await
        .expect("export the site");
}

/// `dir` holding only the site's file of its profile type, as `change` leaves it.
async fn file_of(site: &ProfileSite, change: impl Fn(&mut serde_yml::Value)) -> tempfile::TempDir {
    let (whole, one) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    export(site, whole.path()).await;
    let file = std::fs::read_dir(whole.path())
        .unwrap()
        .map(|f| f.unwrap().path())
        .find(|p| {
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            name.starts_with("item_type.") && name.ends_with("profile.yml")
        })
        .unwrap_or_else(|| panic!("no file of the profile type: {:?}", names(whole.path())));
    let mut held: serde_yml::Value =
        serde_yml::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    change(&mut held);
    std::fs::write(
        one.path().join(file.file_name().unwrap()),
        serde_yml::to_string(&held).unwrap(),
    )
    .unwrap();
    one
}

fn names(dir: &Path) -> Vec<std::ffi::OsString> {
    let files = std::fs::read_dir(dir).unwrap();
    files.map(|f| f.unwrap().file_name()).collect()
}

async fn import(site: &ProfileSite, dir: &Path) -> anyhow::Result<()> {
    let storage = DirectConfigStorage::new(site.app.db.clone());
    let done = site
        .within(import_config(&storage, &site.app.db, dir, false))
        .await
        .map(|_| ());
    let types = site.app.state.content_types();
    site.within(types.reload_site(site.site.tenant))
        .await
        .unwrap();
    done
}

/// Set, or with `None` take away, the visibility `field` has in a file.
fn with_visibility(file: &mut serde_yml::Value, field: &str, to: Option<serde_yml::Value>) {
    let found = file["settings"]["fields"]
        .as_sequence_mut()
        .unwrap()
        .iter_mut()
        .find(|f| f["field_name"] == field)
        .expect("the field in the file");
    let settings = found["settings"].as_mapping_mut().unwrap();
    match to {
        Some(value) => settings.insert("visibility".into(), value),
        None => settings.remove("visibility"),
    };
}

#[test]
fn a_file_carries_a_fields_visibility_to_another_site() {
    run_test(async {
        let from = ProfileSite::new("pffrom").await;
        let to = ProfileSite::plain("pfto").await;
        let ada = to.newcomer("pfto").await;
        let page = format!("/user/{}", ada.id);
        let whole = file_of(&from, |_| {}).await;
        import(&to, whole.path()).await.expect("the other site's");
        let now = stored(&to).await;
        for (name, visibility) in profile_site::FIELDS {
            assert_eq!(now[name], visibility, "{name}");
        }
        to.tell(&ada, json!({ "field_town": TOWN })).await;
        assert_eq!(said(&to.get("", &page).await.2), [TOWN]);

        // A file that does not say keeps the field private.
        let silent = file_of(&from, |f| with_visibility(f, "field_town", None)).await;
        import(&to, silent.path()).await.expect("a file with none");
        assert_eq!(said(&to.get("", &page).await.2), [""; 0]);

        // One that says what the kernel does not know changes nothing.
        import(&to, whole.path()).await.unwrap();
        let before = stored(&to).await;
        for odd in [
            "Public".into(),
            "everybody".into(),
            true.into(),
            serde_yml::Value::Null,
        ] {
            let shown = format!("{odd:?}");
            let odd = file_of(&from, |f| {
                with_visibility(f, "field_phone", Some(odd.clone()));
                with_visibility(f, "field_diary", Some("public".into()));
            })
            .await;
            let refused = import(&to, odd.path()).await.expect_err(&shown);
            let why = format!("{refused:#}");
            assert!(
                why.contains("field_phone") && why.contains("visib"),
                "{why}"
            );
            assert_eq!(stored(&to).await, before, "{shown}");
        }
        // And the kernel's own stay private.
        let open = file_of(&from, |f| {
            with_visibility(f, "notify_email", Some("public".into()));
        })
        .await;
        assert!(import(&to, open.path()).await.is_err());
        let silent = file_of(&from, |f| with_visibility(f, "notify_email", None)).await;
        import(&to, silent.path()).await.expect("none is private");
        assert_eq!(said(&to.get("", &page).await.2), [TOWN]);
    });
}

/// Neither does the screen of who sees which field make a unique one narrower: it says
/// why, and changes nothing, the roles' rights included.
#[test]
fn a_unique_field_gets_no_limit_on_who_views_it() {
    run_test(async {
        let site = ProfileSite::shared("pflimit").await;
        let owner = site.owner().await;
        let types = site.app.state.content_types();
        site.show_to("field_town", json!("public")).await.unwrap();
        let unique = json!({ "unique": true });
        site.within(types.set_field_setting("profile", "field_town", "constraints", unique))
            .await
            .unwrap();
        let role: uuid::Uuid = sqlx::query_scalar(
            "SELECT id FROM roles WHERE tenant_id = $1 AND machine_name NOT IN \
               ('owner', 'system', 'anonymous', 'authenticated') LIMIT 1",
        )
        .bind(site.site.tenant)
        .fetch_one(&site.app.db)
        .await
        .unwrap();
        let limit = async |operations: &[&str]| {
            let rule = |operation: &&str| {
                json!({ "field": "field_town", "operation": operation, "anyone": false,
                    "roles": [role] })
            };
            let rules: Vec<Value> = operations.iter().map(rule).collect();
            let rules = json!({ "content_type": "profile", "rules": rules });
            let by = trovato_kernel::tools::Principal::session(owner.id);
            let done = trovato_kernel::tools::invoke(
                &site.app.state,
                &by,
                trovato_kernel::tools::Channel::Form,
                "field_access_set",
                rules,
                trovato_kernel::tools::Mode::Execute,
            );
            site.within(done)
                .await
                .map(|_| ())
                .map_err(|e| e.to_string())
        };
        let refused = limit(&["view", "edit"])
            .await
            .expect_err("a limit on a unique field");
        assert!(refused.contains("unique"), "{refused}");
        let settings: String =
            sqlx::query_scalar("SELECT settings::text FROM item_type_of($1, 'profile')")
                .bind(site.site.tenant)
                .fetch_one(&site.app.db)
                .await
                .unwrap();
        assert!(!settings.contains("\"view\": true"), "{settings}");
        let granted: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM role_permissions WHERE role_id = $1 \
               AND permission = 'view field profile field_town'",
        )
        .bind(role)
        .fetch_one(&site.app.db)
        .await
        .unwrap();
        assert_eq!(granted, 0);
        limit(&["edit"]).await.expect("a limit on who edits it");
    });
}

/// Until a file on a profile has a rule of its own, who may open it is not what the field
/// says: a profile takes no new field that holds one, whoever adds it. One that is there
/// already stays.
#[test]
fn a_profile_takes_no_new_field_with_a_file() {
    run_test(async {
        let site = ProfileSite::shared("pffile").await;
        let types = site.app.state.content_types();
        let owner = site.owner().await;
        let why = |said: &str| said.contains("profile") && said.contains("picture or file");

        // The screen offers none, and refuses one that is asked for.
        let (_, _, html) = site.get(&owner.cookies, FIELDS).await;
        assert!(html.contains(r#"value="telephone""#), "{html}");
        assert!(!html.contains(r#"value="media""#), "{html}");
        let (_, _, page) = site
            .get(&owner.cookies, "/admin/structure/types/page/fields")
            .await;
        assert!(page.contains(r#"value="media""#), "content still has it");
        let refused = site
            .within(types.add_field("profile", "field_photo", "Photo", "media"))
            .await
            .expect_err("a new picture")
            .to_string();
        assert!(why(&refused), "{refused}");

        // Nor one within a field of sections.
        let sections = |kind: Value| {
            json!([{ "machine_name": "run", "label": "Run", "fields": [
                { "field_name": "where", "field_type": kind, "label": "Where" }] }])
        };
        site.within(types.add_field("profile", "field_runs", "Runs", "compound"))
            .await
            .unwrap();
        let set = async |to: Value| {
            let done = types.set_field_setting("profile", "field_runs", "section_types", to);
            site.within(done).await.map_err(|e| format!("{e:#}"))
        };
        set(sections(json!({ "Text": { "max_length": null } })))
            .await
            .expect("words");
        for kind in ["Media", "File"] {
            let refused = set(sections(json!(kind))).await.expect_err(kind);
            assert!(why(&refused), "{refused}");
        }

        // Nor by a file: a new field, or one there is made one.
        for (field, kind) in [
            ("field_photo", "Media"),
            ("field_photo", "File"),
            ("field_town", "Media"),
        ] {
            let file = file_of(&site, |f| {
                let fields = f["settings"]["fields"].as_sequence_mut().unwrap();
                let mut one = fields
                    .iter()
                    .find(|f| f["field_name"] == "field_town")
                    .unwrap()
                    .clone();
                fields.retain(|f| f["field_name"] != field);
                one["field_name"] = field.into();
                one["field_type"] = kind.into();
                fields.push(one);
            })
            .await;
            let refused = import(&site, file.path()).await.expect_err(kind);
            let refused = format!("{refused:#}");
            assert!(why(&refused) && refused.contains(field), "{refused}");
        }

        // One that is there already is in the way of nothing.
        sqlx::query(
            "UPDATE site_item_type SET settings = jsonb_set(settings, '{fields}', ( \
               SELECT jsonb_agg(CASE f->>'field_name' WHEN 'field_diary' THEN \
                 f || '{\"field_type\": \"Media\"}' ELSE f END) \
               FROM jsonb_array_elements(settings->'fields') f)) \
             WHERE tenant_id = $1 AND type = 'profile'",
        )
        .bind(site.site.tenant)
        .execute(&site.app.db)
        .await
        .unwrap();
        site.within(types.reload_site(site.site.tenant))
            .await
            .unwrap();
        let at = edit("field_diary");
        let (status, _, html) = site
            .submit(&owner.cookies, &at, EDIT_FORM, &at, &[("label", "Photo")])
            .await;
        assert!(status.is_redirection(), "{html}");
        let same = file_of(&site, |_| {}).await;
        import(&site, same.path()).await.expect("its own file");
    });
}

/// Set, or with `None` take away, the unique rule `field` has in a file.
fn with_unique(file: &mut serde_yml::Value, field: &str, to: Option<serde_yml::Value>) {
    let found = file["settings"]["fields"]
        .as_sequence_mut()
        .unwrap()
        .iter_mut()
        .find(|f| f["field_name"] == field)
        .expect("the field in the file");
    let settings = found["settings"].as_mapping_mut().unwrap();
    match to {
        Some(rule) => {
            let mut held = serde_yml::Mapping::new();
            held.insert("unique".into(), rule);
            settings.insert("constraints".into(), held.into())
        }
        None => settings.remove("constraints"),
    };
}

/// A field whose values are being checked before it is unique is held to what a unique one
/// is: it stays open to everybody. Closed once the check ended, it is not checked again,
/// and what people said in it is listed for who administers accounts alone.
#[test]
fn a_field_being_checked_stays_open() {
    use trovato_kernel::content::unique_check::{State, UniqueCheck, duplicates};
    use trovato_kernel::tap::UserContext;
    run_test(async {
        let site = ProfileSite::plain("pfcheck").await;
        let types = site.app.state.content_types();
        let db = &site.app.db;
        site.add_field("field_badge", "public").await;
        for label in ["pfcheck-a", "pfcheck-b"] {
            let person = site.newcomer(label).await;
            site.tell(&person, json!({ "field_badge": TOWN })).await;
        }
        let set = async |setting: &str, to: Value| {
            let done = types.set_field_setting("profile", "field_badge", setting, to);
            site.within(done).await.map_err(|e| format!("{e:#}"))
        };
        let check = async || {
            site.within(UniqueCheck::find(db, "profile", "field_badge"))
                .await
                .unwrap()
        };
        set("constraints", json!({ "unique": true }))
            .await
            .expect("a check starts");
        assert!(check().await.is_some());
        for (setting, to) in [
            ("visibility", json!("members")),
            ("access", json!({ "view": true })),
        ] {
            let why = set(setting, to).await.expect_err(setting);
            assert!(why.contains("unique"), "{why}");
        }
        let owner = site.owner().await;
        let at = edit("field_badge");
        let typed = [("visibility", "private")];
        let (status, _, html) = site
            .submit(&owner.cookies, &at, EDIT_FORM, &at, &typed)
            .await;
        assert_eq!(status, StatusCode::OK, "{html}");
        assert!(html.contains(r#"id="visibility-error""#), "{html}");

        for _ in 0..200 {
            if check()
                .await
                .is_some_and(|c| c.found(None) > 0 && c.ended.is_some())
            {
                break;
            }
            site.app.state.cron().drain_unique_checks().await.unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        let ended = check().await.expect("two people said the same");
        let of = async |permissions: &[&str]| {
            let held = permissions.iter().map(ToString::to_string).collect();
            let viewer = UserContext::authenticated(uuid::Uuid::now_v7(), held);
            let found = duplicates(&site.app.state, &viewer, &ended);
            let list = site.within(found).await.unwrap();
            (list.total, list.values.len(), list.hidden)
        };
        let may = ["administer site item types", "access user profiles"];
        assert_eq!(of(&may).await, (1, 0, 1), "counted, not shown");
        let may = ["administer users", "access user profiles"];
        assert_eq!(of(&may).await, (1, 1, 0));

        set("visibility", json!("private"))
            .await
            .expect("nothing is being checked");
        let form = "unique_check_again";
        let to = format!("{at}/check-again");
        let (status, ..) = site.submit(&owner.cookies, &at, form, &to, &[]).await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        let after = check().await.expect("still there");
        assert_eq!(
            after.state(),
            State::Duplicates,
            "no check of a closed field"
        );
        let html = site.get(&owner.cookies, &at).await.2;
        assert!(html.contains("can be unique"), "it says why: {html}");
    });
}

/// A rule that no two people have one value answers whoever guesses it, so only a field
/// everybody sees can have it: whichever of the two is set last is refused, by a file,
/// by a write and on the screen. One that is stored already is in the way of nothing.
#[test]
fn a_closed_field_cannot_be_unique() {
    run_test(async {
        let site = ProfileSite::shared("pfuni").await;
        let types = site.app.state.content_types();
        let rule = |on: Value| json!({ "unique": on });
        let set = async |name: &str, setting: &str, to: Value| {
            let done = types.set_field_setting("profile", name, setting, to);
            site.within(done).await.map_err(|e| format!("{e:#}"))
        };
        // The rule on a closed field.
        for name in ["field_phone", "field_diary", "quiet_hours_end"] {
            for on in [json!(true), json!({ "case_insensitive": true })] {
                let why = set(name, "constraints", rule(on)).await.expect_err(name);
                assert!(why.contains(name) && why.contains("unique"), "{why}");
            }
        }
        set("field_phone", "constraints", rule(json!(false)))
            .await
            .expect("no rule");
        // Closing one that has it.
        set("field_town", "constraints", rule(json!(true)))
            .await
            .expect("a public field");
        for to in ["members", "private"] {
            let why = set("field_town", "visibility", json!(to))
                .await
                .expect_err(to);
            assert!(
                why.contains("field_town") && why.contains("unique"),
                "{why}"
            );
        }

        // A limit of its own on who views it closes it as well, whichever comes first.
        let why = set("field_town", "access", json!({ "view": true }))
            .await
            .expect_err("a unique field is limited");
        assert!(
            why.contains("field_town") && why.contains("unique"),
            "{why}"
        );
        set("field_town", "access", json!({ "edit": true }))
            .await
            .expect("a limit on who edits it");
        site.add_field("field_club", "public").await;
        set("field_club", "access", json!({ "view": true }))
            .await
            .expect("a limit");
        let why = set("field_club", "constraints", rule(json!(true)))
            .await
            .expect_err("a limited field is unique");
        assert!(
            why.contains("field_club") && why.contains("unique"),
            "{why}"
        );

        // On the screen: beside the choice, with what was typed.
        let owner = site.owner().await;
        let at = edit("field_town");
        let typed = [("visibility", "members"), ("label", "Home town")];
        let (status, _, html) = site
            .submit(&owner.cookies, &at, EDIT_FORM, &at, &typed)
            .await;
        assert_eq!(status, StatusCode::OK, "{html}");
        let beside = html
            .split_once(r#"id="visibility-error""#)
            .unwrap_or_else(|| panic!("no error beside the choice: {html}"))
            .1;
        let error = &beside[..beside.find("</p>").unwrap()];
        assert!(error.contains("unique"), "{error}");
        assert!(html.contains("Home town"), "{html}");
        assert_eq!(choice(&html).as_deref(), Some("members"));
        assert_eq!(stored(&site).await["field_town"], "public");

        // By a file, both ways round.
        let before = stored(&site).await;
        for (field, visibility) in [("field_town", "private"), ("field_phone", "members")] {
            let file = file_of(&site, |f| {
                with_unique(f, field, Some(true.into()));
                with_visibility(f, field, Some(visibility.into()));
            })
            .await;
            let refused = import(&site, file.path()).await.expect_err(field);
            let why = format!("{refused:#}");
            assert!(why.contains(field) && why.contains("unique"), "{why}");
            assert_eq!(stored(&site).await, before, "{field}");
        }
        // One write may take the rule away and close the field.
        let file = file_of(&site, |f| {
            with_unique(f, "field_town", None);
            with_visibility(f, "field_town", Some("private".into()));
        })
        .await;
        import(&site, file.path()).await.expect("no rule is left");
        assert_eq!(stored(&site).await["field_town"], "private");

        // Stored already, by whatever wrote it: other changes go on, and it can be opened.
        sqlx::query(
            "UPDATE site_item_type SET settings = jsonb_set(settings, '{fields}', ( \
               SELECT jsonb_agg(CASE f->>'field_name' WHEN 'field_diary' THEN \
                 jsonb_set(f, '{settings,constraints}', '{\"unique\": true}') ELSE f END) \
               FROM jsonb_array_elements(settings->'fields') f)) \
             WHERE tenant_id = $1 AND type = 'profile'",
        )
        .bind(site.site.tenant)
        .execute(&site.app.db)
        .await
        .unwrap();
        site.within(types.reload_site(site.site.tenant))
            .await
            .unwrap();
        let at = edit("field_diary");
        let (status, _, html) = site
            .submit(&owner.cookies, &at, EDIT_FORM, &at, &[("label", "Notes")])
            .await;
        assert!(status.is_redirection(), "{html}");
        set("field_phone", "visibility", json!("public"))
            .await
            .expect("another field");
        let same = file_of(&site, |_| {}).await;
        import(&site, same.path()).await.expect("its own file");
        set("field_diary", "visibility", json!("public"))
            .await
            .expect("opened");
        set("field_diary", "visibility", json!("private"))
            .await
            .expect_err("closed again");
    });
}

/// Whether the site's stored profile type says it is moderated.
async fn moderated(site: &ProfileSite) -> bool {
    let said: Option<bool> = sqlx::query_scalar(
        "SELECT (settings->>'moderation')::boolean FROM item_type_of($1, 'profile')",
    )
    .bind(site.site.tenant)
    .fetch_one(&site.app.db)
    .await
    .unwrap();
    said.unwrap_or(false)
}

/// Nobody publishes a profile: the type offers no moderation and takes none, by the
/// form, the registry or a file. One that has it already is as one without: people save
/// their account and profile, and its own file goes back in.
#[test]
fn a_profile_is_never_moderated() {
    const EDIT: &str = "/admin/structure/types/profile/edit";
    const TYPE_FORM: &str = "content_type_form";
    run_test(async {
        let site = ProfileSite::shared("pfmod").await;
        let types = site.app.state.content_types();
        let owner = site.owner().await;
        let why = |said: &str| said.contains("profile") && said.contains("moderated");

        let (_, _, html) = site.get(&owner.cookies, EDIT).await;
        assert!(html.contains(r#"name="comment_mode""#), "{html}");
        assert!(!html.contains(r#"name="moderation"#), "{html}");
        let (_, _, page) = site
            .get(&owner.cookies, "/admin/structure/types/page/edit")
            .await;
        assert!(page.contains(r#"name="moderation""#), "{page}");
        let (_, _, html) = site
            .submit(
                &owner.cookies,
                EDIT,
                TYPE_FORM,
                EDIT,
                &[("moderation", "1")],
            )
            .await;
        assert!(why(&html), "{html}");
        assert!(!moderated(&site).await);
        let on = types.update("profile", "Profile", None, json!({ "moderation": true }));
        let refused = site.within(on).await.expect_err("by the registry");
        assert!(why(&format!("{refused:#}")), "{refused:#}");
        assert!(!moderated(&site).await);
        let file = file_of(&site, |f| {
            f["settings"]
                .as_mapping_mut()
                .unwrap()
                .insert("moderation".into(), true.into());
        })
        .await;
        let refused = import(&site, file.path()).await.expect_err("by a file");
        assert!(why(&format!("{refused:#}")), "{refused:#}");
        assert!(!moderated(&site).await);

        // One that has it, as a release before could leave it.
        sqlx::query(
            "UPDATE site_item_type SET settings = settings || '{\"moderation\": true}' \
             WHERE tenant_id = $1 AND type = 'profile'",
        )
        .bind(site.site.tenant)
        .execute(&site.app.db)
        .await
        .unwrap();
        site.within(types.reload_site(site.site.tenant))
            .await
            .unwrap();
        let ada = site.person("pfmod").await;
        for town in ["Assen", "Gieten"] {
            let typed = [("field_town", town), ("display_name", town)];
            let (_, _, html) = site
                .submit(
                    &ada.cookies,
                    "/user/profile",
                    "user_profile_form",
                    "/user/profile",
                    &typed,
                )
                .await;
            assert!(html.contains("Profile updated successfully."), "{html}");
            assert_eq!(site.stored(&ada).await["field_town"], town);
        }
        let status: i16 = sqlx::query_scalar("SELECT status FROM item WHERE id = $1")
            .bind(ada.profile)
            .fetch_one(&site.app.db)
            .await
            .unwrap();
        assert_eq!(status, 1);
        let same = file_of(&site, |_| {}).await;
        import(&site, same.path()).await.expect("its own file");
        assert!(moderated(&site).await, "as it was");

        // Any other save of the type is not refused for it.
        site.within(types.update("profile", "Profile", None, json!({ "moderation": true })))
            .await
            .expect("what it has already");
        let (status, _, html) = site
            .submit(&owner.cookies, EDIT, TYPE_FORM, EDIT, &[])
            .await;
        assert!(status.is_redirection(), "{html}");
    });
}

/// Who opens a field is told that it opens what people wrote before, and who adds one that
/// a deleted field of its name may have left values; no other type's forms say either.
#[test]
fn the_forms_of_a_field_say_that_old_values_become_visible() {
    run_test(async {
        let site = ProfileSite::shared("pfold").await;
        let owner = site.owner().await;
        let edits = "If you let more people see it, what people have already entered becomes \
                     visible to them too.";
        let adds = "If a deleted field had this name, what people entered there comes back \
                    with it, and becomes visible to everybody you show the field to.";
        for (page, says, not) in [
            (format!("{FIELDS}/field_town/edit"), edits, adds),
            (FIELDS.to_string(), adds, edits),
        ] {
            let (_, _, html) = site.get(&owner.cookies, &page).await;
            assert!(html.contains(says) && !html.contains(not), "{page}: {html}");
        }
        let types = site.app.state.content_types();
        let others = site.within(async { types.get("page").is_some() }).await;
        if others {
            let (_, _, html) = site
                .get(&owner.cookies, "/admin/structure/types/page/fields")
                .await;
            assert!(!html.contains(adds), "{html}");
        }
        // How an account is told of things cannot be opened.
        let (_, _, html) = site
            .get(&owner.cookies, &format!("{FIELDS}/notify_email/edit"))
            .await;
        assert!(!html.contains(edits), "{html}");
    });
}
