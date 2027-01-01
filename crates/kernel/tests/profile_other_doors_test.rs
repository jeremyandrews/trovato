#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Three ways to somebody else's profile beside its own page and form: the form of their
//! account, the suggestions of a field that refers to items, and a save that brings a
//! picture with it (BG11 part 14).
//!
//! Requires Postgres and Redis.

mod common;
#[path = "common/profile_site.rs"]
mod profile_site;
#[path = "common/profiles.rs"]
mod profiles;
#[path = "common/profile_waits.rs"]
mod waits;

use axum::http::StatusCode;
use common::{TestApp, run_test};
use profile_site::{ProfileSite, said};
use profiles::{change, one_profile, person};
use serde_json::{Value, json};
use trovato_kernel::content::item_alias::AliasWrite;
use trovato_kernel::tap::UserContext;
use uuid::Uuid;
use waits::{backend, waits_for};

/// The form of an account says nothing of the person's profile and changes nothing of it.
#[test]
fn the_form_of_an_account_leaves_its_profile_alone() {
    run_test(async {
        let site = ProfileSite::new("pdadmin").await;
        let ada = site.person("pdadmin").await;
        let before = site.stored(&ada).await;
        let boss = site.owner().await;
        let path = format!("/admin/people/{}/edit", ada.id);
        let (status, _, html) = site.get(&boss.cookies, &path).await;
        assert_eq!(status, StatusCode::OK, "{html}");
        assert_eq!(said(&html), Vec::<&str>::new(), "{html}");
        for name in before.as_object().unwrap().keys() {
            assert!(
                !html.contains(&format!("name=\"{name}\"")),
                "{name}: {html}"
            );
        }
        // A value that a program adds is no change of the profile either.
        let typed = [("display_name", "Ada L."), ("field_town", "Assen")];
        let (status, _, html) = site
            .submit(&boss.cookies, &path, "user_form", &path, &typed)
            .await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{html}");
        let name: String = sqlx::query_scalar("SELECT display_name FROM users WHERE id = $1")
            .bind(ada.id)
            .fetch_one(&site.app.db)
            .await
            .unwrap();
        assert_eq!(name, "Ada L.");
        assert_eq!(site.stored(&ada).await, before);
    });
}

/// A field that says it refers to profiles suggests none: a profile has no title to be
/// found by, and whether there is one is not told.
#[test]
fn no_profile_is_suggested_to_a_field_that_refers_to_items() {
    run_test(async {
        let site = ProfileSite::new("pdsuggest").await;
        let ada = site.person("pdsuggest").await;
        site.add_field("field_friend", "public").await;
        let friend = json!({ "field_type": { "RecordReference": "profile" } });
        site.redefine("field_friend", friend).await;
        let boss = site.owner().await;
        let title: String = sqlx::query_scalar("SELECT title FROM item WHERE id = $1")
            .bind(ada.profile)
            .fetch_one(&site.app.db)
            .await
            .unwrap();
        for (who, cookies) in [
            ("a visitor", ""),
            ("Ada", &ada.cookies),
            ("the owner", &boss.cookies),
        ] {
            for asked in [title.as_str(), ada.name.as_str(), profile_site::TOWN] {
                for field in ["", "&item_type=profile&field=field_friend"] {
                    let path = format!(
                        "/api/v1/items/autocomplete?type=profile&q={}{field}",
                        urlencoding::encode(asked)
                    );
                    let (status, _, body) = site.get(cookies, &path).await;
                    assert_eq!(status, StatusCode::OK, "{who}: {body}");
                    let found: Value = serde_json::from_str(&body).unwrap();
                    assert_eq!(found["data"], json!([]), "{who}: {asked}{field}");
                    assert_eq!(found["total"], json!(0), "{who}: {asked}{field}");
                }
            }
        }
    });
}

fn png() -> Vec<u8> {
    let picture = image::DynamicImage::ImageRgb8(image::RgbImage::new(4, 4));
    let mut out = std::io::Cursor::new(Vec::new());
    picture.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

/// The pictures there are.
async fn pictures(app: &TestApp) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM item WHERE kind = 5")
        .fetch_one(&app.db)
        .await
        .unwrap()
}

/// The save a tool asks for with `input`, by `by`.
async fn save(
    app: &TestApp,
    by: Uuid,
    holds: &[String],
    input: &Value,
) -> anyhow::Result<Option<trovato_kernel::models::Item>> {
    let by = UserContext::authenticated(by, holds.to_vec());
    app.state
        .items()
        .update_with_media(
            serde_json::from_value(input["id"].clone()).unwrap(),
            change(input["fields"].clone()),
            None,
            None,
            AliasWrite::Keep,
            serde_json::from_value(input["uploads"].clone()).unwrap(),
            &by,
        )
        .await
}

/// A save that brings a picture for a Media field the profile type had before: by who may
/// change the profile and make media, and by nobody else, who makes no picture either. It
/// has the account before the profile. No tool asks for one: none finds a profile.
#[test]
fn a_picture_that_comes_with_a_profiles_save_follows_the_profile() {
    run_test(async {
        let own = common::migrated_db::migrated_scratch_db("bg11_p14b_photo").await;
        let app = TestApp::with_config(|config| config.database_url = own.url()).await;
        let app: &'static TestApp = Box::leak(Box::new(app));
        common::ensure_plugin_tables(app, "trovato_media");
        app.ensure_plugin_enabled("trovato_media").await;
        let photo = json!({ "field_name": "field_photo", "field_type": "Media", "label": "Photo",
            "required": false, "cardinality": 1, "settings": { "visibility": "public" } });
        sqlx::query(
            "UPDATE item_type SET settings = jsonb_set(settings, '{fields}', \
             settings->'fields' || $1) WHERE type = 'profile'",
        )
        .bind(json!([photo]))
        .execute(&app.db)
        .await
        .unwrap();
        app.state.content_types().reload_from_db().await.unwrap();
        let media_type: String = sqlx::query_scalar(
            "SELECT type FROM item_type WHERE kind = 'media' AND type LIKE '%image%'",
        )
        .fetch_one(&app.db)
        .await
        .unwrap();

        let ada = person(app, "pdphoto").await;
        let profile = one_profile(&app.db, ada, "Ada").await;
        let plain = person(app, "pdplain").await;
        let member = person(app, "pdmember").await;
        let manager = person(app, "pdmanager").await;
        let holds = |more: &[&str]| -> Vec<String> {
            let all = ["access content", "access user profiles"];
            all.iter().chain(more).map(|p| (*p).to_string()).collect()
        };
        let people = [
            ("Ada", ada, holds(&["create media"]), true),
            ("without media", plain, holds(&[]), false),
            ("a member", member, holds(&["create media"]), false),
            (
                "who administers accounts",
                manager,
                holds(&["create media", "administer users"]),
                true,
            ),
        ];
        for (_, id, holds, _) in &people {
            let holds: Vec<&str> = holds.iter().map(String::as_str).collect();
            common::grant_via_role(app, *id, &holds).await;
        }
        let brings = async |by: Uuid, of: Uuid| {
            let file = app
                .state
                .files()
                .upload(by, "ada.png", "image/png", &png())
                .await
                .unwrap();
            let picture = Uuid::now_v7();
            let input = json!({ "id": of, "fields": { "field_photo": picture },
                "uploads": [{ "field": "field_photo", "id": picture, "file": file.id,
                              "media_type": media_type, "name": "Ada", "alt": "Ada, laughing" }] });
            (picture, input)
        };
        // No tool changes a profile, whoever asks, and none makes the picture.
        for (who, by, _, _) in &people {
            let (_, input) = brings(*by, profile).await;
            let token = common::tool_token(app, *by).await;
            let (status, body) = common::call_tool(app, &token, "item_update", input).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{who}: {body}");
            assert_eq!(pictures(app).await, 0, "{who}: {body}");
        }
        // The save itself: who may not change the profile, and who may not make media.
        let of_plain = one_profile(&app.db, plain, "without media").await;
        for (place, of) in [(2, profile), (1, of_plain)] {
            let (who, by, holds, _) = &people[place];
            let (_, input) = brings(*by, of).await;
            let refused = save(app, *by, holds, &input).await.expect_err(who);
            assert!(refused.to_string().contains("access denied"), "{refused:?}");
            assert_eq!(pictures(app).await, 0, "{who}");
        }
        for (who, by, holds, may) in people {
            if !may {
                continue;
            }
            let (picture, input) = brings(by, profile).await;
            let before = pictures(app).await;
            let mut holder = app.db.begin().await.unwrap();
            let held = backend(&mut holder).await;
            sqlx::query("SELECT 1 FROM users WHERE id = $1 FOR UPDATE")
                .bind(ada)
                .execute(&mut *holder)
                .await
                .unwrap();
            let saving = tokio::spawn(async move { save(app, by, &holds, &input).await });
            assert!(
                waits_for(&app.db, &saving, held, "users").await,
                "{who}: the save waits for the account"
            );
            // It does not have the profile then.
            sqlx::query("SELECT 1 FROM item WHERE id = $1 FOR UPDATE NOWAIT")
                .bind(profile)
                .execute(&mut *holder)
                .await
                .expect("the profile is free");
            holder.commit().await.unwrap();
            assert!(saving.await.unwrap().expect(who).is_some(), "{who}");
            assert_eq!(pictures(app).await, before + 1, "{who}");
            let stored: Value =
                sqlx::query_scalar("SELECT fields->'field_photo' FROM item WHERE id = $1")
                    .bind(profile)
                    .fetch_one(&app.db)
                    .await
                    .unwrap();
            assert_eq!(stored, json!(picture), "{who}");
        }
    });
}
