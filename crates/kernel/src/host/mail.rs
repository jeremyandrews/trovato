//! Mail host function for WASM plugins.
//!
//! # Why the plugin does not name the recipient
//!
//! (True of `send-to-site-contacts` and `send-to-user`. The one exception,
//! `send-to-address`, is described after them and is opt in twice.)
//!
//! A host function that sends to an address the caller supplies is a spam relay
//! wearing a CMS. Every plugin is code the site owner installed, but "installed
//! it" is not "audited it", and the blast radius of a relay is the site's
//! reputation and its SMTP credentials rather than its own data.
//!
//! So the recipient is not a parameter. `send-to-site-contacts` sends to the
//! address the site configured (`site_mail`), and nothing else. That is enough
//! for the case a CMS actually needs a plugin to cover — a visitor reaching the
//! site owner — and it is useless for sending mail to strangers, which is the
//! point.
//!
//! **Which site's address.** The site the call is made for, learned the way
//! every host function learns it: from the tenant scope of the request or job
//! ([`crate::models::SiteConfig::site_mail_here`]). A call from a request on a
//! hosted site's own host, or from a queue job, timer or other background
//! work that belongs to that site, sends to the site's own `site_mail`; a site
//! with none of its own inherits the network's, as it inherits the network's
//! site name. A call on the network host, or from work that belongs to no
//! site, sends to the network's. The plugin never supplies the site, and the
//! address is never logged or returned to it.
//!
//! **Replies.** The request may carry `reply_to`, the address a reply should
//! go to (the visitor who wrote through a contact form). It becomes the
//! message's `Reply-To` and nothing else: the kernel never sends to it. It must
//! be exactly one plain mailbox with no control character, the rule
//! `send-to-address` applies to its recipient, or the call is refused with
//! `ERR_MAIL_INVALID_REQUEST`. Without it the message keeps the site's own
//! address as its `Reply-To`, left out when that is the recipient. Only
//! `send-to-site-contacts` takes it; `send-to-user` and `send-to-address`
//! refuse a request that carries one.
//!
//! Two consequences worth stating plainly:
//!
//! - **The site's own address must be configured.** With `site_mail` empty
//!   (the site's, or the network's for a site that inherits it) there is no
//!   recipient to fall back to, and the call is refused with
//!   `ERR_MAIL_NO_RECIPIENT` rather than guessing at one (the `from` address
//!   is a transport identity, not a contact address).
//! - **How often a plugin may send is bounded, on every path.** The `mail`
//!   rate-limit bucket is checked here, in the host function, keyed by plugin:
//!   100 messages an hour by default, configurable like every other bucket
//!   (`TROVATO_RATE_LIMIT_MAIL`, or the `rate_limit.mail` site config key).
//!
//!   In the host function rather than in the middleware because the middleware
//!   only sees requests. The web-facing POST was already bounded by the `forms`
//!   bucket per client IP, and a plugin calling from `tap_cron` or
//!   `tap_queue_worker` was bounded by nothing at all. Keying by plugin rather
//!   than by client is deliberate: what is being protected is one mailbox, the
//!   site's own, so a plugin in a loop floods it regardless of who set it going,
//!   and a per-IP bound cannot see that.
//!
//! # Mail to a member: `send-to-user`
//!
//! A plugin that declares `mail_users = true` may mail one of the site's own
//! members by user id. The refusal to be a relay stands: the plugin names a
//! user, never an address, and the address never comes back to it in a return
//! value, an error or a log line at info or above (the kernel logs the user
//! id). The kernel resolves the address of an active user, adds an
//! unsubscribe footer and `List-Unsubscribe` headers carrying a per user, per
//! plugin token, and refuses a user who opted out. Two buckets bound it, both
//! checked before anything else for the reason given below: `mail_users` per
//! plugin and `mail_recipient` per plugin and member. The `mail` bucket keeps
//! bounding `send-to-site-contacts` only.
//!
//! # Mail to an address the plugin supplies: `send-to-address`
//!
//! The one place the plugin does name the recipient, for the visitor with no
//! account (a booking guest, a form submitter) whose own confirmation would
//! otherwise have to go through the site owners. Because that is the relay the
//! top of this page refuses to be, it is opt in twice: the manifest declares
//! `mail_addresses = true` **and** the operator names the plugin in
//! `PLUGIN_MAIL_ADDRESS_ALLOW`
//! ([`PluginMailAddressAllow`](crate::plugin_mail_allow::PluginMailAddressAllow)).
//! A plugin that declares only `mail` or `mail_users` reaches nothing new, and
//! a missing grant of either kind returns the one code
//! `ERR_MAIL_ADDRESS_DENIED`, so a plugin cannot probe the operator setting.
//!
//! The order is the contract: capability, operator, the `mail_addresses` bucket
//! per plugin (200 an hour), parse the request, validate the address (exactly
//! one plain mailbox), the `mail_address` bucket per plugin and a SHA-256 of the
//! trimmed, lowercased address (5 an hour), refuse a site with no SMTP host,
//! validate subject and body, then queue a transactional notification with a
//! footer naming the site and why the
//! reader got it. No attachments and no unsubscribe link. The address is never
//! written to a log line at info or above, an error string or a return value;
//! logs carry the plugin and the first 12 hex characters of the hash.
//!
//! # Delivery
//!
//! The message is queued in the site's one outbox
//! ([`EmailService`](crate::services::email::EmailService), BG18) and sent by
//! the kernel's mail workers, with the transport, `from` address, retries,
//! per site limits and suppression the kernel's own mail gets. **A return of 0
//! means accepted for delivery, not delivered**; `ERR_MAIL_SEND_FAILED` means it
//! could not be queued. A plugin cannot configure its own delivery, and cannot
//! hammer an SMTP host: its mail waits in the queue like everyone else's.
//! Mail to the site contact address is transactional; mail to a member is
//! bulk, so a member's spam complaint stops it.

use anyhow::Result;
use base64::Engine as _;
use serde::Deserialize;
use tracing::{debug, info, warn};
use wasmtime::Linker;

use super::trace::TracedLinker;

use super::read_string_from_memory;
use crate::plugin::{PluginState, WasmtimeExt};
use crate::services::email::{Attachment, has_control};
use trovato_sdk::host_errors;

/// Most attachments one message may carry.
pub const MAX_ATTACHMENTS: usize = 5;

/// Most attachment bytes one message may carry, decoded and totalled.
///
/// Deliberately modest: this exists so a visitor can attach a document to a
/// contact form, not so a plugin can move files through the site's SMTP relay.
pub const MAX_ATTACHMENT_BYTES: usize = 1024 * 1024;

/// Longest subject accepted, in bytes: the outbox's own limit.
pub use crate::services::email::MAX_SUBJECT_BYTES;

/// Longest body accepted, in bytes.
pub const MAX_BODY_BYTES: usize = 256 * 1024;

/// Longest attachment filename accepted, in bytes.
pub const MAX_FILENAME_BYTES: usize = 255;

/// What a plugin sends across the boundary. Attachment bytes are base64 because
/// the payload is JSON, the same way every other structured host call travels.
#[derive(Debug, Deserialize)]
struct MailRequest {
    subject: String,
    body: String,
    #[serde(default)]
    attachments: Vec<MailAttachment>,
    /// Where a reply goes: the message's `Reply-To`, one plain mailbox. The
    /// kernel never sends to it. Absent, the message keeps the site's own
    /// `Reply-To`, as before it existed.
    #[serde(default)]
    reply_to: Option<String>,
}

/// A member mail request as it crosses the boundary. No attachments: member
/// mail does not need them, and leaving them out keeps the surface small.
#[derive(Debug, Deserialize)]
struct UserMailRequest {
    user_id: String,
    subject: String,
    body: String,
    /// Accepted only by `send-to-site-contacts`: present here, the call is
    /// refused rather than the address silently dropped.
    #[serde(default)]
    reply_to: Option<serde::de::IgnoredAny>,
}

/// One attachment as it crosses the boundary.
#[derive(Debug, Deserialize)]
struct MailAttachment {
    filename: String,
    content_type: String,
    /// Base64-encoded file contents (standard alphabet, padding optional).
    bytes_base64: String,
}

/// Register the mail host functions.
///
/// # Errors
///
/// Returns an error if the linker rejects a definition (a duplicate name).
pub fn register_mail_functions(linker: &mut Linker<PluginState>) -> Result<()> {
    // send-to-site-contacts(req_ptr, req_len) -> i32
    // 0 on success, negative host_errors code otherwise. There is nothing to
    // return on success, so there is no output buffer.
    linker
        .func_wrap_async_traced(
            "trovato:kernel/mail",
            "send-to-site-contacts",
            |mut caller: wasmtime::Caller<'_, PluginState>, (req_ptr, req_len): (i32, i32)| {
                Box::new(async move {
                    let Some(wasmtime::Extern::Memory(memory)) = caller.get_export("memory") else {
                        return host_errors::ERR_MEMORY_MISSING;
                    };
                    let Ok(request_json) =
                        read_string_from_memory(&memory, &caller, req_ptr, req_len)
                    else {
                        return host_errors::ERR_PARAM1_READ;
                    };

                    let Some(services) = caller.data().request.services() else {
                        return host_errors::ERR_NO_SERVICES;
                    };
                    let plugin_name = caller.data().plugin_name.clone();
                    let db = services.db.clone();

                    // Bound before anything else is decided, so the answer does
                    // not depend on which path the call arrived on. Checking
                    // after the SMTP-handle test would make a background caller
                    // report "no SMTP host" forever and never reach its own
                    // limit; checking after validation would let a plugin spend
                    // the window on malformed requests.
                    if let Some(limiter) = services.rate_limiter.clone()
                        && let Err(retry_after) = limiter
                            .check("mail", &format!("plugin:{plugin_name}"))
                            .await
                    {
                        warn!(
                            plugin = %plugin_name,
                            retry_after_secs = retry_after,
                            "plugin mail refused: the plugin has sent as much as its bucket allows"
                        );
                        return host_errors::ERR_MAIL_RATE_LIMITED;
                    }

                    let Some(email) = services.email.clone() else {
                        warn!(
                            plugin = %plugin_name,
                            "plugin asked to send mail and the site has no SMTP host configured"
                        );
                        return host_errors::ERR_MAIL_NOT_CONFIGURED;
                    };

                    let request: MailRequest = match serde_json::from_str(&request_json) {
                        Ok(r) => r,
                        Err(e) => {
                            warn!(
                                plugin = %plugin_name,
                                error = %e,
                                "invalid mail request JSON from plugin"
                            );
                            return host_errors::ERR_PARAM_DESERIALIZE;
                        }
                    };

                    let Checked {
                        subject,
                        body,
                        attachments,
                        reply_to,
                    } = match validate(&request) {
                        Ok(checked) => checked,
                        Err(code) => {
                            warn!(
                                plugin = %plugin_name,
                                code,
                                "refusing a mail request the plugin built wrong"
                            );
                            return code;
                        }
                    };

                    // The recipient the plugin does not get to choose: the address
                    // of the site the call is made for, read from the request's or
                    // the job's scope, never from the plugin.
                    let recipient = match crate::models::SiteConfig::site_mail_here(&db).await {
                        Ok(address) if !address.trim().is_empty() => address,
                        Ok(_) => {
                            warn!(
                                plugin = %plugin_name,
                                "plugin asked to send to the site contact address and none is set"
                            );
                            return host_errors::ERR_MAIL_NO_RECIPIENT;
                        }
                        Err(e) => {
                            warn!(
                                plugin = %plugin_name,
                                error = %e,
                                "failed to read the site contact address"
                            );
                            return host_errors::ERR_MAIL_SEND_FAILED;
                        }
                    };

                    let count = attachments.len();
                    let message = crate::services::email::NewMail::notification(
                        &format!("plugin:{plugin_name}"),
                        &recipient,
                        subject,
                        body,
                    )
                    .attachments(attachments)
                    .reply_to(reply_to);
                    match email.queue_now(message).await {
                        Ok(_) => {
                            info!(
                                plugin = %plugin_name,
                                attachments = count,
                                "plugin queued mail to the site contact address"
                            );
                            0
                        }
                        Err(e) => {
                            warn!(
                                plugin = %plugin_name,
                                error = %e,
                                "plugin mail could not be queued"
                            );
                            host_errors::ERR_MAIL_SEND_FAILED
                        }
                    }
                })
            },
        )
        .into_anyhow()?;

    // send-to-user(req_ptr, req_len) -> i32
    // 0 on success, negative host_errors code otherwise.
    linker
        .func_wrap_async_traced(
            "trovato:kernel/mail",
            "send-to-user",
            |mut caller: wasmtime::Caller<'_, PluginState>, (req_ptr, req_len): (i32, i32)| {
                Box::new(async move {
                    let Some(wasmtime::Extern::Memory(memory)) = caller.get_export("memory") else {
                        return host_errors::ERR_MEMORY_MISSING;
                    };
                    let plugin_name = caller.data().plugin_name.clone();
                    if !caller.data().mail_users {
                        warn!(
                            plugin = %plugin_name,
                            "member mail refused: the plugin does not declare mail_users"
                        );
                        return host_errors::ERR_MAIL_USERS_DENIED;
                    }
                    let Ok(request_json) =
                        read_string_from_memory(&memory, &caller, req_ptr, req_len)
                    else {
                        return host_errors::ERR_PARAM1_READ;
                    };
                    let Some(services) = caller.data().request.services() else {
                        return host_errors::ERR_NO_SERVICES;
                    };
                    send_to_user(services, &plugin_name, &request_json).await
                })
            },
        )
        .into_anyhow()?;

    // send-to-address(req_ptr, req_len) -> i32
    // 0 on success, negative host_errors code otherwise.
    linker
        .func_wrap_async_traced(
            "trovato:kernel/mail",
            "send-to-address",
            |mut caller: wasmtime::Caller<'_, PluginState>, (req_ptr, req_len): (i32, i32)| {
                Box::new(async move {
                    let Some(wasmtime::Extern::Memory(memory)) = caller.get_export("memory") else {
                        return host_errors::ERR_MEMORY_MISSING;
                    };
                    let plugin_name = caller.data().plugin_name.clone();
                    // Capability first, then the operator, with one code for
                    // both so a plugin cannot probe the operator setting. The
                    // operator list lives on the services, so a call without
                    // services has no grant to consult and is refused too.
                    let has_capability = caller.data().mail_addresses;
                    let operator_allows = caller
                        .data()
                        .request
                        .services()
                        .is_some_and(|s| s.mail_address_allow.allows(&plugin_name));
                    if !has_capability || !operator_allows {
                        warn!(
                            plugin = %plugin_name,
                            "address mail refused: the plugin lacks the mail_addresses capability or the operator grant"
                        );
                        return host_errors::ERR_MAIL_ADDRESS_DENIED;
                    }
                    let Some(services) = caller.data().request.services() else {
                        return host_errors::ERR_NO_SERVICES;
                    };
                    // The per plugin bucket and a size bound come before the
                    // guest's memory is copied, so a plugin that has used its
                    // window costs the host nothing.
                    if let Err(code) = check_plugin_bucket(services, &plugin_name).await {
                        return code;
                    }
                    if req_len < 0 || req_len as usize > MAX_ADDRESS_REQUEST_BYTES {
                        return host_errors::ERR_PARAM_DESERIALIZE;
                    }
                    let Ok(request_json) =
                        read_string_from_memory(&memory, &caller, req_ptr, req_len)
                    else {
                        return host_errors::ERR_PARAM1_READ;
                    };
                    send_to_address(services, &plugin_name, &request_json).await
                })
            },
        )
        .into_anyhow()?;

    Ok(())
}

/// Serve `send-to-user` for `plugin`, once the capability has been checked:
/// 0 when sent, or the code the plugin gets.
///
/// The order is the contract. The buckets come before anything else is
/// decided, for the reason `send-to-site-contacts` gives; the per-plugin one
/// needs nothing from the request, the per-recipient one needs the user id.
/// Then the message is validated by the same rules as `send-to-site-contacts`,
/// the user resolved in one query, the preference row read or created in one
/// statement, and the message sent.
async fn send_to_user(
    services: &crate::tap::RequestServices,
    plugin: &str,
    request_json: &str,
) -> i32 {
    if let Some(limiter) = services.rate_limiter.as_ref()
        && let Err(retry_after) = limiter
            .check("mail_users", &format!("plugin:{plugin}"))
            .await
    {
        warn!(
            plugin = %plugin,
            retry_after_secs = retry_after,
            "member mail refused: the plugin has sent as much as its bucket allows"
        );
        return host_errors::ERR_MAIL_RATE_LIMITED;
    }

    let request: UserMailRequest = match serde_json::from_str(request_json) {
        Ok(r) => r,
        Err(e) => {
            warn!(plugin = %plugin, error = %e, "invalid member mail request JSON");
            return host_errors::ERR_PARAM_DESERIALIZE;
        }
    };
    if request.reply_to.is_some() {
        warn!(plugin = %plugin, "member mail refused: only send-to-site-contacts takes a reply address");
        return host_errors::ERR_MAIL_INVALID_REQUEST;
    }
    // A malformed id names nobody: the same answer as an unknown one.
    let Ok(user_id) = uuid::Uuid::parse_str(request.user_id.trim()) else {
        return host_errors::ERR_MAIL_RECIPIENT_UNAVAILABLE;
    };

    if let Some(limiter) = services.rate_limiter.as_ref()
        && let Err(retry_after) = limiter
            .check("mail_recipient", &format!("plugin:{plugin}:user:{user_id}"))
            .await
    {
        warn!(
            plugin = %plugin,
            user_id = %user_id,
            retry_after_secs = retry_after,
            "member mail refused: this member has had as much from this plugin as the bucket allows"
        );
        return host_errors::ERR_MAIL_RATE_LIMITED;
    }

    let Some(email) = services.email.clone() else {
        warn!(
            plugin = %plugin,
            "plugin asked to mail a member and the site has no SMTP host configured"
        );
        return host_errors::ERR_MAIL_NOT_CONFIGURED;
    };

    let message = MailRequest {
        subject: request.subject,
        body: request.body,
        attachments: Vec::new(),
        reply_to: None,
    };
    let Checked { subject, body, .. } = match validate(&message) {
        Ok(checked) => checked,
        Err(code) => {
            warn!(plugin = %plugin, code, "refusing a member mail the plugin built wrong");
            return code;
        }
    };

    let db = &services.db;
    let address: Option<String> = match sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT mail FROM users WHERE id = $1 AND status = 1 AND mail <> ''{}",
        crate::tenant_scope::sql_filter_account("")
    )))
    .bind(user_id)
    .fetch_optional(db)
    .await
    {
        Ok(address) => address,
        Err(e) => {
            warn!(plugin = %plugin, error = %e, "failed to resolve a member for mail");
            return host_errors::ERR_MAIL_SEND_FAILED;
        }
    };
    let Some(address) = address else {
        info!(
            plugin = %plugin,
            user_id = %user_id,
            "member mail refused: no active user with an address"
        );
        return host_errors::ERR_MAIL_RECIPIENT_UNAVAILABLE;
    };

    let preference = match crate::models::user_mail_preference::for_send(db, user_id, plugin).await
    {
        Ok(p) => p,
        Err(e) => {
            warn!(plugin = %plugin, error = %e, "failed to read the mail preference");
            return host_errors::ERR_MAIL_SEND_FAILED;
        }
    };
    if preference.opted_out {
        info!(
            plugin = %plugin,
            user_id = %user_id,
            "member mail refused: the member opted out of this plugin's mail"
        );
        return host_errors::ERR_MAIL_OPTED_OUT;
    }

    match crate::content::profile_kind::wants_mail(db, user_id).await {
        Ok(true) => {}
        Ok(false) => {
            info!(
                plugin = %plugin,
                user_id = %user_id,
                "member mail refused: the member wants no notifications by mail"
            );
            return host_errors::ERR_MAIL_OPTED_OUT;
        }
        Err(e) => {
            warn!(plugin = %plugin, error = %e, "failed to read the member's profile");
            return host_errors::ERR_MAIL_SEND_FAILED;
        }
    }

    let unsubscribe_url = format!(
        "{}/user/mail/unsubscribe/{}",
        email.link_base(),
        preference.token
    );
    let site_name = crate::models::SiteConfig::site_name_here(db)
        .await
        .unwrap_or_else(|_| "this site".to_string());
    let body = format!(
        "{body}\n\n-- \nYou are receiving this because you have an account at {site_name}.\n\
         To stop receiving this kind of mail, open:\n{unsubscribe_url}\n"
    );

    let message = crate::services::email::NewMail::bulk(
        &format!("plugin:{plugin}"),
        &address,
        subject,
        &body,
        &unsubscribe_url,
    );
    match email.queue_now(message).await {
        Ok(_) => {
            info!(plugin = %plugin, user_id = %user_id, "plugin queued mail to a member");
            0
        }
        Err(e) => {
            // The error can quote the recipient, so it stays below info.
            debug!(plugin = %plugin, user_id = %user_id, error = %e, "member mail queue error");
            warn!(plugin = %plugin, user_id = %user_id, "plugin mail to a member could not be queued");
            host_errors::ERR_MAIL_SEND_FAILED
        }
    }
}

/// Largest `send-to-address` request read from guest memory: the body limit plus
/// room for the subject, the address and the JSON around them (a body of
/// control characters escapes to six bytes each, so this is generous).
const MAX_ADDRESS_REQUEST_BYTES: usize = 2 * MAX_BODY_BYTES + 4096;

/// Spend one of the plugin's `mail_addresses` window, refusing when it is used up
/// or when the counter cannot be read (no limiter, or Redis down): the call is
/// only allowed when it is bounded.
async fn check_plugin_bucket(
    services: &crate::tap::RequestServices,
    plugin: &str,
) -> Result<(), i32> {
    let Some(limiter) = services.rate_limiter.as_ref() else {
        warn!(plugin = %plugin, "address mail refused: no rate limiter to bound it");
        return Err(host_errors::ERR_NO_SERVICES);
    };
    if let Err(retry_after) = limiter
        .check_closed("mail_addresses", &format!("plugin:{plugin}"))
        .await
    {
        warn!(
            plugin = %plugin,
            retry_after_secs = retry_after,
            "address mail refused: the plugin has sent as much as its bucket allows"
        );
        return Err(host_errors::ERR_MAIL_RATE_LIMITED);
    }
    Ok(())
}

/// Longest address accepted, in bytes (RFC 5321's path limit).
const MAX_ADDRESS_BYTES: usize = 254;

/// An address mail request as it crosses the boundary. No attachments.
#[derive(Debug, Deserialize)]
struct AddressMailRequest {
    address: String,
    subject: String,
    body: String,
    /// Refused, as in [`UserMailRequest`].
    #[serde(default)]
    reply_to: Option<serde::de::IgnoredAny>,
}

/// The address as the kernel will use it, or `None` when it is not exactly one
/// plain mailbox: trimmed, at most 254 bytes, no display name or angle
/// brackets, quotes, whitespace, comma, semicolon or control character, one
/// `@`, and accepted by [`crate::routes::helpers::is_valid_email`].
fn clean_address(raw: &str) -> Option<&str> {
    // Control characters are checked before trimming, so a trailing CR or LF is
    // refused rather than trimmed away.
    if has_control(raw) {
        return None;
    }
    let address = raw.trim();
    // ASCII only: a non ASCII domain has several spellings of one mailbox, which
    // would give each its own per recipient bucket.
    if address.is_empty()
        || address.len() > MAX_ADDRESS_BYTES
        || !address.is_ascii()
        || has_control(address)
    {
        return None;
    }
    let forbidden = |c: char| {
        c.is_whitespace()
            || matches!(
                c,
                ',' | ';' | '<' | '>' | '"' | '(' | ')' | '[' | ']' | '\\'
            )
    };
    if address.chars().any(forbidden) || address.matches('@').count() != 1 {
        return None;
    }
    // The domain is letters, digits, hyphens and dots only, in labels that do
    // not begin or end with a hyphen: neither is_valid_email nor lettre refuses
    // a slash or an underscore there, and a mailbox that cannot be delivered
    // would still spend the recipient's quota.
    let domain = address.rsplit('@').next().unwrap_or_default();
    if !domain.split('.').all(|label| {
        !label.is_empty()
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    }) {
        return None;
    }
    // The outbox parses with lettre, so refuse here what it would refuse later,
    // before any recipient quota is spent.
    if address.parse::<lettre::Address>().is_err() {
        return None;
    }
    crate::routes::helpers::is_valid_email(address).then_some(address)
}

/// SHA-256 of the trimmed, lowercased address, in hex: the key the per
/// recipient bucket uses and the only thing about the address a log line may
/// carry (its first 12 characters).
fn address_hash(address: &str) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(address.trim().to_lowercase().as_bytes()))
}

/// Serve `send-to-address` for `plugin`, once both grants have been checked:
/// 0 when queued, or the code the plugin gets.
///
/// The order is the contract. The per plugin bucket comes first and is spent by
/// the caller before guest memory is read (`check_plugin_bucket`), because it
/// needs nothing from the request. Then the request is parsed and the address validated, then
/// the per recipient bucket (it needs the hash of a valid address), then the
/// subject and body, then the message is queued with a footer saying why the
/// reader got it.
///
/// The address is never written to a log line at info or above, an error
/// string or a return value; logs carry the plugin and a hash prefix.
async fn send_to_address(
    services: &crate::tap::RequestServices,
    plugin: &str,
    request_json: &str,
) -> i32 {
    let request: AddressMailRequest = match serde_json::from_str(request_json) {
        Ok(r) => r,
        // The serde message can quote the input, so it is not logged.
        Err(_) => {
            warn!(plugin = %plugin, "invalid address mail request JSON");
            return host_errors::ERR_PARAM_DESERIALIZE;
        }
    };
    if request.reply_to.is_some() {
        warn!(plugin = %plugin, "address mail refused: only send-to-site-contacts takes a reply address");
        return host_errors::ERR_MAIL_INVALID_REQUEST;
    }
    let Some(address) = clean_address(&request.address) else {
        warn!(plugin = %plugin, "address mail refused: not exactly one plain mailbox");
        return host_errors::ERR_MAIL_ADDRESS_INVALID;
    };
    let hash = address_hash(address);
    let tag = &hash[..12];

    if let Some(limiter) = services.rate_limiter.as_ref()
        && let Err(retry_after) = limiter
            .check_closed("mail_address", &format!("plugin:{plugin}:address:{hash}"))
            .await
    {
        warn!(
            plugin = %plugin,
            address_hash = %tag,
            retry_after_secs = retry_after,
            "address mail refused: this address has had as much from this plugin as the bucket allows"
        );
        return host_errors::ERR_MAIL_RATE_LIMITED;
    }

    let Some(email) = services.email.clone() else {
        warn!(
            plugin = %plugin,
            "plugin asked to mail an address and the site has no SMTP host configured"
        );
        return host_errors::ERR_MAIL_NOT_CONFIGURED;
    };

    let message = MailRequest {
        subject: request.subject,
        body: request.body,
        attachments: Vec::new(),
        reply_to: None,
    };
    let Checked { subject, body, .. } = match validate(&message) {
        Ok(checked) => checked,
        Err(code) => {
            warn!(plugin = %plugin, address_hash = %tag, code, "refusing an address mail the plugin built wrong");
            return code;
        }
    };

    let site_name = crate::models::SiteConfig::site_name_here(&services.db)
        .await
        .unwrap_or_else(|_| "this site".to_string());
    let body = format!(
        "{body}\n\n-- \nThis address was given at {site_name} ({}). \
         If that was not you, you can ignore this message.\n",
        email.link_base()
    );

    let mail = crate::services::email::NewMail::notification(
        &format!("plugin:{plugin}"),
        address,
        subject,
        &body,
    );
    match email.queue_now(mail).await {
        Ok(_) => {
            info!(plugin = %plugin, address_hash = %tag, "plugin queued mail to an address it supplied");
            0
        }
        Err(e) => {
            // The error can quote the recipient, so it stays below info.
            debug!(plugin = %plugin, address_hash = %tag, error = %e, "address mail queue error");
            warn!(plugin = %plugin, address_hash = %tag, "plugin mail to an address could not be queued");
            host_errors::ERR_MAIL_SEND_FAILED
        }
    }
}

#[cfg(test)]
mod address_tests {
    use super::*;

    #[test]
    fn accepts_one_plain_mailbox() {
        assert_eq!(
            clean_address("  Guest@Example.com "),
            Some("Guest@Example.com")
        );
    }

    #[test]
    fn refuses_every_other_shape() {
        for bad in [
            "",
            "no-at-sign",
            "Guest <guest@example.com>",
            "a@example.com, b@example.com",
            "a@example.com;b@example.com",
            "bob@ｅxample.com",
            "a@example.com\r\nBcc: x@example.com",
            "a@@example.com",
            "a@b@example.com",
            "a b@example.com",
            "\"a\"@example.com",
            "a@example",
            &format!("{}@example.com", "a".repeat(250)),
        ] {
            assert!(clean_address(bad).is_none(), "accepted {bad:?}");
        }
    }

    #[test]
    fn hash_ignores_case_and_padding() {
        assert_eq!(
            address_hash(" A@Example.com"),
            address_hash("a@example.com ")
        );
    }

    fn request(reply_to: Option<&str>) -> MailRequest {
        MailRequest {
            subject: "Subject".to_string(),
            body: "Body".to_string(),
            attachments: Vec::new(),
            reply_to: reply_to.map(String::from),
        }
    }

    #[test]
    fn a_reply_address_is_one_plain_mailbox_or_the_request_is_refused() {
        let none = request(None);
        assert_eq!(validate(&none).map(|c| c.reply_to), Ok(None));
        let good = request(Some(" visitor@example.test "));
        assert_eq!(
            validate(&good).map(|c| c.reply_to),
            Ok(Some("visitor@example.test"))
        );
        for bad in [
            "",
            "visitor",
            "Visitor <visitor@example.test>",
            "a@example.test, b@example.test",
            "visitor@example.test\r\nBcc: x@example.test",
        ] {
            let bad_request = request(Some(bad));
            assert_eq!(
                validate(&bad_request).map(|c| c.reply_to),
                Err(host_errors::ERR_MAIL_INVALID_REQUEST),
                "accepted {bad:?}"
            );
        }
    }
}

/// A `send-to-site-contacts` request, checked.
#[derive(Debug)]
struct Checked<'a> {
    subject: &'a str,
    body: &'a str,
    attachments: Vec<Attachment>,
    /// The reply address, exactly one plain mailbox, when the request gave one.
    reply_to: Option<&'a str>,
}

/// Check a request and decode its attachments, or give back the code to return.
///
/// Borrowed subject, body and reply address come back rather than copies, so
/// a valid request costs nothing but the attachment decode. A reply address
/// must be exactly one plain mailbox with no control character
/// ([`clean_address`], the rule `send-to-address` applies to its recipient).
fn validate(request: &MailRequest) -> Result<Checked<'_>, i32> {
    let subject = request.subject.trim();
    if subject.is_empty() || subject.len() > MAX_SUBJECT_BYTES {
        return Err(host_errors::ERR_MAIL_INVALID_REQUEST);
    }
    // A newline in a header value is header injection: it would let a plugin
    // append its own headers, including a Bcc, and get the relay this interface
    // exists to withhold.
    if has_control(subject) {
        return Err(host_errors::ERR_MAIL_INVALID_REQUEST);
    }

    if request.body.is_empty() || request.body.len() > MAX_BODY_BYTES {
        return Err(host_errors::ERR_MAIL_INVALID_REQUEST);
    }

    if request.attachments.len() > MAX_ATTACHMENTS {
        return Err(host_errors::ERR_MAIL_ATTACHMENT_TOO_LARGE);
    }

    let mut total = 0usize;
    let mut attachments = Vec::with_capacity(request.attachments.len());
    for attachment in &request.attachments {
        if !is_usable_filename(&attachment.filename) {
            return Err(host_errors::ERR_MAIL_INVALID_REQUEST);
        }
        if attachment.content_type.trim().is_empty() || has_control(&attachment.content_type) {
            return Err(host_errors::ERR_MAIL_INVALID_REQUEST);
        }

        // Refuse on the encoded length before decoding, so an oversized
        // attachment cannot make the kernel allocate its decoded size first.
        // Base64 encodes 3 bytes as 4, so the decoded size cannot exceed
        // encoded * 3 / 4.
        if attachment.bytes_base64.len() / 4 * 3 > MAX_ATTACHMENT_BYTES {
            return Err(host_errors::ERR_MAIL_ATTACHMENT_TOO_LARGE);
        }

        let Ok(bytes) = base64::engine::general_purpose::STANDARD
            .decode(attachment.bytes_base64.as_bytes())
            .or_else(|_| {
                base64::engine::general_purpose::STANDARD_NO_PAD
                    .decode(attachment.bytes_base64.as_bytes())
            })
        else {
            return Err(host_errors::ERR_MAIL_INVALID_REQUEST);
        };

        total = total.saturating_add(bytes.len());
        if total > MAX_ATTACHMENT_BYTES {
            return Err(host_errors::ERR_MAIL_ATTACHMENT_TOO_LARGE);
        }

        attachments.push(Attachment {
            filename: attachment.filename.clone(),
            content_type: attachment.content_type.trim().to_string(),
            bytes,
        });
    }

    let reply_to = match request.reply_to.as_deref() {
        None => None,
        Some(raw) => Some(clean_address(raw).ok_or(host_errors::ERR_MAIL_INVALID_REQUEST)?),
    };

    Ok(Checked {
        subject,
        body: &request.body,
        attachments,
        reply_to,
    })
}

/// Whether a filename can be offered to a recipient as-is.
///
/// Rejects an empty name, control characters, a quote (which would break out of
/// the `Content-Disposition` parameter), and path separators, so a plugin cannot
/// suggest a path to the recipient's mail client.
fn is_usable_filename(filename: &str) -> bool {
    !filename.is_empty()
        && filename.len() <= MAX_FILENAME_BYTES
        && !has_control(filename)
        && !filename.contains('"')
        && !filename.contains('/')
        && !filename.contains('\\')
        && filename != "."
        && filename != ".."
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn clean_address_refuses_trailing_control_and_unparsable_domains() {
        assert!(clean_address("guest@guests.example.test").is_some());
        assert!(clean_address("guest@guests.example.test\r\n").is_none());
        assert!(clean_address("guest@guests.example.test\n").is_none());
        assert!(clean_address("guest@bad/domain.test").is_none());
    }

    fn request(subject: &str, body: &str) -> MailRequest {
        MailRequest {
            subject: subject.to_string(),
            body: body.to_string(),
            attachments: Vec::new(),
            reply_to: None,
        }
    }

    fn attachment(filename: &str, content_type: &str, bytes: &[u8]) -> MailAttachment {
        MailAttachment {
            filename: filename.to_string(),
            content_type: content_type.to_string(),
            bytes_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
        }
    }

    #[test]
    fn a_plain_message_validates_and_is_trimmed() {
        let req = request("  Contact form  ", "hello");
        let Checked {
            subject,
            body,
            attachments,
            ..
        } = validate(&req).unwrap();
        assert_eq!(subject, "Contact form");
        assert_eq!(body, "hello");
        assert!(attachments.is_empty());
    }

    #[test]
    fn an_empty_subject_or_body_is_refused() {
        assert_eq!(
            validate(&request("", "hello")).unwrap_err(),
            host_errors::ERR_MAIL_INVALID_REQUEST
        );
        assert_eq!(
            validate(&request("   ", "hello")).unwrap_err(),
            host_errors::ERR_MAIL_INVALID_REQUEST
        );
        assert_eq!(
            validate(&request("Subject", "")).unwrap_err(),
            host_errors::ERR_MAIL_INVALID_REQUEST
        );
    }

    /// The one that matters: a newline in the subject would let a plugin append
    /// its own headers and get the relay this interface exists to withhold.
    #[test]
    fn a_subject_carrying_a_newline_is_refused() {
        for subject in [
            "Hello\r\nBcc: victim@example.com",
            "Hello\nBcc: victim@example.com",
            "Hello\rBcc: victim@example.com",
            "Hello\u{0}there",
        ] {
            assert_eq!(
                validate(&request(subject, "body")).unwrap_err(),
                host_errors::ERR_MAIL_INVALID_REQUEST,
                "must refuse {subject:?}"
            );
        }
    }

    #[test]
    fn an_oversized_subject_or_body_is_refused() {
        let long_subject = "s".repeat(MAX_SUBJECT_BYTES + 1);
        assert_eq!(
            validate(&request(&long_subject, "body")).unwrap_err(),
            host_errors::ERR_MAIL_INVALID_REQUEST
        );
        let long_body = "b".repeat(MAX_BODY_BYTES + 1);
        assert_eq!(
            validate(&request("Subject", &long_body)).unwrap_err(),
            host_errors::ERR_MAIL_INVALID_REQUEST
        );
    }

    #[test]
    fn an_attachment_round_trips_from_base64() {
        let mut req = request("Subject", "body");
        req.attachments = vec![attachment("notes.txt", "text/plain", b"hello bytes")];

        let Checked { attachments, .. } = validate(&req).unwrap();

        assert_eq!(attachments.len(), 1);
        assert_eq!(attachments[0].filename, "notes.txt");
        assert_eq!(attachments[0].content_type, "text/plain");
        assert_eq!(attachments[0].bytes, b"hello bytes");
    }

    #[test]
    fn bytes_that_are_not_base64_are_refused() {
        let mut req = request("Subject", "body");
        req.attachments = vec![MailAttachment {
            filename: "notes.txt".to_string(),
            content_type: "text/plain".to_string(),
            bytes_base64: "not valid base64 !!!".to_string(),
        }];

        assert_eq!(
            validate(&req).unwrap_err(),
            host_errors::ERR_MAIL_INVALID_REQUEST
        );
    }

    #[test]
    fn an_unusable_filename_is_refused() {
        for filename in [
            "",
            "../../etc/passwd",
            "sub/dir.txt",
            "back\\slash.txt",
            "quote\".txt",
            "new\nline.txt",
            ".",
            "..",
        ] {
            let mut req = request("Subject", "body");
            req.attachments = vec![attachment(filename, "text/plain", b"x")];
            assert_eq!(
                validate(&req).unwrap_err(),
                host_errors::ERR_MAIL_INVALID_REQUEST,
                "must refuse filename {filename:?}"
            );
        }
    }

    #[test]
    fn a_content_type_carrying_a_newline_is_refused() {
        let mut req = request("Subject", "body");
        req.attachments = vec![attachment("notes.txt", "text/plain\r\nBcc: x", b"x")];

        assert_eq!(
            validate(&req).unwrap_err(),
            host_errors::ERR_MAIL_INVALID_REQUEST
        );
    }

    #[test]
    fn too_many_attachments_are_refused() {
        let mut req = request("Subject", "body");
        req.attachments = (0..=MAX_ATTACHMENTS)
            .map(|i| attachment(&format!("f{i}.txt"), "text/plain", b"x"))
            .collect();

        assert_eq!(
            validate(&req).unwrap_err(),
            host_errors::ERR_MAIL_ATTACHMENT_TOO_LARGE
        );
    }

    #[test]
    fn attachments_over_the_byte_ceiling_are_refused_in_total_not_just_singly() {
        // Each is under the ceiling; together they are over it. Totalling is the
        // check, because five allowed attachments would otherwise be five times
        // the limit.
        let half = vec![b'x'; MAX_ATTACHMENT_BYTES / 2 + 1024];
        let mut req = request("Subject", "body");
        req.attachments = vec![
            attachment("a.bin", "application/octet-stream", &half),
            attachment("b.bin", "application/octet-stream", &half),
        ];

        assert_eq!(
            validate(&req).unwrap_err(),
            host_errors::ERR_MAIL_ATTACHMENT_TOO_LARGE
        );
    }

    #[test]
    fn a_single_oversized_attachment_is_refused_before_it_is_decoded() {
        // The encoded-length check fires first, so the kernel never allocates the
        // decoded size. Built as encoded text directly rather than by encoding
        // two megabytes of input.
        let mut req = request("Subject", "body");
        req.attachments = vec![MailAttachment {
            filename: "big.bin".to_string(),
            content_type: "application/octet-stream".to_string(),
            bytes_base64: "A".repeat(MAX_ATTACHMENT_BYTES * 2),
        }];

        assert_eq!(
            validate(&req).unwrap_err(),
            host_errors::ERR_MAIL_ATTACHMENT_TOO_LARGE
        );
    }
}
