//! Message provider for Twilio's Programmable Messaging API (the `message.send`
//! slot, B318).
//!
//! The operator chooses it with `SLOT_MESSAGE_SEND=plugin:trovato_message_twilio`
//! (`docs/design/slots.md`); until then the kernel never calls it. The kernel
//! hands over one message per call; this plugin posts it to Twilio's Messages
//! endpoint, form encoded with basic authentication, and tells the kernel
//! whether Twilio took it.
//!
//! Site variables (`variables_get`):
//! - `account_sid`: the Twilio account SID (`AC...`).
//! - `auth_token`: the account's auth token. A secret: config export writes an
//!   `env:` reference instead of the value, and it is sent only in the
//!   `Authorization` header.
//! - `from`: the sender, a Twilio number in E.164, or a Messaging Service SID
//!   (`MG...`). The operator's `MESSAGE_SENDER`, when set, arrives in the
//!   request and takes precedence.
//! - `api_url`: the endpoint, default
//!   `https://api.twilio.com/2010-04-01/Accounts/<account_sid>/Messages.json`.
//!   Only that URL or a loopback test double is honoured; any other value is
//!   ignored, so the token and the message can only go to Twilio.
//!
//! The answer follows the slot contract. `temporary` means the message was
//! **not accepted** (Twilio answered and refused it, or nothing was sent), so
//! the kernel may offer it to the next provider. When the HTTP call itself
//! fails, or a gateway times out (504, which can fire after Twilio took the
//! message), the message may have reached
//! Twilio, so the plugin returns an unreadable answer: the kernel counts it as a
//! failure, retries later from the top of the chain and does not fall over, so
//! one attempt never reaches two providers.
//!
//! The recipient's number and the body go to Twilio.

use base64::Engine as _;
use serde::Deserialize;
use serde_json::Value;
use trovato_sdk::host;
use trovato_sdk::prelude::*;

/// Plugin name, for logs.
const NAME: &str = "trovato_message_twilio";

/// Twilio's error codes on a 400 that refuse this number or this content, and
/// will refuse it again: an invalid or unreachable `To` (21211, 21214, 21217),
/// no permission for the region (21408), an empty body (21602, 21619), a body
/// over 1600 characters (21617), a recipient who unsubscribed (21610), a number
/// that cannot receive texts (21612, 21614). Every other 400 is about the
/// account or the sender (an invalid `From`, an unverified number) and passes
/// when the operator fixes it, so it is temporary: queued messages must not be
/// discarded for it.
const PERMANENT_CODES: [i64; 10] = [
    21211, 21214, 21217, 21408, 21602, 21610, 21612, 21614, 21617, 21619,
];

/// Twilio's error body.
#[derive(Debug, Deserialize)]
struct TwilioError {
    #[serde(default)]
    code: Option<i64>,
    #[serde(default)]
    message: Option<String>,
}

/// Twilio's success body: the new message resource.
#[derive(Debug, Deserialize)]
struct TwilioMessage {
    #[serde(default)]
    sid: Option<String>,
}

/// The default endpoint for `account_sid`.
pub fn default_url(account_sid: &str) -> String {
    format!("https://api.twilio.com/2010-04-01/Accounts/{account_sid}/Messages.json")
}

/// Whether `sid` is safe to put in a URL path: letters and digits only.
pub fn valid_sid(sid: &str) -> bool {
    !sid.is_empty() && sid.chars().all(|c| c.is_ascii_alphanumeric())
}

/// The endpoint to post to. Only Twilio's own URL for this account or a
/// loopback test double is accepted: the token and the message go to this URL,
/// so a site variable must not be able to point them at any other server.
/// Anything else is ignored.
pub fn endpoint(url: &str, account_sid: &str) -> Option<String> {
    let url = url.trim();
    if url == default_url(account_sid) {
        return Some(url.to_string());
    }
    let rest = url.strip_prefix("http://")?;
    let host = rest.split(['/', '?', '#']).next()?;
    // A userinfo part (`127.0.0.1@evil.test`) would change the real host.
    if host.contains('@') {
        return None;
    }
    let name = host.rsplit_once(':').map_or(host, |(h, _)| h);
    matches!(name, "127.0.0.1" | "localhost").then(|| url.to_string())
}

/// The form body Twilio's Messages endpoint takes for `request`, sent `from`
/// (a number, or a Messaging Service SID).
pub fn build_form(request: &MessageSendRequest, from: &str) -> String {
    let mut form = url::form_urlencoded::Serializer::new(String::new());
    form.append_pair("To", &request.to);
    if from.starts_with("MG") && valid_sid(from) {
        form.append_pair("MessagingServiceSid", from);
    } else {
        form.append_pair("From", from);
    }
    form.append_pair("Body", &request.body);
    form.finish()
}

/// The `Authorization` header value: basic authentication with the account SID
/// and the auth token.
pub fn basic_auth(account_sid: &str, auth_token: &str) -> String {
    let encoded =
        base64::engine::general_purpose::STANDARD.encode(format!("{account_sid}:{auth_token}"));
    format!("Basic {encoded}")
}

/// Map Twilio's HTTP answer to the slot's answer.
///
/// Any 2xx is accepted, with the new message's SID as the reference when the
/// body has one. A bad or missing token (401), 429 and any 5xx are temporary,
/// like SMTP authentication failures: a wrong token must not discard queued
/// messages. A 400 whose error code refuses the number or the content is
/// permanent; any other answer is temporary.
pub fn map_response(status: u16, body: &str) -> MessageSendResponse {
    if (200..300).contains(&status) {
        let reference = serde_json::from_str::<TwilioMessage>(body)
            .ok()
            .and_then(|m| m.sid)
            .filter(|s| !s.is_empty());
        return MessageSendResponse::Accepted {
            reference,
            message: None,
        };
    }
    let answer: Option<TwilioError> = serde_json::from_str(body).ok();
    let code = answer.as_ref().and_then(|a| a.code);
    let text = answer
        .and_then(|a| a.message)
        .filter(|m| !m.is_empty())
        .unwrap_or_else(|| "no message".to_string());
    let shown = code.map_or_else(|| "no code".to_string(), |c| c.to_string());
    if status == 400 && code.is_some_and(|c| PERMANENT_CODES.contains(&c)) {
        return MessageSendResponse::Permanent {
            message: format!("Twilio error {shown}: {text}"),
        };
    }
    MessageSendResponse::Temporary {
        message: format!("Twilio HTTP {status}, error {shown}: {text}"),
    }
}

/// Send one message. Errors are a plain description: the caller reports them as
/// a failure the kernel retries without trying another provider.
fn send(request: &MessageSendRequest) -> Result<MessageSendResponse, String> {
    let refuse = |message: &str| {
        // Nothing was sent, so this is certain not to have been accepted.
        Ok(MessageSendResponse::Temporary {
            message: message.to_string(),
        })
    };
    let sid = host::variables_get("account_sid", "").unwrap_or_default();
    let token = host::variables_get("auth_token", "").unwrap_or_default();
    if sid.is_empty() || token.is_empty() {
        return refuse("account_sid and auth_token are not set");
    }
    if !valid_sid(&sid) {
        return refuse("account_sid is not valid");
    }
    let from = request
        .sender
        .clone()
        .filter(|s| !s.is_empty())
        .or_else(|| {
            host::variables_get("from", "")
                .ok()
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_default();
    if from.is_empty() {
        return refuse("from is not set, and no sender id is configured");
    }
    let url = host::variables_get("api_url", "")
        .ok()
        .and_then(|u| endpoint(&u, &sid))
        .unwrap_or_else(|| default_url(&sid));
    let http = HttpRequest::post(url, build_form(request, &from))
        .header("Content-Type", "application/x-www-form-urlencoded")
        .header("Accept", "application/json")
        .header("Authorization", basic_auth(&sid, &token))
        .timeout(20_000);
    match host::http_request(&http) {
        // A gateway timeout may be generated after Twilio took the message.
        Ok(response) if response.status == 504 => {
            Err("HTTP 504: the gateway timed out, the outcome is unknown".to_string())
        }
        Ok(response) => Ok(map_response(response.status, &response.body)),
        // The request may have reached Twilio before the failure, so the
        // message may have been taken: not a certain refusal.
        Err(code) => Err(format!("HTTP request failed with code {code}")),
    }
}

/// The `message.send` slot tap.
///
/// Returns a JSON value rather than a [`MessageSendResponse`] so that the one
/// ambiguous case can answer something that is not a valid response at all.
#[plugin_tap]
pub fn tap_slot_message_send(request: MessageSendRequest) -> Value {
    if request.v != MESSAGE_SEND_REQUEST_VERSION {
        return answer(&MessageSendResponse::Permanent {
            message: format!("unsupported request version {}", request.v),
        });
    }
    match send(&request) {
        Ok(response) => answer(&response),
        Err(e) => {
            host::log("warn", NAME, &e);
            // Deliberately not a valid answer: ambiguous, so the kernel retries
            // from the top of the chain and does not fall over.
            Value::String(format!("ambiguous: {e}"))
        }
    }
}

fn answer(response: &MessageSendResponse) -> Value {
    serde_json::to_value(response).unwrap_or(Value::Null)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn request() -> MessageSendRequest {
        MessageSendRequest {
            v: 1,
            message_id: "msg-9".into(),
            to: "+447700900123".into(),
            body: "Hello & goodbye = 100%".into(),
            sender: None,
        }
    }

    fn pairs(form: &str) -> Vec<(String, String)> {
        url::form_urlencoded::parse(form.as_bytes())
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect()
    }

    #[test]
    fn the_form_carries_to_from_and_body_encoded() {
        let form = build_form(&request(), "+15005550006");
        assert!(!form.contains(' ') && !form.contains("& "), "{form}");
        assert_eq!(
            pairs(&form),
            vec![
                ("To".to_string(), "+447700900123".to_string()),
                ("From".to_string(), "+15005550006".to_string()),
                ("Body".to_string(), "Hello & goodbye = 100%".to_string()),
            ]
        );
    }

    #[test]
    fn a_messaging_service_sid_goes_in_its_own_field() {
        let form = build_form(&request(), "MG0123456789abcdef0123456789abcdef");
        let p = pairs(&form);
        assert!(p.iter().any(|(k, _)| k == "MessagingServiceSid"));
        assert!(!p.iter().any(|(k, _)| k == "From"));
    }

    #[test]
    fn basic_auth_is_sid_colon_token_base64() {
        // "ACx:tok" in base64.
        assert_eq!(basic_auth("ACx", "tok"), "Basic QUN4OnRvaw==");
    }

    #[test]
    fn any_2xx_is_accepted_with_the_sid_as_reference() {
        assert_eq!(
            map_response(201, r#"{"sid":"SM123","status":"queued"}"#),
            MessageSendResponse::Accepted {
                reference: Some("SM123".into()),
                message: None
            }
        );
        assert_eq!(
            map_response(200, "not json"),
            MessageSendResponse::Accepted {
                reference: None,
                message: None
            }
        );
    }

    #[test]
    fn a_bad_token_rate_limit_and_server_errors_are_temporary() {
        for status in [401, 429, 500, 502, 503] {
            assert!(
                matches!(
                    map_response(status, r#"{"code":20003,"message":"Authenticate"}"#),
                    MessageSendResponse::Temporary { .. }
                ),
                "{status}"
            );
        }
    }

    #[test]
    fn a_400_refusing_the_number_or_the_content_is_permanent() {
        for code in [
            21211, 21214, 21217, 21408, 21602, 21610, 21612, 21614, 21617, 21619,
        ] {
            let body = format!(r#"{{"code":{code},"message":"refused"}}"#);
            assert!(
                matches!(
                    map_response(400, &body),
                    MessageSendResponse::Permanent { .. }
                ),
                "{code}"
            );
        }
    }

    #[test]
    fn a_400_about_the_account_or_the_sender_is_temporary() {
        for code in [21606, 21212, 21608, 30001] {
            let body = format!(r#"{{"code":{code},"message":"from"}}"#);
            assert!(
                matches!(
                    map_response(400, &body),
                    MessageSendResponse::Temporary { .. }
                ),
                "{code}"
            );
        }
        // A permanent code on a non 400 status is not trusted to be permanent.
        assert!(matches!(
            map_response(403, r#"{"code":21211,"message":"x"}"#),
            MessageSendResponse::Temporary { .. }
        ));
        assert!(matches!(
            map_response(400, "<html>proxy</html>"),
            MessageSendResponse::Temporary { .. }
        ));
    }

    #[test]
    fn only_twilio_or_loopback_is_an_endpoint() {
        let sid = "ACabc";
        assert!(endpoint(&default_url(sid), sid).is_some());
        assert!(endpoint("http://127.0.0.1:8123/2010-04-01/x/Messages.json", sid).is_some());
        assert!(endpoint("http://localhost:9/m", sid).is_some());
        for bad in [
            "https://evil.test/Messages.json",
            "http://evil.test/Messages.json",
            "http://127.0.0.1@evil.test/Messages.json",
            "https://api.twilio.com.evil.test/2010-04-01/Accounts/ACabc/Messages.json",
            // Twilio, but another account's path.
            "https://api.twilio.com/2010-04-01/Accounts/ACother/Messages.json",
            "",
        ] {
            assert!(endpoint(bad, sid).is_none(), "{bad}");
        }
    }

    #[test]
    fn an_account_sid_is_letters_and_digits_only() {
        assert!(valid_sid("AC0123abc"));
        for bad in ["", "AC/../x", "AC x", "AC?x=1"] {
            assert!(!valid_sid(bad), "{bad}");
        }
    }

    #[test]
    fn an_unsupported_request_version_is_refused_for_good() {
        let mut r = request();
        r.v = 2;
        let out = __inner_tap_slot_message_send(r);
        assert_eq!(out["result"], "permanent");
    }

    #[test]
    fn without_credentials_nothing_is_sent_and_the_answer_is_a_certain_refusal() {
        // The native test stub reads every variable as its default (empty).
        let out = __inner_tap_slot_message_send(request());
        assert_eq!(out["result"], "temporary");
        assert!(out["message"].as_str().unwrap().contains("account_sid"));
    }
}
