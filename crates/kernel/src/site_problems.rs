//! Settings that make a publicly reached site misbehave, found once at startup.
//!
//! Two problems are detected: a site address (`SITE_URL`) nobody else can open,
//! and no mail transport. Both come from settings read when the process starts.
//! No configuration reload exists, so the startup state is final for the
//! process; what makes the notices live is [`request_public_host`], the per
//! request test of the `Host` header. A developer on `http://localhost:3000`
//! sees nothing. `Host` only decides whether to show a notice, it never builds
//! a URL.
//!
//! In `host` tenant mode the check is per instance: the network's `SITE_URL`
//! and the network's mail transport, because account mail on every blog uses
//! them. Per blog addresses come from the domain directory, which only holds
//! names requests already arrive on, so they are not checked separately.

use std::future::Future;

/// The problems found in the startup settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiteProblems {
    /// `SITE_URL` as configured.
    pub site_url: String,
    /// `SITE_URL` is unset, unparsable or names a loopback host.
    pub site_address: bool,
    /// No mail transport exists.
    pub no_mail: bool,
    /// `SMTP_FROM_EMAIL` is on a `localhost` domain (a status report row only).
    pub from_on_localhost: bool,
}

impl SiteProblems {
    /// Whether a banner or notice is due (the `localhost` sender is not one).
    pub fn any(&self) -> bool {
        self.site_address || self.no_mail
    }

    /// One warning per problem, naming the setting and the fix.
    pub fn log(&self) {
        if self.site_address {
            tracing::warn!(
                site_url = %self.site_url,
                "SITE_URL is unset or names a loopback host: feed links, feed ids, the \
                 sitemap and account mail will point at it. Set SITE_URL to the site's \
                 public address."
            );
        }
        if self.no_mail {
            tracing::warn!(
                "No mail transport is configured: the site cannot send email. Set \
                 SMTP_HOST (with SMTP_PORT, SMTP_FROM_EMAIL and its credentials) or \
                 choose a provider with SLOT_MAIL_TRANSPORT."
            );
        }
    }
}

/// Find the problems in the settings read at startup.
pub fn detect(site_url: &str, mail_present: bool, from_email: &str) -> SiteProblems {
    let from_domain = from_email.rsplit('@').next().unwrap_or_default();
    SiteProblems {
        site_url: site_url.to_string(),
        site_address: is_loopback_site_url(site_url),
        no_mail: !mail_present,
        from_on_localhost: is_localhost_name(from_domain),
    }
}

/// Whether `site_url` is missing a usable public host: unparsable, hostless,
/// `localhost`, or a loopback or unspecified IP address.
pub fn is_loopback_site_url(site_url: &str) -> bool {
    let Ok(url) = url::Url::parse(site_url.trim()) else {
        return true;
    };
    match url.host() {
        None => true,
        Some(url::Host::Domain(domain)) => is_localhost_name(domain),
        Some(url::Host::Ipv4(ip)) => ip.is_loopback() || ip.is_unspecified(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback() || ip.is_unspecified(),
    }
}

fn is_localhost_name(domain: &str) -> bool {
    let domain = domain.trim_end_matches('.').to_ascii_lowercase();
    domain == "localhost" || domain.ends_with(".localhost")
}

/// The host name (no port) a request's `Host` header shows it reached the site
/// at, when that is not a loopback address. A missing or unreadable header
/// gives none.
pub fn public_host(host: Option<&str>) -> Option<String> {
    // A parsed `http://` URL strips the port and brackets for us.
    let url = url::Url::parse(&format!("http://{}", host?.trim())).ok()?;
    let name = url.host_str()?;
    (!is_loopback_site_url(url.as_str())).then(|| name.to_string())
}

tokio::task_local! {
    /// The `Host` of the request being handled, as sent. It is only parsed
    /// when a notice is due, so a site with no problems never pays for it.
    static REQUEST_HOST: Option<String>;
}

/// Run `f`, a request whose `Host` header is `host`.
pub async fn scope_request<F: Future>(host: Option<&str>, f: F) -> F::Output {
    REQUEST_HOST.scope(host.map(str::to_string), f).await
}

/// The public host name the request being handled reached the site at; none
/// for a loopback request and outside a request.
pub fn request_public_host() -> Option<String> {
    REQUEST_HOST
        .try_with(|host| public_host(host.as_deref()))
        .ok()
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_loopback_or_missing_site_url_is_a_site_address_problem() {
        for url in [
            "http://localhost:3000",
            "http://127.0.0.1",
            "http://[::1]:8080",
            "http://0.0.0.0",
            "http://app.localhost",
            "",
            "not a url",
        ] {
            assert!(detect(url, true, "a@example.com").site_address, "{url}");
        }
        for url in ["https://example.com", "http://192.168.1.20:3000"] {
            assert!(!detect(url, true, "a@example.com").site_address, "{url}");
        }
    }

    #[test]
    fn a_missing_transport_is_a_mail_problem() {
        assert!(detect("https://example.com", false, "a@example.com").no_mail);
        assert!(!detect("https://example.com", true, "a@example.com").any());
    }

    #[test]
    fn a_localhost_sender_is_reported_but_is_not_a_banner() {
        let problems = detect("https://example.com", true, "noreply@localhost");
        assert!(problems.from_on_localhost);
        assert!(!problems.any());
    }

    #[test]
    fn only_a_non_loopback_host_is_public() {
        for host in ["example.com", "10.0.0.5:3000", "Example.COM:8443"] {
            assert!(public_host(Some(host)).is_some(), "{host}");
        }
        for host in [
            "localhost:3000",
            "127.0.0.1",
            "[::1]",
            "[::1]:3000",
            "x.localhost",
        ] {
            assert!(!public_host(Some(host)).is_some(), "{host}");
        }
        assert!(public_host(None).is_none());
    }
}
