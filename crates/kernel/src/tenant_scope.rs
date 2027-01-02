//! The site a request is scoped to, in `host` resolution mode (hosted
//! tenancy part 2, `docs/design/hosted-tenancy.md`).
//!
//! [`crate::middleware::tenant::resolve_tenant`] runs every `host` mode
//! request inside [`scope`], so the item, revision, comment and category
//! models read the request's site from here instead of taking it as an
//! argument through every one of their few hundred callers (and through the
//! frozen plugin API). Reads filter by it; writes store it.
//!
//! Outside a `host` mode request there is no scope at all: [`tenant`] is
//! `None`, no read filters by tenant, and a write stores
//! [`DEFAULT_TENANT_ID`], exactly what the column default stored before. That
//! covers a single site install (the `default` and `header` modes) and code
//! with no request (CLI, cron, import, a task spawned off a request), which
//! keeps the default tenant until a later part gives jobs a tenant.

use std::future::Future;

use uuid::Uuid;

use crate::models::tenant::DEFAULT_TENANT_ID;

pub mod inventory;

/// The site a request was resolved to, and whether it arrived on the
/// configured network host rather than on a site's own host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scope {
    /// The resolved tenant: a site, or [`DEFAULT_TENANT_ID`] on the network
    /// host.
    pub tenant: Uuid,
    /// `true` on the configured network host (and on the exempt probe
    /// paths), the only place a network wide gather answers.
    pub network_host: bool,
}

tokio::task_local! {
    static SCOPE: Scope;
}

/// Run `future` scoped to `scope`.
pub async fn scope<F: Future>(scope: Scope, future: F) -> F::Output {
    SCOPE.scope(scope, future).await
}

/// The current request's scope, `None` outside a `host` mode request.
pub fn current() -> Option<Scope> {
    SCOPE.try_with(|scope| *scope).ok()
}

/// The tenant reads are filtered to, `None` when nothing is filtered.
pub fn tenant() -> Option<Uuid> {
    current().map(|scope| scope.tenant)
}

/// The tenant a write stores: the request's site, or the default tenant.
pub fn write_tenant() -> Uuid {
    tenant().unwrap_or(DEFAULT_TENANT_ID)
}

/// The tenant a background job enqueued now carries (hosted tenancy part 4):
/// the request's site, or `None` (network wide) outside a scope and on the
/// network host, which is what every job carried before.
pub fn job_tenant() -> Option<Uuid> {
    tenant().filter(|tenant| *tenant != DEFAULT_TENANT_ID)
}

/// Run a background job's `future` on the site it was enqueued from: inside
/// that site's scope, as a request on the site's own host runs, so every read
/// and write the job makes is the site's. A network wide job (`None`) runs
/// with no scope, as every job ran before.
pub async fn for_job<F: Future>(tenant: Option<Uuid>, future: F) -> F::Output {
    match tenant {
        Some(tenant) => {
            scope(
                Scope {
                    tenant,
                    network_host: false,
                },
                future,
            )
            .await
        }
        None => future.await,
    }
}

/// Run `future` in `scope`, or as it is for `None`: how a task spawned off
/// a request (a mail sent after the response) keeps the request's site,
/// since a spawned task does not inherit the request's scope. Pair with
/// [`current`] read before spawning. `None` does not leave a scope already
/// entered: a task-local cannot be unset, so call this at the start of a
/// spawned task, which has none.
pub async fn within<F: Future>(scope: Option<Scope>, future: F) -> F::Output {
    match scope {
        Some(scope) => SCOPE.scope(scope, future).await,
        None => future.await,
    }
}

/// The scope a command run with `--site <machine_name>` runs in: the site's,
/// as a request on its own host, or the network host's when the name is the
/// network's own site. A name no site has is an error naming it.
pub async fn of_site(pool: &sqlx::PgPool, machine_name: &str) -> anyhow::Result<Scope> {
    let tenant = crate::models::tenant::Tenant::find_by_machine_name(pool, machine_name)
        .await?
        .ok_or_else(|| anyhow::anyhow!("no site with machine name '{machine_name}'"))?;
    Ok(Scope {
        tenant: tenant.id,
        network_host: tenant.id == DEFAULT_TENANT_ID,
    })
}

/// Run `f` as the network host sees things, when inside a site's scope;
/// as it is outside one.
pub fn as_network<R>(f: impl FnOnce() -> R) -> R {
    if current().is_none() {
        return f();
    }
    let network = Scope {
        tenant: DEFAULT_TENANT_ID,
        network_host: true,
    };
    SCOPE.sync_scope(network, f)
}

/// Whether a row stored for `row_tenant` is visible in the current scope.
pub fn admits(row_tenant: Uuid) -> bool {
    tenant().is_none_or(|tenant| tenant == row_tenant)
}

/// Whether the current request arrived on a site's own host (never the
/// network host): where a network wide gather must not answer.
pub fn on_site_host() -> bool {
    current().is_some_and(|scope| !scope.network_host)
}

/// A stream polled inside the scope current where it was made.
///
/// A response body that is a stream (an SSE turn, say) is polled by the
/// server after [`crate::middleware::tenant::resolve_tenant`] has returned,
/// outside the request's scope; wrapping it here keeps every read and write
/// it makes on the request's site. Outside a scope it is the stream as is.
pub fn scoped_stream<S: futures_core::Stream>(stream: S) -> ScopedStream<S> {
    ScopedStream {
        scope: current(),
        inner: Box::pin(stream),
    }
}

/// See [`scoped_stream`].
pub struct ScopedStream<S> {
    scope: Option<Scope>,
    inner: std::pin::Pin<Box<S>>,
}

impl<S: futures_core::Stream> futures_core::Stream for ScopedStream<S> {
    type Item = S::Item;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        let this = &mut *self;
        match this.scope {
            Some(scope) => SCOPE.sync_scope(scope, || this.inner.as_mut().poll_next(cx)),
            None => this.inner.as_mut().poll_next(cx),
        }
    }
}

/// The tables that carry a `tenant_id` column and hold one site's rows: a
/// gather over any of them is filtered to the request's site in `host` mode.
pub const PER_SITE_TABLES: &[&str] = &[
    "item",
    "item_revision",
    "category",
    "category_tag",
    "url_alias",
    "menu",
    "tile_placement",
    "file_managed",
    "redirect",
];

/// The views over a per site table that keep the name and the columns of a
/// table that went: `comment` shows the comment items, `item_translation` the
/// published translations, `category_tag_hierarchy` the tag items' parents
/// and `category_tag_rows` the tag items and the stages under the columns of
/// `category_tag` (BG11 part 13). Read by site as their table is, and not in
/// the table inventory, which lists what stores rows.
pub const PER_SITE_VIEWS: &[&str] = &[
    "comment",
    "item_translation",
    "category_tag_hierarchy",
    "category_tag_rows",
];

/// Kernel tables whose rows name their site in `tenant_id` but which no
/// plugin reads by site: the job queue (`NULL` for a network wide job) and
/// the settings revisions, and each site's own gathers. A plugin's own SQL over them names no
/// site, so on a site host the kernel adds it (BG54b: read as the site's
/// rows and the network's, written as the site's only); a plugin reaches its
/// jobs through the `queue` host interface. The search
/// tables (hosted tenancy part 6) are here too: item embeddings, the search
/// statistics, the assistant conversations and the proposals name their
/// site, and a plugin's SQL over them would read every site's. So do the
/// group tables (hosted tenancy part 7): a group type (`NULL` for the main
/// site's, which no other site reads, [`reads_the_networks_rows`]) and a
/// relationship name their site, and the counts and
/// individual roles hang off a site's group; a plugin reaches groups through
/// the `group-api` host interface, which answers per site. The unique field
/// claims (`item_unique`, BG11p4) and the item reference index
/// (`item_reference`, BG15b) are keyed by their site and written only by the
/// kernel's item writes, as are the tag index (`item_tag_index`), the tag
/// parents (`item_tag_parent`, BG11 part 12) and the
/// counts (`item_aggregate`, whose keys name their site's subjects and which
/// has no `tenant_id`, so a plugin's SQL over it is refused on a site host).
/// The site theme tables (`site_theme_revision`, `site_theme_live`, themes
/// part (o1)) name their site too.
pub const SITE_TAGGED_TABLES: &[&str] = &[
    "plugin_queue",
    "config_revision",
    "site_gather_query",
    "item_embeddings",
    "search_daily",
    "search_query_daily",
    "ai_conversation",
    "tool_proposal",
    "group_type",
    "group_relationship",
    "group_stats",
    "group_membership_role",
    "site_item_type",
    "comment_link_name",
    "site_lens_config",
    "site_search_field_config",
    "site_text_format",
    "site_theme_revision",
    "site_theme_live",
    "item_unique",
    "item_reference",
    "item_tag_index",
    "item_tag_parent",
    "item_aggregate",
];

/// Whether a site reads the rows of `table` that name no site beside its own,
/// in a plugin's call or SQL on its own host: not of the group types, whose
/// rows with no site are the main site's own (hosted tenancy part S10).
pub fn reads_the_networks_rows(table: &str) -> bool {
    SITE_TAGGED_TABLES.contains(&table) && table != "group_type"
}

/// Plugin owned tables that hold one site's content and name it in
/// `tenant_id` (hosted tenancy part 10): each row is about an item and takes
/// the item's site, stored by a trigger whatever writes it, so the owning
/// plugin's own SQL stores each row on the right site without naming one.
/// The plugins read and write them by item id, an item the request already
/// reached on its site, so their plugin's raw SQL on a site host is scoped
/// to the site like any other (BG54b), and a write that lands a row on another
/// site's item is refused, so a book's outline and a document's conversion
/// status still save there. A structured call over them is filtered by site
/// since BG54a ([`is_scoped_on_site_host`]).
/// (`redirect`, the other plugin table that holds site content, is in
/// [`PER_SITE_TABLES`] since part 3.)
pub const PLUGIN_SITE_TABLES: &[&str] = &["book_page", "editing_lock", "doc_ingest_status"];

/// The column of each [`PLUGIN_SITE_TABLES`] table that names the item
/// whose site its trigger stores in `tenant_id`.
pub const PLUGIN_SITE_ITEM_COLUMNS: &[(&str, &str)] = &[
    ("book_page", "item_id"),
    ("editing_lock", "entity_id"),
    ("doc_ingest_status", "item_id"),
];

/// The column naming the item whose site a trigger stamps on `table`'s rows,
/// for a [`PLUGIN_SITE_TABLES`] table.
pub fn plugin_site_item_column(table: &str) -> Option<&'static str> {
    PLUGIN_SITE_ITEM_COLUMNS
        .iter()
        .find(|(name, _)| *name == table)
        .map(|(_, column)| *column)
}

/// Whether `table` is a kernel table that holds or names a site: a per site
/// table ([`PER_SITE_TABLES`]) or one whose rows name their site
/// ([`SITE_TAGGED_TABLES`]). A plugin's structured calls and raw SQL over it
/// are scoped to the site on a site host.
pub fn is_refused_on_site_host(table: &str) -> bool {
    is_per_site_table(table) || SITE_TAGGED_TABLES.contains(&table)
}

/// Kernel tables keyed by site that only the kernel changes:
/// the unique field claims (`item_unique`, BG11p4) and the item reference
/// index (`item_reference`, BG15b), the tag index and the counts (BG11p7),
/// the tag parents (`item_tag_parent`, BG11p12),
/// and the site theme (`site_theme_revision`, `site_theme_live`, themes
/// part (o1)), which only its store writes, and the tile placements
/// (`tile_placement`, BG15 part 14), whose conditions and number only their
/// service checks.
/// A plugin's structured call over them
/// stays refused on a site host (BG54a scopes the others instead).
pub const KERNEL_WRITTEN_TABLES: &[&str] = &[
    "item_unique",
    "item_reference",
    "item_tag_index",
    "item_tag_parent",
    "item_aggregate",
    "site_theme_revision",
    "site_theme_live",
    "tile_placement",
];

/// The tables loaded plugins declare per site (`[capabilities]
/// site_tables`, BG54a), every plugin's together: a table one plugin
/// declares holds one site's rows whichever plugin reaches it.
static DECLARED_SITE_TABLES: std::sync::LazyLock<
    std::sync::RwLock<std::collections::HashSet<String>>,
> = std::sync::LazyLock::new(Default::default);

/// Record `tables` as declared per site by a loaded plugin. Only ever adds.
pub fn declare_plugin_site_tables<S: AsRef<str>>(tables: impl IntoIterator<Item = S>) {
    let mut declared = DECLARED_SITE_TABLES
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for table in tables {
        declared.insert(table.as_ref().to_ascii_lowercase());
    }
}

/// Whether a loaded plugin declares `table` per site. The audit trail
/// ([`READ_ONLY_ON_A_SITE`]) always is, its plugin loaded or not: another
/// plugin that names it must not find it unscoped.
pub fn is_declared_site_table(table: &str) -> bool {
    if READ_ONLY_ON_A_SITE.contains(&table) {
        return true;
    }
    DECLARED_SITE_TABLES
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .contains(table)
}

/// Whether `table` is one of the kernel's tables that hold or name a site,
/// or that answer on the network only: never a plugin's to declare per
/// site.
pub fn is_kernel_scoped_table(table: &str) -> bool {
    is_refused_on_site_host(table) || is_network_only_table(table)
}

/// Whether a plugin's structured call over `table` is filtered and stamped
/// by the site on a site host (BG54a): the per site, site tagged and plugin
/// site content tables, and every table a loaded plugin declares per site.
pub fn is_scoped_on_site_host(table: &str) -> bool {
    is_refused_on_site_host(table)
        || PLUGIN_SITE_TABLES.contains(&table)
        || is_declared_site_table(table)
}

/// The kernel's own records that answer on the network only: in `host` mode
/// no gather and no plugin's call over them answers on a site host.
///
/// The tool invocations (`tool_invocation`), which a site's owner reads on
/// the kernel's own report, the ledger of erased accounts
/// (`erased_account`), and who acted in a row a network administrator left
/// on a site (`audit_network_actor`), which is the operator's alone.
pub const NETWORK_ONLY_TABLES: &[&str] =
    &["tool_invocation", "erased_account", "audit_network_actor"];

/// A plugin's table whose rows the kernel alone writes and that a site may
/// read but never change: the audit trail. On a site's own host a plugin's
/// write over it is refused, whichever plugin asks.
pub const READ_ONLY_ON_A_SITE: &[&str] = &["audit_log"];

/// The site of a request on a site's own host, `None` on the network host
/// and outside a scope: what a read of rows that name their site (where
/// `NULL` is network wide) is limited to.
pub fn site_host_tenant() -> Option<Uuid> {
    current()
        .filter(|scope| !scope.network_host)
        .map(|scope| scope.tenant)
}

/// Whether `table` is network only (see [`NETWORK_ONLY_TABLES`]).
pub fn is_network_only_table(table: &str) -> bool {
    NETWORK_ONLY_TABLES.contains(&table)
}

/// Whether `table` holds one site's rows (see [`PER_SITE_TABLES`] and
/// [`PER_SITE_VIEWS`]).
pub fn is_per_site_table(table: &str) -> bool {
    PER_SITE_TABLES.contains(&table) || PER_SITE_VIEWS.contains(&table)
}

/// Whether a gather, or a plugin's `query` call, over `table` lists only the
/// request's site's rows: a kernel per site table (see [`is_per_site_table`]),
/// and, on a site's own host, a table a loaded plugin declares per site
/// (BG54a). Off a site's host a declared table is read as it was.
pub fn gathers_per_site(table: &str) -> bool {
    is_per_site_table(table)
        || (on_site_host() && is_declared_site_table(&table.to_ascii_lowercase()))
}

/// `"{column} = '{tenant}'"` in a scope, `None` outside one: the tenant
/// filter as a condition of its own, for a statement that puts it first.
pub fn sql_condition(column: &str) -> Option<String> {
    tenant().map(|tenant| format!("{column} = '{tenant}'::uuid"))
}

/// `" AND {column} = '{tenant}'"` in a scope, `""` outside one.
///
/// The tenant is inlined rather than bound so the filter rides on statements
/// whose placeholders are numbered already, without renumbering them. It is
/// a [`Uuid`] printed in its hyphenated hex form, so nothing a request sends
/// can reach the SQL text through it.
pub fn sql_filter(column: &str) -> String {
    match tenant() {
        Some(tenant) => format!(" AND {column} = '{tenant}'::uuid"),
        None => String::new(),
    }
}

/// `sql` with [`sql_filter`] on its `tenant_id` column where the marker
/// `/*TENANT*/` stands: an `AND tenant_id = ...` in a scope, nothing outside
/// one. The per site models write their statements with the marker.
pub fn scoped_sql(sql: &str) -> String {
    sql.replace("/*TENANT*/", &sql_filter("tenant_id"))
}

/// `sql` with [`sql_filter_account`] where the marker `/*ACCOUNT*/` stands.
pub fn scoped_account_sql(sql: &str) -> String {
    sql.replace("/*ACCOUNT*/", &sql_filter_account(""))
}

/// `" AND ({prefix}tenant_id = '{tenant}' OR {prefix}id = anonymous)"` in a
/// scope, `""` outside one: the filter that keeps an account read to the
/// accounts of the request's tenant. The anonymous account (the nil id, one
/// row on the default tenant) is every tenant's, as it is the author of
/// content with no owner. `prefix` is `""` or a table alias with its dot.
pub fn sql_filter_account(prefix: &str) -> String {
    match tenant() {
        Some(tenant) => format!(
            " AND ({prefix}tenant_id = '{tenant}'::uuid OR {prefix}id = '{}'::uuid)",
            Uuid::nil()
        ),
        None => String::new(),
    }
}

/// Like [`sql_filter_account`], but outside a scope it keeps the read to the
/// default tenant (the network's own accounts) instead of reading every
/// account. For lookups that authenticate or redeem a secret: a token, a
/// plugin's name read, the MCP server's bearer token.
pub fn sql_filter_account_strict(prefix: &str) -> String {
    let tenant = tenant().unwrap_or(DEFAULT_TENANT_ID);
    format!(
        " AND ({prefix}tenant_id = '{tenant}'::uuid OR {prefix}id = '{}'::uuid)",
        Uuid::nil()
    )
}

/// `" AND {column} = '{tenant}'"` for the request's tenant, the default
/// tenant outside a scope. For a token redeemed on a host, whose account must
/// belong to that host's tenant, and for a category, whose machine name alone
/// names one on every site: outside a request it means the main site's.
pub fn sql_filter_tenant_strict(column: &str) -> String {
    let tenant = tenant().unwrap_or(DEFAULT_TENANT_ID);
    format!(" AND {column} = '{tenant}'::uuid")
}

/// The tags the current request's site sees, as an `AND` condition on
/// `category_tag` columns under `prefix` (`""` or `"t."`): its own tags, and
/// the workflow stages (tags of the `stages` vocabulary), which every site
/// shares. Empty outside a scope.
pub fn sql_filter_tag(prefix: &str) -> String {
    match tenant() {
        Some(tenant) => {
            format!(" AND ({prefix}tenant_id = '{tenant}'::uuid OR {prefix}category_id = 'stages')")
        }
        None => String::new(),
    }
}

/// [`sql_filter_tag`] for the tags of one category: outside a scope too they
/// are one site's, the default tenant's, since a category's machine name alone
/// means the main site's there.
pub fn sql_filter_tag_of_category(prefix: &str) -> String {
    match tenant() {
        Some(_) => sql_filter_tag(prefix),
        None => sql_filter_tenant_strict(&format!("{prefix}tenant_id")),
    }
}

/// The base URL, with no trailing slash, that a site's absolute links name
/// (hosted tenancy part 5): `site_url` (the network's `SITE_URL`) as it is
/// when `address` is `None`, which is every request of a single site and of
/// the network host; otherwise `address` (the site's stored primary domain,
/// never a request's `Host`) under `site_url`'s scheme and explicit port.
///
/// A `site_url` that does not parse gives `https`, the scheme a public site
/// is served on.
pub fn base_url_for<'a>(site_url: &'a str, address: Option<&str>) -> std::borrow::Cow<'a, str> {
    let Some(host) = address else {
        return std::borrow::Cow::Borrowed(site_url.trim_end_matches('/'));
    };
    let parsed = url::Url::parse(site_url.trim()).ok();
    let scheme = parsed.as_ref().map_or("https", |url| url.scheme());
    std::borrow::Cow::Owned(match parsed.as_ref().and_then(url::Url::port) {
        Some(port) => format!("{scheme}://{host}:{port}"),
        None => format!("{scheme}://{host}"),
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn a_plugins_sql_over_site_owned_gathers_is_scoped_on_a_site_host() {
        assert!(is_refused_on_site_host("site_gather_query"));
    }

    #[test]
    fn the_default_tenants_base_url_is_exactly_site_url() {
        for site_url in [
            "https://example.com",
            "http://localhost:3000",
            "http://192.0.2.7:8080",
        ] {
            assert_eq!(base_url_for(site_url, None), site_url);
        }
        // A trailing slash is dropped, as the feeds and sitemap always did.
        assert_eq!(
            base_url_for("https://example.com/", None),
            "https://example.com"
        );
    }

    #[test]
    fn a_sites_base_url_is_its_address_under_the_networks_scheme_and_port() {
        assert_eq!(
            base_url_for("https://network.example", Some("a.example")),
            "https://a.example"
        );
        assert_eq!(
            base_url_for("http://localhost:3000/", Some("a.localhost")),
            "http://a.localhost:3000"
        );
        assert_eq!(
            base_url_for("nonsense", Some("a.example")),
            "https://a.example"
        );
    }

    #[test]
    fn outside_a_scope_nothing_is_filtered() {
        assert_eq!(tenant(), None);
        assert_eq!(write_tenant(), DEFAULT_TENANT_ID);
        assert!(admits(Uuid::now_v7()));
        assert!(!on_site_host());
        assert_eq!(sql_filter("i.tenant_id"), "");
        // A category's machine name means the main site's.
        let main = format!(" AND tenant_id = '{DEFAULT_TENANT_ID}'::uuid");
        assert_eq!(sql_filter_tenant_strict("tenant_id"), main);
        assert_eq!(sql_filter_tag(""), "");
        assert_eq!(sql_filter_tag_of_category(""), main);
    }

    #[tokio::test]
    async fn a_site_scope_admits_only_its_own_rows() {
        let site = Uuid::now_v7();
        let other = Uuid::now_v7();
        scope(
            Scope {
                tenant: site,
                network_host: false,
            },
            async {
                assert_eq!(write_tenant(), site);
                assert!(admits(site));
                assert!(!admits(other));
                assert!(!admits(DEFAULT_TENANT_ID));
                assert_eq!(
                    sql_filter_tenant_strict("tenant_id"),
                    format!(" AND tenant_id = '{site}'::uuid")
                );
                assert_eq!(sql_filter_tag_of_category("t."), sql_filter_tag("t."));
                assert_eq!(
                    sql_filter_tag("t."),
                    format!(" AND (t.tenant_id = '{site}'::uuid OR t.category_id = 'stages')")
                );
                assert!(on_site_host());
                assert_eq!(
                    sql_filter("tenant_id"),
                    format!(" AND tenant_id = '{site}'::uuid")
                );
            },
        )
        .await;
    }

    #[tokio::test]
    async fn a_scoped_stream_keeps_its_scope_when_polled_outside_it() {
        use tokio_stream::StreamExt;
        let site = Uuid::now_v7();
        let stream = scope(
            Scope {
                tenant: site,
                network_host: false,
            },
            async { scoped_stream(async_stream::stream! { yield tenant(); }) },
        )
        .await;
        // Polled here, after the scope above has ended.
        let seen: Vec<_> = stream.collect().await;
        assert_eq!(seen, vec![Some(site)]);
        assert_eq!(tenant(), None);
    }

    #[tokio::test]
    async fn a_job_carries_its_site_and_runs_on_it() {
        assert_eq!(job_tenant(), None);
        let site = Uuid::now_v7();
        let carried = scope(
            Scope {
                tenant: site,
                network_host: false,
            },
            async { job_tenant() },
        )
        .await;
        assert_eq!(carried, Some(site));
        let on_network = scope(
            Scope {
                tenant: DEFAULT_TENANT_ID,
                network_host: true,
            },
            async { job_tenant() },
        )
        .await;
        assert_eq!(on_network, None, "a network host job is network wide");
        assert_eq!(for_job(carried, async { tenant() }).await, Some(site));
        assert!(for_job(carried, async { on_site_host() }).await);
        assert_eq!(for_job(None, async { tenant() }).await, None);
    }

    #[tokio::test]
    async fn the_network_host_is_not_a_site_host() {
        scope(
            Scope {
                tenant: DEFAULT_TENANT_ID,
                network_host: true,
            },
            async {
                assert!(!on_site_host());
                assert!(admits(DEFAULT_TENANT_ID));
                assert_eq!(
                    sql_filter_tenant_strict("tenant_id"),
                    format!(" AND tenant_id = '{DEFAULT_TENANT_ID}'::uuid")
                );
            },
        )
        .await;
    }
}
