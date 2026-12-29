//! Telemetry: what one request (or one queue job) did, and how long it took.
//!
//! See `docs/design/tracing-and-performance-tests.md`. Three pieces:
//!
//! - [`profile`]: per-request counters in a task-local scope, filled in by the
//!   few choke points every query, cache call, plugin call, render and
//!   outgoing request passes through.
//! - [`query_listener`]: the `tracing` layer that turns sqlx's own statement
//!   event into a counted query, so no call site is wrapped.
//! - [`fingerprint`]: a statement's name without its values.
//!
//! Spans use the tracing target [`TARGET`] at `TRACE` level. With export off
//! nothing is interested in that target, so every one of those callsites is
//! disabled once and costs an atomic load afterwards.

pub mod export;
pub mod fingerprint;
mod one_line;
pub mod profile;
pub mod query_listener;

pub use profile::{RequestProfile, RequestProfileSnapshot};

/// The tracing target every telemetry span uses (`Design-Web-Layer.md` named it).
pub const TARGET: &str = "trovato::telemetry";

/// The log filter when `RUST_LOG` is not set.
pub const DEFAULT_LOG_FILTER: &str = "info,sqlx=warn";

/// The log filter the server runs with, given the value of `RUST_LOG`.
///
/// A `RUST_LOG` that parses wins in full; with none, or one that does not
/// parse, the filter is [`DEFAULT_LOG_FILTER`], as `main` always chose.
/// `RUST_LOG=info,tower_http=debug,sqlx=warn` logs every request at DEBUG,
/// which the default does not.
pub fn log_filter(rust_log: Option<&str>) -> tracing_subscriber::EnvFilter {
    rust_log
        .and_then(|value| tracing_subscriber::EnvFilter::builder().parse(value).ok())
        .unwrap_or_else(|| tracing_subscriber::EnvFilter::new(DEFAULT_LOG_FILTER))
}

/// The server's `tracing` subscriber: the `fmt` log under `filter`, the query
/// listener, the site log (`log`, at `INFO` and above), and, when `export`
/// holds a provider, the layer that exports telemetry spans through it.
///
/// Built as two different stacks rather than one with an optional layer: an
/// absent `Option` layer still changes how callsite interest is combined, and
/// with export off the subscriber must be exactly what it was before export
/// existed (`tracing_off_test` builds it here too).
///
/// Every event is one line of the log (`one_line.rs`): text a
/// plugin or a visitor chose, inside an error for one, starts no line of its own.
///
/// The site log takes its own level decision (warn and error, and the
/// allowlisted info events), so it sits beside `filter` rather than under it:
/// a quiet `RUST_LOG=error` must not empty the admin's log.
///
/// # Panics
///
/// If `export` is given twice in one process (see [`export::install`]).
pub fn subscriber<W>(
    writer: W,
    filter: tracing_subscriber::EnvFilter,
    log: crate::system_log::SystemLogLayer,
    export: Option<opentelemetry_sdk::trace::SdkTracerProvider>,
) -> tracing::Dispatch
where
    W: for<'w> tracing_subscriber::fmt::MakeWriter<'w> + Send + Sync + 'static,
{
    use tracing_subscriber::Layer as _;
    use tracing_subscriber::layer::SubscriberExt as _;
    let base = tracing_subscriber::registry()
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(one_line::OneLine(writer))
                .with_filter(filter),
        )
        // Counts every sqlx statement into the request in scope.
        .with(query_listener::query_listener())
        .with(log.with_filter(tracing_subscriber::filter::LevelFilter::INFO));
    match export {
        Some(provider) => tracing::Dispatch::new(base.with(export::install(provider))),
        None => tracing::Dispatch::new(base),
    }
}

/// Run one template render of `kind` (`page`, `item`, `element`, `admin`)
/// inside its `template.render` span, counted into the request.
pub fn render<T>(kind: &'static str, f: impl FnOnce() -> T) -> T {
    let _span = tracing::trace_span!(
        target: TARGET,
        "template.render",
        trovato.template.kind = kind,
    )
    .entered();
    profile::render(f)
}

/// The `http.client` span of one outgoing request, counted into the request in
/// scope. Carries the method and the host only: a path or query string can
/// hold a token.
pub fn outgoing_span(method: &str, url: &str) -> tracing::Span {
    profile::count_outgoing();
    tracing::trace_span!(
        target: TARGET,
        "http.client",
        otel.kind = "client",
        http.request.method = method,
        server.address = %server_address(url),
        http.response.status_code = tracing::field::Empty,
        gen_ai.provider.name = tracing::field::Empty,
        gen_ai.request.model = tracing::field::Empty,
    )
}

/// Send an outgoing request inside its `http.client` span, counted into the
/// request in scope: the one way the kernel sends HTTP.
///
/// # Errors
///
/// Whatever building or sending the request returns.
pub async fn send(builder: reqwest::RequestBuilder) -> reqwest::Result<reqwest::Response> {
    send_with(builder, |_| {}).await
}

/// [`send`], letting `annotate` record more fields on the span first (the AI
/// host function records the provider and the model).
///
/// # Errors
///
/// Whatever building or sending the request returns.
pub async fn send_with(
    builder: reqwest::RequestBuilder,
    annotate: impl FnOnce(&tracing::Span),
) -> reqwest::Result<reqwest::Response> {
    let (client, request) = builder.build_split();
    let request = request?;
    // A plugin chooses the method: only a standard one is named.
    let span = outgoing_span(method_label(request.method()), request.url().as_str());
    annotate(&span);
    let response = tracing::Instrument::instrument(client.execute(request), span.clone()).await;
    if let Ok(r) = response.as_ref() {
        span.record("http.response.status_code", r.status().as_u16());
    }
    response
}

/// The method as telemetry names it, in the request spans (telemetry's and the
/// log's) and the `method` label of the request metrics: one of the standard
/// methods, or `_OTHER` (the OpenTelemetry convention). An invented method is
/// text the client chose, so it must not reach a span, a log line or a metric,
/// where it would also add a series per method for the life of the process.
pub fn method_label(method: &axum::http::Method) -> &'static str {
    use axum::http::Method;
    match *method {
        Method::GET => "GET",
        Method::HEAD => "HEAD",
        Method::POST => "POST",
        Method::PUT => "PUT",
        Method::DELETE => "DELETE",
        Method::CONNECT => "CONNECT",
        Method::OPTIONS => "OPTIONS",
        Method::TRACE => "TRACE",
        Method::PATCH => "PATCH",
        _ => "_OTHER",
    }
}

/// The span `TraceLayer` makes for each request: the method and the matched
/// route template, never the URI.
///
/// `TraceLayer::new_for_http()` records `uri=` with its query string, and
/// `RUST_LOG=tower_http=debug` (the default before B428) prints that span on
/// every log line inside a request, so a search term, a reset token or an
/// email in a URL reached the log.
pub fn http_trace_span<B>(request: &axum::http::Request<B>) -> tracing::Span {
    let route = request
        .extensions()
        .get::<axum::extract::MatchedPath>()
        .map_or(crate::middleware::query_profiler::UNMATCHED_ROUTE, |m| {
            m.as_str()
        });
    // The target `tower_http` uses for its own span, so `RUST_LOG=tower_http=debug`
    // keeps showing it exactly where it did.
    tracing::debug_span!(
        target: "tower_http::trace::make_span",
        "request",
        // Displayed, as before, so the log still reads `method=GET`.
        method = %method_label(request.method()),
        route = route,
        version = ?request.version(),
    )
}

/// The kernel's `TraceLayer`, with [`http_trace_span`] as its span.
pub fn trace_layer() -> tower_http::trace::TraceLayer<
    tower_http::classify::SharedClassifier<tower_http::classify::ServerErrorsAsFailures>,
    fn(&axum::http::Request<axum::body::Body>) -> tracing::Span,
> {
    tower_http::trace::TraceLayer::new_for_http().make_span_with(
        http_trace_span::<axum::body::Body>
            as fn(&axum::http::Request<axum::body::Body>) -> tracing::Span,
    )
}

/// The `cache.bin` of a Redis cache key: its first `:`-separated segment when
/// that is a plain lowercase name, otherwise `other`.
///
/// Only the first segment, and only when it is a name, because the rest of a
/// key is an id, a term or a user's value, and a span attribute must carry
/// none of those.
pub fn cache_bin(key: &str) -> &str {
    let first = key.split(':').next().unwrap_or("");
    if !first.is_empty()
        && first.len() <= 32
        && first.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
    {
        first
    } else {
        "other"
    }
}

/// The host of an outgoing URL, for `server.address`: never its path, query
/// or credentials.
pub fn server_address(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .unwrap_or_else(|| "invalid".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tracing::level_filters::LevelFilter;
    use tracing_subscriber::layer::Layer;

    /// The most verbose level `filter` can enable anywhere.
    fn most_verbose(filter: &tracing_subscriber::EnvFilter) -> Option<LevelFilter> {
        <tracing_subscriber::EnvFilter as Layer<tracing_subscriber::Registry>>::max_level_hint(
            filter,
        )
    }

    #[test]
    fn with_no_rust_log_the_filter_is_the_default_and_logs_nothing_at_debug() {
        let filter = log_filter(None);
        assert_eq!(filter.to_string(), default_filter_text());
        assert_eq!(most_verbose(&filter), Some(LevelFilter::INFO));
    }

    #[test]
    fn rust_log_wins_in_full() {
        let filter = log_filter(Some("info,tower_http=debug,sqlx=warn"));
        assert_eq!(most_verbose(&filter), Some(LevelFilter::DEBUG));
        assert!(filter.to_string().contains("tower_http=debug"), "{filter}");
        // Quieter than the default wins too.
        assert_eq!(
            most_verbose(&log_filter(Some("error"))),
            Some(LevelFilter::ERROR)
        );
    }

    #[test]
    fn a_rust_log_that_does_not_parse_falls_back_to_the_default() {
        assert_eq!(
            log_filter(Some("info,tower_http=nonsense[")).to_string(),
            default_filter_text()
        );
    }

    /// Whether `filter` lets through an INFO event on the target sqlx gives a
    /// PostgreSQL `NOTICE`, which is how a migration's `RAISE NOTICE` reaches
    /// the log.
    fn notice_enabled(filter: tracing_subscriber::EnvFilter) -> bool {
        use tracing_subscriber::layer::SubscriberExt;
        let subscriber = tracing_subscriber::registry().with(filter);
        tracing::subscriber::with_default(
            subscriber,
            || tracing::event_enabled!(target: "sqlx::postgres::notice", tracing::Level::INFO),
        )
    }

    #[test]
    fn the_default_filter_hides_migration_notices_and_the_upgrade_override_shows_them() {
        // UPGRADING.md tells an operator to run the stage copy conversion
        // with this RUST_LOG, because its report is a `RAISE NOTICE`, which
        // the default `sqlx=warn` drops.
        assert!(!notice_enabled(log_filter(None)));
        assert!(notice_enabled(log_filter(Some(
            "info,sqlx=warn,sqlx::postgres::notice=info"
        ))));
    }

    /// The default filter, as text.
    fn default_filter_text() -> String {
        tracing_subscriber::EnvFilter::new(DEFAULT_LOG_FILTER).to_string()
    }

    #[test]
    fn a_cache_bin_is_the_name_segment_only() {
        assert_eq!(cache_bin("search_settings"), "search_settings");
        assert_eq!(cache_bin("item:0192-abc"), "item");
        assert_eq!(cache_bin("st:0192:item:1"), "st");
        assert_eq!(cache_bin("Jane@Example.com:x"), "other");
        assert_eq!(cache_bin(""), "other");
        assert_eq!(cache_bin("t:0192"), "t");
    }

    #[test]
    fn a_server_address_drops_everything_but_the_host() {
        assert_eq!(
            server_address("https://user:secret@api.example.com/v1/x?token=abc"),
            "api.example.com"
        );
        assert_eq!(server_address("not a url"), "invalid");
    }
}
