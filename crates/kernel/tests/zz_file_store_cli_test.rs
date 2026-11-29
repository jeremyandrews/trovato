#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! BG16: the file store through the real binary.
//!
//! `trovato serve` refuses to start on a bucket it cannot use, before it
//! touches the database, so a broken store fails the deploy and not the first
//! upload. `trovato files migrate-to-s3` refuses without an S3 destination,
//! copies a directory and says so in one line, and exits nonzero naming a file
//! it could not copy.
//!
//! The S3 cases need the test store (`TROVATO_TEST_S3_ENDPOINT`,
//! `TROVATO_TEST_S3_BUCKET`, `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`); they
//! skip locally without it and fail under CI. No database is used: every
//! command here is given an address where nothing listens.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::process::Command;
use uuid::Uuid;

/// Nothing listens here: proof that the commands under test never reach a
/// database.
const NO_DATABASE: &str = "postgres://trovato:trovato@127.0.0.1:1/none";

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("trovato-{label}-{}", Uuid::now_v7().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The test store, or `None` (skip) outside CI.
struct Store {
    endpoint: String,
    bucket: String,
    key_id: String,
    secret: String,
}

fn store() -> Option<Store> {
    trovato_test_utils::env::load_dotenv();
    let get = |name: &str| std::env::var(name).ok();
    match (
        get("TROVATO_TEST_S3_ENDPOINT"),
        get("TROVATO_TEST_S3_BUCKET"),
        get("AWS_ACCESS_KEY_ID"),
        get("AWS_SECRET_ACCESS_KEY"),
    ) {
        (Some(endpoint), Some(bucket), Some(key_id), Some(secret)) => Some(Store {
            endpoint,
            bucket,
            key_id,
            secret,
        }),
        _ => {
            assert!(
                std::env::var_os("CI").is_none(),
                "CI must run the file store CLI tests: the workflow starts MinIO for them"
            );
            eprintln!("skipping: no S3 test store (TROVATO_TEST_S3_ENDPOINT) configured");
            None
        }
    }
}

/// `trovato <args>` in a clean environment plus `env`, with a time limit, so
/// a check that was skipped fails the test instead of leaving a server up.
async fn run(work: &Path, env: &[(&str, &str)], args: &[&str]) -> (Option<i32>, String) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_trovato"));
    cmd.env_clear()
        .current_dir(work)
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("DATABASE_URL", NO_DATABASE)
        .env("REDIS_URL", "redis://127.0.0.1:1")
        .env("RUST_LOG", "warn")
        .env("UPLOADS_DIR", work.join("uploads"))
        .env("PLUGINS_DIR", work.join("plugins"))
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for (k, v) in env {
        cmd.env(k, v);
    }
    let out = tokio::time::timeout(Duration::from_secs(90), cmd.output())
        .await
        .expect("the command must finish on its own")
        .expect("run trovato");
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out.status.code(), all)
}

fn s3_env<'a>(s: &'a Store, bucket: &'a str, prefix: &'a str) -> Vec<(&'a str, &'a str)> {
    vec![
        ("FILE_STORAGE", "s3"),
        ("S3_BUCKET", bucket),
        ("S3_REGION", "us-east-1"),
        ("S3_ENDPOINT", s.endpoint.as_str()),
        ("S3_ALLOW_HTTP", "true"),
        ("S3_PREFIX", prefix),
        ("AWS_ACCESS_KEY_ID", s.key_id.as_str()),
        ("AWS_SECRET_ACCESS_KEY", s.secret.as_str()),
    ]
}

#[tokio::test]
async fn serve_refuses_a_bucket_it_cannot_use_before_the_database() {
    let Some(s) = store() else { return };
    let work = TempDir::new("serve-s3");
    let bucket = format!("no-such-bucket-{}", Uuid::now_v7().simple());
    let (code, out) = run(&work.0, &s3_env(&s, &bucket, "p"), &["serve"]).await;
    assert_ne!(code, Some(0), "{out}");
    assert!(out.contains("is not usable"), "{out}");
    assert!(out.contains(&bucket), "{out}");
    // A missing bucket is a setting to fix, not an outage to ride out.
    assert!(!out.contains("starting anyway"), "{out}");
    assert!(!out.contains(&s.secret), "the secret must never be printed");
}

#[tokio::test]
async fn migrate_to_s3_refuses_without_an_s3_destination() {
    let work = TempDir::new("migrate-nodest");
    let (code, out) = run(&work.0, &[], &["files", "migrate-to-s3"]).await;
    assert_ne!(code, Some(0), "{out}");
    assert!(out.contains("FILE_STORAGE=s3"), "{out}");
}

#[tokio::test]
async fn migrate_to_s3_copies_a_directory_and_reports_a_file_it_could_not() {
    let Some(s) = store() else { return };
    let work = TempDir::new("migrate-cli");
    let uploads = work.0.join("uploads");
    std::fs::create_dir_all(uploads.join("2026/11")).unwrap();
    std::fs::write(uploads.join("2026/11/a_note.txt"), b"one").unwrap();
    std::fs::write(uploads.join("2026/11/b_note.txt"), b"two").unwrap();
    let prefix = format!("cli-{}", Uuid::now_v7().simple());
    let bucket = s.bucket.clone();
    let env = s3_env(&s, &bucket, &prefix);

    let (code, out) = run(&work.0, &env, &["files", "migrate-to-s3"]).await;
    assert_eq!(code, Some(0), "{out}");
    assert!(
        out.contains(&format!(
            "2 files under {}: 2 copied, 0 already in s3://{bucket}/{prefix}, 0 failed",
            uploads.display()
        )),
        "{out}"
    );

    std::fs::write(uploads.join("2026/bad\\name.txt"), b"x").unwrap();
    let (code, out) = run(
        &work.0,
        &env,
        &["files", "migrate-to-s3", "--parallel", "1"],
    )
    .await;
    assert_ne!(code, Some(0), "{out}");
    assert!(out.contains("failed: 2026/bad\\name.txt"), "{out}");
    assert!(out.contains("0 copied, 2 already in"), "{out}");
    assert!(out.contains("1 failed"), "{out}");
}

/// A store that cannot be reached at all is an outage, not a setting: `serve`
/// says so and goes on starting (here it then stops at the database, which
/// nothing serves), so a pod restarted during an S3 outage does not crash loop.
#[tokio::test]
async fn serve_starts_anyway_when_the_store_cannot_be_reached() {
    let work = TempDir::new("serve-unreachable");
    // Nothing listens on port 1.
    let env = [
        ("FILE_STORAGE", "s3"),
        ("S3_BUCKET", "unreachable"),
        ("S3_REGION", "us-east-1"),
        ("S3_ENDPOINT", "http://127.0.0.1:1"),
        ("S3_ALLOW_HTTP", "true"),
        ("AWS_ACCESS_KEY_ID", "unused"),
        ("AWS_SECRET_ACCESS_KEY", "unused-secret"),
    ];
    let (code, out) = run(&work.0, &env, &["serve"]).await;
    assert_ne!(code, Some(0), "the database is not there: {out}");
    assert!(out.contains("starting anyway"), "{out}");
    assert!(
        !out.contains("unused-secret"),
        "the secret must never be printed"
    );
}

/// A one-answer S3 stand-in on a free local port: every request, whatever it
/// asks, gets `status` with `body`. Returns its `http://` address.
async fn fake_s3(status: &'static str, body: String) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let body = body.clone();
            tokio::spawn(async move {
                // Read the head, then as many body bytes as it announces.
                let mut seen = Vec::new();
                let mut buf = [0u8; 4096];
                let head_end = loop {
                    let Ok(n) = socket.read(&mut buf).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    seen.extend_from_slice(&buf[..n]);
                    if let Some(at) = seen.windows(4).position(|w| w == b"\r\n\r\n") {
                        break at + 4;
                    }
                };
                let head = String::from_utf8_lossy(&seen[..head_end]).to_ascii_lowercase();
                let length = head
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:"))
                    .and_then(|v| v.trim().parse::<usize>().ok())
                    .unwrap_or(0);
                while seen.len() < head_end + length {
                    match socket.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => seen.extend_from_slice(&buf[..n]),
                    }
                }
                let answer = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(answer.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    format!("http://{addr}")
}

/// BG16 round 2: S3's error bodies echo the caller's credentials (a
/// `SignatureDoesNotMatch` body holds the canonical request, session token
/// header and all; an `ExpiredToken` body holds the token itself; an
/// S3-compatible server may put it in the message). `serve` names the error
/// and the bucket, and never prints the token.
#[tokio::test]
async fn serve_never_prints_the_session_token_an_s3_error_body_echoes() {
    let work = TempDir::new("serve-token");
    let token = format!("SESSIONTOKEN{}", Uuid::now_v7().simple());
    let body = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<Error><Code>SignatureDoesNotMatch</Code>\
         <Message>The request signature we calculated does not match the signature you provided for token {token}.</Message>\
         <CanonicalRequest>PUT /echo/key\n\nhost:127.0.0.1\nx-amz-security-token:{token}\n</CanonicalRequest>\
         <Token-0>{token}</Token-0></Error>"
    );
    let endpoint = fake_s3("403 Forbidden", body).await;
    let env = [
        ("FILE_STORAGE", "s3"),
        ("S3_BUCKET", "echo"),
        ("S3_REGION", "us-east-1"),
        ("S3_ENDPOINT", endpoint.as_str()),
        ("S3_ALLOW_HTTP", "true"),
        ("AWS_ACCESS_KEY_ID", "ASIATESTKEY"),
        ("AWS_SECRET_ACCESS_KEY", "unused-secret"),
        ("AWS_SESSION_TOKEN", token.as_str()),
        // The most a server ever logs.
        ("RUST_LOG", "debug"),
    ];
    let (code, out) = run(&work.0, &env, &["serve"]).await;
    assert_ne!(code, Some(0), "a refused signature is a setting: {out}");
    assert!(out.contains("is not usable"), "{out}");
    assert!(out.contains("s3://echo"), "{out}");
    assert!(out.contains("SignatureDoesNotMatch"), "{out}");
    assert!(!out.contains("starting anyway"), "{out}");
    assert!(
        !out.contains(&token),
        "the session token must never be printed: {out}"
    );
    assert!(!out.contains("unused-secret"), "{out}");
}

/// BG16 round 2: a pod with no Pod Identity association has no credentials
/// (the client falls back to the instance metadata service, which an EKS pod
/// cannot reach). That is a setting to fix, so `serve` refuses to start,
/// rather than counting the store as unreachable and starting a server whose
/// every upload fails.
#[tokio::test]
async fn serve_refuses_to_start_with_no_credentials() {
    let work = TempDir::new("serve-nocreds");
    // A store that would answer, so only the credentials can fail.
    let endpoint = fake_s3("200 OK", String::new()).await;
    let env = [
        ("FILE_STORAGE", "s3"),
        ("S3_BUCKET", "nocreds"),
        ("S3_REGION", "us-east-1"),
        ("S3_ENDPOINT", endpoint.as_str()),
        ("S3_ALLOW_HTTP", "true"),
        // No key, no web identity, no Pod Identity: the instance metadata
        // service, here an address where nothing listens.
        ("AWS_METADATA_ENDPOINT", "http://127.0.0.1:1"),
    ];
    let (code, out) = run(&work.0, &env, &["serve"]).await;
    assert_ne!(code, Some(0), "{out}");
    assert!(out.contains("no credentials"), "{out}");
    assert!(out.contains("Pod Identity"), "{out}");
    assert!(out.contains("s3://nocreds"), "{out}");
    assert!(!out.contains("starting anyway"), "{out}");
}

/// The same when the Pod Identity agent cannot be reached (nothing listens):
/// the server must not start and fail every upload.
#[tokio::test]
async fn serve_refuses_to_start_when_pod_identity_cannot_be_reached() {
    let work = TempDir::new("serve-podid");
    let endpoint = fake_s3("200 OK", String::new()).await;
    let token_file = work.0.join("eks-pod-identity-token");
    std::fs::write(&token_file, "a-projected-token").unwrap();
    let token_path = token_file.to_string_lossy().into_owned();
    let env = [
        ("FILE_STORAGE", "s3"),
        ("S3_BUCKET", "podid"),
        ("S3_REGION", "us-east-1"),
        ("S3_ENDPOINT", endpoint.as_str()),
        ("S3_ALLOW_HTTP", "true"),
        (
            "AWS_CONTAINER_CREDENTIALS_FULL_URI",
            "http://127.0.0.1:1/v1/credentials",
        ),
        (
            "AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE",
            token_path.as_str(),
        ),
    ];
    let (code, out) = run(&work.0, &env, &["serve"]).await;
    assert_ne!(code, Some(0), "{out}");
    assert!(out.contains("no credentials"), "{out}");
    assert!(out.contains("s3://podid"), "{out}");
    // The refusal names the agent it could not reach, so it is this one, not
    // an unset environment, that the check tried.
    assert!(out.contains("127.0.0.1:1/v1/credentials"), "{out}");
    assert!(!out.contains("starting anyway"), "{out}");
}

/// The likeliest way a pod has no credentials: the request is accepted and
/// never answered. The credential check's own limit then refuses the start,
/// where the store check's limit would have started the server anyway.
#[tokio::test]
async fn serve_refuses_to_start_when_pod_identity_never_answers() {
    let work = TempDir::new("serve-podid-hang");
    let endpoint = fake_s3("200 OK", String::new()).await;
    let token_file = work.0.join("eks-pod-identity-token");
    std::fs::write(&token_file, "a-projected-token").unwrap();
    let token_path = token_file.to_string_lossy().into_owned();
    // Accepts every connection, reads, and never writes a byte.
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let silent_addr = silent.local_addr().unwrap();
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((socket, _)) = silent.accept().await {
            held.push(socket);
        }
    });
    let uri = format!("http://{silent_addr}/v1/credentials");
    let env = [
        ("FILE_STORAGE", "s3"),
        ("S3_BUCKET", "podid-hang"),
        ("S3_REGION", "us-east-1"),
        ("S3_ENDPOINT", endpoint.as_str()),
        ("S3_ALLOW_HTTP", "true"),
        ("AWS_CONTAINER_CREDENTIALS_FULL_URI", uri.as_str()),
        (
            "AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE",
            token_path.as_str(),
        ),
    ];
    let (code, out) = run(&work.0, &env, &["serve"]).await;
    assert_ne!(code, Some(0), "{out}");
    assert!(
        out.contains("no credential source answered within 5 seconds"),
        "{out}"
    );
    assert!(out.contains("s3://podid-hang"), "{out}");
    assert!(!out.contains("starting anyway"), "{out}");
}

/// A Pod Identity agent that refuses, echoing the projected token in its
/// error body: the server does not start, and the token is not printed.
#[tokio::test]
async fn serve_never_prints_the_token_a_pod_identity_error_echoes() {
    let work = TempDir::new("serve-podid-echo");
    let endpoint = fake_s3("200 OK", String::new()).await;
    let token = format!("PROJECTED{}", Uuid::now_v7().simple());
    let token_file = work.0.join("eks-pod-identity-token");
    std::fs::write(&token_file, &token).unwrap();
    let token_path = token_file.to_string_lossy().into_owned();
    let agent = fake_s3(
        "400 Bad Request",
        format!("{{\"Message\":\"invalid token {token}\"}}"),
    )
    .await;
    let uri = format!("{agent}/v1/credentials");
    let env = [
        ("FILE_STORAGE", "s3"),
        ("S3_BUCKET", "podid-echo"),
        ("S3_REGION", "us-east-1"),
        ("S3_ENDPOINT", endpoint.as_str()),
        ("S3_ALLOW_HTTP", "true"),
        ("AWS_CONTAINER_CREDENTIALS_FULL_URI", uri.as_str()),
        (
            "AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE",
            token_path.as_str(),
        ),
        ("RUST_LOG", "debug"),
    ];
    let (code, out) = run(&work.0, &env, &["serve"]).await;
    assert_ne!(code, Some(0), "{out}");
    assert!(out.contains("no credentials"), "{out}");
    assert!(out.contains("s3://podid-echo"), "{out}");
    // The agent was asked, and answered: its status is reported, its body
    // (which holds the token) is not.
    assert!(out.contains("400 Bad Request"), "{out}");
    assert!(out.contains("body withheld"), "{out}");
    assert!(
        !out.contains(&token),
        "the token must never be printed: {out}"
    );
}
