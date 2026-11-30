#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! BG16: Trovato speaks TLS to Postgres and Redis.
//!
//! Managed Postgres and Redis take encrypted connections only: RDS with
//! `rds.force_ssl = 1`, ElastiCache for Valkey with in-transit encryption
//! required (docs/design/production-hosting.md, decisions 3 and 4). Before
//! BG16 the kernel was built with no TLS for either: sqlx refused
//! `sslmode=require` ("built without TLS support"), the `redis` client
//! refused a `rediss://` URL, and `fred` (sessions) quietly connected in
//! plain text to the TLS port.
//!
//! Each test runs a local stand-in on a free port and drives the client the
//! way the kernel does: `PgPoolOptions::connect` with the `DATABASE_URL`,
//! `redis::Client::open` with the `REDIS_URL`, and
//! `trovato_kernel::session::create_session_layer` for sessions. Postgres
//! completes a real handshake against the test authority in
//! `fixtures/tls/` and refuses a server its `sslrootcert` does not name; the
//! Redis stand-ins check that the first bytes a client sends are a TLS
//! ClientHello rather than a Redis command, and that both Redis clients
//! abort a handshake with a certificate no trusted authority signed. No
//! database or Redis is used.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::rustls::pki_types::pem::PemObject;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer};

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/tls")
        .join(name)
}

fn acceptor() -> TlsAcceptor {
    let certs = CertificateDer::pem_file_iter(fixture("server.pem"))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let key = PrivateKeyDer::from_pem_file(fixture("server.key")).unwrap();
    let config = ServerConfig::builder_with_provider(Arc::new(
        tokio_rustls::rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(certs, key)
    .unwrap();
    TlsAcceptor::from(Arc::new(config))
}

/// A Postgres stand-in: answers the client's SSLRequest with `S`, then
/// attempts the TLS handshake. Sends whether the handshake completed (or
/// `None` when the client never asked for TLS), then closes.
async fn postgres_stand_in() -> (u16, oneshot::Receiver<Option<bool>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = oneshot::channel();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = [0u8; 8];
        if socket.read_exact(&mut request).await.is_err() {
            let _ = tx.send(None);
            return;
        }
        // Length 8, then the SSLRequest code 80877103.
        if request != [0, 0, 0, 8, 4, 210, 22, 47] {
            let _ = tx.send(None);
            return;
        }
        socket.write_all(b"S").await.unwrap();
        let handshake = acceptor().accept(socket).await;
        let _ = tx.send(Some(handshake.is_ok()));
    });
    (port, rx)
}

/// A Redis stand-in: whether the first bytes a client sends are a TLS
/// handshake record (content type 22, version 3.x) rather than a command.
async fn redis_stand_in() -> (u16, oneshot::Receiver<bool>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = oneshot::channel();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut first = [0u8; 2];
        let tls = socket.read_exact(&mut first).await.is_ok() && first == [0x16, 0x03];
        let _ = tx.send(tls);
    });
    (port, rx)
}

async fn connect_postgres(port: u16, root: &str) -> Result<(), sqlx::Error> {
    let url = format!(
        "postgres://trovato:pw@127.0.0.1:{port}/trovato?sslmode=verify-full&sslrootcert={}",
        fixture(root).display()
    );
    sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_secs(10))
        .connect(&url)
        .await
        .map(|_| ())
}

#[tokio::test]
async fn postgres_completes_a_verified_tls_handshake() {
    let (port, handshake) = postgres_stand_in().await;
    // The stand-in closes after the handshake, so the connection itself fails.
    let result = connect_postgres(port, "ca.pem").await;
    let err = result
        .expect_err("the stand-in is not a database")
        .to_string();
    assert!(
        !err.contains("without TLS support"),
        "the kernel must be built with TLS for Postgres: {err}"
    );
    let handshake = tokio::time::timeout(Duration::from_secs(10), handshake)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        handshake,
        Some(true),
        "sslmode=verify-full must complete a TLS handshake with the server: {err}"
    );
}

#[tokio::test]
async fn postgres_refuses_a_server_its_root_does_not_name() {
    let (port, handshake) = postgres_stand_in().await;
    let err = connect_postgres(port, "other-ca.pem")
        .await
        .expect_err("an unknown server must be refused")
        .to_string();
    let handshake = tokio::time::timeout(Duration::from_secs(10), handshake)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        handshake,
        Some(false),
        "the client must reject a certificate its sslrootcert did not sign: {err}"
    );
}

#[tokio::test]
async fn the_redis_client_speaks_tls_to_a_rediss_url() {
    let (port, tls) = redis_stand_in().await;
    let client = redis::Client::open(format!("rediss://127.0.0.1:{port}/0"))
        .expect("a rediss:// REDIS_URL must be accepted");
    let _ = tokio::time::timeout(
        Duration::from_secs(5),
        client.get_multiplexed_async_connection(),
    )
    .await;
    let tls = tokio::time::timeout(Duration::from_secs(5), tls)
        .await
        .unwrap()
        .unwrap();
    assert!(
        tls,
        "the first bytes to a rediss:// server must be a TLS ClientHello"
    );
}

#[tokio::test]
async fn sessions_speak_tls_to_a_rediss_url() {
    let (port, tls) = redis_stand_in().await;
    let _ = tokio::time::timeout(
        Duration::from_secs(5),
        trovato_kernel::session::create_session_layer(
            &format!("rediss://127.0.0.1:{port}/0"),
            tower_sessions::cookie::SameSite::Lax,
            trovato_kernel::session::CookieSecure::Always,
        ),
    )
    .await;
    let tls = tokio::time::timeout(Duration::from_secs(5), tls)
        .await
        .unwrap()
        .unwrap();
    assert!(
        tls,
        "sessions must not connect in plain text to a rediss:// server"
    );
}

/// A Redis TLS stand-in: completes the server side of a TLS handshake with
/// the test certificate, which no public authority signed. Sends whether the
/// handshake completed: a client that verifies the server aborts it.
async fn redis_tls_stand_in() -> (u16, oneshot::Receiver<bool>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = oneshot::channel();
    tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let handshake = acceptor().accept(socket).await;
        let _ = tx.send(handshake.is_ok());
    });
    (port, rx)
}

/// ElastiCache's certificate is signed by a public authority; one that is
/// not (the test authority) must be refused, or TLS would stop no one who
/// can answer on the cache's address.
#[tokio::test]
async fn the_redis_client_refuses_a_server_no_public_authority_signed() {
    let (port, handshake) = redis_tls_stand_in().await;
    let client = redis::Client::open(format!("rediss://127.0.0.1:{port}/0")).unwrap();
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        client.get_multiplexed_async_connection(),
    )
    .await;
    assert!(
        !matches!(result, Ok(Ok(_))),
        "the client must not connect to an unverified server"
    );
    let handshake = tokio::time::timeout(Duration::from_secs(5), handshake)
        .await
        .unwrap()
        .unwrap();
    assert!(
        !handshake,
        "the redis client must reject a certificate no trusted authority signed"
    );
}

#[tokio::test]
async fn sessions_refuse_a_server_no_public_authority_signed() {
    let (port, handshake) = redis_tls_stand_in().await;
    let _ = tokio::time::timeout(
        Duration::from_secs(5),
        trovato_kernel::session::create_session_layer(
            &format!("rediss://127.0.0.1:{port}/0"),
            tower_sessions::cookie::SameSite::Lax,
            trovato_kernel::session::CookieSecure::Always,
        ),
    )
    .await;
    let handshake = tokio::time::timeout(Duration::from_secs(5), handshake)
        .await
        .unwrap()
        .unwrap();
    assert!(
        !handshake,
        "sessions must reject a certificate no trusted authority signed"
    );
}
