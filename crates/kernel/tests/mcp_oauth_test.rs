#![allow(clippy::unwrap_used, clippy::expect_used)]
//! OAuth 2.1 for the site's MCP server (B419g).
//!
//! A hosted client is given the `/mcp` URL and nothing else. These tests are
//! that client: rmcp's own OAuth and Streamable HTTP client where the subject is
//! the whole journey, plain HTTP where it is one refusal, and a scripted browser
//! for the person who signs in and consents. Everything goes over real HTTP to
//! an app whose `SITE_URL` is the address it is served on.
//!
//! Every client registers from an address of its own (`X-Forwarded-For`),
//! because registration is limited per address, and every account, client and
//! audit row is removed when its test ends.

mod common;

use std::collections::BTreeMap;
use std::sync::OnceLock;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use common::TestApp;
use reqwest::StatusCode;
use reqwest::header;
use rmcp::ServiceExt;
use rmcp::model::CallToolRequestParams;
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::auth::{AuthClient, AuthorizationManager, AuthorizationRequest, OAuthState};
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use serde_json::{Value, json};
use sha2::Digest;
use trovato_kernel::models::SiteConfig;
use uuid::Uuid;

const PLUGIN: &str = "trovato_oauth2";
const PASSWORD: &str = "test-password-123";
const JWT_SECRET: &str = "an-oauth-test-secret-of-32-bytes-or-more-7f3a";
/// The callback a desktop client listens on.
const LOOPBACK: &str = "http://127.0.0.1:33418/callback";
/// The callback a hosted client has.
const HOSTED: &str = "https://client.example/oauth/callback";
const ALL_SCOPES: &str = "content:read content:write full";
const EDITOR: &[&str] = &[
    "access content",
    "search content",
    "create page content",
    "edit any content",
    "delete any content",
];

/// The site setting that lets a client register itself. The test that turns it
/// off holds this alone; every test that registers a client shares it.
static REGISTRATION: common::SiteLock = common::SiteLock::new("oauth_client_registration");

struct Site {
    app: &'static TestApp,
    base: String,
}

/// The app, served on the address its `SITE_URL` names.
///
/// The port is taken before the app is built, because an app cannot be told its
/// address afterwards: the issuer, the resource and the audience all come from
/// `SITE_URL`.
fn site() -> &'static Site {
    static SITE: OnceLock<Site> = OnceLock::new();
    SITE.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(async {
                trovato_test_utils::env::load_dotenv();
                let database_url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
                common::ensure_database_migrated(&database_url).await;
                let pool = sqlx::postgres::PgPoolOptions::new()
                    .max_connections(2)
                    .connect(&database_url)
                    .await
                    .expect("connect for fixture setup");
                trovato_kernel::plugin::status::install_plugin(&pool, PLUGIN, "1.0.0")
                    .await
                    .unwrap_or_else(|e| panic!("failed to install '{PLUGIN}': {e:#}"));
                pool.close().await;

                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                let base = format!("http://{}", listener.local_addr().unwrap());
                let url = base.clone();
                let app: &'static TestApp = Box::leak(Box::new(
                    TestApp::with_config(move |c| {
                        c.site_url = url.clone();
                        c.runtime.site_url = url;
                        c.jwt_secret = Some(JWT_SECRET.to_string());
                    })
                    .await,
                ));
                let router =
                    axum::Router::new().fallback(move |request: axum::extract::Request| async move {
                        app.request(request).await
                    });
                tokio::spawn(async move {
                    let _ = axum::serve(listener, router).await;
                });
                Site { app, base }
            })
        })
        .join()
        .expect("fixture init thread panicked")
    });
    let site = SITE.get().expect("the site was built just now");
    static TABLES: OnceLock<()> = OnceLock::new();
    TABLES.get_or_init(|| common::ensure_plugin_tables(site.app, PLUGIN));
    site
}

impl Site {
    fn mcp(&self) -> String {
        format!("{}/mcp", self.base)
    }
    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }
}

/// An HTTP client that follows no redirect, from an address nothing else in the
/// suite calls from.
fn http() -> reqwest::Client {
    let address = common::test_ip_for(&Uuid::now_v7().to_string());
    let mut headers = header::HeaderMap::new();
    headers.insert("x-forwarded-for", address.parse().unwrap());
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .default_headers(headers)
        .build()
        .unwrap()
}

/// The same for rmcp, which is built on another reqwest than the kernel's: the
/// one the kernel already names for the OTLP exporter.
fn rmcp_http() -> reqwest_otlp_tls::Client {
    use reqwest_otlp_tls::header::{HeaderMap, HeaderValue};
    let address = common::test_ip_for(&Uuid::now_v7().to_string());
    let mut headers = HeaderMap::new();
    headers.insert("x-forwarded-for", HeaderValue::from_str(&address).unwrap());
    reqwest_otlp_tls::Client::builder()
        .default_headers(headers)
        .build()
        .unwrap()
}

/// A person's account: its id and name. Removed with everything it left when
/// the test ends.
async fn person(app: &'static TestApp, prefix: &str, permissions: &[&str]) -> (Uuid, String) {
    let name = common::username(prefix);
    app.create_test_user(&name, PASSWORD, &format!("{name}@example.com"))
        .await;
    let id = common::user_id_of(app, &name).await;
    common::grant_via_role(app, id, permissions).await;
    own_account(app, id);
    (id, name)
}

async fn administrator(app: &'static TestApp, prefix: &str) -> (Uuid, String) {
    let name = common::username(prefix);
    app.create_test_admin(&name, PASSWORD, &format!("{name}@example.com"))
        .await;
    let id = common::user_id_of(app, &name).await;
    own_account(app, id);
    (id, name)
}

fn own_account(app: &'static TestApp, id: Uuid) {
    common::defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM tool_invocation WHERE user_id = $1",
            "DELETE FROM tool_proposal WHERE user_id = $1 OR decided_by = $1",
            "DELETE FROM users WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(id).execute(&app.db).await;
        }
    });
}

fn own_client(app: &'static TestApp, client_id: &str) {
    let client_id = client_id.to_string();
    common::defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM oauth_consent WHERE client_id = $1",
            "DELETE FROM oauth_registered_client WHERE client_id = $1",
            "DELETE FROM oauth_client WHERE client_id = $1",
        ] {
            let _ = sqlx::query(sql).bind(&client_id).execute(&app.db).await;
        }
    });
}

/// The browser of the person who consents: cookies, forms, no redirects
/// followed.
struct Browser {
    http: reqwest::Client,
    cookies: BTreeMap<String, String>,
}

struct Page {
    status: StatusCode,
    location: Option<String>,
    html: String,
}

impl Browser {
    fn new() -> Self {
        Self {
            http: http(),
            cookies: BTreeMap::new(),
        }
    }

    async fn send(&mut self, request: reqwest::RequestBuilder) -> Page {
        let cookies: Vec<String> = self
            .cookies
            .iter()
            .map(|(name, value)| format!("{name}={value}"))
            .collect();
        let response = request
            .header("accept", "text/html")
            .header("cookie", cookies.join("; "))
            .send()
            .await
            .expect("the browser's request");
        for cookie in response.headers().get_all(header::SET_COOKIE) {
            let pair = cookie.to_str().unwrap().split(';').next().unwrap();
            let (name, value) = pair.split_once('=').unwrap();
            self.cookies.insert(name.to_string(), value.to_string());
        }
        Page {
            status: response.status(),
            location: response
                .headers()
                .get(header::LOCATION)
                .map(|v| v.to_str().unwrap().to_string()),
            html: response.text().await.unwrap(),
        }
    }

    async fn get(&mut self, url: &str) -> Page {
        let request = self.http.get(url);
        self.send(request).await
    }

    async fn post(&mut self, url: &str, body: String) -> Page {
        let request = self
            .http
            .post(url)
            .header("content-type", "application/x-www-form-urlencoded")
            .body(body);
        self.send(request).await
    }

    /// Open `url` as a visitor, sign in with the form the page shows, and
    /// arrive back at `url`.
    async fn sign_in_at(&mut self, site: &Site, url: &str, name: &str) -> Page {
        let asked = self.get(url).await;
        assert_eq!(asked.status, StatusCode::FORBIDDEN, "{}", asked.html);
        let form = common::form_in(&asked.html, "user_login").expect("the sign in form");
        let destination = common::input_value_in(form, "destination").expect("a way back");
        let body = format!(
            "{}&username={}&password={}&destination={}",
            common::form_fields(&asked.html, "user_login"),
            urlencoding::encode(name),
            urlencoding::encode(PASSWORD),
            urlencoding::encode(&destination),
        );
        let signed_in = self.post(&site.url("/user/login"), body).await;
        assert!(signed_in.status.is_redirection(), "{}", signed_in.html);
        let back = signed_in.location.expect("the way back");
        self.get(&site.url(&back)).await
    }

    /// Answer the consent screen `page` with `choices` (form fields).
    async fn answer(&mut self, site: &Site, page: &Page, choices: &str) -> Page {
        let body = format!(
            "{}&{choices}",
            common::form_fields(&page.html, "oauth_consent")
        );
        self.post(&site.url("/oauth/authorize"), body).await
    }
}

/// The query of a redirect back to the client.
fn query_of(location: &str) -> BTreeMap<String, String> {
    url::Url::parse(location)
        .unwrap()
        .query_pairs()
        .into_owned()
        .collect()
}

/// A client that speaks OAuth by hand.
struct RawClient {
    http: reqwest::Client,
    id: String,
    redirect_uri: String,
    verifier: String,
}

#[derive(Clone)]
struct Tokens {
    access: String,
    refresh: String,
    scope: String,
}

impl RawClient {
    /// Register for `redirect_uri`, owning the registration.
    async fn register(site: &Site, redirect_uri: &str) -> Self {
        REGISTRATION.hold_shared().await;
        let http = http();
        let response = http
            .post(site.url("/oauth/register"))
            .json(&json!({
                "client_name": "Raw Client",
                "redirect_uris": [redirect_uri],
            }))
            .send()
            .await
            .unwrap();
        let status = response.status();
        let text = response.text().await.unwrap();
        assert_eq!(status, StatusCode::CREATED, "{text}");
        let body: Value = serde_json::from_str(&text).unwrap();
        let id = body["client_id"].as_str().unwrap().to_string();
        own_client(site.app, &id);
        Self {
            http,
            id,
            redirect_uri: redirect_uri.to_string(),
            verifier: format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple()),
        }
    }

    /// The parameters of a good authorization request for `scope`.
    fn parameters(&self, site: &Site, scope: &str) -> BTreeMap<&'static str, String> {
        let challenge = URL_SAFE_NO_PAD.encode(sha2::Sha256::digest(self.verifier.as_bytes()));
        BTreeMap::from([
            ("response_type", "code".to_string()),
            ("client_id", self.id.clone()),
            ("redirect_uri", self.redirect_uri.clone()),
            ("scope", scope.to_string()),
            ("state", "the-state".to_string()),
            ("code_challenge", challenge),
            ("code_challenge_method", "S256".to_string()),
            ("resource", site.mcp()),
        ])
    }

    fn authorize_url(&self, site: &Site, scope: &str) -> String {
        authorize_url(site, &self.parameters(site, scope))
    }

    async fn token(&self, site: &Site, fields: &[(&str, &str)]) -> (StatusCode, Value) {
        let response = self
            .http
            .post(site.url("/oauth/token"))
            .form(fields)
            .send()
            .await
            .unwrap();
        let status = response.status();
        let text = response.text().await.unwrap();
        (
            status,
            serde_json::from_str(&text).unwrap_or(Value::String(text)),
        )
    }

    async fn exchange(&self, site: &Site, code: &str) -> (StatusCode, Value) {
        self.token(
            site,
            &[
                ("grant_type", "authorization_code"),
                ("code", code),
                ("client_id", &self.id),
                ("redirect_uri", &self.redirect_uri),
                ("code_verifier", &self.verifier),
                ("resource", &site.mcp()),
            ],
        )
        .await
    }

    async fn refresh(&self, site: &Site, refresh: &str) -> (StatusCode, Value) {
        self.token(
            site,
            &[
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh),
                ("client_id", &self.id),
            ],
        )
        .await
    }

    /// The whole browser step and the exchange: `name` signs in and answers with
    /// `choices`.
    async fn tokens(&self, site: &Site, name: &str, scope: &str, choices: &str) -> Tokens {
        let mut browser = Browser::new();
        let page = browser
            .sign_in_at(site, &self.authorize_url(site, scope), name)
            .await;
        assert_eq!(page.status, StatusCode::OK, "{}", page.html);
        let answered = browser.answer(site, &page, choices).await;
        let location = answered.location.expect("back to the client");
        let code = query_of(&location)["code"].clone();
        let (status, body) = self.exchange(site, &code).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        tokens_of(&body)
    }

    /// A code for `parameters`, from the signed in `browser`, whose person
    /// answers with `choices` when they are asked.
    async fn code(
        &self,
        site: &Site,
        browser: &mut Browser,
        parameters: &BTreeMap<&'static str, String>,
        choices: &str,
    ) -> String {
        let mut page = browser.get(&authorize_url(site, parameters)).await;
        if page.location.is_none() {
            assert_eq!(page.status, StatusCode::OK, "{}", page.html);
            page = browser.answer(site, &page, choices).await;
        }
        query_of(&page.location.expect("back to the client"))["code"].clone()
    }
}

/// A client an administrator configured, with a secret.
struct Configured {
    raw: RawClient,
    secret: String,
}

impl Configured {
    /// Configure a client that receives codes at `redirect_uri`, owning its row.
    async fn new(site: &Site, redirect_uri: &str, grants: Value, scopes: Value) -> Self {
        use argon2::PasswordHasher;
        let raw = RawClient {
            http: http(),
            id: format!("configured-{}", Uuid::now_v7().simple()),
            redirect_uri: redirect_uri.to_string(),
            verifier: format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple()),
        };
        let secret = Uuid::new_v4().to_string();
        let salt =
            argon2::password_hash::SaltString::encode_b64(Uuid::new_v4().as_bytes()).unwrap();
        let hash = argon2::Argon2::default()
            .hash_password(secret.as_bytes(), &salt)
            .unwrap()
            .to_string();
        own_client(site.app, &raw.id);
        sqlx::query(
            "INSERT INTO oauth_client \
               (client_id, client_secret_hash, name, redirect_uris, grant_types, scopes) \
             VALUES ($1, $2, 'Configured Client', $3, $4, $5)",
        )
        .bind(&raw.id)
        .bind(hash)
        .bind(json!([redirect_uri]))
        .bind(grants)
        .bind(scopes)
        .execute(&site.app.db)
        .await
        .unwrap();
        Self { raw, secret }
    }

    async fn set_scopes(&self, site: &Site, scopes: Value) {
        sqlx::query("UPDATE oauth_client SET scopes = $2 WHERE client_id = $1")
            .bind(&self.raw.id)
            .bind(scopes)
            .execute(&site.app.db)
            .await
            .unwrap();
    }

    async fn set_grants(&self, site: &Site, grants: Value) {
        sqlx::query("UPDATE oauth_client SET grant_types = $2 WHERE client_id = $1")
            .bind(&self.raw.id)
            .bind(grants)
            .execute(&site.app.db)
            .await
            .unwrap();
    }

    async fn exchange(&self, site: &Site, code: &str, secret: &str) -> (StatusCode, Value) {
        self.raw
            .token(
                site,
                &[
                    ("grant_type", "authorization_code"),
                    ("code", code),
                    ("client_id", &self.raw.id),
                    ("client_secret", secret),
                    ("code_verifier", &self.raw.verifier),
                ],
            )
            .await
    }

    async fn refresh(&self, site: &Site, refresh: &str, secret: &str) -> (StatusCode, Value) {
        self.raw
            .token(
                site,
                &[
                    ("grant_type", "refresh_token"),
                    ("refresh_token", refresh),
                    ("client_id", &self.raw.id),
                    ("client_secret", secret),
                ],
            )
            .await
    }
}

/// A browser `name` has signed in with.
async fn signed_in(site: &Site, name: &str) -> Browser {
    let mut browser = Browser::new();
    let page = browser
        .sign_in_at(site, &site.url("/user/connected-apps"), name)
        .await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.html);
    browser
}

/// What proposing a page through the JSON API answers `token`.
async fn propose(site: &Site, token: &str) -> StatusCode {
    let page = new_page(&common::username("oauth proposal"));
    let path = "/api/v1/tools/item_create";
    api(site, reqwest::Method::POST, path, token, Some(page))
        .await
        .0
}

fn tokens_of(body: &Value) -> Tokens {
    Tokens {
        access: body["access_token"].as_str().unwrap().to_string(),
        refresh: body["refresh_token"].as_str().unwrap().to_string(),
        scope: body["scope"].as_str().unwrap().to_string(),
    }
}

fn authorize_url(site: &Site, parameters: &BTreeMap<&'static str, String>) -> String {
    let mut url = url::Url::parse(&site.url("/oauth/authorize")).unwrap();
    url.query_pairs_mut().extend_pairs(parameters);
    url.to_string()
}

const READ: &str = "scope=content%3Aread&allow=1";
const WRITE: &str = "scope=content%3Awrite&allow=1";
const FULL: &str = "scope=full&confirm_full=1&allow=1";

/// The answer `/mcp` gives `token`, on a request that opens a session.
async fn mcp_status(site: &Site, token: &str) -> StatusCode {
    http()
        .post(site.mcp())
        .bearer_auth(token)
        .header("accept", "application/json, text/event-stream")
        .json(&json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": {"name": "mcp-oauth-test", "version": "1"}
            }
        }))
        .send()
        .await
        .unwrap()
        .status()
}

async fn api(
    site: &Site,
    method: reqwest::Method,
    path: &str,
    token: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut request = http()
        .request(method, site.url(path))
        .bearer_auth(token)
        .header("accept", "application/json");
    if let Some(body) = body {
        request = request.json(&body);
    }
    let response = request.send().await.unwrap();
    let status = response.status();
    let text = response.text().await.unwrap();
    (
        status,
        serde_json::from_str(&text).unwrap_or(Value::String(text)),
    )
}

type Client = rmcp::service::RunningService<rmcp::RoleClient, ()>;

/// An rmcp session on `/mcp` under the tokens `manager` holds.
async fn session_with(site: &Site, manager: AuthorizationManager) -> Client {
    let transport = StreamableHttpClientTransport::with_client(
        AuthClient::new(rmcp_http(), manager),
        StreamableHttpClientTransportConfig::with_uri(site.mcp()),
    );
    ().serve(transport).await.expect("the client initializes")
}

async fn session(site: &Site, token: &str) -> Client {
    let transport = StreamableHttpClientTransport::from_config(
        StreamableHttpClientTransportConfig::with_uri(site.mcp()).auth_header(token),
    );
    ().serve(transport).await.expect("the client initializes")
}

async fn tool_names(client: &Client) -> Vec<String> {
    let mut names: Vec<String> = client
        .list_all_tools()
        .await
        .expect("tools/list")
        .into_iter()
        .map(|t| t.name.to_string())
        .collect();
    names.sort();
    names
}

fn new_page(title: &str) -> Value {
    json!({"content_type": "page", "title": title, "status": 0})
}

/// The 401 of `/mcp`, and its challenge.
async fn challenge(site: &Site) -> String {
    let response = http()
        .post(site.mcp())
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "ping"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    response.headers()[header::WWW_AUTHENTICATE]
        .to_str()
        .unwrap()
        .to_string()
}

async fn json_at(site: &Site, path: &str) -> Value {
    let response = http().get(site.url(path)).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK, "{path}");
    response.json().await.unwrap()
}

#[test]
fn the_401_leads_to_both_metadata_documents() {
    common::run_test(async {
        let site = site();
        REGISTRATION.hold_shared().await;
        let challenge = challenge(site).await;
        assert!(
            challenge.starts_with(&format!(
                r#"Bearer resource_metadata="{}/.well-known/oauth-protected-resource""#,
                site.base
            )),
            "{challenge}"
        );

        let resource = json_at(site, "/.well-known/oauth-protected-resource").await;
        println!("{}", serde_json::to_string_pretty(&resource).unwrap());
        assert_eq!(resource["resource"], site.mcp());
        assert_eq!(resource["authorization_servers"], json!([site.base]));
        assert_eq!(
            resource["scopes_supported"],
            json!(["content:read", "content:write", "full"])
        );
        assert_eq!(resource["bearer_methods_supported"], json!(["header"]));
        // The address a client derives from the resource's own path.
        assert_eq!(
            json_at(site, "/.well-known/oauth-protected-resource/mcp").await,
            resource
        );

        let server = json_at(site, "/.well-known/oauth-authorization-server").await;
        println!("{}", serde_json::to_string_pretty(&server).unwrap());
        assert_eq!(server["issuer"], site.base);
        for (field, path) in [
            ("authorization_endpoint", "/oauth/authorize"),
            ("token_endpoint", "/oauth/token"),
            ("revocation_endpoint", "/oauth/revoke"),
            ("registration_endpoint", "/oauth/register"),
        ] {
            assert_eq!(server[field], site.url(path), "{field}");
        }
        assert_eq!(server["code_challenge_methods_supported"], json!(["S256"]));
        assert_eq!(server["response_types_supported"], json!(["code"]));
        assert_eq!(
            server["grant_types_supported"],
            json!(["authorization_code", "refresh_token"])
        );
        assert_eq!(server["client_id_metadata_document_supported"], true);
        assert_eq!(
            server["authorization_response_iss_parameter_supported"],
            true
        );
    });
}

#[test]
fn a_client_given_only_the_mcp_url_ends_in_a_working_session() {
    common::run_test(async {
        let site = site();
        REGISTRATION.hold_shared().await;
        let (user, name) = person(site.app, "oauth_flow", EDITOR).await;

        let mut oauth = OAuthState::new(site.mcp(), Some(rmcp_http()))
            .await
            .unwrap();
        oauth
            .start_authorization(
                AuthorizationRequest::new(LOOPBACK)
                    .with_client_name("Flow <Client>")
                    .with_challenge(challenge(site).await),
            )
            .await
            .expect("discovery and registration");
        let url = oauth.get_authorization_url().await.unwrap();
        let client_id = query_of(&url)["client_id"].clone();
        own_client(site.app, &client_id);

        let mut browser = Browser::new();
        let screen = browser.sign_in_at(site, &url, &name).await;
        assert_eq!(screen.status, StatusCode::OK, "{}", screen.html);
        assert!(
            screen.html.contains("Flow &lt;Client&gt;"),
            "the client is named"
        );
        assert!(
            screen.html.contains("127.0.0.1"),
            "the redirect host is shown"
        );
        assert!(
            screen.html.contains("registered itself"),
            "it says nobody vouched for the client"
        );
        let form = common::form_in(&screen.html, "oauth_consent").unwrap();
        for scope in ["content:read", "content:write", "full"] {
            let input = form
                .split('<')
                .find(|tag| tag.contains(&format!(r#"value="{scope}""#)))
                .unwrap_or_else(|| panic!("{scope} is offered"));
            assert_eq!(
                input.contains("checked"),
                scope == "content:read",
                "{scope}: only the narrowest is chosen for the person"
            );
        }

        let answered = browser.answer(site, &screen, WRITE).await;
        assert_eq!(answered.status, StatusCode::SEE_OTHER);
        let location = answered.location.expect("back to the client");
        assert!(location.starts_with(LOOPBACK), "{location}");
        assert_eq!(query_of(&location)["iss"], site.base);
        oauth.handle_callback_url(&location).await.expect("a token");

        let manager = oauth.into_authorization_manager().expect("authorized");
        let client = session_with(site, manager).await;
        assert!(
            tool_names(&client)
                .await
                .contains(&"item_create".to_string())
        );
        let title = common::username("oauth proposal");
        let result = client
            .call_tool(
                CallToolRequestParams::new("item_create")
                    .with_arguments(new_page(&title).as_object().unwrap().clone()),
            )
            .await
            .expect("tools/call");
        let _ = client.cancel().await;
        assert!(
            result.structured_content.expect("a receipt")["proposal_id"].is_string(),
            "a write over OAuth is a proposal"
        );
        let made: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM item WHERE title = $1")
            .bind(&title)
            .fetch_one(&site.app.db)
            .await
            .unwrap();
        assert_eq!(made, 0, "nothing changed until a person applies it");

        let audited: Vec<(String, String, Option<String>)> = sqlx::query_as(
            "SELECT tool, credential_kind, oauth_client_id FROM tool_invocation WHERE user_id = $1",
        )
        .bind(user)
        .fetch_all(&site.app.db)
        .await
        .unwrap();
        assert_eq!(
            audited,
            vec![(
                "item_create".to_string(),
                "oauth".to_string(),
                Some(client_id)
            )]
        );
    });
}

#[test]
fn a_read_consent_hides_the_write_tools() {
    common::run_test(async {
        let site = site();
        let (_, name) = person(site.app, "oauth_read", EDITOR).await;
        let client = RawClient::register(site, LOOPBACK).await;
        // The client asked for everything; the person chose reading.
        let tokens = client.tokens(site, &name, ALL_SCOPES, READ).await;
        assert_eq!(tokens.scope, "content:read");

        let session = session(site, &tokens.access).await;
        let names = tool_names(&session).await;
        assert!(names.contains(&"item_list".to_string()), "{names:?}");
        for write in ["item_create", "item_update", "item_delete"] {
            assert!(!names.contains(&write.to_string()), "{write} is listed");
        }
        let refused = session
            .call_tool(
                CallToolRequestParams::new("item_create")
                    .with_arguments(new_page("no").as_object().unwrap().clone()),
            )
            .await;
        assert!(
            refused.is_err() || refused.unwrap().is_error == Some(true),
            "a tool out of scope is refused, not only hidden"
        );
        let _ = session.cancel().await;
    });
}

/// `token` with its claims passed through `change`, signed with the site's own
/// key.
fn resigned(token: &str, change: impl Fn(&mut Value)) -> String {
    let payload = token.split('.').nth(1).unwrap();
    let mut claims: Value =
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload).unwrap()).unwrap();
    change(&mut claims);
    jsonwebtoken::encode(
        &jsonwebtoken::Header::new(jsonwebtoken::Algorithm::HS256),
        &claims,
        &jsonwebtoken::EncodingKey::from_secret(JWT_SECRET.as_bytes()),
    )
    .unwrap()
}

#[test]
fn a_token_for_another_audience_is_refused() {
    common::run_test(async {
        let site = site();
        let (_, name) = person(site.app, "oauth_aud", EDITOR).await;
        let client = RawClient::register(site, LOOPBACK).await;
        let tokens = client.tokens(site, &name, ALL_SCOPES, READ).await;

        // The control: signing the same claims again is still a good token, so
        // each refusal below is about the one claim it changes.
        let same = resigned(&tokens.access, |_| {});
        assert_eq!(mcp_status(site, &same).await, StatusCode::OK);

        let refused: [(&str, Value); 5] = [
            ("aud", json!("https://other.example/mcp")),
            ("aud", json!(site.base)),
            ("aud", json!(client.id)),
            ("iss", json!("https://other.example")),
            ("exp", json!(chrono::Utc::now().timestamp() - 5)),
        ];
        for (claim, value) in refused {
            let token = resigned(&tokens.access, |claims| claims[claim] = value.clone());
            assert_eq!(
                mcp_status(site, &token).await,
                StatusCode::UNAUTHORIZED,
                "/mcp with {claim} = {value}"
            );
            let (status, _) = api(site, reqwest::Method::GET, "/api/v1/tools", &token, None).await;
            assert_eq!(
                status,
                StatusCode::UNAUTHORIZED,
                "the API with {claim} = {value}"
            );
        }
        let token = resigned(&tokens.access, |claims| {
            claims.as_object_mut().unwrap().remove("aud");
        });
        assert_eq!(mcp_status(site, &token).await, StatusCode::UNAUTHORIZED);
        assert_eq!(
            mcp_status(site, &tokens.refresh).await,
            StatusCode::UNAUTHORIZED,
            "a refresh token is not an access token"
        );
    });
}

#[test]
fn a_request_for_another_resource_is_refused() {
    common::run_test(async {
        let site = site();
        let (_, name) = person(site.app, "oauth_res", EDITOR).await;
        let client = RawClient::register(site, LOOPBACK).await;
        let mut parameters = client.parameters(site, "content:read");
        parameters.insert("resource", "https://other.example/mcp".to_string());
        let mut browser = Browser::new();
        let page = browser
            .sign_in_at(site, &authorize_url(site, &parameters), &name)
            .await;
        assert_eq!(page.status, StatusCode::BAD_REQUEST);
        assert!(common::form_in(&page.html, "oauth_consent").is_none());

        let screen = browser
            .get(&client.authorize_url(site, "content:read"))
            .await;
        let answered = browser.answer(site, &screen, READ).await;
        let code = query_of(&answered.location.unwrap())["code"].clone();
        let (status, body) = client
            .token(
                site,
                &[
                    ("grant_type", "authorization_code"),
                    ("code", &code),
                    ("client_id", &client.id),
                    ("redirect_uri", LOOPBACK),
                    ("code_verifier", &client.verifier),
                    ("resource", "https://other.example/mcp"),
                ],
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "invalid_target");
    });
}

#[test]
fn only_an_s256_challenge_is_accepted() {
    common::run_test(async {
        let site = site();
        let (_, name) = person(site.app, "oauth_pkce", EDITOR).await;
        let client = RawClient::register(site, LOOPBACK).await;
        let mut browser = Browser::new();
        browser
            .sign_in_at(site, &client.authorize_url(site, "content:read"), &name)
            .await;

        let mut plain = client.parameters(site, "content:read");
        plain.insert("code_challenge_method", "plain".to_string());
        plain.insert("code_challenge", client.verifier.clone());
        // RFC 7636 reads a missing method as `plain`.
        let mut unnamed = client.parameters(site, "content:read");
        unnamed.remove("code_challenge_method");
        let mut none = client.parameters(site, "content:read");
        none.remove("code_challenge_method");
        none.remove("code_challenge");
        for (what, parameters) in [("plain", plain), ("no method", unnamed), ("none", none)] {
            let page = browser.get(&authorize_url(site, &parameters)).await;
            assert_eq!(page.status, StatusCode::BAD_REQUEST, "{what}");
            assert!(page.location.is_none(), "{what}");
            assert!(
                common::form_in(&page.html, "oauth_consent").is_none(),
                "{what}"
            );
        }

        // The verifier is checked at the exchange.
        let screen = browser
            .get(&client.authorize_url(site, "content:read"))
            .await;
        let answered = browser.answer(site, &screen, READ).await;
        let code = query_of(&answered.location.unwrap())["code"].clone();
        let (status, body) = client
            .token(
                site,
                &[
                    ("grant_type", "authorization_code"),
                    ("code", &code),
                    ("client_id", &client.id),
                    ("redirect_uri", LOOPBACK),
                    (
                        "code_verifier",
                        "not-the-verifier-not-the-verifier-not-the-v",
                    ),
                ],
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "invalid_grant");
    });
}

#[test]
fn a_redirect_uri_must_match_the_registered_one() {
    common::run_test(async {
        let site = site();
        let (_, name) = person(site.app, "oauth_redir", EDITOR).await;
        let hosted = RawClient::register(site, HOSTED).await;
        let desktop = RawClient::register(site, LOOPBACK).await;
        let mut browser = Browser::new();
        browser
            .sign_in_at(site, &hosted.authorize_url(site, "content:read"), &name)
            .await;

        let refused = [
            (&hosted, "https://client.example/oauth/callback/"),
            (&hosted, "https://client.example/oauth/callback?next=1"),
            (&hosted, "https://client.example:8443/oauth/callback"),
            (&hosted, "http://client.example/oauth/callback"),
            (&hosted, "https://evil.example/oauth/callback"),
            (
                &hosted,
                "https://client.example.evil.example/oauth/callback",
            ),
            (&desktop, "http://127.0.0.1:33418/other"),
            (&desktop, "http://127.0.0.1.evil.example:33418/callback"),
            (&desktop, "http://127.0.0.1@evil.example:33418/callback"),
            (&desktop, "http://localhost:33418/callback"),
            (&desktop, "https://127.0.0.1:33418/callback"),
        ];
        for (client, uri) in refused {
            let mut parameters = client.parameters(site, "content:read");
            parameters.insert("redirect_uri", uri.to_string());
            let page = browser.get(&authorize_url(site, &parameters)).await;
            assert_eq!(page.status, StatusCode::BAD_REQUEST, "{uri}");
            assert!(page.location.is_none(), "{uri}: nothing is sent there");
        }

        // A desktop client cannot know its port when it registers, so only the
        // port of a loopback address may differ (RFC 8252 section 7.3).
        let mut parameters = desktop.parameters(site, "content:read");
        parameters.insert("redirect_uri", "http://127.0.0.1:50123/callback".into());
        let page = browser.get(&authorize_url(site, &parameters)).await;
        assert_eq!(page.status, StatusCode::OK, "another loopback port");
    });
}

#[test]
fn only_https_and_loopback_redirects_can_be_registered() {
    common::run_test(async {
        let site = site();
        REGISTRATION.hold_shared().await;
        let http = http();
        for uri in [
            "http://client.example/callback",
            "myapp://callback",
            "javascript:alert(1)",
            "https://client.example/callback#part",
            "https://user:pass@client.example/callback",
            "http://127.0.0.1.evil.example/callback",
            "not a url",
        ] {
            let response = http
                .post(site.url("/oauth/register"))
                .json(&json!({"client_name": "x", "redirect_uris": [uri]}))
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{uri}");
            let body: Value = response.json().await.unwrap();
            assert_eq!(body["error"], "invalid_redirect_uri", "{uri}");
        }
        let response = http
            .post(site.url("/oauth/register"))
            .json(&json!({"client_name": "x"}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    });
}

#[test]
fn a_reused_refresh_token_revokes_the_family() {
    common::run_test(async {
        let site = site();
        let (_, name) = person(site.app, "oauth_reuse", EDITOR).await;
        let client = RawClient::register(site, LOOPBACK).await;
        let first = client.tokens(site, &name, ALL_SCOPES, WRITE).await;

        let (status, body) = client.refresh(site, &first.refresh).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let second = tokens_of(&body);
        assert_ne!(second.refresh, first.refresh, "rotated on use");
        assert_eq!(second.scope, "content:write");
        assert_eq!(mcp_status(site, &second.access).await, StatusCode::OK);

        // The first token again: a copy is in someone else's hands, and nobody
        // can tell whose is the client's.
        let (status, body) = client.refresh(site, &first.refresh).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "invalid_grant");
        let (status, body) = client.refresh(site, &second.refresh).await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "the newest token is dead too"
        );
        assert_eq!(body["error"], "invalid_grant");
        for access in [&first.access, &second.access] {
            assert_eq!(
                mcp_status(site, access).await,
                StatusCode::UNAUTHORIZED,
                "and so is every access token of the family"
            );
        }
    });
}

#[test]
fn a_reused_code_is_refused_and_revokes_what_it_gave() {
    common::run_test(async {
        let site = site();
        let (_, name) = person(site.app, "oauth_code", EDITOR).await;
        let client = RawClient::register(site, LOOPBACK).await;
        let mut browser = Browser::new();
        let screen = browser
            .sign_in_at(site, &client.authorize_url(site, "content:read"), &name)
            .await;
        let answered = browser.answer(site, &screen, READ).await;
        let code = query_of(&answered.location.unwrap())["code"].clone();
        let (status, body) = client.exchange(site, &code).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let tokens = tokens_of(&body);
        assert_eq!(mcp_status(site, &tokens.access).await, StatusCode::OK);

        let (status, body) = client.exchange(site, &code).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "invalid_grant");
        assert_eq!(
            mcp_status(site, &tokens.access).await,
            StatusCode::UNAUTHORIZED
        );
    });
}

#[test]
fn an_oauth_token_has_the_same_rights_on_the_json_api() {
    common::run_test(async {
        let site = site();
        let app = site.app;
        let (user, name) = administrator(app, "oauth_api").await;
        let client = RawClient::register(site, LOOPBACK).await;
        let read = client.tokens(site, &name, ALL_SCOPES, READ).await;

        let mcp = session(site, &read.access).await;
        let over_mcp = tool_names(&mcp).await;
        let _ = mcp.cancel().await;
        let (status, body) = api(
            site,
            reqwest::Method::GET,
            "/api/v1/tools",
            &read.access,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let mut over_api: Vec<String> = body["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect();
        over_api.sort();
        assert_eq!(over_api, over_mcp);

        let write = |token: String, title: String| async move {
            api(
                site,
                reqwest::Method::POST,
                "/api/v1/tools/item_create",
                &token,
                Some(new_page(&title)),
            )
            .await
        };
        let (status, _) = write(read.access.clone(), "no".into()).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "out of the consented scope");

        // The widest consent of an administrator still applies nothing itself.
        let full = client.tokens(site, &name, ALL_SCOPES, FULL).await;
        assert_eq!(full.scope, "full");
        let (status, body) = write(full.access.clone(), common::username("oauth api")).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        let rows: Vec<Option<String>> = sqlx::query_scalar(
            "SELECT oauth_client_id FROM tool_invocation \
             WHERE user_id = $1 AND channel = 'api' AND tool = 'item_create'",
        )
        .bind(user)
        .fetch_all(&app.db)
        .await
        .unwrap();
        assert!(!rows.is_empty());
        assert!(
            rows.iter().all(|r| r.as_deref() == Some(&*client.id)),
            "{rows:?}"
        );

        // Nor does it reach a page, a token of its own, or a consent.
        for path in [
            "/admin",
            "/admin/config/oauth",
            "/user/connected-apps",
            "/api/v1/tokens",
            &client.authorize_url(site, "full")[site.base.len()..],
        ] {
            let (status, _) = api(site, reqwest::Method::GET, path, &full.access, None).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "GET {path}");
        }
        let (status, _) = api(
            site,
            reqwest::Method::POST,
            "/api/v1/tokens",
            &full.access,
            Some(json!({"name": "x", "scopes": ["full"], "expires_in_days": 30})),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "no lasting credential");
    });
}

#[test]
fn a_blocked_person_s_token_stops_working() {
    common::run_test(async {
        let site = site();
        let (user, name) = person(site.app, "oauth_block", EDITOR).await;
        let client = RawClient::register(site, LOOPBACK).await;
        let tokens = client.tokens(site, &name, ALL_SCOPES, READ).await;
        assert_eq!(mcp_status(site, &tokens.access).await, StatusCode::OK);
        sqlx::query("UPDATE users SET status = 0 WHERE id = $1")
            .bind(user)
            .execute(&site.app.db)
            .await
            .unwrap();
        site.app.state.users().invalidate(user);
        assert_eq!(
            mcp_status(site, &tokens.access).await,
            StatusCode::UNAUTHORIZED
        );
        let (status, body) = client.refresh(site, &tokens.refresh).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "invalid_grant");
    });
}

#[test]
fn revoking_a_consent_fails_the_next_call() {
    common::run_test(async {
        let site = site();
        let (_, name) = person(site.app, "oauth_revoke", EDITOR).await;
        let client = RawClient::register(site, LOOPBACK).await;
        let tokens = client.tokens(site, &name, ALL_SCOPES, WRITE).await;
        let mcp = session(site, &tokens.access).await;
        assert!(!tool_names(&mcp).await.is_empty());

        let mut browser = Browser::new();
        let list = browser
            .sign_in_at(site, &site.url("/user/connected-apps"), &name)
            .await;
        assert_eq!(list.status, StatusCode::OK, "{}", list.html);
        assert!(list.html.contains("Raw Client"));
        let consent = common::input_value_in(&list.html, "id").expect("the consent's id");
        let body = format!(
            "{}&id={consent}",
            common::form_fields(&list.html, "oauth_consent_revoke")
        );
        let revoked = browser.post(&site.url("/user/connected-apps"), body).await;
        assert!(revoked.status.is_redirection(), "{}", revoked.html);

        assert!(
            mcp.list_all_tools().await.is_err(),
            "the open session's next call fails"
        );
        let _ = mcp.cancel().await;
        assert_eq!(
            mcp_status(site, &tokens.access).await,
            StatusCode::UNAUTHORIZED
        );
        let (status, _) = client.refresh(site, &tokens.refresh).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let list = browser.get(&site.url("/user/connected-apps")).await;
        assert!(!list.html.contains("Raw Client"));
    });
}

#[test]
fn a_person_can_say_no_and_full_needs_a_second_yes() {
    common::run_test(async {
        let site = site();
        let (_, name) = person(site.app, "oauth_no", EDITOR).await;
        let client = RawClient::register(site, LOOPBACK).await;
        let mut browser = Browser::new();
        let url = client.authorize_url(site, ALL_SCOPES);
        let screen = browser.sign_in_at(site, &url, &name).await;
        let asked_again = browser.answer(site, &screen, "scope=full&allow=1").await;
        assert!(
            asked_again.location.is_none(),
            "full without its box grants nothing"
        );
        assert!(common::form_in(&asked_again.html, "oauth_consent").is_some());

        // A scope nobody asked for cannot be granted by editing the form.
        let narrow = browser
            .get(&client.authorize_url(site, "content:read"))
            .await;
        let widened = browser.answer(site, &narrow, FULL).await;
        assert!(widened.location.is_none(), "{:?}", widened.location);

        let screen = browser.get(&url).await;
        let denied = browser
            .answer(site, &screen, "scope=content%3Aread&deny=1")
            .await;
        let query = query_of(&denied.location.expect("back to the client"));
        assert_eq!(query["error"], "access_denied");
        assert_eq!(query["state"], "the-state");
        assert_eq!(query["iss"], site.base);
        assert!(!query.contains_key("code"));

        // Without the form's own token there is no consent.
        let forged = browser
            .post(&site.url("/oauth/authorize"), READ.to_string())
            .await;
        assert!(forged.location.is_none(), "{:?}", forged.location);
    });
}

#[test]
fn a_consent_is_remembered_for_a_hosted_client_and_its_scope() {
    common::run_test(async {
        let site = site();
        let (_, name) = person(site.app, "oauth_again", EDITOR).await;
        let hosted = RawClient::register(site, HOSTED).await;
        let mut browser = Browser::new();
        let url = hosted.authorize_url(site, "content:write");
        let screen = browser.sign_in_at(site, &url, &name).await;
        browser.answer(site, &screen, READ).await;

        // Asked again, the site answers for the person, with what they chose.
        let again = browser.get(&url).await;
        let location = again.location.expect("no second question");
        let (status, body) = hosted.exchange(site, &query_of(&location)["code"]).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["scope"], "content:read");

        // Wanting more is a new question.
        let wider = browser.get(&hosted.authorize_url(site, "full")).await;
        assert!(wider.location.is_none());
        assert!(common::form_in(&wider.html, "oauth_consent").is_some());

        // Any program on the machine can listen on a loopback port, so a
        // desktop client is always confirmed by the person.
        let desktop = RawClient::register(site, LOOPBACK).await;
        let url = desktop.authorize_url(site, "content:read");
        let screen = browser.get(&url).await;
        browser.answer(site, &screen, READ).await;
        let again = browser.get(&url).await;
        assert!(again.location.is_none());
        assert!(common::form_in(&again.html, "oauth_consent").is_some());
    });
}

#[test]
fn an_administrator_sees_a_self_registered_client_and_revokes_it() {
    common::run_test(async {
        let site = site();
        let (_, admin) = administrator(site.app, "oauth_admin").await;
        let (_, name) = person(site.app, "oauth_user", EDITOR).await;
        let client = RawClient::register(site, HOSTED).await;
        let tokens = client.tokens(site, &name, ALL_SCOPES, READ).await;

        let mut browser = Browser::new();
        let list = browser
            .sign_in_at(
                site,
                &site.url(&format!("/admin/config/oauth?q={}", client.id)),
                &admin,
            )
            .await;
        assert_eq!(list.status, StatusCode::OK, "{}", list.html);
        let row: Uuid =
            sqlx::query_scalar("SELECT id FROM oauth_registered_client WHERE client_id = $1")
                .bind(&client.id)
                .fetch_one(&site.app.db)
                .await
                .unwrap();
        let shown = list
            .html
            .split("<tr")
            .find(|r| r.contains(&row.to_string()))
            .expect("the client's row");
        assert!(shown.contains("Raw Client"), "{shown}");
        assert!(shown.contains("client.example"), "{shown}");
        assert!(shown.contains("Registered itself"), "{shown}");

        let revoke = site.url(&format!("/admin/config/oauth/{row}/revoke"));
        let confirm = browser.get(&revoke).await;
        let fields = common::form_fields(&confirm.html, "oauth_client_revoke_form");
        let revoked = browser.post(&revoke, fields).await;
        assert!(revoked.status.is_redirection(), "{}", revoked.html);

        assert_eq!(
            mcp_status(site, &tokens.access).await,
            StatusCode::UNAUTHORIZED
        );
        let (status, _) = client.refresh(site, &tokens.refresh).await;
        assert!(status.is_client_error(), "{status}");
        let page = browser
            .get(&client.authorize_url(site, "content:read"))
            .await;
        assert_eq!(page.status, StatusCode::BAD_REQUEST, "it cannot ask again");

        // The list is for whoever holds its permission.
        let mut other = Browser::new();
        let refused = other
            .sign_in_at(site, &site.url("/admin/config/oauth"), &name)
            .await;
        assert_eq!(refused.status, StatusCode::FORBIDDEN);
    });
}

#[test]
fn registration_is_refused_when_the_setting_is_off() {
    common::run_test(async {
        let site = site();
        REGISTRATION.hold().await;
        let key = "oauth_client_registration";
        let before = SiteConfig::get(&site.app.db, key).await.unwrap();
        common::defer_cleanup(move || async move {
            let _ = match before {
                Some(value) => SiteConfig::set(&site.app.db, key, value).await,
                None => SiteConfig::delete(&site.app.db, key).await.map(|_| ()),
            };
        });
        let client = RawClient::register(site, HOSTED).await;
        let (_, admin) = administrator(site.app, "oauth_off").await;
        let mut browser = Browser::new();
        let list = browser
            .sign_in_at(site, &site.url("/admin/config/oauth"), &admin)
            .await;
        let fields = common::form_fields(&list.html, "oauth_registration_form");
        // An unticked box sends nothing.
        let saved = browser
            .post(&site.url("/admin/config/oauth/registration"), fields)
            .await;
        assert!(saved.status.is_redirection(), "{}", saved.html);

        let response = http()
            .post(site.url("/oauth/register"))
            .json(&json!({"client_name": "late", "redirect_uris": [HOSTED]}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let server = json_at(site, "/.well-known/oauth-authorization-server").await;
        assert!(server.get("registration_endpoint").is_none(), "{server}");
        assert_ne!(server["client_id_metadata_document_supported"], true);

        // A client that is already registered goes on working.
        let page = browser
            .get(&client.authorize_url(site, "content:read"))
            .await;
        assert_eq!(page.status, StatusCode::OK, "{}", page.html);
    });
}

#[test]
fn a_client_is_known_by_its_metadata_document() {
    common::run_test(async {
        let site = site();
        REGISTRATION.hold_shared().await;
        let (_, name) = person(site.app, "oauth_cimd", EDITOR).await;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let host = format!("http://{}", listener.local_addr().unwrap());
        let documents = {
            let host = host.clone();
            axum::Router::new().fallback(move |uri: axum::http::Uri| {
                let host = host.clone();
                async move {
                    let own = format!("{host}{}", uri.path());
                    axum::Json(match uri.path() {
                        "/good.json" => json!({
                            "client_id": own,
                            "client_name": "Document Client",
                            "redirect_uris": [HOSTED],
                            "token_endpoint_auth_methods_supported": ["none", "private_key_jwt"],
                        }),
                        _ => json!({
                            "client_id": "https://someone.example/else.json",
                            "client_name": "Pretender",
                            "redirect_uris": [HOSTED],
                        }),
                    })
                }
            })
        };
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, documents).await;
        });
        let client_at = |path: &str| RawClient {
            http: http(),
            id: format!("{host}{path}"),
            redirect_uri: HOSTED.to_string(),
            verifier: "a-verifier-of-forty-three-characters-or-more-x".to_string(),
        };
        let good = client_at("/good.json");
        let pretender = client_at("/other.json");
        let unreachable = client_at("/fenced.json");
        for client in [&good, &pretender, &unreachable] {
            own_client(site.app, &client.id);
        }
        trovato_kernel::host::allow_loopback_http_for_tests(&good.id);
        trovato_kernel::host::allow_loopback_http_for_tests(&pretender.id);

        let mut browser = Browser::new();
        let screen = browser
            .sign_in_at(site, &good.authorize_url(site, "content:read"), &name)
            .await;
        assert_eq!(screen.status, StatusCode::OK, "{}", screen.html);
        assert!(screen.html.contains("Document Client"));
        let answered = browser.answer(site, &screen, READ).await;
        let code = query_of(&answered.location.unwrap())["code"].clone();
        let (status, body) = good.exchange(site, &code).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            mcp_status(site, &tokens_of(&body).access).await,
            StatusCode::OK
        );

        for (what, client) in [
            ("a document naming another client", &pretender),
            ("an address behind the outbound fence", &unreachable),
        ] {
            let page = browser
                .get(&client.authorize_url(site, "content:read"))
                .await;
            assert_eq!(page.status, StatusCode::BAD_REQUEST, "{what}");
            assert!(page.location.is_none(), "{what}");
        }
        server.abort();
    });
}

#[test]
fn a_client_can_revoke_its_own_token() {
    common::run_test(async {
        let site = site();
        let (_, name) = person(site.app, "oauth_giveup", EDITOR).await;
        let client = RawClient::register(site, LOOPBACK).await;
        let tokens = client.tokens(site, &name, ALL_SCOPES, READ).await;
        let response = client
            .http
            .post(site.url("/oauth/revoke"))
            .form(&[("token", &tokens.refresh), ("client_id", &client.id)])
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            mcp_status(site, &tokens.access).await,
            StatusCode::UNAUTHORIZED
        );
    });
}

const BOTH_GRANTS: [&str; 2] = ["authorization_code", "refresh_token"];

#[test]
fn a_configured_client_proves_itself_every_time() {
    common::run_test(async {
        let site = site();
        let (_, name) = person(site.app, "oauth_conf", EDITOR).await;
        let client = Configured::new(site, HOSTED, json!(BOTH_GRANTS), json!([])).await;
        let mut browser = signed_in(site, &name).await;
        let parameters = client.raw.parameters(site, "content:read");
        let code = client.raw.code(site, &mut browser, &parameters, READ).await;
        for wrong in ["", "wrong"] {
            let (status, body) = client.exchange(site, &code, wrong).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
            assert_eq!(body["error"], "invalid_client");
        }
        let (status, body) = client.exchange(site, &code, &client.secret).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let tokens = tokens_of(&body);
        assert_eq!(mcp_status(site, &tokens.access).await, StatusCode::OK);
        let (status, body) = client.refresh(site, &tokens.refresh, "wrong").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body["error"], "invalid_client");
        let (status, body) = client.refresh(site, &tokens.refresh, &client.secret).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    });
}

#[test]
fn a_configured_client_uses_only_the_grants_it_was_given() {
    common::run_test(async {
        let site = site();
        let (_, name) = person(site.app, "oauth_grants", EDITOR).await;
        let client = Configured::new(site, HOSTED, json!(BOTH_GRANTS), json!([])).await;
        let mut browser = signed_in(site, &name).await;
        let parameters = client.raw.parameters(site, "content:read");
        let code = client.raw.code(site, &mut browser, &parameters, READ).await;
        let (status, body) = client.exchange(site, &code, &client.secret).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let tokens = tokens_of(&body);
        let code = client.raw.code(site, &mut browser, &parameters, READ).await;

        // No grant listed, and a list that is not one, are no grant at all.
        for grants in [json!([]), json!({"any": true}), json!("authorization_code")] {
            client.set_grants(site, grants.clone()).await;
            let asked = browser.get(&authorize_url(site, &parameters)).await;
            let answer = query_of(&asked.location.expect("the client is told"));
            assert_eq!(answer["error"], "unauthorized_client", "{grants}");
            for (status, body) in [
                client.exchange(site, &code, &client.secret).await,
                client.refresh(site, &tokens.refresh, &client.secret).await,
            ] {
                assert_eq!(status, StatusCode::BAD_REQUEST, "{grants}");
                assert_eq!(body["error"], "unauthorized_client", "{grants}");
            }
        }
        client.set_grants(site, json!(["authorization_code"])).await;
        let (_, body) = client.refresh(site, &tokens.refresh, &client.secret).await;
        assert_eq!(body["error"], "unauthorized_client");
        let (status, body) = client.exchange(site, &code, &client.secret).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    });
}

#[test]
fn taking_a_scope_from_a_configured_client_takes_it_from_its_tokens() {
    common::run_test(async {
        let site = site();
        let (_, name) = person(site.app, "oauth_narrow", EDITOR).await;
        let client = Configured::new(
            site,
            HOSTED,
            json!(BOTH_GRANTS),
            json!(["content:read", "content:write"]),
        )
        .await;
        let mut browser = signed_in(site, &name).await;
        let parameters = client.raw.parameters(site, ALL_SCOPES);
        let screen = browser.get(&authorize_url(site, &parameters)).await;
        assert!(!screen.html.contains(r#"value="full""#), "{}", screen.html);
        let code = client
            .raw
            .code(site, &mut browser, &parameters, WRITE)
            .await;
        let unused = client
            .raw
            .code(site, &mut browser, &parameters, WRITE)
            .await;
        let (status, body) = client.exchange(site, &code, &client.secret).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let tokens = tokens_of(&body);
        assert_eq!(tokens.scope, "content:write");
        assert_eq!(propose(site, &tokens.access).await, StatusCode::ACCEPTED);

        client.set_scopes(site, json!(["content:read"])).await;
        assert_eq!(
            propose(site, &tokens.access).await,
            StatusCode::FORBIDDEN,
            "a token already out loses the scope"
        );
        assert_eq!(mcp_status(site, &tokens.access).await, StatusCode::OK);
        let (status, body) = client.exchange(site, &unused, &client.secret).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["scope"], "content:read", "a code already out too");
        let (status, body) = client.refresh(site, &tokens.refresh, &client.secret).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let narrowed = tokens_of(&body);
        assert_eq!(narrowed.scope, "content:read", "and what replaces it");

        // A list that is not one allows nothing.
        client.set_scopes(site, json!({"any": true})).await;
        assert_eq!(
            mcp_status(site, &narrowed.access).await,
            StatusCode::UNAUTHORIZED
        );
        let (_, body) = client
            .refresh(site, &narrowed.refresh, &client.secret)
            .await;
        assert_eq!(body["error"], "invalid_grant");
    });
}

#[test]
fn nothing_is_sent_to_a_configured_address_that_is_not_acceptable() {
    common::run_test(async {
        let site = site();
        let (_, name) = person(site.app, "oauth_plain", EDITOR).await;
        let mut browser = signed_in(site, &name).await;
        let plain = "http://client.example/callback";
        let client = Configured::new(site, plain, json!(BOTH_GRANTS), json!([])).await;
        let mut unnamed = client.raw.parameters(site, "content:read");
        unnamed.remove("redirect_uri");
        let mut mistaken = unnamed.clone();
        mistaken.insert("response_type", "token".to_string());
        for parameters in [unnamed, mistaken, client.raw.parameters(site, "full")] {
            let page = browser.get(&authorize_url(site, &parameters)).await;
            assert_eq!(page.status, StatusCode::BAD_REQUEST, "{parameters:?}");
            assert!(page.location.is_none(), "{:?}", page.location);
        }
    });
}

#[test]
fn a_token_issued_for_less_never_becomes_more() {
    common::run_test(async {
        let site = site();
        let (_, name) = person(site.app, "oauth_widen", EDITOR).await;
        let client = RawClient::register(site, LOOPBACK).await;
        let first = client.tokens(site, &name, ALL_SCOPES, FULL).await;
        let mut browser = signed_in(site, &name).await;
        let parameters = client.parameters(site, ALL_SCOPES);
        client.code(site, &mut browser, &parameters, READ).await;
        let (status, body) = client.refresh(site, &first.refresh).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let reading = tokens_of(&body);
        assert_eq!(reading.scope, "content:read");
        client.code(site, &mut browser, &parameters, FULL).await;
        assert_eq!(propose(site, &reading.access).await, StatusCode::FORBIDDEN);
        let (_, body) = client.refresh(site, &reading.refresh).await;
        assert_eq!(body["scope"], "content:read");
    });
}

#[test]
fn a_code_is_known_to_be_used_from_the_moment_it_is_taken() {
    common::run_test(async {
        let site = site();
        let (user, name) = person(site.app, "oauth_race", EDITOR).await;
        let client = RawClient::register(site, HOSTED).await;
        let mut browser = signed_in(site, &name).await;
        let parameters = client.parameters(site, "content:read");
        let mut redis = site
            .app
            .state
            .redis()
            .get_multiplexed_async_connection()
            .await
            .unwrap();

        // An exchange that is refused after it took the code: whoever comes
        // second finds the code used, however far the first one got.
        let code = client.code(site, &mut browser, &parameters, READ).await;
        let mut stranger = client.verifier.clone();
        stranger.replace_range(..1, "~");
        let (status, _) = client
            .token(
                site,
                &[
                    ("grant_type", "authorization_code"),
                    ("code", &code),
                    ("client_id", &client.id),
                    ("code_verifier", &stranger),
                ],
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let used = format!("oauth:used:{code}");
        let family: Option<String> = redis::cmd("GET")
            .arg(&used)
            .query_async(&mut redis)
            .await
            .unwrap();
        assert!(family.is_some(), "taken and not remembered");

        // Two exchanges at once: the first is held where it stores its sign in
        // while the second one comes.
        let code = client.code(site, &mut browser, &parameters, READ).await;
        let used = format!("oauth:used:{code}");
        let mut hold = site.app.db.begin().await.unwrap();
        sqlx::query("SELECT id FROM oauth_consent WHERE user_id = $1 FOR UPDATE")
            .bind(user)
            .execute(&mut *hold)
            .await
            .unwrap();
        let second = async {
            loop {
                let family: Option<String> = redis::cmd("GET")
                    .arg(&used)
                    .query_async(&mut redis)
                    .await
                    .unwrap();
                if family.is_some() {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            let answer = client.exchange(site, &code).await;
            hold.rollback().await.unwrap();
            answer
        };
        let (first, second) = tokio::join!(client.exchange(site, &code), second);
        for (status, body) in [first, second] {
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
            assert_eq!(body["error"], "invalid_grant");
        }
        let left: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM oauth_token_family f \
             JOIN oauth_consent c ON c.id = f.consent_id WHERE c.user_id = $1",
        )
        .bind(user)
        .fetch_one(&site.app.db)
        .await
        .unwrap();
        assert_eq!(left, 0, "no sign in came of it");
    });
}

#[test]
fn a_verifier_is_one_rfc_7636_allows() {
    common::run_test(async {
        let site = site();
        let (_, name) = person(site.app, "oauth_verifier", EDITOR).await;
        let mut client = RawClient::register(site, HOSTED).await;
        let mut browser = signed_in(site, &name).await;
        for (verifier, good) in [
            ("a".repeat(42), false),
            ("a".repeat(129), false),
            (format!("{} ", "a".repeat(43)), false),
            (format!("{}é", "a".repeat(43)), false),
            ("a".repeat(43), true),
            (format!("{}-._~", "Z9".repeat(62)), true),
        ] {
            // The challenge matches every time: only the verifier's own shape
            // is wrong.
            client.verifier = verifier;
            let parameters = client.parameters(site, "content:read");
            let code = client.code(site, &mut browser, &parameters, READ).await;
            let (status, body) = client.exchange(site, &code).await;
            if good {
                assert_eq!(status, StatusCode::OK, "{} {body}", client.verifier);
            } else {
                assert_eq!(status, StatusCode::BAD_REQUEST, "{}", client.verifier);
                assert_eq!(body["error"], "invalid_request");
            }
        }
    });
}

#[test]
fn a_redirect_repeated_at_the_exchange_is_the_one_the_code_went_to() {
    common::run_test(async {
        let site = site();
        let (_, name) = person(site.app, "oauth_repeat", EDITOR).await;
        let mut client = RawClient::register(site, HOSTED).await;
        let mut browser = signed_in(site, &name).await;
        let mut parameters = client.parameters(site, "content:read");
        // Its only address: the client need not name it.
        parameters.remove("redirect_uri");
        for (repeated, good) in [
            ("https://evil.example/oauth/callback", false),
            (HOSTED, true),
            ("", true),
        ] {
            let code = client.code(site, &mut browser, &parameters, READ).await;
            client.redirect_uri = repeated.to_string();
            let (status, body) = client.exchange(site, &code).await;
            if good {
                assert_eq!(status, StatusCode::OK, "{repeated:?} {body}");
            } else {
                assert_eq!(status, StatusCode::BAD_REQUEST, "{repeated:?}");
                assert_eq!(body["error"], "invalid_grant");
            }
        }
    });
}

#[test]
fn a_person_can_make_the_site_read_only_so_many_documents() {
    common::run_test(async {
        let site = site();
        REGISTRATION.hold_shared().await;
        let (_, name) = person(site.app, "oauth_docs", EDITOR).await;
        let known = RawClient::register(site, HOSTED).await;
        let mut browser = signed_in(site, &name).await;
        let mut parameters = known.parameters(site, "content:read");
        let mut refused = None;
        for n in 0..=20 {
            // Behind the outbound fence, so nothing is really asked.
            let id = format!("https://127.0.0.1/{n}.json");
            parameters.insert("client_id", id);
            let page = browser.get(&authorize_url(site, &parameters)).await;
            if page.status != StatusCode::BAD_REQUEST {
                refused = Some((n, page.status));
                break;
            }
        }
        assert_eq!(refused, Some((20, StatusCode::TOO_MANY_REQUESTS)));
        // An app the site knows without asking anyone still works.
        let page = browser
            .get(&known.authorize_url(site, "content:read"))
            .await;
        assert_eq!(page.status, StatusCode::OK, "{}", page.html);
    });
}

#[test]
fn an_administrator_can_find_every_client_that_introduced_itself() {
    common::run_test(async {
        let site = site();
        let (_, admin) = administrator(site.app, "oauth_pages").await;
        let name = common::username("crowd");
        let owned = name.clone();
        common::defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM oauth_registered_client WHERE name = $1")
                .bind(owned)
                .execute(&site.app.db)
                .await;
        });
        // One client, then more than a page of others used after it.
        sqlx::query(
            "INSERT INTO oauth_registered_client \
               (id, tenant_id, client_id, kind, name, redirect_uris, created, last_used) \
             SELECT gen_random_uuid(), $1, $2 || '-' || n || '-', 'dynamic', $2, $3, \
                    $4 + n, $4 + n FROM generate_series(1, 51) n",
        )
        .bind(trovato_kernel::models::tenant::DEFAULT_TENANT_ID)
        .bind(&name)
        .bind(json!([HOSTED]))
        // Ten days ago, so that none of them comes before another test's client.
        .bind(chrono::Utc::now().timestamp() - 10 * 86_400)
        .execute(&site.app.db)
        .await
        .unwrap();
        let oldest: Uuid =
            sqlx::query_scalar("SELECT id FROM oauth_registered_client WHERE client_id = $1")
                .bind(format!("{name}-1-"))
                .fetch_one(&site.app.db)
                .await
                .unwrap();
        let revoke = format!("/admin/config/oauth/{oldest}/revoke");
        let mut browser = Browser::new();
        let list = format!("/admin/config/oauth?q={name}");
        let first = browser.sign_in_at(site, &site.url(&list), &admin).await;
        assert_eq!(first.status, StatusCode::OK, "{}", first.html);
        assert!(!first.html.contains(&revoke), "fifty newer ones come first");
        assert!(first.html.contains("page=2"), "{}", first.html);
        let second = browser.get(&site.url(&format!("{list}&page=2"))).await;
        assert!(second.html.contains(&revoke), "{}", second.html);
        // And by its client id.
        let found = browser
            .get(&site.url(&format!("/admin/config/oauth?q={name}-1-")))
            .await;
        assert!(found.html.contains(&revoke), "{}", found.html);
    });
}
