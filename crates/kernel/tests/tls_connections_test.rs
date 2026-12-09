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
use tokio_rustls::rustls::crypto::CryptoProvider;
use tokio_rustls::rustls::crypto::SupportedKxGroup;
use tokio_rustls::rustls::crypto::aws_lc_rs::kx_group;
use tokio_rustls::rustls::pki_types::pem::PemObject;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio_rustls::rustls::{NamedGroup, ServerConfig, ServerConnection};
use trovato_kernel::services::mail_transport::{MailTransport, OutgoingMail, SmtpTransport};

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
    let config = ServerConfig::builder_with_provider(Arc::new(trovato_kernel::tls::provider()))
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
    trovato_kernel::tls::install_crypto_provider();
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
    trovato_kernel::tls::install_crypto_provider();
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
    trovato_kernel::tls::install_crypto_provider();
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
    trovato_kernel::tls::install_crypto_provider();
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
    trovato_kernel::tls::install_crypto_provider();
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
    trovato_kernel::tls::install_crypto_provider();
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

/// What a client offered, read from the server side: accepts one connection
/// (after a Postgres SSLRequest when `postgres`), drives the handshake by hand
/// and reports the key exchange group it settled on. It reads the group even
/// when the client then refuses the test certificate, which every client but
/// Postgres with its `sslrootcert` does.
fn group_stand_in(
    postgres: bool,
    groups: Vec<&'static dyn SupportedKxGroup>,
) -> (u16, oneshot::Receiver<Option<NamedGroup>>) {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = oneshot::channel();
    listener.set_nonblocking(true).unwrap();
    std::thread::spawn(move || {
        // A client that never connects must not leave this thread in accept().
        let deadline = std::time::Instant::now() + Duration::from_secs(12);
        let mut socket = loop {
            match listener.accept() {
                Ok((socket, _)) => break socket,
                Err(_) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(_) => {
                    let _ = tx.send(None);
                    return;
                }
            }
        };
        socket.set_nonblocking(false).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        if postgres {
            let mut request = [0u8; 8];
            socket.read_exact(&mut request).unwrap();
            socket.write_all(b"S").unwrap();
        }
        let certs = CertificateDer::pem_file_iter(fixture("server.pem"))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        let key = PrivateKeyDer::from_pem_file(fixture("server.key")).unwrap();
        let provider = CryptoProvider {
            kx_groups: groups,
            ..trovato_kernel::tls::provider()
        };
        let config = ServerConfig::builder_with_provider(Arc::new(provider))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(certs, key)
            .unwrap();
        let mut conn = ServerConnection::new(Arc::new(config)).unwrap();
        // The group counts only once the client got past the key exchange: the
        // handshake finished, or the client refused the test certificate with
        // a certificate alert. Any other end (a bare close, a handshake or
        // decrypt failure) means the group was not really usable.
        let reached_certificate = |error: &tokio_rustls::rustls::Error| {
            use tokio_rustls::rustls::AlertDescription::{
                BadCertificate, CertificateUnknown, UnknownCA,
            };
            matches!(
                error,
                tokio_rustls::rustls::Error::AlertReceived(
                    BadCertificate | CertificateUnknown | UnknownCA
                )
            )
        };
        let usable = loop {
            if !conn.is_handshaking() {
                break true;
            }
            if !matches!(conn.read_tls(&mut socket), Ok(n) if n > 0) {
                break false;
            }
            let processed = conn.process_new_packets();
            let _ = conn.write_tls(&mut socket);
            if let Err(error) = processed {
                break reached_certificate(&error);
            }
        };
        let group = conn.negotiated_key_exchange_group().map(|g| g.name());
        let _ = tx.send(group.filter(|_| usable));
    });
    (port, rx)
}

/// Connects one client path to `127.0.0.1:port` and ignores the outcome: only
/// what the client offered matters.
async fn connect(path: &str, port: u16) {
    let timeout = Duration::from_secs(5);
    match path {
        "postgres" => {
            let _ = connect_postgres(port, "ca.pem").await;
        }
        "redis" => {
            let client = redis::Client::open(format!("rediss://127.0.0.1:{port}/0")).unwrap();
            let _ = tokio::time::timeout(timeout, client.get_multiplexed_async_connection()).await;
        }
        "sessions" => {
            let _ = tokio::time::timeout(
                timeout,
                trovato_kernel::session::create_session_layer(
                    &format!("rediss://127.0.0.1:{port}/0"),
                    tower_sessions::cookie::SameSite::Lax,
                    trovato_kernel::session::CookieSecure::Always,
                ),
            )
            .await;
        }
        "smtp" => {
            let smtp = SmtpTransport::new("127.0.0.1", port, None, None, "tls").unwrap();
            let mail = OutgoingMail {
                message_id: "tls-test".into(),
                from_name: None,
                from_address: "a@example.com".into(),
                reply_to: None,
                to: "b@example.com".into(),
                subject: "s".into(),
                text: "t".into(),
                html: None,
                attachments: Vec::new(),
                unsubscribe_url: None,
            };
            let _ = tokio::time::timeout(timeout, smtp.send(&mail)).await;
        }
        "https" => {
            let _ = reqwest::Client::builder()
                .timeout(timeout)
                .build()
                .unwrap()
                .get(format!("https://127.0.0.1:{port}/"))
                .send()
                .await;
        }
        other => panic!("unknown client path {other}"),
    }
}

const ALL_PATHS: &[&str] = &["postgres", "redis", "sessions", "smtp", "https"];

/// Asserts the group a server offering only `groups` negotiates with each of
/// the client `paths`.
async fn assert_negotiates(
    paths: &[&str],
    groups: &[&'static dyn SupportedKxGroup],
    expected: NamedGroup,
) {
    trovato_kernel::tls::install_crypto_provider();
    for path in paths {
        let (port, group) = group_stand_in(*path == "postgres", groups.to_vec());
        connect(path, port).await;
        let seen = tokio::time::timeout(Duration::from_secs(15), group)
            .await
            .unwrap_or_else(|_| panic!("{path} never connected"))
            .unwrap();
        assert_eq!(seen, Some(expected), "{path}");
    }
}

#[tokio::test]
async fn every_client_negotiates_the_post_quantum_hybrid_when_the_server_offers_it() {
    assert_negotiates(
        ALL_PATHS,
        &[kx_group::X25519MLKEM768, kx_group::X25519],
        NamedGroup::X25519MLKEM768,
    )
    .await;
}

#[tokio::test]
async fn every_client_but_postgres_prefers_p384_over_p256_when_the_server_has_no_hybrid() {
    assert_negotiates(
        // sqlx builds its own rustls provider with rustls' default order, which
        // has P-256 before P-384, so Postgres cannot follow the kernel's order.
        &ALL_PATHS[1..],
        &[kx_group::SECP256R1, kx_group::SECP384R1],
        NamedGroup::secp384r1,
    )
    .await;
}

#[tokio::test]
async fn every_client_still_connects_to_a_server_offering_only_x25519() {
    assert_negotiates(ALL_PATHS, &[kx_group::X25519], NamedGroup::X25519).await;
}
