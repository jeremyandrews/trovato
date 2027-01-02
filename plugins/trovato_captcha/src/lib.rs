//! Cloudflare Turnstile as the human check provider (the `form.human_check`
//! slot).
//!
//! The operator chooses it with `SLOT_FORM_HUMAN_CHECK=plugin:trovato_captcha`
//! (`docs/design/slots.md`); until then the kernel never calls it. `describe`
//! tells the kernel which widget a marked form shows; `verify` asks Cloudflare's
//! siteverify about the token the widget posted. It fails closed: any answer but
//! Cloudflare's success refuses the submission.
//!
//! Site variables (`variables_get`):
//! - `turnstile_site_key`: the public key the widget is drawn with.
//! - `turnstile_secret_key`: the secret siteverify is asked with.
//! - `turnstile_verify_url`: the siteverify endpoint, for a test double. Not a
//!   declared setting; the default is Cloudflare's.

use serde::Deserialize;
use trovato_sdk::host;
use trovato_sdk::prelude::*;
use trovato_sdk::types::{
    HumanCheckCsp, HumanCheckDescription, HumanCheckElement, HumanCheckRequest, HumanCheckResult,
    HumanCheckVerdict,
};

/// The one origin the widget loads from, for its script and its frame.
const TURNSTILE_ORIGIN: &str = "https://challenges.cloudflare.com";

/// The widget's script.
const TURNSTILE_SCRIPT: &str = "https://challenges.cloudflare.com/turnstile/v0/api.js";

/// Turnstile siteverify API endpoint.
const TURNSTILE_VERIFY_URL: &str = "https://challenges.cloudflare.com/turnstile/v0/siteverify";

/// The field the widget's script adds to the form.
const TOKEN_FIELD: &str = "cf-turnstile-response";

/// Plugin name, for logs.
const NAME: &str = "trovato_captcha";

/// Response from the Turnstile siteverify API.
#[derive(Debug, Deserialize)]
struct TurnstileResponse {
    success: bool,
    #[serde(default)]
    #[serde(rename = "error-codes")]
    error_codes: Vec<String>,
}

/// Register the CAPTCHA admin permission.
#[plugin_tap]
pub fn tap_perm() -> Vec<PermissionDefinition> {
    vec![PermissionDefinition::new(
        "administer captcha",
        "Configure CAPTCHA settings",
    )]
}

/// The slot tap: describe the widget, or verify a token.
#[plugin_tap]
pub fn tap_slot_form_human_check(request: HumanCheckRequest) -> serde_json::Value {
    match request {
        HumanCheckRequest::Describe { .. } => describe(),
        HumanCheckRequest::Verify {
            token,
            client_address,
            ..
        } => serde_json::to_value(verify(&token, &client_address)).unwrap_or_default(),
    }
}

/// A site variable, trimmed; `None` when it is unset, blank or unreadable.
fn variable(name: &str) -> Option<String> {
    let value = host::variables_get(name, "").unwrap_or_default();
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_string())
}

/// An `error` verdict, its reason logged for the operator.
fn error(reason: &str) -> HumanCheckVerdict {
    host::log("error", NAME, reason);
    HumanCheckVerdict {
        result: HumanCheckResult::Error,
        message: Some(reason.to_string()),
    }
}

/// The widget's description, or an `error` verdict with no site key set: the
/// kernel cannot read that as a description, so the form refuses.
fn describe() -> serde_json::Value {
    match variable("turnstile_site_key") {
        Some(site_key) => serde_json::to_value(description(&site_key)),
        None => serde_json::to_value(error("turnstile_site_key is not set")),
    }
    .unwrap_or_default()
}

/// The Turnstile widget for `site_key`.
fn description(site_key: &str) -> HumanCheckDescription {
    HumanCheckDescription {
        script: TURNSTILE_SCRIPT.to_string(),
        element: HumanCheckElement {
            tag: "div".to_string(),
            attributes: [
                ("class".to_string(), "cf-turnstile".to_string()),
                ("data-sitekey".to_string(), site_key.to_string()),
            ]
            .into(),
        },
        token_field: TOKEN_FIELD.to_string(),
        csp: HumanCheckCsp {
            script_src: vec![TURNSTILE_ORIGIN.to_string()],
            frame_src: vec![TURNSTILE_ORIGIN.to_string()],
            connect_src: Vec::new(),
        },
    }
}

/// Ask siteverify about `token`, posted from `client_address`.
fn verify(token: &str, client_address: &str) -> HumanCheckVerdict {
    if token.trim().is_empty() {
        return HumanCheckVerdict {
            result: HumanCheckResult::Fail,
            message: None,
        };
    }
    let Some(secret) = variable("turnstile_secret_key") else {
        return error("turnstile_secret_key is not set");
    };
    let url = variable("turnstile_verify_url").unwrap_or_else(|| TURNSTILE_VERIFY_URL.to_string());
    let request = HttpRequest::post(url, siteverify_body(&secret, token, client_address))
        .header("Content-Type", "application/x-www-form-urlencoded")
        .timeout(10_000);

    match host::http_request(&request) {
        // An error status is not a verdict, whatever its body says. A wrong
        // secret is one (400), so the log carries the answer.
        Ok(response) if response.status != 200 => {
            host::log(
                "error",
                NAME,
                &format!(
                    "Turnstile siteverify answered HTTP {}: {}",
                    response.status,
                    response.body.chars().take(200).collect::<String>()
                ),
            );
            interpret_siteverify(None)
        }
        Ok(response) => interpret_siteverify(Some(&response.body)),
        Err(code) => {
            host::log(
                "error",
                NAME,
                &format!("Turnstile HTTP request failed with code {code}"),
            );
            interpret_siteverify(None)
        }
    }
}

/// The siteverify form. The token is the visitor's, so every value is encoded:
/// an `&` or `=` in it stays part of it.
fn siteverify_body(secret: &str, token: &str, client_address: &str) -> String {
    url::form_urlencoded::Serializer::new(String::new())
        .append_pair("secret", secret)
        .append_pair("response", token)
        .append_pair("remoteip", client_address)
        .finish()
}

/// Map a siteverify outcome to the slot's verdict. `body` is the response body,
/// or `None` when siteverify could not be asked. Kept apart from [`verify`] so the
/// decision is tested without a live Cloudflare call.
fn interpret_siteverify(body: Option<&str>) -> HumanCheckVerdict {
    let Some(body) = body else {
        return error("Turnstile siteverify is unavailable");
    };
    match serde_json::from_str::<TurnstileResponse>(body) {
        Ok(result) if result.success => HumanCheckVerdict {
            result: HumanCheckResult::Pass,
            message: None,
        },
        Ok(result) => {
            host::log(
                "warn",
                NAME,
                &format!("Turnstile verification failed: {:?}", result.error_codes),
            );
            HumanCheckVerdict {
                result: HumanCheckResult::Fail,
                message: Some("CAPTCHA verification failed. Please try again.".to_string()),
            }
        }
        Err(_) => error("Turnstile siteverify gave an answer that cannot be read"),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use trovato_sdk::types::HUMAN_CHECK_REQUEST_VERSION;

    fn verify(token: &str) -> HumanCheckVerdict {
        let request = HumanCheckRequest::Verify {
            v: HUMAN_CHECK_REQUEST_VERSION,
            token: token.to_string(),
            client_address: "203.0.113.7".to_string(),
            form_id: "user_register".to_string(),
        };
        let answer = __inner_tap_slot_form_human_check(request);
        serde_json::from_value(answer).unwrap()
    }

    #[test]
    fn perm_returns_captcha_permission() {
        let perms = __inner_tap_perm();
        assert_eq!(perms.len(), 1);
        assert_eq!(perms[0].name, "administer captcha");
        assert_eq!(perms[0].description, "Configure CAPTCHA settings");
    }

    #[test]
    fn verify_refuses_when_no_token() {
        assert_eq!(verify("").result, HumanCheckResult::Fail);
    }

    #[test]
    fn verify_refuses_blank_token() {
        assert_eq!(verify("  ").result, HumanCheckResult::Fail);
    }

    #[test]
    fn verify_with_token_but_no_secret_key_is_an_error() {
        // Stub variables_get returns the default (""), so the secret is unset.
        assert_eq!(verify("some-token").result, HumanCheckResult::Error);
    }

    #[test]
    fn describe_without_a_site_key_is_an_error() {
        // Nothing the kernel could read as a description: the form refuses.
        let answer = __inner_tap_slot_form_human_check(HumanCheckRequest::Describe {
            v: HUMAN_CHECK_REQUEST_VERSION,
        });
        assert!(serde_json::from_value::<HumanCheckDescription>(answer.clone()).is_err());
        let verdict: HumanCheckVerdict = serde_json::from_value(answer).unwrap();
        assert_eq!(verdict.result, HumanCheckResult::Error);
    }

    #[test]
    fn description_names_cloudflare_and_nothing_else() {
        let d = description("the-site-key");
        assert_eq!(
            d.script,
            "https://challenges.cloudflare.com/turnstile/v0/api.js"
        );
        assert_eq!(d.element.tag, "div");
        assert_eq!(d.element.attributes.len(), 2);
        assert_eq!(d.element.attributes["class"], "cf-turnstile");
        assert_eq!(d.element.attributes["data-sitekey"], "the-site-key");
        assert_eq!(d.token_field, "cf-turnstile-response");
        assert_eq!(d.csp.script_src, ["https://challenges.cloudflare.com"]);
        assert_eq!(d.csp.frame_src, ["https://challenges.cloudflare.com"]);
        assert!(d.csp.connect_src.is_empty());
    }

    #[test]
    fn siteverify_body_is_form_encoded_and_carries_the_address() {
        let body = siteverify_body("s&k=1", "tok&secret=x", "2001:db8::7");
        let pairs: Vec<(String, String)> = url::form_urlencoded::parse(body.as_bytes())
            .into_owned()
            .collect();
        let pair = |k: &str, v: &str| (k.to_string(), v.to_string());
        assert_eq!(
            pairs,
            [
                pair("secret", "s&k=1"),
                pair("response", "tok&secret=x"),
                pair("remoteip", "2001:db8::7"),
            ]
        );
    }

    // TQ-F3: `interpret_siteverify` is the seam for the accept/reject decision.

    #[test]
    fn interpret_accepts_successful_verification() {
        let verdict = interpret_siteverify(Some(r#"{"success":true}"#));
        assert_eq!(verdict.result, HumanCheckResult::Pass);
    }

    #[test]
    fn interpret_rejects_unsuccessful_verification() {
        let body = r#"{"success":false,"error-codes":["invalid-input-response"]}"#;
        let verdict = interpret_siteverify(Some(body));
        assert_eq!(
            verdict.result,
            HumanCheckResult::Fail,
            "an invalid token must be rejected"
        );
        assert!(verdict.message.unwrap().contains("verification failed"));
    }

    #[test]
    fn interpret_rejects_unparseable_response() {
        for body in [
            "<html>gateway error</html>",
            "{}",
            r#"{"success":"true"}"#,
            "",
        ] {
            let verdict = interpret_siteverify(Some(body));
            assert_eq!(verdict.result, HumanCheckResult::Error, "{body}");
        }
    }

    #[test]
    fn interpret_reports_service_unavailable_on_request_failure() {
        assert_eq!(
            interpret_siteverify(None).result,
            HumanCheckResult::Error,
            "a failed siteverify request must not silently pass"
        );
    }
}
