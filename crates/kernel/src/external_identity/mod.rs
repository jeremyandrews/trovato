//! Authorization code exchange and provider identity verification.
use std::{sync::LazyLock, time::Duration};

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header, jwk::JwkSet};
use moka::future::Cache;
use reqwest::{Response, Url};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use sha2::{Digest, Sha256};

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct Provider {
    pub label: String,
    pub kind: String,
    pub issuer: String,
    pub authorize_url: String,
    pub token_url: String,
    pub userinfo_url: String,
    pub client_id: String,
    pub secret_env: String,
    pub scopes: String,
    pub subject_claim: String,
    pub name_claim: String,
    pub email_claim: String,
    pub verified_claim: String,
    pub enabled: bool,
    pub trusted_email: bool,
    pub store_refresh: bool,
    pub button: String,
    pub icon: String,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Identity {
    pub issuer: String,
    pub subject: String,
    pub name: String,
    pub email: String,
    pub verified: bool,
    pub refresh_ciphertext: Option<Vec<u8>>,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Endpoints {
    issuer: String,
    authorization_endpoint: String,
    token_endpoint: String,
    #[serde(default)]
    jwks_uri: String,
    #[serde(default)]
    token_endpoint_auth_methods_supported: Option<Vec<String>>,
}

static KEYS: LazyLock<Cache<String, JwkSet>> = LazyLock::new(|| {
    Cache::builder()
        .max_capacity(128)
        .time_to_live(Duration::from_secs(300))
        .build()
});

pub(super) struct Transport<'a>(pub &'a crate::host::http::PluginHttpAllowRuntime);

impl Transport<'_> {
    fn request(&self, method: reqwest::Method, url: Url) -> Result<reqwest::RequestBuilder> {
        let client = self
            .0
            .external_login_builder(&url)?
            .no_proxy()
            .use_rustls_tls()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(15))
            .user_agent("Trovato external login")
            .build()?;
        Ok(client.request(method, url))
    }

    fn get(&self, url: Url) -> Result<reqwest::RequestBuilder> {
        self.request(reqwest::Method::GET, url)
    }
    fn post(&self, url: Url) -> Result<reqwest::RequestBuilder> {
        self.request(reqwest::Method::POST, url)
    }
}

fn endpoint(value: &str) -> Result<Url> {
    let url = Url::parse(value)?;
    let secure = url.scheme() == "https" || crate::host::http::loopback_allowed_for_tests(value);
    ensure!(
        secure && url.username().is_empty() && url.password().is_none() && url.fragment().is_none(),
        "invalid endpoint"
    );
    Ok(url)
}

async fn read<T: DeserializeOwned>(mut response: Response) -> Result<T> {
    ensure!(response.status().is_success(), "provider refused request");
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            body.len() + chunk.len() <= 512 * 1024,
            "provider response too large"
        );
        body.extend_from_slice(&chunk);
    }
    Ok(serde_json::from_slice(&body)?)
}

impl Provider {
    pub(super) async fn endpoints(&self, http: &Transport<'_>) -> Result<Endpoints> {
        ensure!(
            self.enabled && !self.client_id.is_empty(),
            "provider disabled or incomplete"
        );
        match self.kind.as_str() {
            "oidc" => {
                let issuer = endpoint(&self.issuer)?;
                ensure!(issuer.query().is_none(), "invalid issuer");
                let discovery = format!(
                    "{}/.well-known/openid-configuration",
                    self.issuer.trim_end_matches('/')
                );
                let metadata: Endpoints =
                    read(http.get(endpoint(&discovery)?)?.send().await?).await?;
                ensure!(metadata.issuer == self.issuer, "issuer mismatch");
                endpoint(&metadata.jwks_uri)?;
                endpoint(&metadata.token_endpoint)?;
                endpoint(&metadata.authorization_endpoint)?;
                Ok(metadata)
            }
            "oauth2" => {
                endpoint(&self.userinfo_url)?;
                endpoint(&self.token_url)?;
                endpoint(&self.authorize_url)?;
                Ok(Endpoints {
                    issuer: self.userinfo_url.clone(),
                    authorization_endpoint: self.authorize_url.clone(),
                    token_endpoint: self.token_url.clone(),
                    jwks_uri: String::new(),
                    token_endpoint_auth_methods_supported: Some(vec!["client_secret_post".into()]),
                })
            }
            _ => anyhow::bail!("unknown protocol"),
        }
    }

    pub(super) fn authorize(
        &self,
        endpoints: &Endpoints,
        callback: &str,
        state: &str,
        verifier: &str,
        nonce: &str,
    ) -> Result<Url> {
        let mut url = endpoint(&endpoints.authorization_endpoint)?;
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        url.query_pairs_mut().extend_pairs([
            ("client_id", self.client_id.as_str()),
            ("response_type", "code"),
            ("redirect_uri", callback),
            ("scope", &self.scopes),
            ("state", state),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
        ]);
        if self.kind == "oidc" {
            url.query_pairs_mut().append_pair("nonce", nonce);
        }
        Ok(url)
    }

    pub(super) async fn exchange(
        &self,
        http: &Transport<'_>,
        endpoints: &Endpoints,
        callback: &str,
        code: &str,
        verifier: &str,
        nonce: &str,
    ) -> Result<Identity> {
        let mut form = vec![
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", callback),
            ("code_verifier", verifier),
            ("client_id", &self.client_id),
        ];
        let mut request = http
            .post(endpoint(&endpoints.token_endpoint)?)?
            .header("Accept", "application/json");
        let secret;
        if !self.secret_env.is_empty() {
            ensure!(
                self.secret_env.starts_with("TROVATO_OIDC_")
                    && self
                        .secret_env
                        .bytes()
                        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_'),
                "invalid secret reference"
            );
            secret = std::env::var(&self.secret_env)?;
            let methods = endpoints.token_endpoint_auth_methods_supported.as_deref();
            if methods.is_none_or(|m| m.iter().any(|a| a == "client_secret_basic")) {
                let encode = |s: &str| {
                    url::form_urlencoded::byte_serialize(s.as_bytes()).collect::<String>()
                };
                request = request.basic_auth(encode(&self.client_id), Some(encode(&secret)));
                form.retain(|(k, _)| *k != "client_id");
            } else {
                ensure!(
                    methods.is_some_and(|m| m.iter().any(|a| a == "client_secret_post")),
                    "unsupported client authentication"
                );
                form.push(("client_secret", &secret));
            }
        }
        let tokens: Value = read(request.form(&form).send().await?).await?;
        let mut identity = if self.kind == "oidc" {
            let token = tokens["id_token"].as_str().context("missing ID token")?;
            let header = decode_header(token)?;
            let kid = header.kid.context("missing key ID")?;
            let mut keys = KEYS.get(&endpoints.jwks_uri).await;
            if keys.as_ref().and_then(|set| set.find(&kid)).is_none() {
                let fetched: JwkSet =
                    read(http.get(endpoint(&endpoints.jwks_uri)?)?.send().await?).await?;
                KEYS.insert(endpoints.jwks_uri.clone(), fetched.clone())
                    .await;
                keys = Some(fetched);
            }
            let key = keys
                .as_ref()
                .and_then(|set| set.find(&kid))
                .context("unknown key ID")?;
            ensure!(
                matches!(
                    header.alg,
                    Algorithm::RS256
                        | Algorithm::RS384
                        | Algorithm::RS512
                        | Algorithm::ES256
                        | Algorithm::ES384
                        | Algorithm::PS256
                        | Algorithm::PS384
                        | Algorithm::PS512
                        | Algorithm::EdDSA
                ),
                "unsupported signing algorithm"
            );
            use jsonwebtoken::jwk::{KeyOperations, PublicKeyUse};
            ensure!(
                key.common
                    .public_key_use
                    .as_ref()
                    .is_none_or(|u| *u == PublicKeyUse::Signature)
                    && key
                        .common
                        .key_operations
                        .as_ref()
                        .is_none_or(|ops| ops.contains(&KeyOperations::Verify))
                    && key.common.key_algorithm.is_none_or(|a| a
                        .to_string()
                        .parse::<Algorithm>()
                        .ok()
                        == Some(header.alg)),
                "incompatible key"
            );
            let mut checks = Validation::new(header.alg);
            checks.set_issuer(&[&self.issuer]);
            checks.set_audience(&[&self.client_id]);
            checks.set_required_spec_claims(&["exp", "iss", "aud"]);
            checks.validate_nbf = true;
            checks.leeway = 0;
            let claims = decode::<Value>(token, &DecodingKey::from_jwk(key)?, &checks)?.claims;
            ensure!(
                claims["iss"].as_str() == Some(&self.issuer),
                "issuer mismatch"
            );
            ensure!(claims["nonce"].as_str() == Some(nonce), "nonce mismatch");
            if claims.get("azp").is_some() || claims["aud"].as_array().is_some_and(|a| a.len() > 1)
            {
                ensure!(
                    claims["azp"].as_str() == Some(&self.client_id),
                    "authorized party mismatch"
                );
            }
            map_identity(
                &claims,
                &endpoints.issuer,
                "sub",
                "name",
                "email",
                "email_verified",
            )
        } else {
            let token = tokens["access_token"]
                .as_str()
                .context("missing access token")?;
            let claims: Value = read(
                http.get(endpoint(&self.userinfo_url)?)?
                    .bearer_auth(token)
                    .send()
                    .await?,
            )
            .await?;
            map_identity(
                &claims,
                &endpoints.issuer,
                &self.subject_claim,
                &self.name_claim,
                &self.email_claim,
                &self.verified_claim,
            )
        }?;
        if self.store_refresh
            && let Some(refresh) = tokens["refresh_token"].as_str()
        {
            let key = URL_SAFE_NO_PAD.decode(std::env::var("TROVATO_EXTERNAL_TOKEN_KEY")?)?;
            let context = serde_json::to_vec(&(
                crate::tenant_scope::write_tenant(),
                &self.client_id,
                &identity.issuer,
                &identity.subject,
            ))?;
            identity.refresh_ciphertext = Some(seal_refresh(&key, &context, refresh)?);
        }
        Ok(identity)
    }
}

fn seal_refresh(key: &[u8], context: &[u8], refresh: &str) -> Result<Vec<u8>> {
    seal_with_nonce(key, context, refresh, rand::random())
}

/// The envelope is the 12 byte nonce, then the AES-256-GCM ciphertext and tag
/// with `context` as associated data. Stored values depend on this layout.
fn seal_with_nonce(key: &[u8], context: &[u8], refresh: &str, nonce: [u8; 12]) -> Result<Vec<u8>> {
    use aws_lc_rs::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
    let key = LessSafeKey::new(
        UnboundKey::new(&AES_256_GCM, key)
            .map_err(|_| anyhow::anyhow!("invalid encryption key"))?,
    );
    let mut sealed = refresh.as_bytes().to_vec();
    key.seal_in_place_append_tag(
        Nonce::assume_unique_for_key(nonce),
        Aad::from(context),
        &mut sealed,
    )
    .map_err(|_| anyhow::anyhow!("encryption failed"))?;
    let mut envelope = nonce.to_vec();
    envelope.extend(sealed);
    Ok(envelope)
}

fn map_identity(
    claims: &Value,
    issuer: &str,
    subject: &str,
    name: &str,
    email: &str,
    verified: &str,
) -> Result<Identity> {
    let sub = &claims[subject];
    let subject = sub
        .as_str()
        .map(str::to_owned)
        .or_else(|| sub.as_u64().map(|n| n.to_string()))
        .context("missing subject")?;
    ensure!(
        !subject.is_empty() && subject.len() <= 255,
        "invalid subject"
    );
    Ok(Identity {
        issuer: issuer.to_owned(),
        subject,
        name: claims[name].as_str().unwrap_or_default().into(),
        email: claims[email].as_str().unwrap_or_default().into(),
        refresh_ciphertext: None,
        verified: claims[verified].as_bool() == Some(true),
    })
}

#[cfg(test)]
// An invalid fixture should fail the test at its source.
#[allow(clippy::expect_used)]
mod tests;
