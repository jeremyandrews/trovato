//! WebAuthn relying-party configuration and ceremony state (FR-7a, D-34).
//!
//! WebAuthn is **kernel-native**, not a plugin (AD-4 / Law 4): a WASM plugin
//! cannot hold per-request ceremony state, cannot sit on the login critical path
//! before any plugin loads, and cannot speak the browser WebAuthn API. So the
//! `Webauthn` instance is a plain non-optional field on `AppState`, built from
//! the site origin at startup.
//!
//! # Where challenge state lives
//!
//! In the **session**, not a new store (design §1). A ceremony is two round
//! trips (options → browser → response) and the intermediate state is
//! per-session, short-lived, and single-use — exactly what a session is for. The
//! session is already Redis-backed, so this reuses the existing infrastructure
//! with no new challenge table and no new Redis client, and it binds the
//! challenge to the browser that asked for it for free.
//!
//! # PRF non-preclusion (FR-7a NOTE, AC-4)
//!
//! Nothing here disables or forecloses a future PRF extension. We use
//! `webauthn-rs`'s stock passkey builders, which request `cred_protect` / `uvm` /
//! `cred_props` and leave the extension set open; a post-1.0 Cairn key hierarchy
//! can request PRF at creation time without invalidating any credential
//! registered now. This is a "don't close the door" constraint, asserted by the
//! `registration_options_do_not_preclude_prf` unit test, not a 1.0 feature.

use anyhow::{Context, Result};
use url::Url;
use webauthn_rs::prelude::{PasskeyAuthentication, PasskeyRegistration};
use webauthn_rs::{Webauthn, WebauthnBuilder};

/// Session key holding the in-flight passkey **registration** ceremony.
pub const SESSION_WEBAUTHN_REG: &str = "webauthn_reg";

/// Session key holding the in-flight passkey **authentication** ceremony.
pub const SESSION_WEBAUTHN_AUTH: &str = "webauthn_auth";

/// Session key holding the in-flight assertion that proves an account is its
/// owner's before a factor is added to it (B674). Neither the sign in key nor
/// the deletion one: a ceremony of either kind is never taken for this one,
/// nor this one for either.
pub const SESSION_WEBAUTHN_PROOF: &str = "webauthn_proof";

/// How long an in-flight ceremony stays usable, in seconds.
///
/// The browser-side timeout `webauthn-rs` puts in the challenge options is
/// advisory; this is the kernel's own bound, checked when `/finish` reloads the
/// state. Without it a ceremony would live as long as the session (24h), which
/// is far longer than a challenge should be replayable.
pub const CEREMONY_TTL_SECS: i64 = 300;

/// An in-flight registration ceremony, plus the kernel's own expiry stamp.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct PendingRegistration {
    /// The `webauthn-rs` ceremony state (requires `danger-allow-state-serialisation`).
    pub state: PasskeyRegistration,
    /// Unix seconds when this ceremony stops being accepted.
    pub expires_at: i64,
    /// The account the ceremony was started for. Re-checked at `/finish` so a
    /// ceremony started as one user can never be completed as another.
    pub user_id: uuid::Uuid,
    /// What proved, at `/start`, that the account is its owner's. `/finish`
    /// asks again whether it would be accepted now. A ceremony stored by a
    /// server from before B674 has none, and is refused.
    #[serde(default)]
    pub proof: Option<crate::services::account_proof::Proven>,
}

/// An in-flight assertion asked for as the proof that an account is its
/// owner's (B674), under [`SESSION_WEBAUTHN_PROOF`]. Its own type, so that a
/// sign in or a deletion ceremony is never read as one.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct PendingProof {
    /// The `webauthn-rs` ceremony state.
    pub state: PasskeyAuthentication,
    /// Unix seconds when this ceremony stops being accepted.
    pub expires_at: i64,
    /// The account whose passkeys were offered. The assertion proves nothing
    /// for any other.
    pub user_id: uuid::Uuid,
    /// What the proof is for: a proof for one change is not one for another.
    pub purpose: crate::services::account_proof::Purpose,
    /// The relying party id the passkeys offered work under.
    pub rp_id: String,
    /// A random id, claimed once in Redis when the assertion is checked, so
    /// that two requests holding one copy of the session cannot both use it.
    #[serde(default)]
    pub nonce: String,
}

/// An in-flight authentication ceremony, plus the kernel's own expiry stamp.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct PendingAuthentication {
    /// The `webauthn-rs` ceremony state.
    pub state: PasskeyAuthentication,
    /// Unix seconds when this ceremony stops being accepted.
    pub expires_at: i64,
    /// The account whose credentials were offered in the allow-list. The
    /// assertion is only accepted against this account.
    pub user_id: uuid::Uuid,
}

/// Whether a stored ceremony is still inside the kernel's TTL.
pub fn ceremony_is_live(expires_at: i64, now: i64) -> bool {
    now < expires_at
}

/// The expiry stamp for a ceremony starting now.
pub fn ceremony_expiry(now: i64) -> i64 {
    now + CEREMONY_TTL_SECS
}

/// Derive the relying-party id (the effective domain) from the site URL.
///
/// The RP ID is the registrable domain the credential is scoped to. WebAuthn
/// binds credentials to it, so it must be the bare host — no scheme, no port,
/// no path. A credential registered against the wrong RP ID is simply unusable,
/// which is why this is derived from one source (`SITE_URL`) rather than
/// configured separately and allowed to drift from the origin.
pub fn rp_id_from_site_url(site_url: &str) -> Result<String> {
    let url =
        Url::parse(site_url).with_context(|| format!("SITE_URL is not a valid URL: {site_url}"))?;
    url.host_str()
        .map(str::to_string)
        .with_context(|| format!("SITE_URL has no host to use as the WebAuthn RP ID: {site_url}"))
}

/// The relying party as the operator configured it: which RP ID credentials are
/// bound to, and which other origins a browser may run a ceremony from.
///
/// With neither `WEBAUTHN_RP_ID` nor `WEBAUTHN_RELATED_ORIGINS` set this is
/// exactly what the kernel always did: the RP ID is the host of `SITE_URL` and
/// `SITE_URL` is the only origin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelyingPartySettings {
    /// The `SITE_URL`, as configured.
    pub site_url: String,
    /// The active RP ID: new passkeys are bound to it and a ceremony runs
    /// under it. A passkey stored under another RP ID cannot be used here.
    pub rp_id: String,
    /// Extra origins (scheme, host and port) a ceremony may run from.
    pub related_origins: Vec<String>,
    /// The `/.well-known/webauthn` body, serialized once at resolve time.
    well_known_body: Option<String>,
}

/// A plausible DNS name: dot separated labels of letters, digits and hyphens,
/// none empty or starting or ending with a hyphen.
fn is_domain_name(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 253
        && host.split('.').all(|l| {
            !l.is_empty()
                && l.len() <= 63
                && !l.starts_with('-')
                && !l.ends_with('-')
                && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

/// Whether `name` is a public suffix a browser refuses as an RP ID: a single
/// label (`com`) or a country code second level such as `co.uk`. Without a
/// public suffix list this recognises those shapes, not every suffix; the
/// browser has the final say.
fn is_public_suffix(name: &str) -> bool {
    const SECOND_LEVEL: [&str; 10] = [
        "co", "com", "org", "net", "gov", "edu", "ac", "or", "ne", "go",
    ];
    let labels: Vec<&str> = name.split('.').collect();
    match labels.as_slice() {
        [single] => *single != "localhost",
        [second, tld] => tld.len() == 2 && SECOND_LEVEL.contains(second),
        _ => false,
    }
}

fn is_ip_host(host: &str) -> bool {
    host.trim_matches(['[', ']'])
        .parse::<std::net::IpAddr>()
        .is_ok()
}

impl RelyingPartySettings {
    /// Resolve and validate the settings.
    ///
    /// `rp_id` and `related` are the raw `WEBAUTHN_RP_ID` and
    /// `WEBAUTHN_RELATED_ORIGINS` values. A bare IP `SITE_URL` with no explicit
    /// RP ID is not an error here (passkeys are then disabled, as before).
    ///
    /// A related origin must be `https://`; `http://localhost` is also accepted
    /// when `SITE_URL` is itself plain HTTP (development and tests).
    ///
    /// # Errors
    ///
    /// The message names the variable that is wrong.
    pub fn resolve(site_url: &str, rp_id: Option<&str>, related: &[String]) -> Result<Self> {
        let host = rp_id_from_site_url(site_url)?;
        let site_is_plain_http = Url::parse(site_url).is_ok_and(|u| u.scheme() == "http");
        let mut origins: Vec<String> = Vec::new();
        for raw in related {
            let raw = raw.trim();
            if raw.is_empty() {
                continue;
            }
            let url = Url::parse(raw).with_context(|| {
                format!("WEBAUTHN_RELATED_ORIGINS: {raw} is not a valid origin")
            })?;
            // Plain HTTP localhost is a development setup: allowed only when
            // `SITE_URL` itself is plain HTTP, never beside an https site.
            let local_http =
                url.scheme() == "http" && url.host_str() == Some("localhost") && site_is_plain_http;
            if url.scheme() != "https" && !local_http {
                anyhow::bail!(
                    "WEBAUTHN_RELATED_ORIGINS: {raw} is not an https:// origin; browsers only \
                     honour related origins over HTTPS"
                );
            }
            if url.host_str().is_none_or(is_ip_host) {
                anyhow::bail!(
                    "WEBAUTHN_RELATED_ORIGINS: {raw} must be a host name, not an address"
                );
            }
            if url.path() != "/" || url.query().is_some() || url.fragment().is_some() {
                anyhow::bail!(
                    "WEBAUTHN_RELATED_ORIGINS: {raw} must be an origin only (scheme, host, \
                     port), with no path"
                );
            }
            let origin = url.origin().ascii_serialization();
            if !origins.contains(&origin) {
                origins.push(origin);
            }
        }

        let rp_id = match rp_id.map(|r| r.trim().to_ascii_lowercase()) {
            None => host,
            Some(r) if r.is_empty() => host,
            Some(r) => {
                if is_ip_host(&r) {
                    anyhow::bail!(
                        "WEBAUTHN_RP_ID: {r} is an IP address; a relying party id must be a domain"
                    );
                }
                if !is_domain_name(&r) {
                    anyhow::bail!("WEBAUTHN_RP_ID: {r} is not a valid domain name");
                }
                if r != host && is_public_suffix(&r) {
                    anyhow::bail!(
                        "WEBAUTHN_RP_ID: {r} is a public suffix, which a browser refuses as a \
                         relying party id"
                    );
                }
                let parent = host.ends_with(&format!(".{r}"));
                if r != host && !parent && origins.is_empty() {
                    anyhow::bail!(
                        "WEBAUTHN_RP_ID: {r} is neither the host of SITE_URL ({host}) nor a \
                         registrable parent of it; set WEBAUTHN_RELATED_ORIGINS to the origins \
                         that may use it, or change the id"
                    );
                }
                r
            }
        };
        let mut settings = Self {
            site_url: site_url.to_string(),
            rp_id,
            related_origins: origins,
            well_known_body: None,
        };
        settings.well_known_body = settings.well_known().map(|doc| doc.to_string());
        Ok(settings)
    }

    /// The origin of `SITE_URL`.
    pub fn site_origin(&self) -> Option<String> {
        Url::parse(&self.site_url)
            .ok()
            .map(|u| u.origin().ascii_serialization())
    }

    /// The document as serialized once at resolve time; `None` when no related
    /// origins are configured. The route serves this, so a request does no work.
    pub fn well_known_body(&self) -> Option<&str> {
        self.well_known_body.as_deref()
    }

    /// The `/.well-known/webauthn` document, or `None` when no related origins
    /// are configured (the path then answers 404).
    pub fn well_known(&self) -> Option<serde_json::Value> {
        if self.related_origins.is_empty() {
            return None;
        }
        let mut origins: Vec<String> = self.site_origin().into_iter().collect();
        for o in &self.related_origins {
            if !origins.contains(o) {
                origins.push(o.clone());
            }
        }
        Some(serde_json::json!({ "origins": origins }))
    }
}

/// Build the relying-party instance from the site URL, the default way.
///
/// `rp_name` is what the browser shows the user in the platform passkey prompt.
pub fn build_webauthn(site_url: &str, rp_name: &str) -> Result<Webauthn> {
    build_webauthn_with(
        &RelyingPartySettings::resolve(site_url, None, &[])?,
        rp_name,
    )
}

/// Build the relying-party instance from resolved settings.
///
/// The allowed origins are `SITE_URL` plus every related origin
/// (`WebauthnBuilder::append_allowed_origin`). The builder insists its first
/// origin lies under the RP ID; when `SITE_URL` does not (a moved site keeping
/// its old RP ID) that first origin is `https://<rp id>`, the RP ID's own
/// origin, which a ceremony from the old domain may legitimately use.
pub fn build_webauthn_with(settings: &RelyingPartySettings, rp_name: &str) -> Result<Webauthn> {
    let rp_id = settings.rp_id.as_str();
    let site = Url::parse(&settings.site_url)
        .with_context(|| format!("SITE_URL is not a valid URL: {}", settings.site_url))?;
    let site_under_rp = site
        .domain()
        .is_some_and(|d| d == rp_id || d.ends_with(&format!(".{rp_id}")));
    let base = if site_under_rp {
        site.clone()
    } else {
        Url::parse(&format!("https://{rp_id}"))
            .with_context(|| format!("WEBAUTHN_RP_ID is not a usable domain: {rp_id}"))?
    };

    let mut builder = WebauthnBuilder::new(rp_id, &base)
        .context("failed to build the WebAuthn relying party")?
        .rp_name(rp_name);
    let mut extra: Vec<Url> = Vec::new();
    if !site_under_rp {
        extra.push(site);
    }
    for origin in &settings.related_origins {
        extra.push(
            Url::parse(origin)
                .with_context(|| format!("WEBAUTHN_RELATED_ORIGINS: {origin} is not a URL"))?,
        );
    }
    for url in extra {
        if url.origin() != base.origin() {
            builder = builder.append_allowed_origin(&url);
        }
    }
    builder
        .build()
        .context("failed to finalize the WebAuthn relying party")
}

/// Whether a host is one of the addresses of the site `here`: `routed` is the
/// site the directory routes it to, if any. The network and a single site
/// (`here` is the default tenant) are also at `SITE_URL`'s host. An allowed
/// origin may be neither: a domain the site left, or another application's.
pub fn is_host_of(here: uuid::Uuid, routed: Option<uuid::Uuid>, is_site_url_host: bool) -> bool {
    match routed {
        Some(site) => site == here,
        None => is_site_url_host && here == crate::models::tenant::DEFAULT_TENANT_ID,
    }
}

/// Where a browser runs a passkey ceremony for a site: its `own` address, else
/// another origin the relying party allows whose host is one of the site's
/// (`ours`), whatever scheme and port `SITE_URL` has. Over HTTPS or on this
/// machine alone: a browser has no passkeys on another plain `http://`
/// address, which building the relying party does not refuse.
pub fn passkey_address(
    webauthn: &Webauthn,
    own: &str,
    ours: impl Fn(&str) -> bool,
) -> Option<String> {
    let allowed = webauthn.get_allowed_origins();
    let secure = |url: &&Url| {
        // Nor at an IP address, which cannot be under a relying party id.
        url.domain().is_some_and(|host| {
            url.scheme() == "https" || host == "localhost" || host.ends_with(".localhost")
        })
    };
    let own = Url::parse(own).ok().map(|url| url.origin());
    allowed
        .iter()
        .filter(secure)
        .find(|url| Some(url.origin()) == own)
        .or_else(|| {
            allowed
                .iter()
                .filter(secure)
                .find(|url| url.host_str().is_some_and(&ours))
        })
        .map(|url| url.origin().ascii_serialization())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn rp_id_is_the_bare_host() {
        assert_eq!(
            rp_id_from_site_url("https://example.com").unwrap(),
            "example.com"
        );
        // A port must not leak into the RP ID — credentials scoped to
        // "localhost:8080" would be unusable.
        assert_eq!(
            rp_id_from_site_url("http://localhost:8080").unwrap(),
            "localhost"
        );
        assert_eq!(
            rp_id_from_site_url("https://cms.example.com/admin").unwrap(),
            "cms.example.com"
        );
    }

    #[test]
    fn rp_id_rejects_a_hostless_url() {
        assert!(rp_id_from_site_url("not-a-url").is_err());
        assert!(rp_id_from_site_url("file:///tmp/x").is_err());
    }

    #[test]
    fn relying_party_builds_from_a_plain_site_url() {
        assert!(build_webauthn("http://localhost:8080", "Trovato").is_ok());
        assert!(build_webauthn("https://example.com", "Trovato").is_ok());
    }

    /// B144: `webauthn-rs` refuses an IP address as a relying party id — it is
    /// not an "effective domain" — for both IPv4 and IPv6. `AppState` treats
    /// this as "disable passkeys", not a startup failure, but the failure
    /// itself has to keep happening here for that fallback to have anything
    /// to catch.
    #[test]
    fn build_webauthn_rejects_an_ip_site_url() {
        assert!(
            build_webauthn("http://10.20.250.7", "Trovato").is_err(),
            "an IPv4 SITE_URL must not be a usable relying party"
        );
        assert!(
            build_webauthn("http://[fe80::1]:3000", "Trovato").is_err(),
            "an IPv6 SITE_URL must not be a usable relying party"
        );
    }

    fn related(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn defaults_are_the_site_host_and_no_related_origins() {
        let s = RelyingPartySettings::resolve("https://example.com:8443/x", None, &[]).unwrap();
        assert_eq!(s.rp_id, "example.com");
        assert!(s.related_origins.is_empty());
        assert!(s.well_known().is_none());
        let w = build_webauthn_with(&s, "T").unwrap();
        assert_eq!(w.get_allowed_origins().len(), 1);
        assert_eq!(
            w.get_allowed_origins()[0].as_str(),
            "https://example.com:8443/x"
        );
    }

    #[test]
    fn rp_id_may_be_a_registrable_parent_of_the_site_host() {
        let s = RelyingPartySettings::resolve("https://www.example.com", Some("Example.com"), &[])
            .unwrap();
        assert_eq!(s.rp_id, "example.com");
        assert!(build_webauthn_with(&s, "T").is_ok());
    }

    #[test]
    fn rp_id_elsewhere_needs_related_origins() {
        for rp in ["old.example.test", "test"] {
            let err = RelyingPartySettings::resolve("https://new.example.test", Some(rp), &[])
                .unwrap_err()
                .to_string();
            assert!(err.contains("WEBAUTHN_RP_ID"), "{rp}: {err}");
        }
    }

    #[test]
    fn rp_id_elsewhere_with_related_origins_builds_and_allows_both() {
        let s = RelyingPartySettings::resolve(
            "https://new.example.test",
            Some("old.example.test"),
            &related(&["https://new.example.test"]),
        )
        .unwrap();
        let w = build_webauthn_with(&s, "T").unwrap();
        let origins: Vec<String> = w
            .get_allowed_origins()
            .iter()
            .map(|u| u.origin().ascii_serialization())
            .collect();
        assert!(origins.contains(&"https://new.example.test".to_string()));
        assert!(origins.contains(&"https://old.example.test".to_string()));
        assert_eq!(
            s.well_known().unwrap(),
            serde_json::json!({"origins": ["https://new.example.test"]})
        );
    }

    /// The site's own address first, then any other of its hosts, whatever
    /// `SITE_URL`'s scheme and port; never a plain `http://` one, where a
    /// browser has no passkeys, and never another site's.
    #[test]
    fn passkeys_work_at_an_allowed_and_secure_address() {
        let at = |site: &str, others: &[&str], own: &str, hosts: &[&str]| {
            let settings = RelyingPartySettings::resolve(site, None, &related(others)).unwrap();
            let webauthn = build_webauthn_with(&settings, "Test").unwrap();
            passkey_address(&webauthn, own, |host| hosts.contains(&host))
        };
        let net = "https://net.example";
        assert_eq!(at(net, &[], net, &["net.example"]).as_deref(), Some(net));
        assert_eq!(
            at(net, &[], "https://site.example", &["site.example"]),
            None
        );
        let second = "https://b.example";
        let hosts = ["a.example", "b.example"];
        let own = "https://a.example";
        assert_eq!(at(net, &[second], own, &hosts).as_deref(), Some(second));
        assert_eq!(at(net, &[second], own, &["a.example"]), None);
        // Behind a proxy that speaks HTTPS, or with a port of its own.
        for site in ["http://intranet.example", "http://intranet.example:3000"] {
            let hosts = ["intranet.example"];
            assert_eq!(at(site, &[], site, &hosts), None);
            let public = "https://intranet.example";
            assert_eq!(at(site, &[public], site, &hosts).as_deref(), Some(public));
        }
        let address = "https://192.0.2.7";
        let settings =
            RelyingPartySettings::resolve(address, Some("old.example"), &related(&[net])).unwrap();
        let webauthn = build_webauthn_with(&settings, "Test").unwrap();
        assert_eq!(passkey_address(&webauthn, address, |_| false), None);
        let local = "http://localhost:3000";
        assert_eq!(at(local, &[], local, &[]).as_deref(), Some(local));
    }

    /// Behind a proxy that speaks HTTPS `SITE_URL` may be `http://`. Passkeys
    /// work at the site's own host, never at a domain it left, another
    /// application's or another site's.
    #[test]
    fn only_a_sites_own_hosts_are_its_addresses() {
        let network = crate::models::tenant::DEFAULT_TENANT_ID;
        let (here, there) = (uuid::Uuid::from_u128(7), uuid::Uuid::from_u128(8));
        assert!(is_host_of(network, None, true));
        assert!(is_host_of(network, Some(network), false));
        assert!(!is_host_of(network, None, false));
        assert!(!is_host_of(network, Some(here), true));
        assert!(is_host_of(here, Some(here), false));
        assert!(!is_host_of(here, Some(there), false));
        assert!(!is_host_of(here, None, true));

        let at = |rp_id: &str, others: &[&str]| {
            let site = "http://new.example";
            let settings =
                RelyingPartySettings::resolve(site, Some(rp_id), &related(others)).unwrap();
            let webauthn = build_webauthn_with(&settings, "Test").unwrap();
            passkey_address(&webauthn, site, |host| {
                is_host_of(network, None, host == "new.example")
            })
        };
        let new = "https://new.example";
        assert_eq!(at("new.example", &["https://other.example"]), None);
        assert_eq!(at("new.example", &[new]).as_deref(), Some(new));
        let moved = at("old.example", &[new]);
        assert_eq!(moved.as_deref(), Some(new), "not where it was before");
        assert_eq!(at("old.example", &["https://x.example"]), None);
    }

    #[test]
    fn related_origins_must_be_https() {
        for bad in [
            "http://a.example.test",
            "ftp://a.example.test",
            "a.example.test",
            "https://a.example.test/p",
        ] {
            let err = RelyingPartySettings::resolve("https://example.test", None, &related(&[bad]))
                .unwrap_err()
                .to_string();
            assert!(err.contains("WEBAUTHN_RELATED_ORIGINS"), "{bad}: {err}");
        }
        assert!(
            RelyingPartySettings::resolve(
                "http://localhost:3000",
                None,
                &related(&["http://localhost:4000"])
            )
            .is_ok()
        );
    }

    #[test]
    fn a_malformed_or_public_suffix_rp_id_is_refused_even_with_related_origins() {
        let origins = related(&["https://x.example.test"]);
        for bad in ["bad host", "a..b", "-a.test", "co.uk", "com"] {
            let err =
                RelyingPartySettings::resolve("https://shop.example.co.uk", Some(bad), &origins)
                    .unwrap_err()
                    .to_string();
            assert!(err.contains("WEBAUTHN_RP_ID"), "{bad}: {err}");
        }
        let err = RelyingPartySettings::resolve("https://shop.example.co.uk", Some("co.uk"), &[])
            .unwrap_err()
            .to_string();
        assert!(err.contains("WEBAUTHN_RP_ID"), "{err}");
        assert!(
            RelyingPartySettings::resolve("https://shop.example.co.uk", Some("example.co.uk"), &[])
                .is_ok()
        );
    }

    #[test]
    fn plain_http_localhost_is_refused_beside_an_https_site() {
        let err = RelyingPartySettings::resolve(
            "https://example.test",
            None,
            &related(&["http://localhost:4000"]),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("WEBAUTHN_RELATED_ORIGINS"), "{err}");
    }

    #[test]
    fn the_well_known_body_is_prepared_once() {
        let s = RelyingPartySettings::resolve(
            "https://new.example.test",
            Some("old.example.test"),
            &related(&["https://new.example.test"]),
        )
        .unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(s.well_known_body().unwrap()).unwrap(),
            s.well_known().unwrap()
        );
    }

    #[test]
    fn an_ip_rp_id_is_refused() {
        for ip in ["10.0.0.1", "[::1]"] {
            let err = RelyingPartySettings::resolve(
                "https://example.test",
                Some(ip),
                &related(&["https://x.example.test"]),
            )
            .unwrap_err()
            .to_string();
            assert!(err.contains("WEBAUTHN_RP_ID"), "{ip}: {err}");
        }
    }

    #[test]
    fn well_known_lists_the_site_then_each_related_origin_once() {
        let s = RelyingPartySettings::resolve(
            "https://old.example.test",
            None,
            &related(&[
                "https://new.example.test",
                "https://old.example.test",
                "https://new.example.test",
            ]),
        )
        .unwrap();
        assert_eq!(
            s.well_known().unwrap(),
            serde_json::json!({"origins": ["https://old.example.test", "https://new.example.test"]})
        );
    }

    #[test]
    fn ceremony_ttl_is_bounded_and_short() {
        // Long enough for a human to touch a key, far shorter than a session.
        const { assert!(CEREMONY_TTL_SECS > 0) };
        const { assert!(CEREMONY_TTL_SECS <= 600) };
    }

    #[test]
    fn ceremony_expires() {
        let now = 1_000_000;
        let exp = ceremony_expiry(now);
        assert!(ceremony_is_live(exp, now));
        assert!(ceremony_is_live(exp, exp - 1));
        // Exactly at the stamp is already dead: the comparison is strict.
        assert!(!ceremony_is_live(exp, exp));
        assert!(!ceremony_is_live(exp, exp + 1));
    }

    #[test]
    fn registration_options_do_not_preclude_prf() {
        // FR-7a AC-4 (PRF non-preclusion, Cairn post-1.0). We must never emit
        // creation options that foreclose a later PRF extension request. The
        // check that matters is that we do not disable extensions wholesale:
        // the stock passkey builder leaves the extension set open, so a future
        // PRF request is additive rather than a re-registration.
        let webauthn = build_webauthn("https://example.com", "Trovato").unwrap();
        let (ccr, _state) = webauthn
            .start_passkey_registration(uuid::Uuid::now_v7(), "claire", "Claire", None)
            .unwrap();
        let json = serde_json::to_value(&ccr).unwrap();
        let extensions = &json["publicKey"]["extensions"];
        // Extensions are present and open — not `false`, not absent-because-disabled.
        assert!(
            extensions.is_object(),
            "creation options must carry an open extension map so PRF stays reachable: {json}"
        );
        // And nothing pins the credential to a shape a PRF request would break.
        assert!(
            json["publicKey"]["challenge"].is_string(),
            "expected a well-formed creation challenge: {json}"
        );
    }
}
