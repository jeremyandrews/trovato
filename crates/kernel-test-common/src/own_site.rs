//! A hosted site of one test's own, for a test that counts what a page costs.
//!
//! A count taken on the network depends on what every other target running on
//! the database does at the time, in two ways (B575bf):
//!
//! - A page of the network draws the active tiles placed on it whose
//!   visibility rules let it, and a test in another target can place one
//!   between two measured renders: an unrelated `gather_query` tile adds its
//!   three statements to every render.
//!   Tiles, gathers and items belong to the site they were made on, so a page
//!   of a site only this test knows reads only this test's tiles.
//! - Any process's cache generation bump clears that kind in every app that
//!   watches the shared Redis, and a count then pays for the refill: a role
//!   granted to some user in another target clears every server's permission
//!   cache. [`host_app`] watches a Redis database nothing bumps in, so only
//!   its own process's writes clear its caches.
//!
//! [`host_app`] is one `host` mode app per test binary, on the shared runtime;
//! [`own_site`] makes a site on it, removed with everything left on it when
//! the test ends. Make the page's rows inside [`OwnSite::within`] and request
//! it with [`OwnSite::get`]. Caches that live in the process rather than in
//! an app (the config menus) are cleared by any app's watcher; a count empties
//! every cache with `clear_local_caches` before the request it counts.

use std::sync::OnceLock;

use axum::body::Body;
use axum::http::{Request, header};
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::services::tenant_service;
use trovato_kernel::tenant_scope::{self, Scope};
use uuid::Uuid;

use crate::{TestApp, defer_cleanup};

/// The domain the sites of [`own_site`] are made under.
const BASE_DOMAIN: &str = "own-site.invalid";

/// The network host of [`host_app`].
pub const NETWORK_HOST: &str = "network.own-site.invalid";

/// The Redis database [`host_app`] keeps its sessions in and reads its cache
/// generations from. Nothing bumps a generation there: every write in the
/// process bumps those of the shared Redis, which [`host_app`] makes the
/// process's choice before it is built. `token_scopes_test`'s quiet server
/// reads this one for the same reason, and so does an app given [`quiet_redis_url`].
/// Kept for these readers alone
/// (`scripts/test-all.sh` lists who has each database): no lane uses it, and
/// `zz_operator_cli_test`, which empties the databases it claims and runs
/// `trovato cache clear` against them, claims only 6 to 9.
pub const QUIET_REDIS_DB: u32 = 10;

static APP: OnceLock<TestApp> = OnceLock::new();

/// The address of the quiet Redis ([`QUIET_REDIS_DB`]), for an app that hears no cache
/// generation bump: none of another process, and none of this one's, which go to the
/// shared Redis from here on.
///
/// # Panics
///
/// Panics if `REDIS_URL` is no Redis address.
pub fn quiet_redis_url() -> String {
    // The first state built in a process chooses where every bump of the process
    // goes. The shared Redis, before an app is built: a bump sent to the quiet
    // database would reach a second copy of a target's own app.
    let shared = redis::Client::open(trovato_test_utils::env::redis_url())
        .expect("REDIS_URL is a Redis URL");
    trovato_kernel::cache::generation::init(&shared);
    crate::perf::perf_redis_url(QUIET_REDIS_DB)
}

/// The `host` mode app every [`own_site`] in this binary is served by, built
/// on first use on the shared runtime. It hears no other process's cache
/// generation bump, and no write of this process but its own clears its
/// caches.
///
/// # Panics
///
/// Panics if the app cannot be built.
pub fn host_app() -> &'static TestApp {
    APP.get_or_init(|| {
        let quiet = quiet_redis_url();
        let handle = crate::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(TestApp::with_config(|config| {
                config.redis_url = quiet;
                // So a site can be given an AI provider key.
                config.encryption_key = Some(trovato_kernel::config::EncryptionKey::from([7; 32]));
                config.runtime.tenant_resolution = TenantResolution::Host;
                config.runtime.network_host = Some(NETWORK_HOST.to_string());
                config.runtime.base_domain = Some(BASE_DOMAIN.to_string());
                config.site_url = format!("https://{NETWORK_HOST}");
                config.runtime.site_url = format!("https://{NETWORK_HOST}");
            }))
        })
        .join()
        .expect("own site app init thread panicked")
    })
}

/// A site of one test's own on [`host_app`].
pub struct OwnSite {
    /// The site's tenant id.
    pub tenant: Uuid,
    /// The site's host, which [`Self::get`] requests its pages on.
    pub host: String,
}

/// The tables holding a site's rows that do not go with its `tenant` row,
/// emptied of the site's rows around it, children first.
pub const SITE_ROWS: &[&str] = &[
    "DELETE FROM tool_invocation WHERE user_id IN (SELECT id FROM users WHERE tenant_id = $1)",
    "DELETE FROM tool_proposal WHERE user_id IN (SELECT id FROM users WHERE tenant_id = $1)",
    "DELETE FROM security_audit_log WHERE actor_id IN (SELECT id FROM users WHERE tenant_id = $1)",
    crate::tiles::REMOVE_OF_SITE,
    crate::menu_links::REMOVE_OF_SITE,
    "DELETE FROM url_alias WHERE tenant_id = $1",
    "DELETE FROM comment WHERE tenant_id = $1",
    "DELETE FROM item WHERE tenant_id = $1",
    "DELETE FROM file_managed WHERE tenant_id = $1",
    "DELETE FROM config_revision WHERE tenant_id = $1",
    "DELETE FROM site_config WHERE tenant_id = $1",
    "DELETE FROM category_tag WHERE tenant_id = $1",
    "DELETE FROM category WHERE tenant_id = $1",
    "DELETE FROM site_text_format WHERE tenant_id = $1",
    "DELETE FROM user_tenant_role WHERE tenant_id = $1",
    "DELETE FROM user_tenant WHERE tenant_id = $1",
    "DELETE FROM users WHERE tenant_id = $1",
    "DELETE FROM roles WHERE tenant_id = $1",
    "DELETE FROM tenant WHERE id = $1",
    // The redirects the `canonical_url` of a gather adds on the site, whenever a test
    // has the gathers read again; deleting the gather leaves them. After the site, as
    // none is added once it is gone. No table when the redirects plugin is not
    // installed.
    "DELETE FROM redirect WHERE tenant_id = $1",
];

/// A new site on [`host_app`], named after `label`, removed with every row
/// left on it when the test ends. Register it before anything made on it, so
/// that its removal runs after theirs.
///
/// # Panics
///
/// Panics if the site cannot be made or routed.
pub async fn own_site(label: &str) -> OwnSite {
    let app = host_app();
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
    .expect("create a site of the test's own");
    let tenant = created.tenant.id;
    crate::owner_role_without_second_factor(&app.db, tenant).await;
    let db = app.db.clone();
    defer_cleanup(move || async move {
        for sql in SITE_ROWS {
            let _ = sqlx::query(*sql).bind(tenant).execute(&db).await;
        }
        trovato_kernel::cache::generation::bump(
            trovato_kernel::cache::generation::CacheKind::TenantDomains,
        );
        // What the site's requests cached in the quiet database (a sitemap's
        // boundary list, kept for an hour): every key of a site starts
        // `t:{tenant}:`, and the site was this test's alone.
        crate::forget_cached_keys(
            &crate::perf::perf_redis_url(QUIET_REDIS_DB),
            &format!("t:{tenant}:*"),
        )
        .await;
    });
    app.state
        .tenant_domains()
        .reload_from_db(&app.db)
        .await
        .expect("route the new site");
    OwnSite {
        tenant,
        host: created
            .primary_domain
            .expect("a new site has a primary domain"),
    }
}

impl OwnSite {
    /// The scope a request on [`Self::host`] runs in.
    pub fn scope(&self) -> Scope {
        Scope {
            tenant: self.tenant,
            network_host: false,
        }
    }

    /// Run `work` on this site, as a request on its host would: whatever it
    /// makes is the site's.
    pub async fn within<F: std::future::Future>(&self, work: F) -> F::Output {
        // Boxed: a page's setup is a deep future, and a debug build runs it on
        // the test thread's stack.
        tenant_scope::scope(self.scope(), Box::pin(work)).await
    }

    /// A GET of `path` on this site's host.
    ///
    /// # Panics
    ///
    /// Panics if `path` is not a valid request path.
    pub fn get(&self, path: &str) -> Request<Body> {
        Request::get(path)
            .header(header::HOST, &self.host)
            .body(Body::empty())
            .expect("a GET request")
    }
}
