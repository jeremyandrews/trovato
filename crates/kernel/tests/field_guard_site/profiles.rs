//! [`super::field_guard_site`]'s site with fields on its people's profiles, shared by the
//! `field_guard_profile*` targets through `#[path]`: a person, and a guard that answers,
//! fails or is not there.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use serde_json::{Value, json};
use uuid::Uuid;

use super::common::{self, TestApp};
use super::field_guard_site::{OPEN, PRIVATE, SECRET, Site, get};

/// Break the guard's module, as a bad copy of a release does.
pub fn break_guard(site: &Site) {
    std::fs::write(site.guard_file("wasm"), "not a module").unwrap();
}

/// The body of a page, which must be `200`.
pub async fn page(app: &TestApp, path: &str, cookies: &str) -> String {
    let (status, body) = get(app, path, cookies).await;
    assert_eq!(status, 200, "{path}: {body}");
    body
}

/// `text` gives neither the guarded field nor the unguarded one.
pub fn holds_no_field(what: &str, text: &str) {
    assert!(!text.contains(SECRET), "{what} gives the field: {text}");
    assert!(!text.contains(OPEN), "{what} gives a field: {text}");
}

/// The site's own field of a profile, open to everybody, of which the guard says
/// nothing. [`PRIVATE`] is one of a profile as well, open too, which the guard denies.
pub const TOWN: &str = "field_town";
/// A box, which a browser posts only when it is ticked.
pub const FLAG: &str = "field_flag";
pub const PROFILE_PAGE: &str = "/user/profile";
pub const PROFILE_FORM: &str = "user_profile_form";

/// How a guard answers, or fails to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Guard {
    Whole,
    Traps,
    Missing,
}

/// [`Site::guarded`], whose profiles have fields open to everybody, and may be read by
/// everybody.
pub async fn profile_site(label: &str) -> (Site, TestApp) {
    profile_site_on(label, None).await
}

/// [`profile_site`] whose app has its sessions in and hears of other servers' writes by
/// the Redis at `redis`.
pub async fn profile_site_on(label: &str, redis: Option<String>) -> (Site, TestApp) {
    let site = Site::guarded(label).await;
    let app = Box::pin(site.start_with(|config| {
        if let Some(redis) = redis {
            config.redis_url = redis;
        }
    }))
    .await;
    let types = app.state.content_types();
    for (name, kind) in [(TOWN, "text"), (PRIVATE, "text"), (FLAG, "boolean")] {
        types
            .add_field("profile", name, name, kind)
            .await
            .expect("a field of a profile");
        types
            .set_field_setting("profile", name, "visibility", json!("public"))
            .await
            .expect("its visibility");
    }
    sqlx::query(
        "INSERT INTO role_permissions (role_id, permission) \
         SELECT id, unnest(ARRAY['access content', 'access user profiles']) FROM roles \
         WHERE tenant_id IS NULL AND machine_name IN ('anonymous', 'authenticated') \
         ON CONFLICT DO NOTHING",
    )
    .execute(&app.db)
    .await
    .unwrap();
    app.state.permissions().invalidate_all();
    (site, app)
}

/// Make the guard of `site` be as `guard` says: a server that runs goes on for one that
/// answers or traps, and another is started without a missing one.
pub async fn guard_is(site: &Site, app: TestApp, guard: Guard) -> TestApp {
    match guard {
        Guard::Whole | Guard::Traps => {
            let mode = if guard == Guard::Traps { "trap" } else { "ok" };
            site.guard_mode(mode).await;
            app.state.items().flush_field_access_cache();
            app
        }
        Guard::Missing => {
            break_guard(site);
            Box::pin(site.start()).await
        }
    }
}

/// An account whose profile says [`OPEN`] and [`SECRET`]: its id, its profile's, its
/// name and its cookies.
pub async fn person(app: &TestApp, prefix: &str) -> (Uuid, Uuid, String, String) {
    let (id, cookies) = common::user_holding(app, prefix, &["use tool api"]).await;
    let profile = trovato_kernel::content::profile_kind::for_editing(&app.db, id)
        .await
        .unwrap()
        .expect("the account's profile");
    sqlx::query("UPDATE item SET fields = fields || $2 WHERE id = $1")
        .bind(profile)
        .bind(json!({ TOWN: OPEN, PRIVATE: SECRET, FLAG: true, "notify_email": false }))
        .execute(&app.db)
        .await
        .unwrap();
    app.state.items().invalidate(profile);
    let name = sqlx::query_scalar("SELECT name FROM users WHERE id = $1")
        .bind(id)
        .fetch_one(&app.db)
        .await
        .unwrap();
    (id, profile, name, cookies)
}

/// The fields of `profile` as stored.
pub async fn stored(app: &TestApp, profile: Uuid) -> Value {
    sqlx::query_scalar("SELECT fields FROM item WHERE id = $1")
        .bind(profile)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

/// Let the guard trap when it is asked about a name with a `z` and about nothing else.
pub async fn guard_traps_at_z(site: &Site, app: &TestApp) {
    site.guard_mode("zz").await;
    app.state.items().flush_field_access_cache();
}
