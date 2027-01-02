#![allow(clippy::unwrap_used, clippy::expect_used)]
//! What a feed of people's profiles shows of their fields (BG11 part 14), through a lens
//! the site saved.
//!
//! Alone in its file: a process has one registry of lenses, and an app that starts on
//! another database, as one of `profile_fields_test` does, puts its own in place of it.
//!
//! Requires Postgres and Redis.

mod common;
#[path = "common/profile_site.rs"]
mod profile_site;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::run_test;
use profile_site::{ALL, PHONE, ProfileSite, TOWN, said};
use serde_json::json;
use tower::ServiceExt;
use trovato_kernel::gather::GatherQuery;
use uuid::Uuid;

/// A feed draws each entry from its whole item, whatever the gather lists: of a profile
/// it has those of the fields a lens of the site's names that its reader is shown, those
/// that say how the person is told of things among them.
#[test]
fn a_feed_of_profiles_has_the_fields_its_reader_is_shown() {
    use trovato_kernel::display::store;
    use trovato_kernel::routes::feed::build_feed_router;
    run_test(async {
        let site = ProfileSite::new("pffeed").await;
        let ada = site.person("pf_ada").await;
        site.tell(&ada, json!({ "digest_frequency": "weekly" }))
            .await;
        let bert = site.newcomer("pf_bert").await;
        let owner = site.owner().await;
        let gather = site.app.state.gather();
        let listed = format!("bg11p14f_{}", &Uuid::now_v7().simple().to_string()[16..]);
        let path = format!("/rss/{listed}.xml");
        let query: GatherQuery = serde_json::from_value(json!({
            "query_id": listed, "label": "Profiles", "description": null, "plugin": "core",
            "created": 0, "changed": 0,
            "definition": { "base_table": "item", "kinds": ["profile"],
                "fields": [{ "field_name": "id" }, { "field_name": "title" }],
                "filters": [{ "field": "author_id", "operator": "in", "value": [ada.id] }],
                "sorts": [{ "field": "created", "direction": "desc" }] },
            "display": { "items_per_page": 50, "feed": { "path": path, "title": "People" } },
        }))
        .expect("a gather");
        site.within(gather.register_query(query.clone()))
            .await
            .unwrap();
        let sessions = trovato_kernel::session::create_session_layer(
            &trovato_test_utils::env::redis_url(),
            tower_sessions::cookie::SameSite::Strict,
            trovato_kernel::session::CookieSecure::Always,
        )
        .await
        .unwrap();
        let of_type = site
            .within(async { site.app.state.content_types().get("profile") })
            .await
            .unwrap();
        for own_lens in [false, true] {
            if own_lens {
                let lens = [
                    "field_diary",
                    "digest_frequency",
                    "field_phone",
                    "field_town",
                ]
                .map(|name| json!({ "field": name }));
                let lens = serde_json::from_value(json!({ "fields": lens })).unwrap();
                let saved = store::save(&site.app.db, "profile", "feed", &lens, &of_type.fields);
                site.within(saved).await.unwrap().expect("the site's lens");
            }
            for (who, cookies, sees) in [
                ("the person", ada.cookies.as_str(), &ALL[..]),
                ("another member", bert.cookies.as_str(), &[TOWN, PHONE][..]),
                ("a visitor", "", &[TOWN][..]),
                ("who administers the site", owner.cookies.as_str(), &ALL[..]),
            ] {
                for path in [path.clone(), format!("/rss/{listed}.atom")] {
                    let request = Request::get(&path)
                        .header(header::HOST, &site.site.host)
                        .header(header::COOKIE, cookies)
                        .body(Body::empty())
                        .unwrap();
                    let feed = build_feed_router(std::slice::from_ref(&query))
                        .with_state(site.app.state.clone())
                        .layer(sessions.clone());
                    let answer = site.within(feed.oneshot(request)).await.unwrap();
                    assert_eq!(answer.status(), StatusCode::OK, "{who}: {path}");
                    let body = to_bytes(answer.into_body(), 1024 * 1024).await.unwrap();
                    let feed = String::from_utf8_lossy(&body).into_owned();
                    let what = format!("{who}, a lens of the site's: {own_lens}: {feed}");
                    assert!(
                        feed.contains(&ada.id.to_string()) || feed.contains(&ada.name),
                        "{what}"
                    );
                    // The lens as shipped draws the text of an item, which a profile has not.
                    assert_eq!(said(&feed), if own_lens { sees } else { &[] }, "{what}");
                    let all = own_lens && sees.len() == ALL.len();
                    assert_eq!(feed.contains("Weekly"), all, "{what}");
                }
            }
        }
        // What a reader kept of the document serves no more once who is shown a field of
        // it changes, or a field goes, by the tag and by the date alone; until then the
        // tag does.
        let path = format!("/rss/{listed}.xml");
        let ask = async |with: Option<(header::HeaderName, String)>| {
            let mut request = Request::get(&path).header(header::HOST, &site.site.host);
            if let Some((name, value)) = with {
                request = request.header(name, value);
            }
            let feed = build_feed_router(std::slice::from_ref(&query))
                .with_state(site.app.state.clone())
                .layer(sessions.clone());
            let answer = feed.oneshot(request.body(Body::empty()).unwrap());
            let answer = site.within(answer).await.unwrap();
            let (status, headers) = (answer.status(), answer.headers().clone());
            let body = to_bytes(answer.into_body(), 1024 * 1024).await.unwrap();
            (status, headers, String::from_utf8_lossy(&body).into_owned())
        };
        let tag = |headers: &axum::http::HeaderMap| {
            let tag = headers[header::ETAG].to_str().unwrap().to_string();
            (header::IF_NONE_MATCH, tag)
        };
        let (_, kept, _) = ask(None).await;
        assert_eq!(ask(Some(tag(&kept))).await.0, StatusCode::NOT_MODIFIED);
        let types = site.app.state.content_types();
        for (what, shown) in [
            ("the town closed", vec![]),
            ("the phone opened", vec![PHONE]),
            ("the phone gone", vec![]),
        ] {
            let (_, kept, _) = ask(None).await;
            match what {
                "the town closed" => site.show_to("field_town", json!("private")).await,
                "the phone opened" => site.show_to("field_phone", json!("public")).await,
                _ => {
                    site.within(types.delete_field("profile", "field_phone"))
                        .await
                }
            }
            .unwrap();
            let (status, _, feed) = ask(Some(tag(&kept))).await;
            assert_eq!(status, StatusCode::OK, "{what}: {feed}");
            assert_eq!(said(&feed), shown, "{what}");
            // By the time the reader asked at last, later than any date it was given.
            let now = chrono::Utc::now().format("%a, %d %b %Y %H:%M:%S GMT");
            let (status, _, feed) = ask(Some((header::IF_MODIFIED_SINCE, now.to_string()))).await;
            assert_eq!(status, StatusCode::OK, "{what}");
            assert_eq!(said(&feed), shown, "{what}");
        }
    });
}
