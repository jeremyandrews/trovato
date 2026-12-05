//! Mail transport provider for the Postmark HTTP API (the `mail.transport` slot).
//!
//! The operator chooses it with `SLOT_MAIL_TRANSPORT=plugin:trovato_mail_postmark`
//! (`docs/design/slots.md`); until then the kernel never calls it. The kernel
//! hands over one message per call; this plugin posts it to Postmark and tells
//! the kernel whether it was accepted.
//!
//! Site variables (`variables_get`):
//! - `server_token`: the Postmark server API token. A secret: config export
//!   writes an `env:` reference instead of the value.
//! - `message_stream`: the Postmark message stream, default `outbound`.
//! - `api_url`: the endpoint, default `https://api.postmarkapp.com/email`.
//!   Only a loopback test double is honoured; any other value is ignored, so
//!   the token and the mail can only go to Postmark.
//!
//! The answer follows the slot contract. `temporary` means the message was **not
//! accepted** (Postmark answered and refused it), so the kernel may offer it to
//! the next provider. When the HTTP call itself fails, the message may have
//! reached Postmark, so the plugin returns an unreadable answer: the kernel
//! counts it as a failure, retries later from the top of the chain and does not
//! fall over, so one attempt never reaches two providers.

use serde::Deserialize;
use serde_json::{Value, json};
use trovato_sdk::host;
use trovato_sdk::prelude::*;

/// Postmark's single message endpoint.
const DEFAULT_API_URL: &str = "https://api.postmarkapp.com/email";
/// The default message stream.
const DEFAULT_STREAM: &str = "outbound";
/// Plugin name, for logs.
const NAME: &str = "trovato_mail_postmark";

/// Postmark's answer body.
#[derive(Debug, Deserialize)]
struct PostmarkAnswer {
    #[serde(rename = "ErrorCode")]
    error_code: i64,
    #[serde(rename = "Message", default)]
    message: String,
}

/// Postmark `ErrorCode`s on HTTP 422 that refuse this message or recipient and
/// will refuse it again: invalid request (300, which includes a message too
/// large), unreadable or incompatible JSON (402, 403), an inactive recipient
/// (406) and a forbidden attachment type (411). Every other 422 is about the
/// account (sender signature, sending not allowed) and passes when the operator
/// fixes it, so it is temporary: queued mail must not be discarded for it.
const PERMANENT_CODES: [i64; 5] = [300, 402, 403, 406, 411];

/// Quote a display name for a `From` header value.
fn quoted(name: &str) -> String {
    let clean: String = name.chars().filter(|c| !c.is_control()).collect();
    format!("\"{}\"", clean.replace('\\', "\\\\").replace('"', "\\\""))
}

/// The JSON body Postmark's `/email` endpoint takes for `request`.
pub fn build_body(request: &MailTransportRequest, stream: &str) -> Value {
    let from = match &request.from_name {
        Some(name) if !name.is_empty() => format!("{} <{}>", quoted(name), request.from_address),
        _ => request.from_address.clone(),
    };
    let mut headers =
        vec![json!({"Name": "Message-ID", "Value": format!("<{}>", request.message_id)})];
    if let Some(url) = &request.unsubscribe_url {
        headers.push(json!({"Name": "List-Unsubscribe", "Value": format!("<{url}>")}));
        headers
            .push(json!({"Name": "List-Unsubscribe-Post", "Value": "List-Unsubscribe=One-Click"}));
    }
    let mut body = json!({
        "From": from,
        "To": request.to,
        "Subject": request.subject,
        "TextBody": request.text,
        "MessageStream": stream,
        "Headers": headers,
    });
    if let Some(html) = &request.html {
        body["HtmlBody"] = json!(html);
    }
    if let Some(reply_to) = &request.reply_to {
        body["ReplyTo"] = json!(reply_to);
    }
    if !request.attachments.is_empty() {
        body["Attachments"] = request
            .attachments
            .iter()
            .map(|a| json!({"Name": a.filename, "Content": a.data, "ContentType": a.content_type}))
            .collect();
    }
    body
}

/// Map Postmark's HTTP answer to the slot's answer.
///
/// Success is HTTP 200 with `ErrorCode` 0. A bad or missing token (401), 429
/// and any 5xx are temporary, like SMTP authentication failures: a wrong token
/// must not discard queued mail. A 422 whose `ErrorCode` refuses the recipient
/// or the message is permanent; any other answer is temporary.
///
/// A 200 whose body is not a Postmark answer (a proxy's page, a cut off body)
/// is the one case that is not certain: the message may have been taken, so it
/// is an error, and the kernel retries without trying another provider.
pub fn map_response(status: u16, body: &str) -> Result<MailTransportResponse, String> {
    let answer: Option<PostmarkAnswer> = serde_json::from_str(body).ok();
    let code = answer.as_ref().map_or(-1, |a| a.error_code);
    let text = answer
        .as_ref()
        .map(|a| a.message.clone())
        .filter(|m| !m.is_empty())
        .unwrap_or_else(|| "no message".to_string());
    if status == 200 && answer.is_none() {
        return Err("HTTP 200 with a body that is not a Postmark answer".to_string());
    }
    Ok(match status {
        200 if code == 0 => MailTransportResponse::Accepted,
        422 if PERMANENT_CODES.contains(&code) => MailTransportResponse::Permanent {
            message: format!("Postmark error {code}: {text}"),
        },
        _ => MailTransportResponse::Temporary {
            message: format!("Postmark HTTP {status}, error {code}: {text}"),
        },
    })
}

/// The endpoint to post to. Only Postmark itself or a loopback test double is
/// accepted: the token and the message go to this URL, so a site variable must
/// not be able to point them at any other server. Anything else is ignored.
pub fn endpoint(url: &str) -> Option<String> {
    let url = url.trim();
    if url == DEFAULT_API_URL {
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

/// Send one message. Errors are a plain description: the caller reports them
/// as a failure the kernel retries without trying another provider.
fn send(request: &MailTransportRequest) -> Result<MailTransportResponse, String> {
    let token = host::variables_get("server_token", "").unwrap_or_default();
    if token.is_empty() {
        // Nothing was sent, so this is certain not to have been accepted.
        return Ok(MailTransportResponse::Temporary {
            message: "server_token is not set".to_string(),
        });
    }
    let stream = host::variables_get("message_stream", DEFAULT_STREAM)
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_STREAM.to_string());
    let url = host::variables_get("api_url", DEFAULT_API_URL)
        .ok()
        .and_then(|u| endpoint(&u))
        .unwrap_or_else(|| DEFAULT_API_URL.to_string());
    let body = build_body(request, &stream).to_string();
    let http = HttpRequest::post(url, body)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .header("X-Postmark-Server-Token", &token)
        .timeout(20_000);
    match host::http_request(&http) {
        Ok(response) => map_response(response.status, &response.body),
        // The request may have reached Postmark before the failure, so the
        // message may have been taken: not a certain refusal.
        Err(code) => Err(format!("HTTP request failed with code {code}")),
    }
}

/// The `mail.transport` slot tap.
///
/// Returns a JSON value rather than a [`MailTransportResponse`] so that the one
/// ambiguous case can answer something that is not a valid response at all.
#[plugin_tap]
pub fn tap_slot_mail_transport(request: MailTransportRequest) -> Value {
    if request.v != MAIL_TRANSPORT_REQUEST_VERSION {
        return answer(&MailTransportResponse::Permanent {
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

fn answer(response: &MailTransportResponse) -> Value {
    serde_json::to_value(response).unwrap_or(Value::Null)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn request() -> MailTransportRequest {
        MailTransportRequest {
            v: 1,
            message_id: "outbox-9@blog.test".into(),
            from_name: Some("My \"Blog\"".into()),
            from_address: "noreply@blog.test".into(),
            reply_to: Some("owner@blog.test".into()),
            to: "reader@example.test".into(),
            subject: "Hello".into(),
            text: "Plain".into(),
            html: Some("<p>Plain</p>".into()),
            attachments: vec![MailTransportAttachment {
                filename: "a.txt".into(),
                content_type: "text/plain".into(),
                data: "aGk=".into(),
            }],
            unsubscribe_url: Some("https://blog.test/u/x".into()),
        }
    }

    #[test]
    fn every_field_is_mapped() {
        let b = build_body(&request(), "broadcast");
        assert_eq!(b["From"], "\"My \\\"Blog\\\"\" <noreply@blog.test>");
        assert_eq!(b["To"], "reader@example.test");
        assert_eq!(b["Subject"], "Hello");
        assert_eq!(b["TextBody"], "Plain");
        assert_eq!(b["HtmlBody"], "<p>Plain</p>");
        assert_eq!(b["ReplyTo"], "owner@blog.test");
        assert_eq!(b["MessageStream"], "broadcast");
        assert_eq!(b["Attachments"][0]["Name"], "a.txt");
        assert_eq!(b["Attachments"][0]["Content"], "aGk=");
        assert_eq!(b["Attachments"][0]["ContentType"], "text/plain");
        let headers = b["Headers"].as_array().unwrap();
        let find = |n: &str| {
            headers
                .iter()
                .find(|h| h["Name"] == n)
                .map(|h| h["Value"].clone())
        };
        assert_eq!(find("Message-ID").unwrap(), "<outbox-9@blog.test>");
        assert_eq!(find("List-Unsubscribe").unwrap(), "<https://blog.test/u/x>");
        assert!(find("List-Unsubscribe-Post").is_some());
    }

    #[test]
    fn optional_fields_are_left_out() {
        let mut r = request();
        r.html = None;
        r.reply_to = None;
        r.attachments.clear();
        r.unsubscribe_url = None;
        r.from_name = None;
        let b = build_body(&r, "outbound");
        assert!(b.get("HtmlBody").is_none());
        assert!(b.get("ReplyTo").is_none());
        assert!(b.get("Attachments").is_none());
        assert_eq!(b["From"], "noreply@blog.test");
        assert_eq!(b["Headers"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn success_is_200_with_error_code_zero() {
        assert_eq!(
            map_response(200, r#"{"ErrorCode":0,"Message":"OK"}"#).unwrap(),
            MailTransportResponse::Accepted
        );
    }

    #[test]
    fn a_200_that_is_not_a_clean_success_is_not_accepted() {
        assert!(matches!(
            map_response(200, r#"{"ErrorCode":300,"Message":"x"}"#).unwrap(),
            MailTransportResponse::Temporary { .. }
        ));
        // Not a Postmark answer: the message may have been taken, so not a
        // certain refusal.
        assert!(map_response(200, "not json").is_err());
        assert!(map_response(200, "<html>proxy</html>").is_err());
    }

    #[test]
    fn a_200_without_an_error_code_is_not_accepted() {
        assert!(map_response(200, "{}").is_err());
        assert!(map_response(200, r#"{"Message":"OK"}"#).is_err());
    }

    #[test]
    fn only_postmark_or_loopback_is_an_endpoint() {
        assert!(endpoint("https://api.postmarkapp.com/email").is_some());
        assert!(endpoint("http://127.0.0.1:8123/email").is_some());
        assert!(endpoint("http://localhost:9/email").is_some());
        for bad in [
            "https://evil.test/email",
            "http://evil.test/email",
            "http://127.0.0.1@evil.test/email",
            "https://api.postmarkapp.com.evil.test/email",
            "",
        ] {
            assert!(endpoint(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn a_bad_token_rate_limit_and_server_errors_are_temporary() {
        for status in [401, 429, 500, 502, 503] {
            assert!(
                matches!(
                    map_response(
                        status,
                        r#"{"ErrorCode":10,"Message":"Bad or missing token"}"#
                    )
                    .unwrap(),
                    MailTransportResponse::Temporary { .. }
                ),
                "{status}"
            );
        }
    }

    #[test]
    fn a_refused_recipient_or_message_is_permanent() {
        for code in [300, 406, 411] {
            let body = format!(r#"{{"ErrorCode":{code},"Message":"refused"}}"#);
            assert!(
                matches!(
                    map_response(422, &body).unwrap(),
                    MailTransportResponse::Permanent { .. }
                ),
                "{code}"
            );
        }
    }

    #[test]
    fn a_422_about_the_account_is_temporary() {
        for code in [400, 401, 405] {
            let body = format!(r#"{{"ErrorCode":{code},"Message":"signature"}}"#);
            assert!(
                matches!(
                    map_response(422, &body).unwrap(),
                    MailTransportResponse::Temporary { .. }
                ),
                "{code}"
            );
        }
    }

    #[test]
    fn an_unsupported_request_version_is_refused_for_good() {
        let mut r = request();
        r.v = 2;
        let out = __inner_tap_slot_mail_transport(r);
        assert_eq!(out["result"], "permanent");
    }

    #[test]
    fn without_a_token_nothing_is_sent_and_the_answer_is_a_certain_refusal() {
        // The native test stub reads every variable as its default (empty).
        let out = __inner_tap_slot_mail_transport(request());
        assert_eq!(out["result"], "temporary");
        assert!(out["message"].as_str().unwrap().contains("server_token"));
    }
}
