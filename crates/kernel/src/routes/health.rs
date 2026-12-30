//! Health probes (`docs/design/upgrades-and-probes.md` §5).
//!
//! - `/health/live`: the process answers. Checks nothing, so a database blip
//!   never makes Kubernetes restart a pod.
//! - `/health/ready`: Postgres and Redis answer and the server is not draining.
//!   The full application only serves once the schema it needs is there and
//!   its plugins are loaded; before that, [`waiting_router`] answers 503.
//! - `/health`: as it always was, 200 when Postgres and Redis answer.
//!
//! Postgres and Redis are checked at most once a second per process, behind a
//! single-flight lock, whatever the probe rate. An anonymous caller gets only
//! the status word; pool statistics and the services report go to a loopback
//! caller with no forwarding header, or to the holder of `HEALTH_TOKEN`.

use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use crate::routes::routing::get;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use serde::Serialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio_util::sync::{CancellationToken, WaitForCancellationFutureOwned};
use tokio_util::task::TaskTracker;
use tokio_util::task::task_tracker::TaskTrackerToken;

use crate::state::AppState;

/// The probe paths, whatever the method. Middleware that only rewrites or
/// gates by path (maintenance, redirects, aliases, language, the installer
/// check) asks this; middleware that costs a session or a rate-limit bucket
/// asks [`is_probe`], which exempts reads only.
pub fn is_probe_path(path: &str) -> bool {
    matches!(path, "/health" | "/health/live" | "/health/ready")
}

/// A probe request: `GET` or `HEAD` on a probe path. The exemptions that
/// remove a cost a visitor would pay (rate limits, credential lookups, the
/// session index) ask this, so any other method on these paths, which answers
/// 405 through the themed error page, is charged like any other request.
pub fn is_probe(method: &axum::http::Method, path: &str) -> bool {
    matches!(*method, axum::http::Method::GET | axum::http::Method::HEAD) && is_probe_path(path)
}

/// A request whose `Authorization: Bearer` is an operator's token, not a
/// user's credential: a probe (`HEALTH_TOKEN`), a read of `/metrics`
/// (`METRICS_TOKEN`), or the reverse proxy's certificate check
/// (`DOMAIN_CHECK_SECRET`). The API token and JWT middleware leave these
/// alone.
pub fn carries_operator_token(method: &axum::http::Method, path: &str) -> bool {
    matches!(*method, axum::http::Method::GET | axum::http::Method::HEAD)
        && (is_probe_path(path) || path == "/metrics" || path == "/_tenant/domain-allowed")
}

/// How long one dependency check is reused.
const CHECK_TTL: Duration = Duration::from_secs(1);

/// How long one dependency check may take before it counts as down.
const CHECK_TIMEOUT: Duration = Duration::from_secs(2);

/// Readiness state shared by the probes and the shutdown path.
pub struct Probes {
    draining: AtomicBool,
    last: tokio::sync::Mutex<Option<(Instant, Dependencies)>>,
    token: Option<String>,
}

#[derive(Clone, Copy, Debug)]
struct Dependencies {
    postgres: bool,
    redis: bool,
}

impl Probes {
    /// `token` is `HEALTH_TOKEN`: its holder sees the details from anywhere.
    pub fn new(token: Option<String>) -> Self {
        Self {
            draining: AtomicBool::new(false),
            last: tokio::sync::Mutex::new(None),
            token,
        }
    }

    /// Report not ready from now on (at the shutdown signal).
    pub fn start_draining(&self) {
        self.draining.store(true, Ordering::SeqCst);
    }

    /// Whether shutdown has begun.
    pub fn is_draining(&self) -> bool {
        self.draining.load(Ordering::SeqCst)
    }

    /// Postgres and Redis, checked at most once per [`CHECK_TTL`]. Concurrent
    /// callers wait for the check in progress and share its answer.
    async fn dependencies(&self, state: &AppState) -> Dependencies {
        let mut last = self.last.lock().await;
        if let Some((at, deps)) = *last
            && at.elapsed() < CHECK_TTL
        {
            return deps;
        }
        let (postgres, redis) = tokio::join!(
            tokio::time::timeout(CHECK_TIMEOUT, state.postgres_healthy()),
            tokio::time::timeout(CHECK_TIMEOUT, state.redis_healthy()),
        );
        let deps = Dependencies {
            postgres: postgres.unwrap_or(false),
            redis: redis.unwrap_or(false),
        };
        *last = Some((Instant::now(), deps));
        deps
    }

    /// Whether the caller may see the details: the token holder, or a loopback
    /// peer that is not a reverse proxy relaying someone else.
    fn is_trusted(&self, request: &Request) -> bool {
        is_operator(request, self.token.as_deref())
    }
}

/// Whether `request` comes from an operator: it carries `token` as its bearer
/// token (compared in constant time), or it comes from a loopback peer and
/// is not a reverse proxy on the same host relaying someone else (no
/// `Forwarded`, `X-Forwarded-For` or `X-Real-IP`). The health details and
/// `/metrics` both answer only this.
pub(crate) fn is_operator(request: &Request, token: Option<&str>) -> bool {
    let headers = request.headers();
    if let Some(expected) = token
        && let Some(given) = bearer(headers)
        // Digests, so the comparison is constant time in the length too.
        && bool::from(Sha256::digest(given.as_bytes()).ct_eq(&Sha256::digest(expected.as_bytes())))
    {
        return true;
    }
    let loopback = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .is_some_and(|ConnectInfo(addr)| addr.ip().to_canonical().is_loopback());
    let forwarded = ["x-forwarded-for", "forwarded", "x-real-ip"]
        .iter()
        .any(|h| headers.contains_key(*h));
    loopback && !forwarded
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
}

/// A probe answer: never cached by anything in between.
fn answer(status: StatusCode, body: serde_json::Value) -> Response {
    (status, [(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
}

fn status_code(ok: bool) -> StatusCode {
    if ok {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    }
}

/// Database connection pool statistics, for a trusted caller.
#[derive(Debug, Serialize)]
struct PoolHealth {
    /// Current number of connections in the pool.
    size: u32,
    /// Number of idle (unused) connections.
    idle: u32,
    /// Number of actively used connections.
    active: u32,
    /// Pool utilization as a percentage (active / size * 100).
    utilization_pct: u32,
}

async fn live() -> Response {
    answer(StatusCode::OK, json!({"status": "alive"}))
}

async fn ready(State(state): State<AppState>, request: Request) -> Response {
    let probes = state.probes();
    let deps = probes.dependencies(&state).await;
    let draining = probes.is_draining();
    let ok = deps.postgres && deps.redis && !draining;
    let word = if ok { "ready" } else { "not ready" };
    if !probes.is_trusted(&request) {
        return answer(status_code(ok), json!({"status": word}));
    }
    answer(
        status_code(ok),
        json!({
            "status": word,
            "postgres": deps.postgres,
            "redis": deps.redis,
            "draining": draining,
        }),
    )
}

async fn health(State(state): State<AppState>, request: Request) -> Response {
    let probes = state.probes();
    let deps = probes.dependencies(&state).await;
    let ok = deps.postgres && deps.redis;
    let word = if ok { "healthy" } else { "unhealthy" };
    if !probes.is_trusted(&request) {
        return answer(status_code(ok), json!({"status": word}));
    }

    let size = state.db().size();
    let idle = state.db().num_idle() as u32;
    let active = size.saturating_sub(idle);
    let pool = PoolHealth {
        size,
        idle,
        active,
        utilization_pct: (active * 100).checked_div(size).unwrap_or(0),
    };
    // The full service report (circuit breaker states and so on).
    // Bounded like the cached checks: two of them, uncached, run inside it.
    let services = tokio::time::timeout(CHECK_TIMEOUT * 2, state.health_report())
        .await
        .ok();
    answer(
        status_code(ok),
        json!({
            "status": word,
            "postgres": deps.postgres,
            "redis": deps.redis,
            "pool": pool,
            "ai": tokio::time::timeout(CHECK_TIMEOUT,state.ai_providers().ai_status()).await.map_or("unknown",|s|s.state),
            "services": services,
        }),
    )
}

/// The probe routes of the running application.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/health", get(health))
        .route("/health/live", get(live))
        .route("/health/ready", get(ready))
}

/// What `serve` answers while it waits for its schema
/// (`MIGRATE_ON_START=false`): alive, not ready, nothing else.
pub fn waiting_router() -> Router {
    Router::new()
        .route("/health/live", get(live))
        .route(
            "/health/ready",
            get(|| async {
                answer(
                    StatusCode::SERVICE_UNAVAILABLE,
                    json!({"status": "not ready"}),
                )
            }),
        )
        .route(
            "/health",
            get(|| async {
                answer(
                    StatusCode::SERVICE_UNAVAILABLE,
                    json!({"status": "unhealthy"}),
                )
            }),
        )
        .fallback(|| async { StatusCode::SERVICE_UNAVAILABLE })
}

/// How long the waiting server's accepted connections get, from the start of
/// the hand-over, before what is left of them is closed.
const HAND_OVER_BOUND: Duration = Duration::from_secs(2);

/// The socket `serve` binds while it waits for its schema
/// (`MIGRATE_ON_START=false`), and the probe-only server answering on it.
///
/// Dropped without [`hand_over`](Self::hand_over), it stops serving, closes
/// its connections and releases the port.
pub struct WaitingServer {
    /// `None` only once handed over.
    listener: Option<std::net::TcpListener>,
    /// Cancelled when the hand-over starts: accept nothing more, close idle
    /// kept-alive connections, answer the rest with `Connection: close`.
    stop: CancellationToken,
    /// Cancelled once the connections have had [`HAND_OVER_BOUND`]: every
    /// connection still open reads end of file and closes.
    cut: CancellationToken,
    /// One token per accepted connection, dropped when it closes.
    connections: TaskTracker,
    /// Resolves once the accept loop has seen the stop, by which time every
    /// connection it accepted is tracked in `connections`.
    stopped: Option<tokio::sync::oneshot::Receiver<()>>,
    /// The server: the accept loop, never ending by itself, under axum.
    task: tokio::task::JoinHandle<()>,
}

impl WaitingServer {
    /// Answer the probes with [`waiting_router`] on `listener`, which must be
    /// nonblocking, until [`hand_over`](Self::hand_over).
    pub fn start(listener: std::net::TcpListener) -> std::io::Result<Self> {
        let stop = CancellationToken::new();
        let cut = CancellationToken::new();
        let connections = TaskTracker::new();
        let (stopped_tx, stopped) = tokio::sync::oneshot::channel();
        let probe_listener = ProbeListener {
            inner: tokio::net::TcpListener::from_std(listener.try_clone()?)?,
            stop: stop.clone(),
            cut: cut.clone(),
            connections: connections.clone(),
            accepting: Some(stopped_tx),
        };
        let stopping = stop.clone();
        let app = waiting_router().layer(axum::middleware::map_response(
            move |mut response: Response| {
                let stopping = stopping.clone();
                async move {
                    // Answered after the hand-over started: tell the client
                    // not to send another request on this connection.
                    if stopping.is_cancelled() {
                        response.headers_mut().insert(
                            header::CONNECTION,
                            header::HeaderValue::from_static("close"),
                        );
                    }
                    response
                }
            },
        ));
        let task = tokio::spawn(async move {
            let _ = axum::serve(probe_listener, app).await;
        });
        Ok(Self {
            listener: Some(listener),
            stop,
            cut,
            connections,
            stopped: Some(stopped),
            task,
        })
    }

    /// Start the hand-over: from the accept loop's next turn no connection is
    /// accepted, so every new one waits in the socket's backlog for the full
    /// server. A connection already accepted is still answered, once, with
    /// `Connection: close`, whether its request arrived before this or
    /// arrives after; one idle between requests on a kept-alive connection is
    /// closed.
    pub fn stop_accepting(&self) {
        self.stop.cancel();
    }

    /// Stop answering probes and give the socket to the full server.
    ///
    /// The socket is handed over as soon as the waiting server has stopped
    /// accepting, without waiting for the connections it already has: those
    /// finish alongside the full server. No connection is dropped unanswered
    /// on the way. Those still in the backlog are left there for the full
    /// server, and every one the waiting server has accepted gets an answer
    /// to the request it sends within 2 seconds of the start of the
    /// hand-over (see [`stop_accepting`](Self::stop_accepting)). After that,
    /// whatever is left (a client holding a half-sent request, or one that
    /// never sends) is closed.
    ///
    /// What a client may lose is a request it sends on a kept-alive
    /// connection after an answer already told it `Connection: close`, or
    /// after that connection sat idle when the hand-over started, as with any
    /// server closing an idle connection. A pipelined request whose bytes
    /// were split around an earlier answer counts as idle too, and a client
    /// that pipelines must be ready to send such a request again (RFC 9112,
    /// section 9.3.2).
    ///
    /// Never hangs: waiting for the accept loop to stop is bounded too.
    pub async fn hand_over(mut self) -> std::io::Result<tokio::net::TcpListener> {
        self.stop_accepting();
        let deadline = tokio::time::Instant::now() + HAND_OVER_BOUND;
        if let Some(stopped) = self.stopped.take() {
            // Ok or closed: either way the loop accepts nothing more.
            let _ = tokio::time::timeout_at(deadline, stopped).await;
        }
        // The loop now waits forever without accepting. It stays until the
        // connections are done: ending axum's server starts the graceful
        // shutdown of every connection it accepted, which closes one that
        // has not sent its request yet.
        let server = self.task.abort_handle();
        let connections = self.connections.clone();
        let cut = self.cut.clone();
        connections.close();
        tokio::spawn(async move {
            if tokio::time::timeout_at(deadline, connections.wait())
                .await
                .is_err()
            {
                cut.cancel();
            }
            server.abort();
        });
        let Some(listener) = self.listener.take() else {
            return Err(std::io::Error::other(
                "the waiting server was already handed over",
            ));
        };
        tokio::net::TcpListener::from_std(listener)
    }
}

impl Drop for WaitingServer {
    fn drop(&mut self) {
        // Not handed over: stop serving now and close every connection.
        if self.listener.is_some() {
            self.stop.cancel();
            self.cut.cancel();
            self.task.abort();
        }
    }
}

/// The waiting server's side of its listening socket: accepts until the
/// hand-over starts, then nothing, leaving the backlog to the full server.
struct ProbeListener {
    inner: tokio::net::TcpListener,
    stop: CancellationToken,
    cut: CancellationToken,
    connections: TaskTracker,
    /// Dropped once the loop has seen the stop. A socket accepted before
    /// that is tracked before `accept` returns it, and the server hands it
    /// to a task of its own before calling `accept` again, so when this is
    /// dropped every accepted connection is tracked.
    accepting: Option<tokio::sync::oneshot::Sender<()>>,
}

impl axum::serve::Listener for ProbeListener {
    type Io = ProbeConnection;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            let accepted = tokio::select! {
                biased;
                () = self.stop.cancelled() => None,
                accepted = self.inner.accept() => Some(accepted),
            };
            let Some(accepted) = accepted else {
                self.accepting = None;
                return std::future::pending().await;
            };
            match accepted {
                Ok((stream, addr)) => {
                    let connection = ProbeConnection {
                        stream,
                        idle: false,
                        stop: Box::pin(self.stop.clone().cancelled_owned()),
                        cut: Box::pin(self.cut.clone().cancelled_owned()),
                        _tracked: self.connections.token(),
                    };
                    return (connection, addr);
                }
                // As axum's own listener does: a connection that failed
                // before it was accepted is skipped; anything else (out of
                // file descriptors) is waited out.
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::ConnectionRefused
                            | std::io::ErrorKind::ConnectionAborted
                            | std::io::ErrorKind::ConnectionReset
                    ) => {}
                Err(_) => {
                    tokio::select! {
                        () = self.stop.cancelled() => {}
                        () = tokio::time::sleep(Duration::from_secs(1)) => {}
                    }
                }
            }
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        self.inner.local_addr()
    }
}

/// A connection the waiting server accepted.
struct ProbeConnection {
    stream: tokio::net::TcpStream,
    /// An answer was written and no request byte has been read since: the
    /// connection waits between requests.
    idle: bool,
    stop: Pin<Box<WaitForCancellationFutureOwned>>,
    cut: Pin<Box<WaitForCancellationFutureOwned>>,
    _tracked: TaskTrackerToken,
}

impl ProbeConnection {
    /// Whether the hand-over has given up on this connection, registering
    /// for the wake-up if not.
    fn is_cut(&mut self, cx: &mut Context<'_>) -> bool {
        self.cut.as_mut().poll(cx).is_ready()
    }

    /// Whether a read with nothing to read should end the connection: the
    /// hand-over gave up on it, or started while it sat idle. Registers for
    /// both wake-ups either way, since the server may not read again after
    /// its next answer until something wakes it.
    fn ends_on_pending_read(&mut self, cx: &mut Context<'_>) -> bool {
        let stopped = self.stop.as_mut().poll(cx).is_ready();
        self.is_cut(cx) || (self.idle && stopped)
    }
}

impl AsyncRead for ProbeConnection {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let this = self.get_mut();
        if this.is_cut(cx) {
            return Poll::Ready(Ok(()));
        }
        let before = buf.filled().len();
        match Pin::new(&mut this.stream).poll_read(cx, buf) {
            Poll::Ready(Ok(())) => {
                if buf.filled().len() > before {
                    this.idle = false;
                }
                Poll::Ready(Ok(()))
            }
            Poll::Ready(Err(e)) => Poll::Ready(Err(e)),
            // End of file, which closes the connection.
            Poll::Pending if this.ends_on_pending_read(cx) => Poll::Ready(Ok(())),
            Poll::Pending => Poll::Pending,
        }
    }
}

impl AsyncWrite for ProbeConnection {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        let this = self.get_mut();
        let written = Pin::new(&mut this.stream).poll_write(cx, buf);
        this.after_write(cx, written)
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[std::io::IoSlice<'_>],
    ) -> Poll<std::io::Result<usize>> {
        let this = self.get_mut();
        let written = Pin::new(&mut this.stream).poll_write_vectored(cx, bufs);
        this.after_write(cx, written)
    }

    fn is_write_vectored(&self) -> bool {
        self.stream.is_write_vectored()
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.get_mut().stream).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.get_mut().stream).poll_shutdown(cx)
    }
}

impl ProbeConnection {
    /// Note an answer written, and fail a write the client is not taking
    /// once the hand-over has given up on the connection.
    fn after_write(
        &mut self,
        cx: &mut Context<'_>,
        written: Poll<std::io::Result<usize>>,
    ) -> Poll<std::io::Result<usize>> {
        match written {
            Poll::Ready(Ok(n)) => {
                if n > 0 {
                    self.idle = true;
                    // The hand-over has started, so the server must read
                    // again to find the connection idle and close it: wake it
                    // rather than leave that to the bound.
                    if self.stop.as_mut().poll(cx).is_ready() {
                        cx.waker().wake_by_ref();
                    }
                }
                Poll::Ready(Ok(n))
            }
            Poll::Pending if self.is_cut(cx) => {
                Poll::Ready(Err(std::io::ErrorKind::BrokenPipe.into()))
            }
            other => other,
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// Once the accept loop says it has stopped, every connection it accepted
    /// is tracked, and a connection still in the backlog stays there for the
    /// full server: the hand-over can never miss one accepted at the moment
    /// it starts.
    #[tokio::test]
    async fn the_accept_loop_tracks_what_it_accepted_before_it_says_it_stopped() {
        use axum::serve::Listener as _;

        let std_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        std_listener.set_nonblocking(true).unwrap();
        let addr = std_listener.local_addr().unwrap();
        let stop = CancellationToken::new();
        let connections = TaskTracker::new();
        let (accepting, mut stopped) = tokio::sync::oneshot::channel();
        let mut listener = ProbeListener {
            inner: tokio::net::TcpListener::from_std(std_listener).unwrap(),
            stop: stop.clone(),
            cut: CancellationToken::new(),
            connections: connections.clone(),
            accepting: Some(accepting),
        };

        let _first = tokio::net::TcpStream::connect(addr).await.unwrap();
        let (accepted, _) = listener.accept().await;
        // The stop lands while the accepted socket is still on its way to a
        // task of its own, and another connection waits in the backlog.
        stop.cancel();
        let _second = tokio::net::TcpStream::connect(addr).await.unwrap();
        assert!(
            stopped
                .try_recv()
                .is_err_and(|e| e == tokio::sync::oneshot::error::TryRecvError::Empty),
            "stopped before the loop took another turn"
        );
        assert_eq!(connections.len(), 1, "the accepted socket is tracked");

        // The loop's next turn sees the stop: it accepts nothing and says so.
        tokio::select! {
            biased;
            _ = listener.accept() => panic!("accepted after the stop"),
            () = std::future::ready(()) => {}
        }
        assert!(
            stopped
                .try_recv()
                .is_err_and(|e| e == tokio::sync::oneshot::error::TryRecvError::Closed),
            "the loop did not say it stopped"
        );
        assert_eq!(connections.len(), 1);
        tokio::time::timeout(Duration::from_secs(10), listener.inner.accept())
            .await
            .unwrap()
            .unwrap();

        connections.close();
        drop(accepted);
        tokio::time::timeout(Duration::from_secs(10), connections.wait())
            .await
            .unwrap();
    }

    fn request(peer: impl Into<std::net::IpAddr>, headers: &[(&str, &str)]) -> Request {
        let mut builder = axum::http::Request::get("/health");
        for (k, v) in headers {
            builder = builder.header(*k, *v);
        }
        let mut request = builder.body(axum::body::Body::empty()).unwrap();
        request
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from((peer.into(), 4000))));
        request
    }

    #[test]
    fn only_an_operator_or_the_token_holder_is_trusted() {
        let probes = Probes::new(Some("s3cret".to_string()));
        assert!(probes.is_trusted(&request([127, 0, 0, 1], &[])));
        assert!(probes.is_trusted(&request(std::net::Ipv6Addr::LOCALHOST, &[])));
        // A dual-stack listener sees IPv4 peers as IPv4-mapped IPv6 addresses.
        let mapped = |v4: std::net::Ipv4Addr| v4.to_ipv6_mapped();
        assert!(probes.is_trusted(&request(mapped(std::net::Ipv4Addr::LOCALHOST), &[])));
        assert!(!probes.is_trusted(&request(
            mapped(std::net::Ipv4Addr::new(203, 0, 113, 9)),
            &[]
        )));
        assert!(!probes.is_trusted(&request(
            std::net::Ipv6Addr::LOCALHOST,
            &[("x-forwarded-for", "203.0.113.9")]
        )));
        assert!(!probes.is_trusted(&request([203, 0, 113, 9], &[])));
        assert!(!probes.is_trusted(&request(
            [127, 0, 0, 1],
            &[("x-forwarded-for", "203.0.113.9")]
        )));
        assert!(!probes.is_trusted(&request([127, 0, 0, 1], &[("forwarded", "for=x")])));
        assert!(!probes.is_trusted(&request([127, 0, 0, 1], &[("x-real-ip", "x")])));
        assert!(probes.is_trusted(&request(
            [203, 0, 113, 9],
            &[("authorization", "Bearer s3cret")]
        )));
        assert!(!probes.is_trusted(&request(
            [203, 0, 113, 9],
            &[("authorization", "Bearer s3cre")]
        )));
        // No token configured: a bearer header earns nothing.
        let open = Probes::new(None);
        assert!(!open.is_trusted(&request([203, 0, 113, 9], &[("authorization", "Bearer ")])));
    }

    #[test]
    fn probe_paths_are_exact() {
        for path in ["/health", "/health/live", "/health/ready"] {
            assert!(is_probe_path(path), "{path}");
        }
        for path in ["/health/", "/health/deep", "/healthz", "/"] {
            assert!(!is_probe_path(path), "{path}");
        }
    }

    #[test]
    fn only_reads_of_a_probe_path_are_probes() {
        use axum::http::Method;
        for method in [Method::GET, Method::HEAD] {
            assert!(is_probe(&method, "/health"), "{method}");
            assert!(is_probe(&method, "/health/ready"), "{method}");
        }
        for method in [Method::POST, Method::PUT, Method::DELETE, Method::OPTIONS] {
            assert!(!is_probe(&method, "/health"), "{method}");
        }
        assert!(!is_probe(&Method::GET, "/healthz"));
    }

    #[test]
    fn probes_and_metrics_reads_carry_an_operator_token() {
        use axum::http::Method;
        for method in [Method::GET, Method::HEAD] {
            assert!(carries_operator_token(&method, "/health"), "{method}");
            assert!(carries_operator_token(&method, "/metrics"), "{method}");
        }
        assert!(carries_operator_token(
            &Method::GET,
            "/_tenant/domain-allowed"
        ));
        assert!(!carries_operator_token(&Method::POST, "/metrics"));
        assert!(!carries_operator_token(
            &Method::POST,
            "/_tenant/domain-allowed"
        ));
        assert!(!carries_operator_token(&Method::GET, "/metrics/x"));
        assert!(!carries_operator_token(&Method::GET, "/api/v1/items"));
    }
}
