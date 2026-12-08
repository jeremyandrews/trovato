//! Geocoding provider for Nominatim, OpenStreetMap's geocoder (the
//! `geo.geocode` slot).
//!
//! The operator chooses it with `SLOT_GEO_GEOCODE=plugin:trovato_geo_nominatim`
//! (`docs/design/slots.md`); until then the kernel never calls it. The kernel
//! hands over one address per call, caches the answer, and keeps calls at least
//! one second apart (the manifest declares it, as Nominatim's usage policy
//! requires), so this plugin only builds the request and maps the answer.
//!
//! Site variables (`variables_get`):
//! - `base_url`: the Nominatim endpoint, default `https://nominatim.openstreetmap.org`.
//!   An `https` address or a loopback `http` one (a test double); anything else
//!   is ignored and the default is used.
//! - `contact_email`: sent in the `User-Agent`, which Nominatim's policy
//!   requires. Without it the public endpoint is not called: the answer is
//!   `temporary`, so the kernel moves on to the next provider.
//!
//! The answer follows the slot contract: an address Nominatim knows is `found`;
//! one it does not is `not_found` (an answer, cached a day); a refused or failed
//! call is `temporary`, so the chain falls over; a request Nominatim calls bad
//! is `permanent`.

use serde::Deserialize;
use trovato_sdk::host;
use trovato_sdk::prelude::*;

/// The public endpoint.
const DEFAULT_BASE_URL: &str = "https://nominatim.openstreetmap.org";
/// Plugin name, for logs.
const NAME: &str = "trovato_geo_nominatim";

/// One place in Nominatim's `jsonv2` answer. Coordinates are strings there.
#[derive(Debug, Deserialize)]
struct Place {
    lat: String,
    lon: String,
    #[serde(default)]
    display_name: String,
    #[serde(default)]
    addresstype: Option<String>,
    #[serde(default, rename = "type")]
    kind: Option<String>,
}

/// Percent encode `s` for a query string value (RFC 3986 unreserved stay).
pub fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                const HEX: &[u8; 16] = b"0123456789ABCDEF";
                out.push('%');
                out.push(HEX[usize::from(b >> 4)] as char);
                out.push(HEX[usize::from(b & 15)] as char);
            }
        }
    }
    out
}

/// The endpoint to call. The default, any `https` address, or a loopback
/// `http` test double; anything else is ignored.
pub fn endpoint(url: &str) -> String {
    let url = url.trim().trim_end_matches('/');
    if url.is_empty() {
        return DEFAULT_BASE_URL.to_string();
    }
    if let Some(rest) = url.strip_prefix("https://") {
        let host = rest.split(['/', '?', '#']).next().unwrap_or("");
        if !host.is_empty() && !host.contains('@') {
            return url.to_string();
        }
    }
    if let Some(rest) = url.strip_prefix("http://") {
        let host = rest.split(['/', '?', '#']).next().unwrap_or("");
        if !host.contains('@') {
            let name = host.rsplit_once(':').map_or(host, |(h, _)| h);
            if matches!(name, "127.0.0.1" | "localhost") {
                return url.to_string();
            }
        }
    }
    DEFAULT_BASE_URL.to_string()
}

/// Whether `base` is the public Nominatim service, however it is spelled: the
/// host in any case, with or without the default port or a trailing dot.
pub fn is_public_endpoint(base: &str) -> bool {
    let Some(rest) = base.trim().strip_prefix("https://") else {
        return false;
    };
    let host = rest
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let host = host.strip_suffix(":443").unwrap_or(&host);
    host.trim_end_matches('.') == "nominatim.openstreetmap.org"
}

/// The search URL for `request` against `base`.
pub fn build_url(base: &str, request: &GeocodeRequest) -> String {
    let mut url = format!(
        "{}/search?format=jsonv2&limit=1&addressdetails=0&q={}",
        base.trim_end_matches('/'),
        encode(&request.address)
    );
    if let Some(country) = &request.country {
        url.push_str("&countrycodes=");
        url.push_str(&encode(&country.to_ascii_lowercase()));
    }
    if let Some(language) = &request.language {
        url.push_str("&accept-language=");
        url.push_str(&encode(language));
    }
    url
}

/// The `User-Agent`: Nominatim's policy asks for one that identifies the
/// application and a way to reach its operator.
pub fn user_agent(contact_email: &str) -> String {
    let version = env!("CARGO_PKG_VERSION");
    if contact_email.is_empty() {
        format!("Trovato/{version} geo.geocode")
    } else {
        format!("Trovato/{version} geo.geocode ({contact_email})")
    }
}

/// Map Nominatim's HTTP answer to the slot's answer.
///
/// 200 with an empty list is `not_found`. 200 with a place is `found`, the
/// accuracy being the place's `addresstype` (else its `type`). 400 is
/// `permanent`; every other status (429 over the limit, 403 blocked, 5xx) and a
/// body that is not a list of places is `temporary`.
pub fn map_response(status: u16, body: &str) -> GeocodeResponse {
    match status {
        200 => {}
        400 => {
            return GeocodeResponse::Permanent {
                message: "Nominatim refused the request (HTTP 400)".to_string(),
            };
        }
        other => {
            return GeocodeResponse::Temporary {
                message: format!("Nominatim answered HTTP {other}"),
            };
        }
    }
    let Ok(places) = serde_json::from_str::<Vec<Place>>(body) else {
        return GeocodeResponse::Temporary {
            message: "Nominatim's answer was not a list of places".to_string(),
        };
    };
    let Some(place) = places.into_iter().next() else {
        return GeocodeResponse::NotFound;
    };
    let (Ok(latitude), Ok(longitude)) = (place.lat.parse::<f64>(), place.lon.parse::<f64>()) else {
        return GeocodeResponse::Temporary {
            message: "Nominatim's answer had unreadable coordinates".to_string(),
        };
    };
    GeocodeResponse::Found {
        latitude,
        longitude,
        label: place.display_name,
        accuracy: place
            .addresstype
            .or(place.kind)
            .unwrap_or_else(|| "unknown".to_string()),
    }
}

/// Ask Nominatim.
fn lookup(request: &GeocodeRequest) -> GeocodeResponse {
    // A setting that cannot be read is not a setting left empty: it may be a
    // private endpoint, and the address must not fall back to the public one.
    let (Ok(email), Ok(configured)) = (
        host::variables_get("contact_email", ""),
        host::variables_get("base_url", DEFAULT_BASE_URL),
    ) else {
        return GeocodeResponse::Temporary {
            message: "the plugin's settings could not be read".to_string(),
        };
    };
    let base = endpoint(&configured);
    if email.trim().is_empty() && is_public_endpoint(&base) {
        return GeocodeResponse::Temporary {
            message: "contact_email is not set; the public Nominatim requires one".to_string(),
        };
    }
    let http = HttpRequest::get(build_url(&base, request))
        .header("User-Agent", user_agent(email.trim()))
        .header("Accept", "application/json")
        .timeout(10_000);
    match host::http_request(&http) {
        Ok(response) => map_response(response.status, &response.body),
        Err(code) => {
            // Never log the address: it is the visitor's data.
            host::log(
                "warn",
                NAME,
                &format!("HTTP request failed with code {code}"),
            );
            GeocodeResponse::Temporary {
                message: format!("HTTP request failed with code {code}"),
            }
        }
    }
}

/// The `geo.geocode` slot tap.
#[plugin_tap]
pub fn tap_slot_geo_geocode(request: GeocodeRequest) -> GeocodeResponse {
    if request.v != GEOCODE_REQUEST_VERSION {
        return GeocodeResponse::Permanent {
            message: format!("unsupported request version {}", request.v),
        };
    }
    lookup(&request)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn request() -> GeocodeRequest {
        GeocodeRequest {
            v: 1,
            address: "10 Downing St, London".into(),
            country: Some("GB".into()),
            language: Some("en".into()),
        }
    }

    #[test]
    fn the_url_carries_every_field_encoded() {
        let url = build_url("https://n.test/", &request());
        assert_eq!(
            url,
            "https://n.test/search?format=jsonv2&limit=1&addressdetails=0&q=10%20Downing%20St%2C%20London&countrycodes=gb&accept-language=en"
        );
    }

    #[test]
    fn an_address_cannot_add_query_parameters() {
        let mut r = request();
        r.address = "x&limit=500#frag".into();
        r.country = None;
        r.language = None;
        let url = build_url("https://n.test", &r);
        assert!(url.ends_with("&q=x%26limit%3D500%23frag"), "{url}");
        assert_eq!(url.matches("limit=").count(), 1);
    }

    #[test]
    fn optional_fields_are_left_out() {
        let mut r = request();
        r.country = None;
        r.language = None;
        let url = build_url("https://n.test", &r);
        assert!(!url.contains("countrycodes") && !url.contains("accept-language"));
    }

    #[test]
    fn the_user_agent_names_the_contact() {
        assert!(user_agent("ops@blog.test").contains("(ops@blog.test)"));
        assert!(!user_agent("").contains('('));
    }

    #[test]
    fn only_https_or_loopback_endpoints_are_used() {
        assert_eq!(
            endpoint("https://geo.example.test/"),
            "https://geo.example.test"
        );
        assert_eq!(endpoint("http://127.0.0.1:8080"), "http://127.0.0.1:8080");
        assert_eq!(endpoint("http://localhost:1"), "http://localhost:1");
        for bad in [
            "http://evil.test",
            "http://127.0.0.1@evil.test",
            "ftp://x",
            "https://",
            "https://u@evil.test",
            "",
        ] {
            assert_eq!(endpoint(bad), DEFAULT_BASE_URL, "{bad}");
        }
    }

    #[test]
    fn every_spelling_of_the_public_endpoint_is_public() {
        for public in [
            "https://nominatim.openstreetmap.org",
            "https://nominatim.openstreetmap.org:443",
            "https://NOMINATIM.OpenStreetMap.org/",
            "https://nominatim.openstreetmap.org.",
            "https://nominatim.openstreetmap.org/search",
        ] {
            assert!(is_public_endpoint(&endpoint(public)), "{public}");
        }
        assert!(is_public_endpoint(DEFAULT_BASE_URL));
        assert!(!is_public_endpoint("https://geo.example.test"));
        assert!(!is_public_endpoint("http://127.0.0.1:8080"));
    }

    #[test]
    fn multibyte_text_is_encoded_byte_by_byte() {
        assert_eq!(encode("é €"), "%C3%A9%20%E2%82%AC");
    }

    #[test]
    fn a_place_is_found() {
        let body = r#"[{"lat":"51.5033","lon":"-0.1276","display_name":"10 Downing Street, London","addresstype":"building","type":"house"}]"#;
        assert_eq!(
            map_response(200, body),
            GeocodeResponse::Found {
                latitude: 51.5033,
                longitude: -0.1276,
                label: "10 Downing Street, London".into(),
                accuracy: "building".into(),
            }
        );
    }

    #[test]
    fn accuracy_falls_back_to_type_then_unknown() {
        let a = map_response(200, r#"[{"lat":"1","lon":"2","type":"city"}]"#);
        assert!(matches!(a, GeocodeResponse::Found { accuracy, .. } if accuracy == "city"));
        let b = map_response(200, r#"[{"lat":"1","lon":"2"}]"#);
        assert!(matches!(b, GeocodeResponse::Found { accuracy, .. } if accuracy == "unknown"));
    }

    #[test]
    fn an_empty_list_is_not_found() {
        assert_eq!(map_response(200, "[]"), GeocodeResponse::NotFound);
    }

    #[test]
    fn failures_are_temporary_and_a_bad_request_is_permanent() {
        for status in [403, 429, 500, 502, 503] {
            assert!(
                matches!(map_response(status, ""), GeocodeResponse::Temporary { .. }),
                "{status}"
            );
        }
        assert!(matches!(
            map_response(400, ""),
            GeocodeResponse::Permanent { .. }
        ));
        for body in ["", "<html>", "{}", r#"[{"lat":"x","lon":"y"}]"#] {
            assert!(
                matches!(map_response(200, body), GeocodeResponse::Temporary { .. }),
                "{body}"
            );
        }
    }
}
