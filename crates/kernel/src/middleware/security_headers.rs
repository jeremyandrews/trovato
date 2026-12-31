//! Security response headers middleware.
//!
//! Injects Content-Security-Policy, X-Frame-Options, HSTS, and other
//! security headers on all responses. CSP prevents XSS even when
//! sanitization is bypassed. Other headers protect against clickjacking,
//! MIME sniffing, and downgrade attacks.

use std::net::SocketAddr;

use axum::{
    body::Body,
    extract::{ConnectInfo, State},
    http::{HeaderMap, HeaderValue, Request},
    middleware::Next,
    response::Response,
};

use crate::client_addr::forwarded_https;
use crate::state::AppState;

/// Static header values — constructed at compile time from string literals.
static DENY: HeaderValue = HeaderValue::from_static("DENY");
static SAMEORIGIN: HeaderValue = HeaderValue::from_static("SAMEORIGIN");
static NOSNIFF: HeaderValue = HeaderValue::from_static("nosniff");
static REFERRER: HeaderValue = HeaderValue::from_static("strict-origin-when-cross-origin");
static NO_REFERRER: HeaderValue = HeaderValue::from_static("no-referrer");
static PERMISSIONS: HeaderValue =
    HeaderValue::from_static("camera=(), microphone=(), geolocation=()");
static HSTS: HeaderValue = HeaderValue::from_static("max-age=31536000; includeSubDomains");

/// The default CSP policy.
///
/// `script-src` carries no `'unsafe-inline'`, nonce or hash, so the browser
/// refuses every inline `<script>` block and inline `on*=` handler. Executable
/// JavaScript has to be a file under `static/js/`, loaded with `src`.
/// Template-dependent data is passed via `<script type="application/json">`
/// data blocks (which are not subject to CSP because they don't execute).
///
/// Not every stock template obeys that yet: the ones that still carry inline
/// scripts or handlers are tracked as BL-08 in `docs/BACKLOG.md`, and those
/// scripts do not run under this policy.
///
/// `style-src` carries no `'unsafe-inline'` either (BL-68), so the browser
/// refuses every inline `style=` attribute and `<style>` block. Static
/// declarations moved to the stylesheet for their area (`static/css/theme.css`,
/// `admin.css`, `forms.css`, `scolta.css`, `media-picker.css`, a new
/// `install.css`); a data-driven value became a class plus a data attribute
/// or a CSSOM assignment from a script file; the one response that truly
/// varies per request (none, today) would carry a nonce instead, never a
/// `style=`, because a nonce cannot attach to an attribute. A plugin or theme
/// fragment that still emits `style=` keeps rendering — the browser just
/// ignores that one attribute — so this is additive to the plugin contract,
/// not a break (see `CHANGELOG.md`, `UPGRADING.md`).
///
/// `script-src` names no other origin (B364). It allowed all of
/// `https://cdn.jsdelivr.net` for the block editor, and that CDN serves any
/// file of any npm package or GitHub repository, so any HTML injection could
/// load and run a script from it. The editor is vendored under
/// `static/js/vendor/` instead (`form::assets`).
///
/// `form-action 'self'` keeps a form, and the redirect that answers it, on
/// this site: a plugin or an injected attribute cannot post a form's fields
/// to another. The one form whose answer goes elsewhere, OAuth consent,
/// carries [`FormActionOrigin`] for its client's address. `base-uri 'none'`
/// stops an injected `<base>` from moving every relative address, and
/// `object-src 'none'` refuses plugins in `<object>` and `<embed>`.
static DEFAULT_CSP: HeaderValue = HeaderValue::from_static(
    "default-src 'self'; \
     script-src 'self' 'wasm-unsafe-eval'; \
     style-src 'self'; \
     img-src 'self' data:; \
     font-src 'self'; \
     connect-src 'self'; \
     object-src 'none'; \
     base-uri 'none'; \
     form-action 'self'; \
     frame-ancestors 'none'",
);

/// The directive [`FormActionOrigin`] widens.
const FORM_ACTION: &str = "form-action 'self'";

/// The header name for an enforcing policy.
const CSP_ENFORCE: &str = "content-security-policy";

/// The header name for a report-only policy.
const CSP_REPORT_ONLY: &str = "content-security-policy-report-only";

/// The Content-Security-Policy to send, resolved once at startup.
///
/// Both inputs used to be read from the environment on **every response**, and
/// the `report-uri` variant rebuilt and re-parsed the whole policy string each
/// time. Resolving once turns serving a response into a name lookup and a
/// `HeaderValue` clone, and — the reason this type exists — makes the policy an
/// input a caller can set instead of a process-global a test has to mutate.
#[derive(Debug, Clone)]
pub struct SecurityHeaders {
    /// `content-security-policy`, or the `-report-only` variant when
    /// `CSP_REPORT_ONLY` is truthy.
    csp_header_name: &'static str,
    /// The assembled policy, including `report-uri` when one is configured.
    csp: HeaderValue,
    /// The same policy with `frame-ancestors 'self'`, for the one response
    /// that carries [`FramePolicy`].
    csp_same_origin: HeaderValue,
    /// The two policies above with the tile server's origin in `img-src`,
    /// for a page that carries [`MapPolicy`]; the plain ones when maps are
    /// off for the install.
    csp_map: HeaderValue,
    /// `csp_same_origin` with the tile server's origin.
    csp_same_origin_map: HeaderValue,
}

impl SecurityHeaders {
    /// Resolve the security headers from a settings lookup.
    ///
    /// - `CSP_REPORT_ONLY` (truthy) — send the policy as report-only, so a
    ///   tightening can be observed before it starts blocking.
    /// - `CSP_REPORT_URI` — appended to the policy as `report-uri`.
    ///
    /// A `report-uri` that cannot go in a header value (a control character, a
    /// newline) is dropped with a warning rather than silently discarding the
    /// whole policy, which is what the per-response version did: its
    /// `HeaderValue::from_str` failure left the response with **no CSP at all**.
    pub(crate) fn from_lookup(lookup: crate::config::Lookup<'_>) -> Self {
        let csp_header_name = if crate::config::parse_bool_or(lookup, "CSP_REPORT_ONLY", false) {
            CSP_REPORT_ONLY
        } else {
            CSP_ENFORCE
        };

        let csp = match lookup("CSP_REPORT_URI") {
            Some(report_uri) if !report_uri.trim().is_empty() => {
                let policy = format!(
                    "{}; report-uri {}",
                    DEFAULT_CSP.to_str().unwrap_or_default(),
                    report_uri.trim()
                );
                HeaderValue::from_str(&policy).unwrap_or_else(|_| {
                    tracing::warn!(
                        report_uri = %report_uri,
                        "CSP_REPORT_URI is not a valid header value; serving the policy without it"
                    );
                    DEFAULT_CSP.clone()
                })
            }
            _ => DEFAULT_CSP.clone(),
        };

        // ASCII replaced by ASCII, so this cannot fail; were it to, the page
        // would refuse every frame, which is safe.
        let csp_same_origin = csp
            .to_str()
            .ok()
            .map(|policy| policy.replace("frame-ancestors 'none'", "frame-ancestors 'self'"))
            .and_then(|policy| HeaderValue::from_str(&policy).ok())
            .unwrap_or_else(|| csp.clone());
        Self {
            csp_header_name,
            csp_map: csp.clone(),
            csp_same_origin_map: csp_same_origin.clone(),
            csp,
            csp_same_origin,
        }
    }

    /// The same headers, a page with a map allowed to load images from
    /// `origin`, the tile server's (`display::map::MapTiles::origin`): only
    /// `img-src` changes, in the policies a `MapPolicy` response gets.
    /// `None` (maps off) leaves them the plain policies.
    pub fn with_tile_origin(mut self, origin: Option<&str>) -> Self {
        let Some(origin) = origin else {
            return self;
        };
        let add = |policy: &HeaderValue| {
            // The origin was checked to be a plain https origin, and ASCII
            // replaced by ASCII cannot fail; were it to, the map page would
            // keep the plain policy and show no tiles, which is safe.
            policy
                .to_str()
                .ok()
                .map(|p| p.replacen(IMG_SRC, &format!("{IMG_SRC} {origin}"), 1))
                .and_then(|p| HeaderValue::from_str(&p).ok())
                .unwrap_or_else(|| policy.clone())
        };
        self.csp_map = add(&self.csp);
        self.csp_same_origin_map = add(&self.csp_same_origin);
        self
    }
}

/// The directives [`SecurityHeaders::with_sources`] may extend.
pub const EXTENDABLE_DIRECTIVES: &[&str] = &["script-src", "frame-src", "connect-src"];

impl SecurityHeaders {
    /// The same headers with `sources` added to `directive` of every policy
    /// they send, for a kernel feature that loads from another origin on
    /// every page (the human check provider, `services::human_check`). The one
    /// function for this: a later feature adding sources calls it too.
    ///
    /// Only a directive of [`EXTENDABLE_DIRECTIVES`] is extended; `frame-src`,
    /// absent from the default policy, is created as `'self'` plus the
    /// sources. Only a bare `https://host[:port]` origin is added
    /// (`human_check::is_bare_https_origin`): never `'unsafe-inline'`, a
    /// wildcard or a scheme alone. Any other source is dropped with a warning.
    /// No sources leaves the policy byte for byte as it was.
    ///
    /// Resolved once at startup: sources that change need a restart.
    pub fn with_sources(mut self, directive: &str, sources: &[String]) -> Self {
        if !EXTENDABLE_DIRECTIVES.contains(&directive) {
            tracing::warn!(directive, "refused to extend a policy directive");
            return self;
        }
        let mut kept: Vec<&str> = Vec::new();
        for source in sources {
            if !crate::services::human_check::is_bare_https_origin(source) {
                tracing::warn!(directive, source = %source, "refused a policy source that is not a bare https origin");
            } else if !kept.contains(&source.as_str()) {
                kept.push(source);
            }
        }
        if kept.is_empty() {
            return self;
        }
        let add = |policy: &HeaderValue| {
            // Every source is ASCII and checked above, so the value is valid;
            // were it not, the page would keep the narrower policy, which is
            // safe.
            policy
                .to_str()
                .ok()
                .map(|p| add_sources(p, directive, &kept))
                .and_then(|p| HeaderValue::from_str(&p).ok())
                .unwrap_or_else(|| policy.clone())
        };
        self.csp = add(&self.csp);
        self.csp_same_origin = add(&self.csp_same_origin);
        self.csp_map = add(&self.csp_map);
        self.csp_same_origin_map = add(&self.csp_same_origin_map);
        self
    }
}

/// `policy` with `sources` appended to `directive`, which is created as
/// `'self'` plus them when absent (before a `report-uri`, if there is one). A
/// source already there is not added twice.
fn add_sources(policy: &str, directive: &str, sources: &[&str]) -> String {
    let mut directives: Vec<String> = policy
        .split(';')
        .map(str::trim)
        .filter(|d| !d.is_empty())
        .map(str::to_string)
        .collect();
    let named = |d: &str| d == directive || d.starts_with(&format!("{directive} "));
    match directives.iter_mut().find(|d| named(d)) {
        Some(existing) => {
            for source in sources {
                if !existing.split_whitespace().any(|s| s == *source) {
                    existing.push(' ');
                    existing.push_str(source);
                }
            }
        }
        None => {
            let created = format!("{directive} 'self' {}", sources.join(" "));
            let at = directives
                .iter()
                .position(|d| d.starts_with("report-uri"))
                .unwrap_or(directives.len());
            directives.insert(at, created);
        }
    }
    directives.join("; ")
}

/// The policy's image sources, which a map page extends.
const IMG_SRC: &str = "img-src 'self' data:";

impl Default for SecurityHeaders {
    /// The enforcing default policy with no `report-uri`.
    fn default() -> Self {
        Self::from_lookup(&|_| None)
    }
}

/// The policy of a document a site stored that could hold a script: nothing
/// loads and nothing runs, and `sandbox` gives it an origin of its own. An SVG
/// keeps its inline styles and embedded images.
static STORED_DOCUMENT_CSP: HeaderValue = HeaderValue::from_static(
    "default-src 'none'; style-src 'unsafe-inline'; img-src data:; font-src data:; \
     frame-ancestors 'none'; sandbox",
);

/// A response extension: this body is a document a site stored that could hold
/// a script (a site's own SVG, `routes::static_files`), so it is sent with
/// [`STORED_DOCUMENT_CSP`] in place of the site's policy. Always enforced, whatever
/// `CSP_REPORT_ONLY` says.
#[derive(Debug, Clone, Copy)]
pub(crate) struct StoredDocument;

/// A response extension: this response may be framed by pages of its own
/// origin. Only `routes::theme_sheet`'s preview page inserts it (themes part
/// (l), "The one frame override"). An extension, not a header, so nothing
/// that sets headers can ask for it, and a layer that rebuilds the response
/// drops it and so fails safe to `DENY`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct FramePolicy(());

impl FramePolicy {
    /// `X-Frame-Options: SAMEORIGIN` and `frame-ancestors 'self'`.
    pub(crate) fn same_origin() -> Self {
        Self(())
    }
}

/// A response extension: this page has a map, so it may load images from
/// the tile server the operator named (`display::map::MapTiles`), and from
/// no other. Only kernel code makes one: `edge_cache` when the page's
/// render attached the `map` behaviour (`routes::helpers::merge_page_assets`
/// records it), and the page cache on a hit of a page stored with a map. An
/// extension, not a header, so neither a plugin nor anything that sets
/// headers can ask for it, and a layer that rebuilds the response drops it
/// and so fails safe to the plain policy. Honoured on a success only, and
/// combined with [`FramePolicy`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct MapPolicy(());

impl MapPolicy {
    /// `img-src` gains the tile server's origin.
    pub(crate) fn tiles() -> Self {
        Self(())
    }
}

tokio::task_local! {
    /// Set while a response is drawn: whether its page attached the map
    /// behaviour.
    static MAP_PAGE: std::sync::atomic::AtomicBool;
}

/// Run `fut`, a response being drawn, and mark the response with a
/// [`MapPolicy`] when its page attached the map behaviour
/// ([`record_map_page`]). `middleware::edge_cache` wraps every request in
/// it, inside the page cache's store, which keeps the fact with the page.
pub(crate) async fn scope_map_page<F>(fut: F) -> Response
where
    F: std::future::Future<Output = Response>,
{
    // Boxed: every request passes here, and the nested front page probe runs
    // the stack twice, so the wrapped response future stays off the stack
    // (`page_cache_lookup` boxes its own for the same reason).
    let fut = Box::pin(fut);
    let (mut response, map) = MAP_PAGE
        .scope(std::sync::atomic::AtomicBool::new(false), async {
            let response = fut.await;
            let map = MAP_PAGE.with(|m| m.load(std::sync::atomic::Ordering::Relaxed));
            (response, map)
        })
        .await;
    if map {
        response.extensions_mut().insert(MapPolicy::tiles());
    }
    response
}

/// Record that the page being drawn attached the map behaviour. Outside a
/// drawn response (a unit test, a background render) it does nothing.
pub(crate) fn record_map_page() {
    let _ = MAP_PAGE.try_with(|m| m.store(true, std::sync::atomic::Ordering::Relaxed));
}

/// A response extension: the one origin besides this site that a form on this
/// page may post to, or be redirected to after posting: the OAuth consent
/// page's client address (B364). The policy's `form-action 'self'` gains it on
/// this response alone. An extension, not a header, so nothing a plugin
/// returns can ask for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FormActionOrigin(String);

impl FormActionOrigin {
    /// The source expression for the redirect address `uri`, already
    /// validated by its caller as one the form may answer to: the origin of
    /// an `http` or `https` address, or the scheme of an app's own (a native
    /// app's `com.example.app:/callback`). `None` for anything a policy
    /// cannot name safely.
    pub(crate) fn for_redirect(uri: &str) -> Option<Self> {
        let url = url::Url::parse(uri).ok()?;
        let source = match url.scheme() {
            "http" | "https" => {
                let origin = url.origin();
                if !origin.is_tuple() {
                    return None;
                }
                origin.ascii_serialization()
            }
            // `javascript:` and `data:` would let a form run or carry a
            // script; nothing else here may either.
            "javascript" | "data" | "blob" | "filesystem" => return None,
            scheme => format!("{scheme}:"),
        };
        source
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"+-.:/[]".contains(&b))
            .then_some(Self(source))
    }
}

/// A response extension: this body is a plugin's own document (HTML, SVG or
/// XML) served as the plugin wrote it (`routes::plugin_api`), so it carries
/// `Content-Security-Policy: sandbox` beside the site's policy: an origin of
/// its own, no script, no form, whatever the plugin put in it (B364).
/// Always enforced, whatever `CSP_REPORT_ONLY` says.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SandboxedDocument;

/// The second policy a [`SandboxedDocument`] carries.
static SANDBOX: HeaderValue = HeaderValue::from_static("sandbox");

/// Inject security response headers on every request.
///
/// Headers set:
/// - `Content-Security-Policy` (or `Content-Security-Policy-Report-Only`)
/// - `X-Frame-Options: DENY`, or `SAMEORIGIN` with `frame-ancestors 'self'` in
///   the policy for a response carrying `FramePolicy`
/// - `X-Content-Type-Options: nosniff`
/// - `Referrer-Policy: strict-origin-when-cross-origin`, unless the route set
///   `no-referrer`
/// - `Permissions-Policy: camera=(), microphone=(), geolocation=()`
/// - `Strict-Transport-Security`, only when the request arrived over HTTPS, which
///   is known from `X-Forwarded-Proto` sent by a trusted proxy
///   ([`forwarded_https`]); the header from any other peer is ignored
///
/// The CSP comes from [`SecurityHeaders`] on the application state, resolved at
/// startup. Neither script-src nor style-src includes 'unsafe-inline', so an
/// inline script or an inline `style=`/`<style>` is blocked (see
/// `DEFAULT_CSP`).
pub async fn inject_security_headers(
    State(state): State<AppState>,
    request: Request<Body>,
    next: Next,
) -> Response {
    // `X-Forwarded-Proto` only from a trusted proxy, the gate
    // `X-Forwarded-For` goes through (see `client_addr`).
    let peer = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ci| ci.0.ip());
    let is_https = forwarded_https(
        peer,
        request.headers(),
        state.rate_limiter().trusted_proxies(),
    );

    let mut response = next.run(request).await;
    let frame = frame_policy(&mut response);
    let map = map_policy(&mut response);
    let stored = stored_document(&mut response);
    let form_action = form_action_origin(&mut response);
    let sandboxed = response
        .extensions_mut()
        .remove::<SandboxedDocument>()
        .is_some();
    let security = &state.runtime().security_headers;
    apply(response.headers_mut(), security, is_https, frame, map);
    if let Some(origin) = form_action {
        widen_form_action(response.headers_mut(), security, &origin);
    }
    if sandboxed {
        response.headers_mut().append(CSP_ENFORCE, SANDBOX.clone());
    }
    if stored {
        let headers = response.headers_mut();
        headers.remove(CSP_REPORT_ONLY);
        headers.insert(CSP_ENFORCE, STORED_DOCUMENT_CSP.clone());
    }
    response
}

/// Whether the response is a [`StoredDocument`], or the 304 that stands for one
/// (a cache takes the 304's headers). An error page that replaced the body is
/// not.
fn stored_document(response: &mut Response) -> bool {
    let stored = response.extensions_mut().remove::<StoredDocument>();
    let status = response.status();
    stored.is_some() && (status.is_success() || status == axum::http::StatusCode::NOT_MODIFIED)
}

/// The response's [`FormActionOrigin`], taken out, honoured only on a success:
/// an error page that replaced the consent page posts nowhere else.
fn form_action_origin(response: &mut Response) -> Option<FormActionOrigin> {
    let origin = response.extensions_mut().remove::<FormActionOrigin>();
    origin.filter(|_| response.status().is_success())
}

/// Add `origin` to the `form-action` directive of the policy `apply` wrote.
pub(crate) fn widen_form_action(
    headers: &mut HeaderMap,
    security: &SecurityHeaders,
    origin: &FormActionOrigin,
) {
    let widened = headers
        .get(security.csp_header_name)
        .and_then(|policy| policy.to_str().ok())
        .map(|policy| policy.replace(FORM_ACTION, &format!("{FORM_ACTION} {}", origin.0)))
        .and_then(|policy| HeaderValue::from_str(&policy).ok());
    if let Some(policy) = widened {
        headers.insert(security.csp_header_name, policy);
    }
}

/// The response's [`FramePolicy`], taken out, honoured only on a success:
/// an error page that replaced the body (`middleware::error_page`) keeps
/// the response's extensions and must not be framed.
fn frame_policy(response: &mut Response) -> Option<FramePolicy> {
    let frame = response.extensions_mut().remove::<FramePolicy>();
    frame.filter(|_| response.status().is_success())
}

/// The response's [`MapPolicy`], taken out, honoured only on a success:
/// an error page that replaced a map page's body draws no map, and a
/// `304` carries no page.
fn map_policy(response: &mut Response) -> Option<MapPolicy> {
    let map = response.extensions_mut().remove::<MapPolicy>();
    map.filter(|_| response.status().is_success())
}

/// Write the security headers onto a response.
///
/// A pure core so the header set is testable without a router or an `AppState`:
/// the middleware above is a thin wrapper that decides `is_https` and hands the
/// response headers over.
pub(crate) fn apply(
    headers: &mut HeaderMap,
    security: &SecurityHeaders,
    is_https: bool,
    frame: Option<FramePolicy>,
    map: Option<MapPolicy>,
) {
    let (csp, frame_options) = match (frame, map) {
        (Some(FramePolicy(())), Some(MapPolicy(()))) => {
            (&security.csp_same_origin_map, &SAMEORIGIN)
        }
        (Some(FramePolicy(())), None) => (&security.csp_same_origin, &SAMEORIGIN),
        (None, Some(MapPolicy(()))) => (&security.csp_map, &DENY),
        (None, None) => (&security.csp, &DENY),
    };
    headers.insert(security.csp_header_name, csp.clone());
    headers.insert("x-frame-options", frame_options.clone());
    headers.insert("x-content-type-options", NOSNIFF.clone());
    // A page whose URL carries a secret (a reset or unsubscribe token) sends
    // `no-referrer` so no link on it leaks the token; overwriting that with the
    // site default would undo it. Only the strictest policy survives: any
    // other value a route set is replaced by the default.
    if headers.get("referrer-policy") != Some(&NO_REFERRER) {
        headers.insert("referrer-policy", REFERRER.clone());
    }
    headers.insert("permissions-policy", PERMISSIONS.clone());

    // HSTS — only on HTTPS connections. Sending it over plain HTTP would ask a
    // browser to pin a scheme the deployment may not serve.
    if is_https {
        headers.insert("strict-transport-security", HSTS.clone());
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn the_stock_theme_fetches_its_fonts_from_the_site_itself() {
        let csp = DEFAULT_CSP.to_str().unwrap();
        assert!(!csp.contains("fonts."), "{csp}");
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let sheet = std::fs::read_to_string(root.join("static/css/theme.css")).unwrap();
        assert!(
            !sheet.contains("@import")
                && !sheet.contains("url(http")
                && !sheet.contains("url('http")
        );
        let fonts: Vec<&str> = sheet
            .split("url('/static/fonts/")
            .skip(1)
            .map(|rest| rest.split('\'').next().unwrap())
            .collect();
        assert_eq!(fonts.len(), 13, "one file per family and script");
        for font in fonts {
            assert!(root.join("static/fonts").join(font).is_file(), "{font}");
        }
    }

    #[test]
    fn nosniff_header_value() {
        assert_eq!(NOSNIFF.to_str().unwrap(), "nosniff");
    }

    #[test]
    fn x_frame_options_value() {
        assert_eq!(DENY.to_str().unwrap(), "DENY");
    }

    #[test]
    fn referrer_policy_value() {
        assert_eq!(
            REFERRER.to_str().unwrap(),
            "strict-origin-when-cross-origin"
        );
    }

    #[test]
    fn permissions_policy_value() {
        assert_eq!(
            PERMISSIONS.to_str().unwrap(),
            "camera=(), microphone=(), geolocation=()"
        );
    }

    #[test]
    fn hsts_value() {
        assert_eq!(
            HSTS.to_str().unwrap(),
            "max-age=31536000; includeSubDomains"
        );
    }

    #[test]
    fn default_csp_includes_self() {
        let csp = DEFAULT_CSP.to_str().unwrap();
        assert!(csp.contains("default-src 'self'"));
        assert!(csp.contains("frame-ancestors 'none'"));
    }

    /// BL-68: `style-src` allows no inline style, and no other directive was
    /// loosened to get there.
    #[test]
    fn default_style_src_carries_no_unsafe_inline() {
        let csp = DEFAULT_CSP.to_str().unwrap();
        let style_src = csp
            .split(';')
            .map(str::trim)
            .find(|d| d.starts_with("style-src"))
            .unwrap();
        assert_eq!(style_src, "style-src 'self'");
        assert!(!csp.contains("unsafe-hashes"));
    }

    /// Resolve `SecurityHeaders` from an explicit settings map — no process
    /// environment involved, which is the point of the `from_lookup` split.
    fn from_map(pairs: &[(&str, &str)]) -> SecurityHeaders {
        let settings: std::collections::HashMap<&str, &str> = pairs.iter().copied().collect();
        SecurityHeaders::from_lookup(&|name| settings.get(name).map(|v| (*v).to_string()))
    }

    #[test]
    fn nothing_configured_enforces_the_default_policy() {
        let headers = from_map(&[]);
        assert_eq!(headers.csp_header_name, CSP_ENFORCE);
        assert_eq!(headers.csp, DEFAULT_CSP);
        // The `Default` impl has to agree with "nothing configured", or a caller
        // building state without a config would get a different policy.
        let default = SecurityHeaders::default();
        assert_eq!(default.csp_header_name, headers.csp_header_name);
        assert_eq!(default.csp, headers.csp);
    }

    #[test]
    fn report_only_switches_the_header_name_not_the_policy() {
        for truthy in ["1", "true", "TRUE", "yes", "on"] {
            let headers = from_map(&[("CSP_REPORT_ONLY", truthy)]);
            assert_eq!(
                headers.csp_header_name, CSP_REPORT_ONLY,
                "{truthy:?} should report only"
            );
            assert_eq!(headers.csp, DEFAULT_CSP, "the policy itself is unchanged");
        }
        for falsy in ["0", "false", "off", ""] {
            assert_eq!(
                from_map(&[("CSP_REPORT_ONLY", falsy)]).csp_header_name,
                CSP_ENFORCE,
                "{falsy:?} should enforce"
            );
        }
    }

    #[test]
    fn report_uri_is_appended_to_the_policy() {
        let headers = from_map(&[("CSP_REPORT_URI", "https://csp.example.com/report")]);
        let csp = headers.csp.to_str().unwrap();
        assert!(csp.starts_with(DEFAULT_CSP.to_str().unwrap()));
        assert!(csp.ends_with("; report-uri https://csp.example.com/report"));
        // Still enforcing: the two settings are independent.
        assert_eq!(headers.csp_header_name, CSP_ENFORCE);
    }

    /// An unusable `report-uri` must cost the report endpoint, not the policy.
    ///
    /// The per-response version failed open here: `HeaderValue::from_str`
    /// returned `Err` for a value with a control character and the whole
    /// `headers.insert` was skipped, so the response carried **no CSP at all**.
    #[test]
    fn an_unusable_report_uri_keeps_the_policy() {
        for bad in ["https://example.com/\nX-Evil: 1", "\u{7f}", "   "] {
            let headers = from_map(&[("CSP_REPORT_URI", bad)]);
            assert_eq!(
                headers.csp, DEFAULT_CSP,
                "{bad:?} must fall back to the full default policy"
            );
        }
    }

    /// The full header set, asserted against a bare `HeaderMap` — no router and
    /// no `AppState`, because `apply` is where the decision lives.
    #[test]
    fn every_security_header_is_written() {
        let mut headers = HeaderMap::new();
        apply(&mut headers, &SecurityHeaders::default(), false, None, None);

        assert_eq!(headers.get("x-content-type-options").unwrap(), "nosniff");
        assert_eq!(headers.get("x-frame-options").unwrap(), "DENY");
        assert_eq!(
            headers.get("referrer-policy").unwrap(),
            "strict-origin-when-cross-origin"
        );
        assert_eq!(
            headers.get("permissions-policy").unwrap(),
            "camera=(), microphone=(), geolocation=()"
        );
        assert_eq!(
            headers.get(CSP_ENFORCE).unwrap(),
            DEFAULT_CSP.to_str().unwrap()
        );
        // No HSTS without HTTPS.
        assert!(headers.get("strict-transport-security").is_none());
    }

    #[test]
    fn hsts_is_written_only_over_https() {
        let mut headers = HeaderMap::new();
        apply(&mut headers, &SecurityHeaders::default(), true, None, None);
        assert_eq!(
            headers.get("strict-transport-security").unwrap(),
            "max-age=31536000; includeSubDomains"
        );
    }

    /// Report-only mode changes which header carries the policy, and must not
    /// leave an enforcing one behind alongside it.
    #[test]
    fn report_only_mode_writes_only_the_report_only_header() {
        let mut headers = HeaderMap::new();
        apply(
            &mut headers,
            &from_map(&[("CSP_REPORT_ONLY", "true")]),
            false,
            None,
            None,
        );
        assert!(headers.get(CSP_REPORT_ONLY).is_some());
        assert!(
            headers.get(CSP_ENFORCE).is_none(),
            "an enforcing policy alongside the report-only one would block anyway"
        );
    }

    #[test]
    fn the_frame_override_lets_only_the_same_origin_frame() {
        let mut headers = HeaderMap::new();
        apply(
            &mut headers,
            &SecurityHeaders::default(),
            false,
            Some(FramePolicy::same_origin()),
            None,
        );
        assert_eq!(headers.get("x-frame-options").unwrap(), "SAMEORIGIN");
        assert_eq!(
            headers.get(CSP_ENFORCE).unwrap().to_str().unwrap(),
            DEFAULT_CSP
                .to_str()
                .unwrap()
                .replace("frame-ancestors 'none'", "frame-ancestors 'self'")
        );
    }

    /// No sources leave every policy byte for byte as it was.
    #[test]
    fn no_sources_change_nothing() {
        let plain = SecurityHeaders::default();
        let same = SecurityHeaders::default()
            .with_sources("script-src", &[])
            .with_sources("frame-src", &[])
            .with_sources("connect-src", &["https://*.evil.test".to_string()]);
        assert_eq!(plain.csp, same.csp);
        assert_eq!(plain.csp, DEFAULT_CSP);
        assert_eq!(plain.csp_same_origin, same.csp_same_origin);
        assert_eq!(plain.csp_map, same.csp_map);
    }

    /// A source joins its directive in every policy; `frame-src` is created
    /// with `'self'`; nothing but a bare https origin is ever added.
    #[test]
    fn sources_join_their_directives_and_only_bare_https_origins() {
        let origin = "https://challenges.example.com".to_string();
        let security = SecurityHeaders::default()
            .with_tile_origin(Some(OSM))
            .with_sources("script-src", std::slice::from_ref(&origin))
            .with_sources(
                "frame-src",
                &[
                    origin.clone(),
                    origin.clone(),
                    "'unsafe-inline'".to_string(),
                    "https:".to_string(),
                    "*".to_string(),
                ],
            )
            .with_sources("connect-src", &["https://api.example.com".to_string()])
            .with_sources("style-src", std::slice::from_ref(&origin));
        for policy in [
            &security.csp,
            &security.csp_same_origin,
            &security.csp_map,
            &security.csp_same_origin_map,
        ] {
            let p = policy.to_str().unwrap();
            assert!(
                p.contains(&format!("script-src 'self' 'wasm-unsafe-eval' {origin};")),
                "{p}"
            );
            assert!(p.contains(&format!("frame-src 'self' {origin}")), "{p}");
            assert!(
                p.contains("connect-src 'self' https://api.example.com;"),
                "{p}"
            );
            assert!(
                p.contains("style-src 'self';"),
                "style-src is not extended: {p}"
            );
            assert!(!p.contains("unsafe-inline"), "{p}");
            assert!(!p.contains('*'), "{p}");
            assert_eq!(p.matches(origin.as_str()).count(), 2, "{p}");
        }
        assert!(
            security
                .csp_map
                .to_str()
                .unwrap()
                .contains(&format!("img-src 'self' data: {OSM}"))
        );
    }

    /// A created `frame-src` goes before a `report-uri`.
    #[test]
    fn a_created_frame_src_goes_before_the_report_uri() {
        let security = from_map(&[("CSP_REPORT_URI", "/csp-report")])
            .with_sources("frame-src", &["https://challenges.example.com".to_string()]);
        let p = security.csp.to_str().unwrap().to_string();
        assert!(
            p.ends_with("frame-src 'self' https://challenges.example.com; report-uri /csp-report"),
            "{p}"
        );
    }

    /// Only the response extension loosens framing: a header a route set is
    /// overwritten.
    #[test]
    fn a_route_set_frame_header_is_overwritten() {
        let mut headers = HeaderMap::new();
        headers.insert("x-frame-options", HeaderValue::from_static("SAMEORIGIN"));
        apply(&mut headers, &SecurityHeaders::default(), false, None, None);
        assert_eq!(headers.get("x-frame-options").unwrap(), "DENY");
    }

    #[test]
    fn the_frame_override_keeps_report_only_and_the_report_uri() {
        let mut headers = HeaderMap::new();
        let security = from_map(&[
            ("CSP_REPORT_ONLY", "true"),
            ("CSP_REPORT_URI", "https://csp.example.com/report"),
        ]);
        apply(
            &mut headers,
            &security,
            false,
            Some(FramePolicy::same_origin()),
            None,
        );
        let csp = headers.get(CSP_REPORT_ONLY).unwrap().to_str().unwrap();
        assert!(csp.contains("frame-ancestors 'self'"), "{csp}");
        assert!(csp.ends_with("; report-uri https://csp.example.com/report"));
        assert!(headers.get(CSP_ENFORCE).is_none());
        assert_eq!(headers.get("x-frame-options").unwrap(), "SAMEORIGIN");
    }

    #[test]
    fn an_error_response_is_never_framed() {
        use axum::http::StatusCode;
        for (status, framed) in [
            (StatusCode::OK, true),
            (StatusCode::INTERNAL_SERVER_ERROR, false),
        ] {
            let mut response = Response::new(Body::empty());
            *response.status_mut() = status;
            response.extensions_mut().insert(FramePolicy::same_origin());
            assert_eq!(frame_policy(&mut response).is_some(), framed, "{status}");
            assert!(response.extensions().get::<FramePolicy>().is_none());
        }
    }

    /// The route walk in `theme_gallery_test` sees what each route answers
    /// to a GET; this sees every handler: the preview page alone asks.
    #[test]
    fn only_the_preview_page_asks_to_be_framed() {
        fn callers(dir: &std::path::Path, found: &mut Vec<String>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    callers(&path, found);
                } else if path.extension().is_some_and(|e| e == "rs")
                    && !path.ends_with("middleware/security_headers.rs")
                {
                    let source = std::fs::read_to_string(&path).unwrap();
                    for _ in source.matches("FramePolicy::same_origin()") {
                        found.push(path.display().to_string());
                    }
                }
            }
        }
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut found = Vec::new();
        callers(&src, &mut found);
        assert_eq!(
            found,
            [src.join("routes/theme_sheet.rs").display().to_string()]
        );
    }

    /// The policy of a page with a map: `img-src` gains the tile origin and
    /// nothing else changes; a page without one keeps the plain policy.
    #[test]
    fn a_map_page_may_load_tiles_and_nothing_else_changes() {
        let security = SecurityHeaders::default().with_tile_origin(Some(OSM));
        let mut plain = HeaderMap::new();
        apply(&mut plain, &security, false, None, None);
        assert_eq!(
            plain.get(CSP_ENFORCE).unwrap(),
            DEFAULT_CSP.to_str().unwrap()
        );
        let mut map = HeaderMap::new();
        apply(&mut map, &security, false, None, Some(MapPolicy::tiles()));
        let csp = map.get(CSP_ENFORCE).unwrap().to_str().unwrap();
        assert_eq!(
            csp,
            DEFAULT_CSP.to_str().unwrap().replace(
                "img-src 'self' data:",
                "img-src 'self' data: https://tile.openstreetmap.org"
            )
        );
        assert_eq!(map.get("x-frame-options").unwrap(), "DENY");
        for (name, value) in &plain {
            if name != CSP_ENFORCE {
                assert_eq!(map.get(name), Some(value), "{name}");
            }
        }
    }

    /// Maps off for the install: a map page gets the plain policy.
    #[test]
    fn with_maps_off_a_map_page_keeps_the_plain_policy() {
        let security = SecurityHeaders::default().with_tile_origin(None);
        let mut headers = HeaderMap::new();
        apply(
            &mut headers,
            &security,
            false,
            None,
            Some(MapPolicy::tiles()),
        );
        assert_eq!(
            headers.get(CSP_ENFORCE).unwrap(),
            DEFAULT_CSP.to_str().unwrap()
        );
    }

    #[test]
    fn the_map_exception_combines_with_the_frame_one_and_keeps_report_only() {
        let security = from_map(&[
            ("CSP_REPORT_ONLY", "true"),
            ("CSP_REPORT_URI", "https://csp.example.com/report"),
        ])
        .with_tile_origin(Some(OSM));
        let mut headers = HeaderMap::new();
        apply(
            &mut headers,
            &security,
            false,
            Some(FramePolicy::same_origin()),
            Some(MapPolicy::tiles()),
        );
        let csp = headers.get(CSP_REPORT_ONLY).unwrap().to_str().unwrap();
        assert!(csp.contains("frame-ancestors 'self'"), "{csp}");
        assert!(
            csp.contains("img-src 'self' data: https://tile.openstreetmap.org;"),
            "{csp}"
        );
        assert!(csp.ends_with("; report-uri https://csp.example.com/report"));
        assert!(headers.get(CSP_ENFORCE).is_none());
        assert_eq!(headers.get("x-frame-options").unwrap(), "SAMEORIGIN");
    }

    /// An error page that replaced a map page, and a `304`, never load tiles.
    #[test]
    fn only_a_success_loads_tiles() {
        use axum::http::StatusCode;
        for (status, tiles) in [
            (StatusCode::OK, true),
            (StatusCode::NOT_FOUND, false),
            (StatusCode::INTERNAL_SERVER_ERROR, false),
            (StatusCode::NOT_MODIFIED, false),
        ] {
            let mut response = Response::new(Body::empty());
            *response.status_mut() = status;
            response.extensions_mut().insert(MapPolicy::tiles());
            assert_eq!(map_policy(&mut response).is_some(), tiles, "{status}");
            assert!(response.extensions().get::<MapPolicy>().is_none());
        }
    }

    /// A page records its map while it is drawn; the scope turns that into
    /// the extension, and a page that recorded nothing gets none.
    #[tokio::test]
    async fn a_drawn_map_page_is_marked() {
        let marked = scope_map_page(async {
            record_map_page();
            Response::new(Body::empty())
        })
        .await;
        assert!(marked.extensions().get::<MapPolicy>().is_some());
        let plain = scope_map_page(async { Response::new(Body::empty()) }).await;
        assert!(plain.extensions().get::<MapPolicy>().is_none());
        // Outside a scope, recording is a no-op.
        record_map_page();
    }

    /// Only the page cache, restoring a page stored with a map, and the
    /// scope above make the extension; only the one way a page attaches an
    /// asset (`routes::helpers::merge_page_assets`) records a map page for
    /// that scope. Comments are not calls.
    #[test]
    fn only_the_kernel_marks_a_map_page() {
        fn callers(dir: &std::path::Path, call: &str, found: &mut Vec<String>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    callers(&path, call, found);
                } else if path.extension().is_some_and(|e| e == "rs")
                    && !path.ends_with("middleware/security_headers.rs")
                {
                    let source = std::fs::read_to_string(&path).unwrap();
                    let code = source
                        .lines()
                        .filter(|line| !line.trim_start().starts_with("//"))
                        .flat_map(|line| line.matches(call));
                    for _ in code {
                        found.push(path.display().to_string());
                    }
                }
            }
        }
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        for (call, only) in [
            ("MapPolicy::tiles(", "middleware/page_cache.rs"),
            ("record_map_page(", "routes/helpers.rs"),
        ] {
            let mut found = Vec::new();
            callers(&src, call, &mut found);
            assert_eq!(found, [src.join(only).display().to_string()], "{call}");
        }
    }

    const OSM: &str = "https://tile.openstreetmap.org";

    // Whether `X-Forwarded-Proto` earns HSTS is decided by
    // `client_addr::forwarded_https` (unit tested there) and exercised through
    // the real middleware, with a trusted and an untrusted socket peer, in
    // `tests/forwarded_proto_hsts_test.rs`.

    #[test]
    fn the_policy_names_no_cdn_and_closes_forms_bases_and_objects() {
        let csp = DEFAULT_CSP.to_str().unwrap();
        assert!(!csp.contains("jsdelivr"), "{csp}");
        assert!(!csp.contains("https:"), "no other origin: {csp}");
        for directive in ["form-action 'self'", "base-uri 'none'", "object-src 'none'"] {
            assert!(
                csp.split(';').any(|d| d.trim() == directive),
                "{directive} missing from {csp}"
            );
        }
    }

    #[test]
    fn a_consent_page_may_post_to_its_clients_origin_alone() {
        let security = SecurityHeaders::default();
        let mut headers = HeaderMap::new();
        apply(&mut headers, &security, false, None, None);
        let origin = FormActionOrigin::for_redirect("https://app.example.com:8443/cb?x=1").unwrap();
        widen_form_action(&mut headers, &security, &origin);
        let csp = headers[CSP_ENFORCE].to_str().unwrap();
        assert!(
            csp.contains("form-action 'self' https://app.example.com:8443;"),
            "{csp}"
        );
        // Everything else is the site's policy.
        assert_eq!(
            csp.replace(" https://app.example.com:8443", ""),
            DEFAULT_CSP.to_str().unwrap()
        );

        // In report only mode the report only policy is the one widened.
        let report_only = from_map(&[("CSP_REPORT_ONLY", "1")]);
        let mut headers = HeaderMap::new();
        apply(&mut headers, &report_only, false, None, None);
        widen_form_action(&mut headers, &report_only, &origin);
        assert!(
            headers[CSP_REPORT_ONLY]
                .to_str()
                .unwrap()
                .contains("form-action 'self' https://app.example.com:8443;")
        );
    }

    #[test]
    fn only_an_origin_or_an_apps_own_scheme_widens_form_action() {
        let source = |uri: &str| FormActionOrigin::for_redirect(uri).map(|o| o.0);
        assert_eq!(
            source("http://127.0.0.1:51234/callback").as_deref(),
            Some("http://127.0.0.1:51234")
        );
        assert_eq!(
            source("com.example.app:/oauth/callback").as_deref(),
            Some("com.example.app:")
        );
        for refused in [
            "javascript:alert(1)",
            "data:text/html,x",
            "not a url",
            "https://bad host/",
        ] {
            assert_eq!(source(refused), None, "{refused}");
        }
    }
}
