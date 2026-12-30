//! The `mail.transport` slot (B315, `docs/design/slots.md`).
//!
//! [`PluginMailTransport`] adapts one plugin's `tap_slot_mail_transport` to
//! [`MailTransport`]; [`ChainMailTransport`] holds the providers the operator
//! chose, in order; [`RoutedMailTransport`] sends bulk mail (a message with an
//! unsubscribe address) through the bulk chain and everything else through the
//! main one. The worker sees only the trait and never knows which it has.
//!
//! One rule keeps a message from being sent twice: a chain falls over to the
//! next provider only when the current one is certain it did not accept the
//! message (a plugin's `temporary` answer, an open breaker, or an SMTP failure
//! before the message was taken). Anything ambiguous (a trap, a timeout,
//! unreadable output) ends the attempt as a temporary failure, and the worker's
//! backoff retries it later from the top of the chain.

use std::sync::Arc;

use async_trait::async_trait;
use base64::Engine as _;
use trovato_sdk::types::{
    MAIL_TRANSPORT_REQUEST_VERSION, MailTransportAttachment, MailTransportRequest,
    MailTransportResponse,
};

use crate::circuit_breaker::{BreakerConfig, CircuitBreaker, CircuitBreakerError};
use crate::services::mail_transport::{MailTransport, OutgoingMail, TransportError};
use crate::slots::{self, Step};
use crate::tap::{DispatchOutcome, RequestServices, RequestState, TapDispatcher};

/// The request a slot provider receives for `mail`.
pub fn slot_request(mail: &OutgoingMail) -> MailTransportRequest {
    let b64 = base64::engine::general_purpose::STANDARD;
    MailTransportRequest {
        v: MAIL_TRANSPORT_REQUEST_VERSION,
        message_id: mail.message_id.clone(),
        from_name: mail.from_name.clone(),
        from_address: mail.from_address.clone(),
        reply_to: mail.reply_to.clone(),
        to: mail.to.clone(),
        subject: mail.subject.clone(),
        text: mail.text.clone(),
        html: mail.html.clone(),
        attachments: mail
            .attachments
            .iter()
            .map(|a| MailTransportAttachment {
                filename: a.filename.clone(),
                content_type: a.content_type.clone(),
                data: b64.encode(&a.bytes),
            })
            .collect(),
        unsubscribe_url: mail.unsubscribe_url.clone(),
    }
}

/// Read a provider's answer. Unreadable output and an unknown `result` are
/// errors: the caller treats them as a temporary failure that is not known to
/// have been refused.
pub fn parse_response(output: &str) -> Result<MailTransportResponse, String> {
    serde_json::from_str(output).map_err(|e| format!("unreadable answer: {e}"))
}

/// One plugin as a mail transport, behind its own circuit breaker.
pub struct PluginMailTransport {
    plugin: String,
    dispatcher: Arc<TapDispatcher>,
    services: RequestServices,
    breaker: CircuitBreaker,
}

impl PluginMailTransport {
    /// A transport over `plugin`'s slot tap. `services` is the background
    /// services template its host calls run with.
    pub fn new(plugin: &str, dispatcher: Arc<TapDispatcher>, services: RequestServices) -> Self {
        Self {
            plugin: plugin.to_string(),
            dispatcher,
            services,
            breaker: CircuitBreaker::new(format!("mail_slot_{plugin}"), BreakerConfig::default()),
        }
    }

    /// One call to the plugin. Errors here are what the breaker counts.
    async fn call(&self, input: &str) -> Result<MailTransportResponse, TransportError> {
        let state = RequestState::new(
            crate::services::system_account::context_or_unloaded(&self.services.db).await,
            self.services.clone(),
        );
        let tap = slots::slot(slots::MAIL_TRANSPORT)
            .map(|s| s.tap)
            .unwrap_or("tap_slot_mail_transport");
        let outcome = self
            .dispatcher
            .dispatch_to_plugin_outcome(tap, input, &self.plugin, state)
            .await;
        let output = match outcome {
            DispatchOutcome::Ok(result) => result.output,
            DispatchOutcome::NoHandler => {
                return Err(self.ambiguous("does not implement the mail transport tap"));
            }
            DispatchOutcome::CpuExhausted => {
                return Err(self.ambiguous("ran out of its CPU budget"));
            }
            DispatchOutcome::WallClockExceeded => {
                return Err(self.ambiguous("ran past its time limit"));
            }
            DispatchOutcome::Failed(e) => return Err(self.ambiguous(&format!("failed: {e}"))),
        };
        parse_response(&output).map_err(|e| self.ambiguous(&e))
    }

    /// A failure after which the message may or may not have been taken: a
    /// temporary failure that does not let a chain fall over.
    fn ambiguous(&self, what: &str) -> TransportError {
        tracing::warn!(plugin = %self.plugin, "mail transport plugin {what}");
        TransportError::temporary(format!("plugin {} {what}", self.plugin))
    }

    /// What `send` does.
    fn send_shallow<'a>(
        &'a self,
        mail: &'a OutgoingMail,
    ) -> crate::shallow::Shallow<'a, Result<(), TransportError>> {
        crate::shallow::shallow(self.send_boxed(mail))
    }

    async fn send_boxed(&self, mail: &OutgoingMail) -> Result<(), TransportError> {
        let input = serde_json::to_string(&slot_request(mail))
            .map_err(|e| TransportError::permanent(format!("cannot encode the message: {e}")))?;
        let cap = trovato_sdk::abi::PLUGIN_IO_MAX_BYTES;
        if input.len() > cap {
            return Err(TransportError::permanent(format!(
                "the message is {} bytes as a plugin request, over the {cap} byte limit on what a plugin is handed",
                input.len()
            )));
        }
        // A permanent answer says nothing about whether the plugin is up, so
        // only the temporary and ambiguous ones count against the breaker.
        let outcome = self
            .breaker
            .call(|| async {
                match self.call(&input).await? {
                    MailTransportResponse::Accepted => Ok(Ok(())),
                    MailTransportResponse::Permanent { message } => Ok(Err(
                        TransportError::permanent(format!("{}: {message}", self.plugin)),
                    )),
                    MailTransportResponse::Temporary { message } => {
                        Err(TransportError::temporary_not_accepted(format!(
                            "{}: {message}",
                            self.plugin
                        )))
                    }
                }
            })
            .await;
        match outcome {
            Ok(result) => result,
            Err(CircuitBreakerError::Open) => Err(TransportError::temporary_not_accepted(format!(
                "circuit breaker for plugin {} is open after repeated failures",
                self.plugin
            ))),
            Err(CircuitBreakerError::ServiceError(e)) => Err(e),
        }
    }
}

#[async_trait]
impl MailTransport for PluginMailTransport {
    // Not an `async fn`: see `crate::shallow`.
    fn send<'life0, 'life1, 'async_trait>(
        &'life0 self,
        mail: &'life1 OutgoingMail,
    ) -> crate::shallow::Shallow<'async_trait, Result<(), TransportError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        self.send_shallow(mail)
    }

    fn breaker_state(&self) -> Option<&'static str> {
        Some(self.breaker.state_name())
    }

    fn sender_name(&self) -> String {
        format!("plugin:{}", self.plugin)
    }
}

/// How long a chain may spend before it stops trying further providers: well
/// inside the outbox claim lease, so a retry never overlaps a live attempt.
pub(crate) const CHAIN_BUDGET: std::time::Duration = std::time::Duration::from_secs(30);

/// The providers of one slot, tried in order.
pub struct ChainMailTransport {
    providers: Vec<Arc<dyn MailTransport>>,
    budget: std::time::Duration,
}

impl ChainMailTransport {
    /// A chain over `providers`, first choice first.
    pub fn new(providers: Vec<Arc<dyn MailTransport>>) -> Self {
        Self {
            providers,
            budget: CHAIN_BUDGET,
        }
    }

    /// The same chain with another time budget.
    pub fn with_budget(mut self, budget: std::time::Duration) -> Self {
        self.budget = budget;
        self
    }
}

#[async_trait]
impl MailTransport for ChainMailTransport {
    async fn send(&self, mail: &OutgoingMail) -> Result<(), TransportError> {
        self.deliver(mail).await.map(|_| ())
    }

    async fn deliver(&self, mail: &OutgoingMail) -> Result<String, TransportError> {
        let skipped = std::sync::Mutex::new(Vec::<String>::new());
        let started = std::time::Instant::now();
        let budget = self.budget;
        let result = slots::run_chain(&self.providers, |p| {
            let skipped = &skipped;
            async move {
                // The outbox claim is a lease: a chain that has used most of it
                // must not start another provider, or a second worker could take
                // the row while this one is still delivering it.
                if started.elapsed() > budget
                    && !skipped.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
                {
                    return Step::Stop(TransportError::temporary(format!(
                        "the chain used its time budget before trying {}",
                        p.sender_name()
                    )));
                }
                match p.deliver(mail).await {
                    Ok(sender) => Step::Done(sender),
                    // Certain it did not accept: the next provider may try.
                    Err(e) if !e.permanent && e.not_accepted => {
                        skipped
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push(format!("{}: {}", p.sender_name(), e.message));
                        Step::FallOver(e)
                    }
                    // Permanent, or ambiguous: the chain ends here.
                    Err(e) => Step::Stop(e),
                }
            }
        })
        .await;
        match result {
            Some(Ok(sender)) => Ok(sender),
            Some(Err(mut e)) => {
                let skipped = skipped.into_inner().unwrap_or_else(|e| e.into_inner());
                // Only when the last word was also a fall over: a permanent or
                // ambiguous answer is the real reason and stays as it is.
                if e.not_accepted && skipped.len() > 1 {
                    e.message = skipped.join("; ");
                }
                Err(e)
            }
            None => Err(TransportError::temporary(
                "no mail transport is configured for this slot",
            )),
        }
    }

    fn breaker_state(&self) -> Option<&'static str> {
        worst_breaker(self.providers.iter().filter_map(|p| p.breaker_state()))
    }

    fn sender_name(&self) -> String {
        self.providers
            .first()
            .map_or_else(|| "builtin".to_string(), |p| p.sender_name())
    }
}

/// A slot whose chosen providers are all unavailable. Every message is a
/// temporary failure, not a certain refusal, so it is retried and nothing is
/// lost or sent elsewhere.
struct UnavailableMailTransport(&'static str);

#[async_trait]
impl MailTransport for UnavailableMailTransport {
    async fn send(&self, _: &OutgoingMail) -> Result<(), TransportError> {
        Err(TransportError::temporary(self.0))
    }
}

/// Route by kind: a message with an unsubscribe address is bulk mail.
pub struct RoutedMailTransport {
    main: Arc<dyn MailTransport>,
    bulk: Arc<dyn MailTransport>,
}

impl RoutedMailTransport {
    /// Bulk mail through `bulk`, everything else through `main`.
    pub fn new(main: Arc<dyn MailTransport>, bulk: Arc<dyn MailTransport>) -> Self {
        Self { main, bulk }
    }

    fn route(&self, mail: &OutgoingMail) -> &Arc<dyn MailTransport> {
        if mail.unsubscribe_url.is_some() {
            &self.bulk
        } else {
            &self.main
        }
    }
}

#[async_trait]
impl MailTransport for RoutedMailTransport {
    async fn send(&self, mail: &OutgoingMail) -> Result<(), TransportError> {
        self.route(mail).send(mail).await
    }

    async fn deliver(&self, mail: &OutgoingMail) -> Result<String, TransportError> {
        self.route(mail).deliver(mail).await
    }

    fn breaker_state(&self) -> Option<&'static str> {
        worst_breaker(
            [&self.main, &self.bulk]
                .into_iter()
                .filter_map(|p| p.breaker_state()),
        )
    }
}

/// Build the transport the email service sends through, from the operator's
/// slot choices.
///
/// `smtp` is the built in provider, `None` when `SMTP_HOST` is not set: it is
/// then left out of any chain it was named in (with a warning), so a plugin
/// alone can carry the mail. `plugin_services` is the background services
/// template a plugin provider's host calls run with.
///
/// Returns `None` when no provider is left for the main slot, which leaves mail
/// off exactly as an unset `SMTP_HOST` does today. With no slot setting this is
/// the SMTP transport itself, unwrapped: today's behaviour.
pub fn build_transport(
    choices: &slots::SlotChoices,
    smtp: Option<Arc<dyn MailTransport>>,
    dispatcher: &Arc<TapDispatcher>,
    plugin_services: &RequestServices,
) -> Option<Arc<dyn MailTransport>> {
    let mut plugins: std::collections::HashMap<String, Arc<dyn MailTransport>> =
        std::collections::HashMap::new();
    let mut chain_for = |slot_id: &str| -> Option<Arc<dyn MailTransport>> {
        let mut members: Vec<Arc<dyn MailTransport>> = Vec::new();
        for provider in choices.providers(slot_id) {
            match provider {
                slots::Provider::Builtin => match &smtp {
                    Some(t) => members.push(Arc::clone(t)),
                    None => tracing::warn!(
                        slot = slot_id,
                        "the built in provider is named in the chain but SMTP_HOST is not set; it is left out"
                    ),
                },
                slots::Provider::Plugin(name) => {
                    let t = plugins.entry(name.clone()).or_insert_with(|| {
                        Arc::new(PluginMailTransport::new(
                            name,
                            Arc::clone(dispatcher),
                            plugin_services.clone(),
                        ))
                    });
                    members.push(Arc::clone(t));
                }
            }
        }
        match members.len() {
            0 => None,
            1 => members.pop(),
            _ => Some(Arc::new(ChainMailTransport::new(members)) as Arc<dyn MailTransport>),
        }
    };
    let main = chain_for(slots::MAIL_TRANSPORT);
    if choices.providers(slots::MAIL_TRANSPORT) == choices.providers(slots::MAIL_TRANSPORT_BULK) {
        return main;
    }
    // A bulk chain the operator set but that has no provider (`builtin` with
    // no `SMTP_HOST`) must not quietly send bulk mail through the main chain
    // they chose for other mail: it holds the mail, retried, and says why.
    let bulk = chain_for(slots::MAIL_TRANSPORT_BULK);
    if main.is_none() && bulk.is_none() {
        return None;
    }
    let bulk = bulk.unwrap_or_else(|| {
        Arc::new(UnavailableMailTransport(
            "no provider is available for mail.transport.bulk (the built in provider needs SMTP_HOST)",
        ))
    });
    // No main provider (`builtin` with no `SMTP_HOST`) but a bulk one: bulk mail
    // still goes out, and other mail is held, retried, until one is set.
    let main = main.unwrap_or_else(|| {
        Arc::new(UnavailableMailTransport(
            "no provider is available for mail.transport (the built in provider needs SMTP_HOST)",
        ))
    });
    Some(Arc::new(RoutedMailTransport::new(main, bulk)))
}

/// The least healthy of several breaker states.
pub(crate) fn worst_breaker<'a>(states: impl Iterator<Item = &'a str>) -> Option<&'static str> {
    let mut worst: Option<&'static str> = None;
    for s in states {
        let s: &'static str = match s {
            "open" => "open",
            "half_open" => "half_open",
            _ => "closed",
        };
        worst = Some(match (worst, s) {
            (Some("open"), _) | (_, "open") => "open",
            (Some("half_open"), _) | (_, "half_open") => "half_open",
            _ => "closed",
        });
    }
    worst
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::services::email::Attachment;
    use std::sync::Mutex;

    fn mail(unsubscribe: Option<&str>) -> OutgoingMail {
        OutgoingMail {
            message_id: "outbox-1@x.test".into(),
            from_name: Some("Blog".into()),
            from_address: "a@x.test".into(),
            reply_to: Some("r@x.test".into()),
            to: "b@x.test".into(),
            subject: "S".into(),
            text: "T".into(),
            html: Some("<p>T</p>".into()),
            attachments: vec![Attachment {
                filename: "f.txt".into(),
                content_type: "text/plain".into(),
                bytes: b"hi".to_vec(),
            }],
            unsubscribe_url: unsubscribe.map(str::to_string),
        }
    }

    /// A transport that answers from a script and counts calls.
    struct Scripted {
        name: &'static str,
        answer: Mutex<Option<Result<(), TransportError>>>,
        calls: Mutex<u32>,
    }

    impl Scripted {
        fn new(name: &'static str, answer: Result<(), TransportError>) -> Arc<Self> {
            Arc::new(Self {
                name,
                answer: Mutex::new(Some(answer)),
                calls: Mutex::new(0),
            })
        }
        fn calls(&self) -> u32 {
            *self.calls.lock().unwrap()
        }
    }

    #[async_trait]
    impl MailTransport for Scripted {
        async fn send(&self, _: &OutgoingMail) -> Result<(), TransportError> {
            *self.calls.lock().unwrap() += 1;
            self.answer.lock().unwrap().clone().unwrap()
        }
        fn sender_name(&self) -> String {
            self.name.to_string()
        }
    }

    fn chain(parts: &[&Arc<Scripted>]) -> ChainMailTransport {
        ChainMailTransport::new(
            parts
                .iter()
                .map(|p| Arc::clone(p) as Arc<dyn MailTransport>)
                .collect(),
        )
    }

    #[test]
    fn the_request_carries_every_field_with_base64_attachments() {
        let r = slot_request(&mail(Some("https://x.test/u")));
        assert_eq!(r.v, 1);
        assert_eq!(r.attachments[0].data, "aGk=");
        assert_eq!(r.unsubscribe_url.as_deref(), Some("https://x.test/u"));
        let json = serde_json::to_value(&r).unwrap();
        for k in [
            "v",
            "message_id",
            "from_name",
            "from_address",
            "reply_to",
            "to",
            "subject",
            "text",
            "html",
            "attachments",
            "unsubscribe_url",
        ] {
            assert!(json.get(k).is_some(), "{k}");
        }
    }

    #[test]
    fn answers_parse_and_unknown_results_are_errors() {
        assert_eq!(
            parse_response(r#"{"result":"accepted"}"#).unwrap(),
            MailTransportResponse::Accepted
        );
        assert!(parse_response(r#"{"result":"temporary","message":"m"}"#).is_ok());
        assert!(parse_response(r#"{"result":"maybe"}"#).is_err());
        assert!(parse_response("not json").is_err());
    }

    #[tokio::test]
    async fn a_certain_refusal_falls_over_and_the_acceptor_is_recorded() {
        let a = Scripted::new(
            "plugin:a",
            Err(TransportError::temporary_not_accepted("503")),
        );
        let b = Scripted::new("builtin", Ok(()));
        let sender = chain(&[&a, &b]).deliver(&mail(None)).await.unwrap();
        assert_eq!(sender, "builtin");
        assert_eq!((a.calls(), b.calls()), (1, 1));
    }

    #[tokio::test]
    async fn an_ambiguous_failure_does_not_fall_over() {
        let a = Scripted::new("plugin:a", Err(TransportError::temporary("timed out")));
        let b = Scripted::new("builtin", Ok(()));
        let e = chain(&[&a, &b]).deliver(&mail(None)).await.unwrap_err();
        assert!(!e.permanent);
        assert_eq!((a.calls(), b.calls()), (1, 0), "never sent twice");
    }

    #[tokio::test]
    async fn a_chain_past_its_budget_does_not_start_another_provider() {
        let a = Scripted::new(
            "plugin:a",
            Err(TransportError::temporary_not_accepted("503")),
        );
        let b = Scripted::new("builtin", Ok(()));
        let chain = chain(&[&a, &b]).with_budget(std::time::Duration::ZERO);
        let e = chain.deliver(&mail(None)).await.unwrap_err();
        assert!(!e.permanent && !e.not_accepted, "{e}");
        assert_eq!((a.calls(), b.calls()), (1, 0));
    }

    #[tokio::test]
    async fn a_permanent_failure_stops_the_chain() {
        let a = Scripted::new("plugin:a", Err(TransportError::permanent("bad address")));
        let b = Scripted::new("builtin", Ok(()));
        let e = chain(&[&a, &b]).deliver(&mail(None)).await.unwrap_err();
        assert!(e.permanent);
        assert_eq!(b.calls(), 0);
    }

    #[tokio::test]
    async fn every_provider_refusing_is_one_temporary_failure_naming_each() {
        let a = Scripted::new(
            "plugin:a",
            Err(TransportError::temporary_not_accepted("503")),
        );
        let b = Scripted::new(
            "builtin",
            Err(TransportError::temporary_not_accepted("down")),
        );
        let e = chain(&[&a, &b]).deliver(&mail(None)).await.unwrap_err();
        assert!(!e.permanent);
        assert!(
            e.message.contains("plugin:a") && e.message.contains("builtin"),
            "{e}"
        );
    }

    #[tokio::test]
    async fn bulk_mail_takes_the_bulk_chain_and_the_rest_the_main_one() {
        let main = Scripted::new("main", Ok(()));
        let bulk = Scripted::new("bulk", Ok(()));
        let routed = RoutedMailTransport::new(
            Arc::clone(&main) as Arc<dyn MailTransport>,
            Arc::clone(&bulk) as Arc<dyn MailTransport>,
        );
        assert_eq!(routed.deliver(&mail(None)).await.unwrap(), "main");
        assert_eq!(
            routed.deliver(&mail(Some("https://u"))).await.unwrap(),
            "bulk"
        );
        assert_eq!((main.calls(), bulk.calls()), (1, 1));
    }

    #[test]
    fn the_worst_breaker_state_wins() {
        assert_eq!(worst_breaker(["closed", "open"].into_iter()), Some("open"));
        assert_eq!(
            worst_breaker(["closed", "half_open"].into_iter()),
            Some("half_open")
        );
        assert_eq!(worst_breaker(std::iter::empty()), None);
    }
}
