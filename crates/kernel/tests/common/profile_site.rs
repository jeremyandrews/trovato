//! A site of a test's own whose profile type has a field of each visibility, and
//! people who fill theirs in. Included with `#[path]` by the tests of who sees a
//! field of a profile (`profile_fields_test` and those named after it).

#![allow(dead_code)]

use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, Request, StatusCode, header};
use serde_json::{Value, json};
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::models::{CreateUser, UpdateItem};
use trovato_kernel::services::tenant_service;
use trovato_kernel::tap::UserContext;
use trovato_kernel_test_common::own_site::{self, OwnSite};
use trovato_kernel_test_common::{TestApp, migrated_db};
use uuid::Uuid;

const NETWORK_HOST: &str = "network.profile-site.invalid";
const BASE_DOMAIN: &str = "profile-site.invalid";

/// The app the sites of this process are served by, on a database of its own: reading
/// profiles is the network's to grant, on every site at once, and other tests ask what
/// a visitor without it sees. The database is dropped when the process ends.
static OPEN: tokio::sync::OnceCell<&'static TestApp> = tokio::sync::OnceCell::const_new();

/// An app on a new database, where visitors and members hold `held` everywhere.
async fn own_app(held: Vec<String>) -> &'static TestApp {
    let own = migrated_db::migrated_scratch_file_copy("bg11_p14b_site").await;
    let app = TestApp::with_config(|config| {
        config.database_url = own.url();
        config.runtime.tenant_resolution = TenantResolution::Host;
        config.runtime.network_host = Some(NETWORK_HOST.to_string());
        config.runtime.base_domain = Some(BASE_DOMAIN.to_string());
        config.site_url = format!("https://{NETWORK_HOST}");
        config.runtime.site_url = format!("https://{NETWORK_HOST}");
    })
    .await;
    own.drop_at_exit();
    sqlx::query(
        "INSERT INTO role_permissions (role_id, permission) \
         SELECT r.id, p FROM roles r, unnest($1::text[]) p \
         WHERE r.tenant_id IS NULL AND r.machine_name IN ('anonymous', 'authenticated') \
         ON CONFLICT DO NOTHING",
    )
    .bind(held)
    .execute(&app.db)
    .await
    .unwrap();
    app.state.permissions().invalidate_all();
    Box::leak(Box::new(app))
}

pub const PASSWORD: &str = "test-password-123";

/// The permission that opens other people's profiles.
pub const READS: &str = "access user profiles";

/// The fields of [`ProfileSite::new`]: a name and who is shown it.
pub const FIELDS: [(&str, &str); 3] = [
    ("field_town", "public"),
    ("field_phone", "members"),
    ("field_diary", "private"),
];

/// What [`ProfileSite::person`] wrote in each of [`FIELDS`]: no other text of a
/// page holds one of these.
pub const TOWN: &str = "Zuidlaren";
pub const PHONE: &str = "555-0147-88";
pub const DIARY: &str = "wrote-this-for-myself";

/// Everything one of the three fields can say.
pub const ALL: [&str; 3] = [TOWN, PHONE, DIARY];

/// One account of the site.
#[derive(Clone)]
pub struct Person {
    pub id: Uuid,
    pub profile: Uuid,
    pub name: String,
    pub cookies: String,
}

impl Person {
    /// The person as a caller of a service, with what a member of the site holds.
    pub fn context(&self) -> UserContext {
        UserContext::authenticated(self.id, held(&[]))
    }
}

fn held(more: &[&str]) -> Vec<String> {
    let mut all = vec!["access content".to_string(), READS.to_string()];
    all.extend(more.iter().map(|p| (*p).to_string()));
    all
}

/// A member of the site nobody has an account of: may read profiles.
pub fn member() -> UserContext {
    UserContext::authenticated(Uuid::now_v7(), held(&[]))
}

/// A visitor of a site whose profiles are open to everybody.
pub fn visitor() -> UserContext {
    let mut visitor = UserContext::anonymous();
    visitor.permissions = held(&[]);
    visitor
}

/// Who administers accounts.
pub fn manager() -> UserContext {
    UserContext::authenticated(Uuid::now_v7(), held(&["administer users"]))
}

pub struct ProfileSite {
    pub app: &'static TestApp,
    pub site: OwnSite,
}

impl ProfileSite {
    /// A site whose visitors and members may read profiles, which have [`FIELDS`].
    pub async fn new(label: &str) -> Self {
        let site = Self::plain(label).await;
        for (name, visibility) in FIELDS {
            site.add_field(name, visibility).await;
        }
        site
    }

    /// The same with the profile type as shipped.
    pub async fn plain(label: &str) -> Self {
        let app = *OPEN.get_or_init(|| own_app(held(&[]))).await;
        Self::on(app, label).await
    }

    /// The same as [`Self::new`] on the database the suite shares, which is there
    /// already: for a test that asks no page of somebody else's profile as a visitor or
    /// a member, who may read none there. A viewer a test hands to a service holds what
    /// the test gives them.
    pub async fn shared(label: &str) -> Self {
        let site = Self::shared_plain(label).await;
        for (name, visibility) in FIELDS {
            site.add_field(name, visibility).await;
        }
        site
    }

    /// [`Self::shared`] with the profile type as shipped.
    pub async fn shared_plain(label: &str) -> Self {
        Self {
            app: own_site::host_app(),
            site: own_site::own_site(label).await,
        }
    }

    /// The same where nobody but who administers accounts may read profiles.
    pub async fn shut(label: &str) -> Self {
        let site = Self::on(own_app(Vec::new()).await, label).await;
        for (name, visibility) in FIELDS {
            site.add_field(name, visibility).await;
        }
        site
    }

    /// A new site of `app`.
    async fn on(app: &'static TestApp, label: &str) -> Self {
        let machine = format!("{label}-{}", &Uuid::now_v7().simple().to_string()[16..]);
        let created = tenant_service::create_site_with_new_owner(
            &app.db,
            label,
            &machine,
            "owner",
            &format!("owner-{machine}@{BASE_DOMAIN}"),
            Some(BASE_DOMAIN),
            Some(NETWORK_HOST),
            None,
        )
        .await
        .expect("a site of the test's own");
        let domains = app.state.tenant_domains();
        domains.reload_from_db(&app.db).await.expect("its route");
        Self {
            app,
            site: OwnSite {
                tenant: created.tenant.id,
                host: created.primary_domain.expect("its host"),
            },
        }
    }

    pub async fn within<F: std::future::Future>(&self, work: F) -> F::Output {
        self.site.within(work).await
    }

    /// A text field of the site's profiles, shown to `visibility`.
    pub async fn add_field(&self, name: &str, visibility: &str) {
        let types = self.app.state.content_types();
        self.within(types.add_field("profile", name, name, "text"))
            .await
            .expect("a field of the site's profiles");
        self.show_to(name, json!(visibility)).await.expect(name);
    }

    /// Merge `patch` into the definition of the field `name` of the site's profiles.
    pub async fn redefine(&self, name: &str, patch: Value) {
        sqlx::query(
            "UPDATE site_item_type SET settings = jsonb_set(settings, '{fields}', ( \
               SELECT jsonb_agg(CASE f->>'field_name' WHEN $2 THEN f || $3 ELSE f END) \
               FROM jsonb_array_elements(settings->'fields') f)) \
             WHERE tenant_id = $1 AND type = 'profile'",
        )
        .bind(self.site.tenant)
        .bind(name)
        .bind(patch)
        .execute(&self.app.db)
        .await
        .unwrap();
        let types = self.app.state.content_types();
        self.within(types.reload_site(self.site.tenant))
            .await
            .unwrap();
    }

    /// Store who is shown the field `name`.
    pub async fn show_to(&self, name: &str, visibility: Value) -> anyhow::Result<()> {
        let types = self.app.state.content_types();
        self.within(types.set_field_setting("profile", name, "visibility", visibility))
            .await
            .map(|_| ())
    }

    /// A person of the site, signed in, whose profile holds one of each.
    pub async fn person(&self, prefix: &str) -> Person {
        let person = self.newcomer(prefix).await;
        self.tell(
            &person,
            json!({ "field_town": TOWN, "field_phone": PHONE, "field_diary": DIARY }),
        )
        .await;
        person
    }

    /// A person of the site, signed in, whose profile is as it was made.
    pub async fn newcomer(&self, prefix: &str) -> Person {
        let name = trovato_kernel_test_common::username(prefix);
        let input = CreateUser {
            name: name.clone(),
            password: PASSWORD.to_string(),
            mail: format!("{name}@example.com"),
            display_name: String::new(),
        };
        let admin = UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()]);
        let made = self
            .within(self.app.state.users().create(input, &admin, "admin"))
            .await
            .expect("an account of the site");
        let profile = sqlx::query_scalar("SELECT id FROM item WHERE author_id = $1 AND kind = 4")
            .bind(made.id)
            .fetch_one(&self.app.db)
            .await
            .expect("its profile");
        let cookies = self.sign_in(&name).await;
        Person {
            id: made.id,
            profile,
            name,
            cookies,
        }
    }

    /// Let every member of this site, and of no other, do what `permissions` name.
    pub async fn members_may(&self, permissions: &[&str]) {
        let given = sqlx::query(
            "INSERT INTO role_permissions (role_id, permission) \
             SELECT r.id, p FROM roles r, unnest($2::text[]) p \
             WHERE r.tenant_id = $1 AND r.machine_name = 'authenticated' \
             ON CONFLICT DO NOTHING",
        )
        .bind(self.site.tenant)
        .bind(permissions)
        .execute(&self.app.db)
        .await
        .unwrap();
        assert_eq!(given.rows_affected(), permissions.len() as u64);
        self.app.state.permissions().invalidate_all();
    }

    /// The owner of the site, who administers it, signed in.
    pub async fn owner(&self) -> Person {
        let (id, name): (Uuid, String) =
            sqlx::query_as("SELECT id, name FROM users WHERE tenant_id = $1 AND name = 'owner'")
                .bind(self.site.tenant)
                .fetch_one(&self.app.db)
                .await
                .unwrap();
        self.within(self.app.state.users().update_password(
            id,
            PASSWORD,
            &UserContext::anonymous(),
            "admin",
        ))
        .await
        .unwrap();
        let profile = sqlx::query_scalar("SELECT id FROM item WHERE author_id = $1 AND kind = 4")
            .bind(id)
            .fetch_one(&self.app.db)
            .await
            .unwrap();
        let cookies = self.sign_in(&name).await;
        Person {
            id,
            profile,
            name,
            cookies,
        }
    }

    async fn sign_in(&self, name: &str) -> String {
        let from = format!(
            "10.81.{}.{}",
            Uuid::new_v4().as_u128() % 250,
            Uuid::new_v4().as_u128() % 250
        );
        let request = Request::post("/user/login/json")
            .header(header::HOST, &self.site.host)
            .header(header::CONTENT_TYPE, "application/json")
            .header("x-forwarded-for", from)
            .body(Body::from(
                json!({ "username": name, "password": PASSWORD }).to_string(),
            ))
            .unwrap();
        let response = self.app.request(request).await;
        assert_eq!(response.status(), StatusCode::OK, "{name} signs in");
        trovato_kernel_test_common::extract_cookies(&response)
    }

    /// `person` saves `fields` in their profile, keeping the rest.
    pub async fn tell(&self, person: &Person, fields: Value) {
        let mut all: Value = sqlx::query_scalar("SELECT fields FROM item WHERE id = $1")
            .bind(person.profile)
            .fetch_one(&self.app.db)
            .await
            .unwrap();
        for (name, value) in fields.as_object().unwrap() {
            all[name] = value.clone();
        }
        let input = UpdateItem {
            title: None,
            status: None,
            promote: None,
            sticky: None,
            fields: Some(all),
            log: None,
            stage_id: None,
            author_id: None,
            created: None,
        };
        let by = person.context();
        let items = self.app.state.items();
        self.within(items.update(person.profile, input, &by))
            .await
            .expect("a person saves their profile")
            .expect("the profile");
    }

    /// The fields of `person`'s profile as stored.
    pub async fn stored(&self, person: &Person) -> Value {
        sqlx::query_scalar("SELECT fields FROM item WHERE id = $1")
            .bind(person.profile)
            .fetch_one(&self.app.db)
            .await
            .unwrap()
    }

    /// A page of the site, asked for with `cookies`: its status, headers and text.
    pub async fn get(&self, cookies: &str, path: &str) -> (StatusCode, HeaderMap, String) {
        let request = self.site.get(path);
        read(self.app.request_with_cookies(request, cookies).await).await
    }

    /// Submit the form `form_id` of `page`: what it holds, with `changes` typed over
    /// it (a checkbox is unticked by an empty value).
    pub async fn submit(
        &self,
        cookies: &str,
        page: &str,
        form_id: &str,
        to: &str,
        changes: &[(&str, &str)],
    ) -> (StatusCode, HeaderMap, String) {
        let (status, _, html) = self.get(cookies, page).await;
        assert_eq!(status, StatusCode::OK, "{page}: {html}");
        self.submit_shown(cookies, &html, form_id, to, changes)
            .await
    }

    /// [`Self::submit`] of the form as it is on `html`.
    pub async fn submit_shown(
        &self,
        cookies: &str,
        html: &str,
        form_id: &str,
        to: &str,
        changes: &[(&str, &str)],
    ) -> (StatusCode, HeaderMap, String) {
        let form = trovato_kernel_test_common::form_in(html, form_id)
            .unwrap_or_else(|| panic!("no form {form_id} in {html}"));
        let mut sent = values_of(form);
        for (name, value) in changes {
            sent.retain(|(n, _)| n != name);
            if !(value.is_empty() && form.contains(&format!(r#"type="checkbox" name="{name}""#))) {
                sent.push(((*name).to_string(), (*value).to_string()));
            }
        }
        let body: Vec<String> = sent
            .iter()
            .map(|(n, v)| format!("{}={}", urlencoding::encode(n), urlencoding::encode(v)))
            .collect();
        let request = Request::post(to)
            .header(header::HOST, &self.site.host)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(body.join("&")))
            .unwrap();
        read(self.app.request_with_cookies(request, cookies).await).await
    }
}

async fn read(response: axum::response::Response) -> (StatusCode, HeaderMap, String) {
    let (status, headers) = (response.status(), response.headers().clone());
    let body = to_bytes(response.into_body(), 16 * 1024 * 1024)
        .await
        .unwrap();
    let text = String::from_utf8_lossy(&body).into_owned();
    (status, headers, text)
}

fn unescaped(text: &str) -> String {
    text.replace("&#x2F;", "/")
        .replace("&#x27;", "'")
        .replace("&quot;", "\"")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

fn attribute(tag: &str, name: &str) -> Option<String> {
    let at = tag.find(&format!(" {name}=\""))? + name.len() + 3;
    let end = tag[at..].find('"')? + at;
    Some(unescaped(&tag[at..end]))
}

/// What an input of the type `kind` holds of `value`, as the HTML standard says: nothing
/// of one it cannot show.
fn held_by_input(kind: &str, value: String) -> String {
    use chrono::{NaiveDate, NaiveDateTime, NaiveTime};
    let value = match kind {
        "hidden" | "checkbox" | "radio" => return value,
        _ => value.replace(['\r', '\n'], ""),
    };
    match kind {
        "email" | "url" => value.trim().to_string(),
        "number" => {
            let last = value.chars().last();
            let is_one = last.is_some_and(|c| c.is_ascii_digit())
                && value.starts_with(|c: char| c == '-' || c == '.' || c.is_ascii_digit())
                && value.parse::<f64>().is_ok_and(f64::is_finite);
            if is_one { value } else { String::new() }
        }
        "date" => match NaiveDate::parse_from_str(&value, "%Y-%m-%d") {
            Ok(date) if date.to_string() == value => value,
            _ => String::new(),
        },
        "time" => {
            let read = ["%H:%M", "%H:%M:%S"];
            let known = read
                .iter()
                .any(|f| value.len() >= 5 && NaiveTime::parse_from_str(&value, f).is_ok());
            if known { value } else { String::new() }
        }
        "datetime-local" => {
            let read = ["%Y-%m-%dT%H:%M:%S", "%Y-%m-%dT%H:%M"];
            let value = value.replacen(' ', "T", 1);
            let at = read
                .iter()
                .find_map(|f| NaiveDateTime::parse_from_str(&value, f).ok());
            at.map(|at| at.format(read[0]).to_string())
                .map(|at| at.strip_suffix(":00").unwrap_or(&at).to_string())
                .unwrap_or_default()
        }
        _ => value,
    }
}

/// What a browser posts of `form` as it was served.
pub fn values_of(form: &str) -> Vec<(String, String)> {
    let mut found = Vec::new();
    let mut rest = form;
    while let Some(at) = rest.find('<') {
        rest = &rest[at..];
        let end = rest.find('>').unwrap_or(rest.len() - 1);
        let tag = &rest[..end];
        let after = &rest[end + 1..];
        let name = attribute(tag, "name").filter(|_| !tag.contains(" disabled"));
        if let Some(name) = name {
            if tag.starts_with("<input") {
                let kind = attribute(tag, "type").unwrap_or_default();
                let ticks = kind == "checkbox" || kind == "radio";
                if kind != "submit" && (!ticks || tag.contains(" checked")) {
                    let value = attribute(tag, "value");
                    let default = if ticks { "on" } else { "" };
                    let value = value.unwrap_or_else(|| default.to_string());
                    found.push((name, held_by_input(&kind, value)));
                }
            } else if tag.starts_with("<textarea") {
                let close = after.find("</textarea>").unwrap_or(0);
                found.push((name, unescaped(after[..close].trim_start_matches('\n'))));
            } else if tag.starts_with("<select") {
                let close = after.find("</select>").unwrap_or(0);
                let options: Vec<&str> = after[..close].split("<option").skip(1).collect();
                let chosen = options
                    .iter()
                    .find(|o| o.split('>').next().is_some_and(|t| t.contains("selected")))
                    .or(options.first());
                let value = chosen.and_then(|o| attribute(o.split('>').next()?, "value"));
                found.push((name, value.unwrap_or_default()));
            }
        }
        rest = after;
    }
    found
}

/// Which of [`ALL`] `text` says.
pub fn said(text: &str) -> Vec<&'static str> {
    ALL.into_iter()
        .filter(|value| text.contains(value))
        .collect()
}
