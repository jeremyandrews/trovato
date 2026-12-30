//! The `message.send` slot and its queue (B318, `docs/design/slots.md`).
//!
//! Short text messages (SMS, or a chat gateway) leave the kernel the way mail
//! does. [`MessageService`] is the one path that writes `message_outbox`: it
//! refuses a send with no provider, a recipient that is not an E.164 number, a
//! bad body, and a send past the site's daily cap or the recipient's hourly
//! cap, all before anything is queued. [`MessageWorker`] claims due rows with
//! `FOR UPDATE SKIP LOCKED`, sends each through the operator's chain of
//! providers, and marks the row sent (recording which provider took it),
//! rescheduled with backoff, or failed.
//!
//! The chain follows mail's rule: it falls over to the next provider only when
//! the current one is certain it did not accept the message (a plugin's
//! `temporary` answer, an open breaker). Anything ambiguous (a trap, a timeout,
//! unreadable output) ends the attempt as a temporary failure *without* falling
//! over, and the worker's backoff retries it later from the top, so one attempt
//! never reaches two providers. Delivery is at least once: the `message_id` is
//! stable across retries so a provider can deduplicate.
//!
//! The recipient's number and the body go to the vendor the operator chose.

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use async_trait::async_trait;
use sqlx::{FromRow, PgPool};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};
use trovato_sdk::host_errors;
use trovato_sdk::types::{
    MESSAGE_BODY_MAX_CHARS, MESSAGE_SEND_REQUEST_VERSION, MessageSendRequest, MessageSendResponse,
};
use uuid::Uuid;

use crate::circuit_breaker::{BreakerConfig, CircuitBreaker, CircuitBreakerError};
use crate::config::MessageConfig;
use crate::content::field_value::telephone_e164;
use crate::services::mail_slot::{CHAIN_BUDGET, worst_breaker};
use crate::services::mail_transport::TransportError;
use crate::services::mail_worker::{DrainScope, DrainStats, backoff_secs};
use crate::slots::{self, Step};
use crate::tap::{DispatchOutcome, RequestServices, RequestState, TapDispatcher};

/// How long a claim holds a message before another worker may take it.
const CLAIM_LEASE_SECS: i64 = 300;
/// Seconds between polls when nothing wakes the worker.
const POLL_SECS: u64 = 2;
/// The message claim of a `host` mode install draining every site, in turns
/// across sites (`$1` resource, `$2` sites to visit, `$3` rows per site, `$4`
/// rows in all, `$5` lease seconds, `$6` this worker). Public so a test and
/// the benchmark run exactly this statement.
pub const MESSAGE_CLAIM_FAIR_SQL: &str = crate::fair_claim!(
    table: "message_outbox",
    key: "tenant_id",
    ready: "(next_attempt_at <= now() \
            AND status IN ('queued', 'sending') \
            AND (status = 'queued' OR locked_until <= now()))",
    order: "next_attempt_at, id",
    update: "UPDATE message_outbox m \
             SET status = 'sending', attempts = m.attempts + 1, \
                 locked_until = now() + make_interval(secs => $5), locked_by = $6 \
             FROM picked WHERE m.id = picked.id \
             RETURNING m.id, m.tenant_id, m.recipient, m.body, m.sender, m.attempts, m.max_attempts"
);

/// Messages one claim takes.
const BATCH: i64 = 10;
/// Days a finished message keeps its body.
const BODY_RETENTION_DAYS: i32 = 7;
/// Days a finished message is kept at all. Longer than the daily cap's window.
const LOG_RETENTION_DAYS: i32 = 90;

// ---------------------------------------------------------------------------
// The contract
// ---------------------------------------------------------------------------

/// One message, ready to send: the recipient in E.164, the sender resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutgoingMessage {
    /// Stable across retries, so a provider can deduplicate.
    pub message_id: String,
    /// The recipient, E.164.
    pub to: String,
    /// Plain text, at most 1600 characters.
    pub body: String,
    /// The operator's sender id, when there is one.
    pub sender: Option<String>,
}

/// A message a provider accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delivered {
    /// Who took it: `builtin`, or `plugin:<machine name>`.
    pub provider: String,
    /// The provider's own id for it, when it gave one.
    pub reference: Option<String>,
}

/// Something that can deliver an [`OutgoingMessage`].
///
/// Errors are [`TransportError`], as for mail: `permanent` stops, `not_accepted`
/// on a temporary failure lets a chain offer the message to the next provider,
/// and any other temporary failure is retried later from the top.
#[async_trait]
pub trait MessageTransport: Send + Sync {
    /// Hand the message over. `Ok` means the far end accepted it.
    async fn deliver(&self, message: &OutgoingMessage) -> Result<Delivered, TransportError>;

    /// The transport's circuit breaker state, when it has one.
    fn breaker_state(&self) -> Option<&'static str> {
        None
    }

    /// How this transport names itself as a sender.
    fn sender_name(&self) -> String {
        "builtin".to_string()
    }
}

/// The built in provider: refuses every send, so a site without a provider never
/// pretends to deliver. It says it is certain nothing was accepted, so it never
/// ends a chain it appears in.
pub struct BuiltinMessageTransport;

#[async_trait]
impl MessageTransport for BuiltinMessageTransport {
    async fn deliver(&self, _: &OutgoingMessage) -> Result<Delivered, TransportError> {
        Err(TransportError::temporary_not_accepted(NO_PROVIDER))
    }
}

/// What a refusal for want of a provider says.
const NO_PROVIDER: &str = "no message provider configured";

// ---------------------------------------------------------------------------
// Providers: a plugin, and a chain of them
// ---------------------------------------------------------------------------

/// The request a slot provider receives for `message`.
pub fn slot_request(message: &OutgoingMessage) -> MessageSendRequest {
    MessageSendRequest {
        v: MESSAGE_SEND_REQUEST_VERSION,
        message_id: message.message_id.clone(),
        to: message.to.clone(),
        body: message.body.clone(),
        sender: message.sender.clone(),
    }
}

/// Read a provider's answer. Unreadable output and an unknown `result` are
/// errors: the caller treats them as a temporary failure that is not known to
/// have been refused.
pub fn parse_response(output: &str) -> Result<MessageSendResponse, String> {
    serde_json::from_str(output).map_err(|e| format!("unreadable answer: {e}"))
}

/// One plugin as a message provider, behind its own circuit breaker.
pub struct PluginMessageTransport {
    plugin: String,
    dispatcher: Arc<TapDispatcher>,
    services: RequestServices,
    breaker: CircuitBreaker,
}

impl PluginMessageTransport {
    /// A provider over `plugin`'s slot tap. `services` is the background
    /// services template its host calls run with.
    pub fn new(plugin: &str, dispatcher: Arc<TapDispatcher>, services: RequestServices) -> Self {
        Self {
            plugin: plugin.to_string(),
            dispatcher,
            services,
            breaker: CircuitBreaker::new(
                format!("message_slot_{plugin}"),
                BreakerConfig::default(),
            ),
        }
    }

    /// One call to the plugin. Errors here are what the breaker counts.
    async fn call(&self, input: &str) -> Result<MessageSendResponse, TransportError> {
        let state = RequestState::new(
            crate::services::system_account::context_or_unloaded(&self.services.db).await,
            self.services.clone(),
        );
        let tap = slots::slot(slots::MESSAGE_SEND)
            .map(|s| s.tap)
            .unwrap_or("tap_slot_message_send");
        let outcome = self
            .dispatcher
            .dispatch_to_plugin_outcome(tap, input, &self.plugin, state)
            .await;
        let output = match outcome {
            DispatchOutcome::Ok(result) => result.output,
            DispatchOutcome::NoHandler => {
                return Err(self.ambiguous("does not implement the message tap"));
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
        tracing::warn!(plugin = %self.plugin, "message provider plugin {what}");
        TransportError::temporary(format!("plugin {} {what}", self.plugin))
    }

    /// What `deliver` does.
    fn deliver_shallow<'a>(
        &'a self,
        message: &'a OutgoingMessage,
    ) -> crate::shallow::Shallow<'a, Result<Delivered, TransportError>> {
        crate::shallow::shallow(self.deliver_boxed(message))
    }

    async fn deliver_boxed(&self, message: &OutgoingMessage) -> Result<Delivered, TransportError> {
        let input = serde_json::to_string(&slot_request(message))
            .map_err(|e| TransportError::permanent(format!("cannot encode the message: {e}")))?;
        // A permanent answer says nothing about whether the plugin is up, so
        // only the temporary and ambiguous ones count against the breaker.
        let outcome = self
            .breaker
            .call(|| async {
                match self.call(&input).await? {
                    MessageSendResponse::Accepted { reference, .. } => Ok(Ok(Delivered {
                        provider: self.sender_name(),
                        reference,
                    })),
                    MessageSendResponse::Permanent { message } => Ok(Err(
                        TransportError::permanent(format!("{}: {message}", self.plugin)),
                    )),
                    MessageSendResponse::Temporary { message } => {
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
impl MessageTransport for PluginMessageTransport {
    // Not an `async fn`: see `crate::shallow`.
    fn deliver<'life0, 'life1, 'async_trait>(
        &'life0 self,
        message: &'life1 OutgoingMessage,
    ) -> crate::shallow::Shallow<'async_trait, Result<Delivered, TransportError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        self.deliver_shallow(message)
    }

    fn breaker_state(&self) -> Option<&'static str> {
        Some(self.breaker.state_name())
    }

    fn sender_name(&self) -> String {
        format!("plugin:{}", self.plugin)
    }
}

/// The providers the operator chose, tried in order.
pub struct ChainMessageTransport {
    providers: Vec<Arc<dyn MessageTransport>>,
    budget: Duration,
}

impl ChainMessageTransport {
    /// A chain over `providers`, first choice first.
    pub fn new(providers: Vec<Arc<dyn MessageTransport>>) -> Self {
        Self {
            providers,
            budget: CHAIN_BUDGET,
        }
    }

    /// The same chain with another time budget.
    pub fn with_budget(mut self, budget: Duration) -> Self {
        self.budget = budget;
        self
    }
}

#[async_trait]
impl MessageTransport for ChainMessageTransport {
    async fn deliver(&self, message: &OutgoingMessage) -> Result<Delivered, TransportError> {
        let skipped = std::sync::Mutex::new(Vec::<String>::new());
        let started = Instant::now();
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
                match p.deliver(message).await {
                    Ok(delivered) => Step::Done(delivered),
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
            Some(Ok(delivered)) => Ok(delivered),
            Some(Err(mut e)) => {
                let skipped = skipped.into_inner().unwrap_or_else(|e| e.into_inner());
                // Only when the last word was also a fall over: a permanent or
                // ambiguous answer is the real reason and stays as it is.
                if e.not_accepted && skipped.len() > 1 {
                    e.message = skipped.join("; ");
                }
                Err(e)
            }
            None => Err(TransportError::temporary(NO_PROVIDER)),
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

/// Build the transport the message service sends through, from the operator's
/// choice for `message.send`.
///
/// The built in provider refuses every send, so it is left out: `None` when no
/// plugin is chosen, which makes every send refused with "no message provider
/// configured" and leaves nothing queued.
pub fn build_transport(
    choices: &slots::SlotChoices,
    dispatcher: &Arc<TapDispatcher>,
    plugin_services: &RequestServices,
) -> Option<Arc<dyn MessageTransport>> {
    let mut members: Vec<Arc<dyn MessageTransport>> = Vec::new();
    for provider in choices.providers(slots::MESSAGE_SEND) {
        if let slots::Provider::Plugin(name) = provider {
            members.push(Arc::new(PluginMessageTransport::new(
                name,
                Arc::clone(dispatcher),
                plugin_services.clone(),
            )));
        }
    }
    match members.len() {
        0 => None,
        1 => members.pop(),
        _ => Some(Arc::new(ChainMessageTransport::new(members))),
    }
}

// ---------------------------------------------------------------------------
// The service: the one path that queues
// ---------------------------------------------------------------------------

/// Why a message was not queued. Nothing is written in any of these cases.
#[derive(Debug, thiserror::Error)]
pub enum MessageError {
    /// `SLOT_MESSAGE_SEND` names no plugin.
    #[error(
        "no message provider configured: set SLOT_MESSAGE_SEND to a message provider plugin (plugin:<machine name>) and restart"
    )]
    NoProvider,
    /// The recipient does not normalise to E.164.
    #[error(
        "the recipient is not a phone number with a country code (a leading + or 00, then 7 to 15 digits)"
    )]
    InvalidRecipient,
    /// The body is empty, too long, or has a control character.
    #[error("{0}")]
    InvalidBody(String),
    /// The site's daily cap is reached.
    #[error("the daily message limit ({0}) is reached for this site; try again tomorrow")]
    DailyLimit(i64),
    /// The recipient's hourly cap is reached.
    #[error("the hourly message limit ({0}) for this recipient is reached; try again later")]
    RecipientLimit(i64),
    /// The database failed.
    #[error("the message could not be queued: {0}")]
    Storage(String),
}

impl MessageError {
    /// The code a plugin gets from the `message` host interface.
    pub fn code(&self) -> i32 {
        match self {
            Self::NoProvider => host_errors::ERR_MESSAGE_NOT_CONFIGURED,
            Self::InvalidRecipient => host_errors::ERR_MESSAGE_INVALID_RECIPIENT,
            Self::InvalidBody(_) => host_errors::ERR_MESSAGE_INVALID_BODY,
            Self::DailyLimit(_) => host_errors::ERR_MESSAGE_DAILY_LIMIT,
            Self::RecipientLimit(_) => host_errors::ERR_MESSAGE_RECIPIENT_LIMIT,
            Self::Storage(_) => host_errors::ERR_MESSAGE_QUEUE_FAILED,
        }
    }
}

/// The site's text messages: the outbox, the provider chain the worker sends
/// through, and the limits.
pub struct MessageService {
    pool: PgPool,
    transport: Option<Arc<dyn MessageTransport>>,
    config: MessageConfig,
    wake: Arc<Notify>,
}

impl MessageService {
    /// The service over `transport`: `None` when no provider is chosen, which
    /// refuses every send.
    pub fn new(
        pool: PgPool,
        transport: Option<Arc<dyn MessageTransport>>,
        config: MessageConfig,
    ) -> Self {
        Self {
            pool,
            transport,
            config,
            wake: Arc::new(Notify::new()),
        }
    }

    /// Whether a provider is chosen.
    pub fn has_provider(&self) -> bool {
        self.transport.is_some()
    }

    /// The providers' circuit breaker state, for the health report.
    pub fn breaker_state(&self) -> Option<&'static str> {
        self.transport.as_ref().and_then(|t| t.breaker_state())
    }

    /// Limits and sender.
    pub fn config(&self) -> &MessageConfig {
        &self.config
    }

    /// The pool the outbox lives in.
    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// The notifier the worker waits on.
    pub fn wake_handle(&self) -> Arc<Notify> {
        Arc::clone(&self.wake)
    }

    /// The id message `row_id` is sent with, every attempt.
    pub fn message_id(&self, row_id: i64) -> String {
        format!("msg-{row_id}")
    }

    /// Queue one message for `to`: the one path that writes `message_outbox`.
    /// Returns the row id. `origin` says who asked (`cli`, or
    /// `plugin:<machine name>`) and is kept on the row.
    ///
    /// Every check runs before anything is written, and the two caps are counted
    /// and the row inserted under one lock per site, so concurrent callers
    /// cannot get past a cap together.
    ///
    /// # Errors
    ///
    /// A [`MessageError`] naming why nothing was queued.
    pub async fn queue(
        &self,
        tenant: Uuid,
        to: &str,
        body: &str,
        origin: &str,
    ) -> Result<i64, MessageError> {
        if self.transport.is_none() {
            return Err(MessageError::NoProvider);
        }
        let recipient = telephone_e164(to).ok_or(MessageError::InvalidRecipient)?;
        check_body(body)?;
        let storage = |e: sqlx::Error| MessageError::Storage(e.to_string());

        let mut tx = self.pool.begin().await.map_err(storage)?;
        // One queue write per site at a time, until commit; with both caps
        // off there is nothing to serialise.
        if self.config.daily_limit > 0 || self.config.recipient_hourly_limit > 0 {
            sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
                .bind(format!("message_outbox:{tenant}"))
                .execute(&mut *tx)
                .await
                .map_err(storage)?;
        }
        if self.config.daily_limit > 0 {
            let today: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM (SELECT 1 FROM message_outbox
                 WHERE tenant_id = $1 AND created_at > now() - interval '24 hours'
                 LIMIT $2) c",
            )
            .bind(tenant)
            .bind(self.config.daily_limit)
            .fetch_one(&mut *tx)
            .await
            .map_err(storage)?;
            if today >= self.config.daily_limit {
                warn!(
                    origin,
                    limit = self.config.daily_limit,
                    "message refused: the daily limit is reached"
                );
                return Err(MessageError::DailyLimit(self.config.daily_limit));
            }
        }
        if self.config.recipient_hourly_limit > 0 {
            let recent: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM (SELECT 1 FROM message_outbox
                 WHERE tenant_id = $1 AND recipient = $2
                   AND created_at > now() - interval '1 hour'
                 LIMIT $3) c",
            )
            .bind(tenant)
            .bind(&recipient)
            .bind(self.config.recipient_hourly_limit)
            .fetch_one(&mut *tx)
            .await
            .map_err(storage)?;
            if recent >= self.config.recipient_hourly_limit {
                warn!(
                    origin,
                    limit = self.config.recipient_hourly_limit,
                    "message refused: the recipient's hourly limit is reached"
                );
                return Err(MessageError::RecipientLimit(
                    self.config.recipient_hourly_limit,
                ));
            }
        }
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO message_outbox (tenant_id, recipient, body, sender, origin, max_attempts)
             VALUES ($1, $2, $3, $4, $5, $6)
             RETURNING id",
        )
        .bind(tenant)
        .bind(&recipient)
        .bind(body)
        .bind(&self.config.sender)
        .bind(origin)
        .bind(self.config.max_attempts)
        .fetch_one(&mut *tx)
        .await
        .map_err(storage)?;
        tx.commit().await.map_err(storage)?;
        self.wake.notify_one();
        Ok(id)
    }
}

/// The rules for a body: text, not empty, at most 1600 characters, with no
/// control character other than a line break or tab.
fn check_body(body: &str) -> Result<(), MessageError> {
    if body.trim().is_empty() {
        return Err(MessageError::InvalidBody("the message is empty".into()));
    }
    if body.chars().count() > MESSAGE_BODY_MAX_CHARS {
        return Err(MessageError::InvalidBody(format!(
            "the message is longer than {MESSAGE_BODY_MAX_CHARS} characters"
        )));
    }
    if body
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        return Err(MessageError::InvalidBody(
            "the message has a control character".into(),
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// The worker
// ---------------------------------------------------------------------------

/// A claimed row.
#[derive(Debug, FromRow)]
struct Claimed {
    id: i64,
    recipient: String,
    body: Option<String>,
    sender: Option<String>,
    attempts: i32,
    max_attempts: i32,
}

/// One message worker.
pub struct MessageWorker {
    pool: PgPool,
    transport: Option<Arc<dyn MessageTransport>>,
    name: String,
    scope: DrainScope,
}

impl MessageWorker {
    /// A worker for `service`'s outbox.
    pub fn new(service: &MessageService, scope: DrainScope) -> Self {
        let host = hostname::get()
            .ok()
            .and_then(|h| h.into_string().ok())
            .unwrap_or_else(|| "host".to_string());
        Self {
            pool: service.pool.clone(),
            transport: service.transport.clone(),
            name: format!("{host}:{}:{}", std::process::id(), Uuid::now_v7().simple()),
            scope,
        }
    }

    /// Run until `token` is cancelled: claim and send, then wait for a wake or
    /// the poll interval. On cancellation the message in flight finishes and
    /// every other claimed message is put back unsent.
    pub async fn run(self, token: CancellationToken, wake: Arc<Notify>) {
        info!(worker = %self.name, "message worker started");
        while !token.is_cancelled() {
            let claimed = match self.run_once(Some(&token)).await {
                Ok(stats) => stats.claimed(),
                Err(e) => {
                    warn!(worker = %self.name, error = %e, "message worker pass failed");
                    0
                }
            };
            if claimed == 0 {
                tokio::select! {
                    () = wake.notified() => {}
                    () = tokio::time::sleep(Duration::from_secs(POLL_SECS)) => {}
                    () = token.cancelled() => {}
                }
            }
        }
        info!(worker = %self.name, "message worker stopped");
    }

    /// Claim and process until nothing is due.
    ///
    /// # Errors
    ///
    /// When the database fails.
    pub async fn drain(&self) -> Result<DrainStats> {
        let mut total = DrainStats::default();
        loop {
            let stats = self.run_once(None).await?;
            let claimed = stats.claimed();
            total.sent += stats.sent;
            total.retried += stats.retried;
            total.failed += stats.failed;
            total.released += stats.released;
            if claimed == 0 {
                return Ok(total);
            }
        }
    }

    /// Claim one batch and process it. With `stop`, a cancellation between
    /// messages puts the rest back unsent; so does reaching half the claim's
    /// lease.
    ///
    /// # Errors
    ///
    /// When the claim fails. A failure while recording one message's outcome is
    /// logged; its lease brings it back.
    pub async fn run_once(&self, stop: Option<&CancellationToken>) -> Result<DrainStats> {
        let mut stats = DrainStats::default();
        // Nothing is claimed without a provider: queued messages wait for one.
        let Some(transport) = self.transport.clone() else {
            return Ok(stats);
        };
        let claimed_at = Instant::now();
        let send_window = Duration::from_secs(CLAIM_LEASE_SECS as u64 / 2);
        let batch = self.claim().await?;
        let mut rest = batch.into_iter();
        while let Some(row) = rest.next() {
            if stop.is_some_and(CancellationToken::is_cancelled)
                || claimed_at.elapsed() >= send_window
            {
                let mut ids = vec![row.id];
                ids.extend(rest.map(|r| r.id));
                stats.released += self.release(&ids).await;
                break;
            }
            let id = row.id;
            match self.process(&transport, row).await {
                Ok(outcome) => {
                    stats.sent += outcome.sent;
                    stats.retried += outcome.retried;
                    stats.failed += outcome.failed;
                }
                Err(e) => {
                    warn!(worker = %self.name, id, error = %e, "failed to record a message outcome");
                    // The row is claimed: count it so a drain moves on.
                    stats.released += 1;
                }
            }
        }
        Ok(stats)
    }

    /// Claim due rows for this scope, skipping rows another worker holds.
    async fn claim(&self) -> Result<Vec<Claimed>> {
        if crate::background_fair::hosted() && self.scope == DrainScope::All {
            let mut rows = self.claim_fair().await?;
            rows.sort_by_key(|r| r.id);
            return Ok(rows);
        }
        let (tenant, recipients) = match &self.scope {
            DrainScope::All => (None, None),
            DrainScope::Tenant(t) => (Some(*t), None),
            DrainScope::Recipients(r) => (None, Some(r.clone())),
        };
        let mut rows: Vec<Claimed> = sqlx::query_as(
            r#"
            WITH due AS (
                SELECT id FROM message_outbox
                WHERE next_attempt_at <= now()
                  AND (status = 'queued' OR (status = 'sending' AND locked_until <= now()))
                  AND ($1::uuid IS NULL OR tenant_id = $1)
                  AND ($2::text[] IS NULL OR recipient = ANY($2))
                ORDER BY next_attempt_at, id
                LIMIT $3
                FOR UPDATE SKIP LOCKED
            )
            UPDATE message_outbox m
            SET status = 'sending',
                attempts = m.attempts + 1,
                locked_until = now() + make_interval(secs => $4),
                locked_by = $5
            FROM due
            WHERE m.id = due.id
            RETURNING m.id, m.recipient, m.body, m.sender, m.attempts, m.max_attempts
            "#,
        )
        .bind(tenant)
        .bind(recipients)
        .bind(BATCH)
        .bind(CLAIM_LEASE_SECS as f64)
        .bind(&self.name)
        .fetch_all(&self.pool)
        .await
        .context("failed to claim messages")?;
        // RETURNING keeps no order; send in the order the claim chose.
        rows.sort_by_key(|r| r.id);
        Ok(rows)
    }

    /// [`Self::claim`] for a `host` mode install draining every site: sites
    /// with due messages take turns, at most [`crate::background_fair::site_cap`]
    /// rows of one while another has some, and a second claim fills what the
    /// sites visited could not.
    async fn claim_fair(&self) -> Result<Vec<Claimed>> {
        let run = |(ring, cap): (i64, i64), total: usize| {
            sqlx::query_as::<_, Claimed>(MESSAGE_CLAIM_FAIR_SQL)
                .bind("message")
                .bind(ring)
                .bind(cap)
                .bind(total as i64)
                .bind(CLAIM_LEASE_SECS as f64)
                .bind(&self.name)
                .fetch_all(&self.pool)
        };
        let limit = BATCH as usize;
        let mut rows = run(crate::background_fair::shares(limit), limit)
            .await
            .context("failed to claim messages")?;
        if let Some((rest, fill)) = crate::background_fair::plan_refill(limit, rows.len()) {
            match run(fill, rest).await {
                Ok(more) => rows.extend(more),
                Err(e) => crate::background_fair::refill_failed("message", &e),
            }
        }
        Ok(rows)
    }

    /// Put claimed rows back to `queued` without counting the attempt.
    async fn release(&self, ids: &[i64]) -> u64 {
        let result = sqlx::query(
            "UPDATE message_outbox
             SET status = 'queued', attempts = greatest(attempts - 1, 0),
                 locked_until = NULL, locked_by = NULL
             WHERE id = ANY($1) AND locked_by = $2 AND status = 'sending'",
        )
        .bind(ids)
        .bind(&self.name)
        .execute(&self.pool)
        .await;
        match result {
            Ok(r) => r.rows_affected(),
            Err(e) => {
                warn!(worker = %self.name, error = %e, "failed to put claimed messages back; their lease will");
                0
            }
        }
    }

    /// Send one claimed row and record what happened.
    async fn process(
        &self,
        transport: &Arc<dyn MessageTransport>,
        row: Claimed,
    ) -> Result<DrainStats> {
        let mut stats = DrainStats::default();

        // A message whose workers keep dying (the lease expired with the attempt
        // still counted) is not tried forever.
        if row.attempts > row.max_attempts {
            self.finish(
                row.id,
                "failed: the claim expired on every attempt; no worker finished sending it",
            )
            .await?;
            stats.failed = 1;
            return Ok(stats);
        }
        let Some(body) = row.body.clone() else {
            self.finish(row.id, "failed: the body was cleared before it was sent")
                .await?;
            stats.failed = 1;
            return Ok(stats);
        };
        let message = OutgoingMessage {
            message_id: format!("msg-{}", row.id),
            to: row.recipient.clone(),
            body,
            sender: row.sender.clone(),
        };

        match transport.deliver(&message).await {
            Ok(delivered) => {
                let done = sqlx::query(
                    "UPDATE message_outbox
                     SET status = 'sent', sent_at = now(), finished_at = now(),
                         locked_until = NULL, last_error = NULL,
                         sent_via = $3, provider_reference = $4
                     WHERE id = $1 AND locked_by = $2 AND status = 'sending'",
                )
                .bind(row.id)
                .bind(&self.name)
                .bind(&delivered.provider)
                .bind(&delivered.reference)
                .execute(&self.pool)
                .await
                .context("failed to mark a message sent")?;
                if done.rows_affected() == 0 {
                    warn!(
                        id = row.id,
                        "message sent, but the row was no longer this worker's to mark: its claim passed on"
                    );
                }
                debug!(id = row.id, "message sent");
                stats.sent = 1;
            }
            Err(e) if e.permanent || row.attempts >= row.max_attempts => {
                let reason = if e.permanent {
                    format!("failed: {}", e.message)
                } else {
                    format!("failed after {} attempts: {}", row.attempts, e.message)
                };
                self.finish(row.id, &reason).await?;
                warn!(
                    id = row.id,
                    attempts = row.attempts,
                    "message failed for good"
                );
                stats.failed = 1;
            }
            Err(e) => {
                let delay = backoff_secs(row.attempts);
                sqlx::query(
                    "UPDATE message_outbox
                     SET status = 'queued', next_attempt_at = now() + make_interval(secs => $3),
                         last_error = $4, locked_until = NULL, locked_by = NULL
                     WHERE id = $1 AND locked_by = $2 AND status = 'sending'",
                )
                .bind(row.id)
                .bind(&self.name)
                .bind(delay as f64)
                .bind(format!(
                    "attempt {} of {}: {}",
                    row.attempts, row.max_attempts, e.message
                ))
                .execute(&self.pool)
                .await
                .context("failed to reschedule a message")?;
                info!(
                    id = row.id,
                    attempts = row.attempts,
                    delay_secs = delay,
                    "message send failed; retrying later"
                );
                stats.retried = 1;
            }
        }
        Ok(stats)
    }

    /// Mark a row failed, with the reason.
    async fn finish(&self, id: i64, reason: &str) -> Result<()> {
        sqlx::query(
            "UPDATE message_outbox
             SET status = 'failed', finished_at = now(), last_error = $3, locked_until = NULL
             WHERE id = $1 AND locked_by = $2 AND status = 'sending'",
        )
        .bind(id)
        .bind(&self.name)
        .bind(reason)
        .execute(&self.pool)
        .await
        .context("failed to mark a message failed")?;
        Ok(())
    }
}

/// Start the site's message worker.
pub fn spawn_worker(
    service: &Arc<MessageService>,
    token: &CancellationToken,
) -> tokio::task::JoinHandle<()> {
    let worker = MessageWorker::new(service, DrainScope::All);
    let token = token.clone();
    let wake = service.wake_handle();
    tokio::spawn(async move { worker.run(token, wake).await })
}

/// Retention: clear the bodies of finished messages older than seven days, and
/// delete finished messages older than ninety, at most `batch` rows of each per
/// call. Returns `(cleared, deleted)`.
///
/// # Errors
///
/// When the database fails.
pub async fn purge(pool: &PgPool, batch: i64) -> Result<(u64, u64)> {
    let cleared = sqlx::query(
        "UPDATE message_outbox
         SET body = NULL, body_purged_at = now()
         WHERE id IN (
             SELECT id FROM message_outbox
             WHERE finished_at < now() - make_interval(days => $1)
               AND body_purged_at IS NULL
             LIMIT $2)",
    )
    .bind(BODY_RETENTION_DAYS)
    .bind(batch)
    .execute(pool)
    .await
    .context("failed to clear old message bodies")?
    .rows_affected();
    let deleted = sqlx::query(
        "DELETE FROM message_outbox
         WHERE id IN (
             SELECT id FROM message_outbox
             WHERE finished_at < now() - make_interval(days => $1)
             LIMIT $2)",
    )
    .bind(LOG_RETENTION_DAYS)
    .bind(batch)
    .execute(pool)
    .await
    .context("failed to delete old messages")?
    .rows_affected();
    Ok((cleared, deleted))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn message() -> OutgoingMessage {
        OutgoingMessage {
            message_id: "msg-1".into(),
            to: "+447700900123".into(),
            body: "Hello".into(),
            sender: Some("Blog".into()),
        }
    }

    /// A provider that answers from a script and counts calls.
    struct Scripted {
        name: &'static str,
        answer: Result<Delivered, TransportError>,
        calls: Mutex<u32>,
    }

    impl Scripted {
        fn new(name: &'static str, answer: Result<Delivered, TransportError>) -> Arc<Self> {
            Arc::new(Self {
                name,
                answer,
                calls: Mutex::new(0),
            })
        }
        fn ok(name: &'static str) -> Arc<Self> {
            Self::new(
                name,
                Ok(Delivered {
                    provider: name.into(),
                    reference: None,
                }),
            )
        }
        fn calls(&self) -> u32 {
            *self.calls.lock().unwrap()
        }
    }

    #[async_trait]
    impl MessageTransport for Scripted {
        async fn deliver(&self, _: &OutgoingMessage) -> Result<Delivered, TransportError> {
            *self.calls.lock().unwrap() += 1;
            self.answer.clone()
        }
        fn sender_name(&self) -> String {
            self.name.to_string()
        }
    }

    fn chain(parts: &[&Arc<Scripted>]) -> ChainMessageTransport {
        ChainMessageTransport::new(
            parts
                .iter()
                .map(|p| Arc::clone(p) as Arc<dyn MessageTransport>)
                .collect(),
        )
    }

    #[test]
    fn the_request_carries_every_field() {
        let r = slot_request(&message());
        assert_eq!(r.v, 1);
        let json = serde_json::to_value(&r).unwrap();
        for k in ["v", "message_id", "to", "body", "sender"] {
            assert!(json.get(k).is_some(), "{k}");
        }
    }

    #[test]
    fn answers_parse_and_unknown_results_are_errors() {
        assert_eq!(
            parse_response(r#"{"result":"accepted"}"#).unwrap(),
            MessageSendResponse::Accepted {
                reference: None,
                message: None
            }
        );
        assert_eq!(
            parse_response(r#"{"result":"accepted","reference":"SM1"}"#).unwrap(),
            MessageSendResponse::Accepted {
                reference: Some("SM1".into()),
                message: None
            }
        );
        assert!(parse_response(r#"{"result":"temporary","message":"m"}"#).is_ok());
        assert!(parse_response(r#"{"result":"maybe"}"#).is_err());
        assert!(parse_response("not json").is_err());
    }

    #[test]
    fn bodies_are_checked() {
        assert!(check_body("Hello\nthere").is_ok());
        assert!(check_body(&"é".repeat(1600)).is_ok());
        assert!(check_body("").is_err());
        assert!(check_body(" \n ").is_err());
        assert!(check_body(&"x".repeat(1601)).is_err());
        assert!(check_body("a\u{0}b").is_err());
        assert!(check_body("a\u{1b}[31mb").is_err());
    }

    #[test]
    fn each_refusal_has_its_own_code() {
        use MessageError::*;
        let codes = [
            NoProvider.code(),
            InvalidRecipient.code(),
            InvalidBody(String::new()).code(),
            DailyLimit(1).code(),
            RecipientLimit(1).code(),
            Storage(String::new()).code(),
        ];
        let mut sorted = codes.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), codes.len());
    }

    #[tokio::test]
    async fn the_built_in_provider_refuses_and_never_ends_a_chain() {
        let e = BuiltinMessageTransport
            .deliver(&message())
            .await
            .unwrap_err();
        assert!(e.message.contains("no message provider configured"));
        let b = Scripted::ok("plugin:b");
        let d = chain(&[&Scripted::new("a", Err(e.clone())), &b])
            .deliver(&message())
            .await
            .unwrap();
        assert_eq!(d.provider, "plugin:b");
    }

    #[tokio::test]
    async fn a_certain_refusal_falls_over_and_the_acceptor_is_recorded() {
        let a = Scripted::new(
            "plugin:a",
            Err(TransportError::temporary_not_accepted("503")),
        );
        let b = Scripted::ok("plugin:b");
        let d = chain(&[&a, &b]).deliver(&message()).await.unwrap();
        assert_eq!(d.provider, "plugin:b");
        assert_eq!((a.calls(), b.calls()), (1, 1));
    }

    #[tokio::test]
    async fn an_ambiguous_failure_does_not_fall_over() {
        let a = Scripted::new("plugin:a", Err(TransportError::temporary("timed out")));
        let b = Scripted::ok("plugin:b");
        let e = chain(&[&a, &b]).deliver(&message()).await.unwrap_err();
        assert!(!e.permanent);
        assert_eq!((a.calls(), b.calls()), (1, 0), "never sent twice");
    }

    #[tokio::test]
    async fn a_permanent_failure_stops_the_chain() {
        let a = Scripted::new("plugin:a", Err(TransportError::permanent("bad number")));
        let b = Scripted::ok("plugin:b");
        let e = chain(&[&a, &b]).deliver(&message()).await.unwrap_err();
        assert!(e.permanent);
        assert_eq!(b.calls(), 0);
    }

    #[tokio::test]
    async fn a_chain_past_its_budget_does_not_start_another_provider() {
        let a = Scripted::new(
            "plugin:a",
            Err(TransportError::temporary_not_accepted("503")),
        );
        let b = Scripted::ok("plugin:b");
        let chain = chain(&[&a, &b]).with_budget(Duration::ZERO);
        let e = chain.deliver(&message()).await.unwrap_err();
        assert!(!e.permanent && !e.not_accepted, "{e}");
        assert_eq!((a.calls(), b.calls()), (1, 0));
    }

    #[tokio::test]
    async fn every_provider_refusing_is_one_temporary_failure_naming_each() {
        let a = Scripted::new(
            "plugin:a",
            Err(TransportError::temporary_not_accepted("503")),
        );
        let b = Scripted::new(
            "plugin:b",
            Err(TransportError::temporary_not_accepted("down")),
        );
        let e = chain(&[&a, &b]).deliver(&message()).await.unwrap_err();
        assert!(!e.permanent);
        assert!(
            e.message.contains("plugin:a") && e.message.contains("plugin:b"),
            "{e}"
        );
    }
}
