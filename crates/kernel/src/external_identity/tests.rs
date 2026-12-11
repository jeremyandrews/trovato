//! Exercise discovery, authorization and code exchange against a local provider.
use super::*;
use aws_lc_rs::{
    rand::SystemRandom,
    signature::{Ed25519KeyPair, KeyPair},
};
use axum::{
    Form, Json, Router,
    extract::State,
    routing::{get, post},
};
use jsonwebtoken::{EncodingKey, Header, encode};
use serde_json::json;
use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

struct Mock {
    issuer: String,
    signing: Vec<u8>,
    other: Vec<u8>,
    public: String,
    keys: AtomicUsize,
}

async fn tokens(
    State(mock): State<Arc<Mock>>,
    Form(form): Form<HashMap<String, String>>,
) -> Json<Value> {
    assert_eq!(form["code_verifier"], "test-verifier");
    assert_eq!(form["client_id"], "test-client");
    assert_eq!(form["redirect_uri"], "https://cms.example/callback");
    let case = form["code"].as_str();
    let mut claims = json!({"iss":mock.issuer,"aud":"test-client","sub":"1345","exp":chrono::Utc::now().timestamp()+120,"nonce":"test-nonce","email":"a@example.org","email_verified":true});
    match case {
        "audience" => claims["aud"] = json!("another-client"),
        "nonce" => claims["nonce"] = json!("wrong-nonce"),
        "expired" => claims["exp"] = json!(1),
        "issuer" => claims["iss"] = json!("https://other.example"),
        _ => {}
    }
    let mut header = Header::new(Algorithm::EdDSA);
    header.kid = Some(if case == "rotated" { "two" } else { "one" }.into());
    let key = if case == "bad-signature" {
        &mock.other
    } else {
        &mock.signing
    };
    let token = encode(&header, &claims, &EncodingKey::from_ed_der(key)).expect("mock token");
    Json(json!({"id_token":token,"access_token":"mock-access"}))
}

#[tokio::test]
async fn verifies_provider_tokens_and_refreshes_unknown_keys() {
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("mock socket");
    let issuer = format!("http://{}", socket.local_addr().expect("socket address"));
    let key = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).expect("test key");
    let signing = Ed25519KeyPair::from_pkcs8(key.as_ref()).expect("key pair");
    let mock = Arc::new(Mock {
        issuer: issuer.clone(),
        signing: key.as_ref().to_vec(),
        other: Ed25519KeyPair::generate_pkcs8(&SystemRandom::new())
            .expect("second key")
            .as_ref()
            .to_vec(),
        public: URL_SAFE_NO_PAD.encode(signing.public_key().as_ref()),
        keys: AtomicUsize::new(0),
    });
    let app=Router::new()
        .route("/.well-known/openid-configuration",get(|State(m):State<Arc<Mock>>| async move {
            Json(json!({"issuer":m.issuer,"authorization_endpoint":format!("{}/authorize",m.issuer),"token_endpoint":format!("{}/token",m.issuer),"jwks_uri":format!("{}/keys",m.issuer)}))
        }))
        .route("/keys",get(|State(m):State<Arc<Mock>>| async move {
            let kid=if m.keys.fetch_add(1,Ordering::SeqCst)==0{"one"}else{"two"};
            Json(json!({"keys":[{"kty":"OKP","crv":"Ed25519","alg":"EdDSA","kid":kid,"x":m.public,"use":"sig"}]}))
        }))
        .route("/token",post(tokens))
        .route("/user",get(|headers:axum::http::HeaderMap| async move {
            assert_eq!(headers["authorization"],"Bearer mock-access");
            Json(json!({"account_id":87,"login":"testuser","mail":"profile@example.org","verified":"true"}))
        })).with_state(mock.clone());
    let server = tokio::spawn(async move {
        axum::serve(socket, app).await.expect("mock provider");
    });
    for suffix in [
        "",
        "/.well-known/openid-configuration",
        "/authorize",
        "/keys",
        "/token",
        "/user",
    ] {
        crate::host::allow_loopback_http_for_tests(&format!("{issuer}{suffix}"));
    }
    let allow = crate::host::http::PluginHttpAllowRuntime::empty();
    let http = Transport(&allow);
    let mut p = Provider {
        kind: "oidc".into(),
        issuer,
        client_id: "test-client".into(),
        enabled: true,
        scopes: "openid".into(),
        ..Provider::default()
    };
    let endpoints = p.endpoints(&http).await.expect("discovery");
    let url = p
        .authorize(
            &endpoints,
            "https://cms.example/callback",
            "state",
            "test-verifier",
            "test-nonce",
        )
        .expect("authorize");
    let params: HashMap<_, _> = url.query_pairs().collect();
    assert_eq!(params["state"], "state");
    assert_eq!(params["nonce"], "test-nonce");
    assert_eq!(params["code_challenge_method"], "S256");
    assert_eq!(
        params["code_challenge"],
        URL_SAFE_NO_PAD.encode(Sha256::digest("test-verifier"))
    );
    for case in [
        "success",
        "bad-signature",
        "audience",
        "expired",
        "nonce",
        "issuer",
        "rotated",
    ] {
        let result = p
            .exchange(
                &http,
                &endpoints,
                "https://cms.example/callback",
                case,
                "test-verifier",
                "test-nonce",
            )
            .await;
        if matches!(case, "success" | "rotated") {
            let id = result.expect("valid token");
            assert_eq!(id.subject, "1345");
            assert!(id.verified);
            assert!(id.refresh_ciphertext.is_none());
        } else {
            assert!(result.is_err(), "accepted {case}");
        }
    }
    assert_eq!(mock.keys.load(Ordering::SeqCst), 2);
    p.kind = "oauth2".into();
    p.token_url = endpoints.token_endpoint;
    p.authorize_url = endpoints.authorization_endpoint;
    p.userinfo_url = format!("{}/user", p.issuer);
    p.subject_claim = "account_id".into();
    p.name_claim = "login".into();
    p.email_claim = "mail".into();
    p.verified_claim = "verified".into();
    let oauth = p.endpoints(&http).await.expect("OAuth2 endpoints");
    let id = p
        .exchange(
            &http,
            &oauth,
            "https://cms.example/callback",
            "success",
            "test-verifier",
            "",
        )
        .await
        .expect("userinfo");
    assert_eq!(
        (id.subject.as_str(), id.name.as_str(), id.email.as_str()),
        ("87", "testuser", "profile@example.org")
    );
    assert!(!id.verified);
    server.abort();
}

/// Sealed by the `ring` code this replaced, with the key `00..1f`, nonce
/// `09 08 07 06 05 04 03 02 01 00 0a 0b` and context `ctx`.
const SEALED_BEFORE_AWS_LC: &str =
    "090807060504030201000a0b7f9dde1394ee3af61907df8d7d8000b88188c4868bf9c2acb13c90b065c0dd";

#[test]
fn a_refresh_token_sealed_before_the_provider_change_is_sealed_identically_now() {
    let key: Vec<u8> = (0..32).collect();
    let nonce = [9, 8, 7, 6, 5, 4, 3, 2, 1, 0, 10, 11];
    let sealed = seal_with_nonce(&key, b"ctx", "refresh-token-1", nonce).expect("seal");
    let hex: String = sealed.iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(hex, SEALED_BEFORE_AWS_LC);
}

#[test]
fn a_refresh_token_sealed_before_the_provider_change_still_opens() {
    use aws_lc_rs::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
    let key: Vec<u8> = (0..32).collect();
    let mut envelope: Vec<u8> = (0..SEALED_BEFORE_AWS_LC.len() / 2)
        .map(|i| u8::from_str_radix(&SEALED_BEFORE_AWS_LC[2 * i..2 * i + 2], 16).expect("hex"))
        .collect();
    let mut sealed = envelope.split_off(12);
    let nonce = Nonce::try_assume_unique_for_key(&envelope).expect("nonce");
    let opened = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &key).expect("key"))
        .open_in_place(nonce, Aad::from(b"ctx".as_slice()), &mut sealed)
        .expect("a value sealed before the change must open");
    assert_eq!(opened, b"refresh-token-1");
}
