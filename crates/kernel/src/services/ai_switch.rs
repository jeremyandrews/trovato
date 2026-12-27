//! Operator, network and site restrictions shared by AI callers.
//!
//! Three settings decide, in this order: the server's `TROVATO_AI`, the
//! network's switch, and, for a hosted site, the site's own. A site can turn
//! off for itself what the network allows, and cannot turn on what the network
//! turned off. A standalone site and the network host have the first two only.
//! Which site is asked about is the current scope's
//! ([`crate::tenant_scope::write_tenant`]), and every cache here is keyed by it.
use std::collections::{BTreeSet, HashMap, HashSet};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;

use crate::models::SiteConfig;

/// The message delivered to a person when a switch refuses work.
pub const DISABLED_MESSAGE: &str = "AI is turned off on this site.";

pub(crate) const UNAVAILABLE_REASON: &str = "AI switch settings unavailable";

/// Independently switchable AI features.
#[derive(
    Clone,
    Copy,
    Debug,
    Eq,
    PartialEq,
    Hash,
    Ord,
    PartialOrd,
    Serialize,
    Deserialize,
    clap::ValueEnum,
)]
#[serde(rename_all = "snake_case")]
#[value(rename_all = "snake_case")]
pub enum AiFeature {
    /// Visitor chat.
    VisitorChat,
    /// Configuration Assistant.
    Assistant,
    /// Generated content, including plugin chat.
    Generation,
    /// Search, sentiment and embeddings.
    Search,
    /// MCP sessions and tools.
    ExternalAgents,
}

impl AiFeature {
    /// Every feature reported in status and metrics.
    pub const ALL: [Self; 5] = [
        Self::VisitorChat,
        Self::Assistant,
        Self::Generation,
        Self::Search,
        Self::ExternalAgents,
    ];

    /// The name the command line, `TROVATO_AI` and the admin page use.
    pub const fn name(self) -> &'static str {
        match self {
            Self::VisitorChat => "visitor_chat",
            Self::Assistant => "assistant",
            Self::Generation => "generation",
            Self::Search => "search",
            Self::ExternalAgents => "external_agents",
        }
    }

    /// The feature named `name`, as [`Self::name`] spells it.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|f| f.name() == name)
    }

    /// What the admin page and banner call the feature (English source text).
    pub const fn label(self) -> &'static str {
        match self {
            Self::VisitorChat => "Visitor chat",
            Self::Assistant => "Assistant",
            Self::Generation => "Writing and generation",
            Self::Search => "AI search",
            Self::ExternalAgents => "External agents",
        }
    }

    /// One plain sentence on what turning the feature off stops.
    pub const fn description(self) -> &'static str {
        match self {
            Self::VisitorChat => "The chat box visitors use to ask the site questions.",
            Self::Assistant => {
                "The assistant that helps editors configure the site, and its link on item pages."
            }
            Self::Generation => {
                "The AI Assist buttons on editing forms, generated field values, and text plugins ask AI to write."
            }
            Self::Search => {
                "Query expansion, result summaries, semantic search and the embeddings behind them. Keyword search keeps working."
            }
            Self::ExternalAgents => "AI agents that connect from outside through the MCP server.",
        }
    }
}

/// One restriction in force, as the admin banner and switch page show it.
#[derive(Debug, Clone, Serialize)]
pub struct OffNotice {
    /// Where the restriction is set.
    pub level: AiLevel,
    /// The features it covers; empty when it covers all AI.
    pub features: Vec<AiFeature>,
    /// Who set it: a person, the command line, a config import, or
    /// `TROVATO_AI` for the operator setting.
    pub changed_by: String,
    /// Epoch seconds it was set: for the operator setting, when this process
    /// started.
    pub changed_at: i64,
    /// The reason given.
    pub reason: String,
}

/// The stored settings that decide for one site.
#[derive(Debug, Clone)]
pub(crate) struct SitePolicy {
    /// The network's switch, which stands above a hosted site's own. `None` on
    /// a standalone site and on the network host, whose own switch it is.
    pub(crate) network: Option<SwitchConfig>,
    /// The switch the current site's administrators change.
    pub(crate) own: SwitchConfig,
    /// Whether AI has anything to call here. A hosted site without an enabled
    /// provider of its own has no AI, so its AI controls are not offered.
    /// Elsewhere it is always `true`: a control is offered as it always was.
    pub(crate) has_provider: bool,
}

impl SitePolicy {
    /// The policy of a standalone site or the network, whose own switch is
    /// `own`.
    pub(crate) fn alone(own: SwitchConfig) -> Self {
        Self {
            network: None,
            own,
            has_provider: true,
        }
    }

    /// The policy of the current site from the rows read for it: the network's
    /// switch, and, on a hosted site, the site's own switch and providers.
    /// `None` when a switch does not parse, which refuses everything. A
    /// provider row that does not parse is a site with no provider.
    pub(crate) fn from_rows(
        hosted: bool,
        network: Option<&serde_json::Value>,
        own: Option<&serde_json::Value>,
        providers: Option<&serde_json::Value>,
    ) -> Option<Self> {
        let parse = |value: Option<&serde_json::Value>| match value {
            None => Some(SwitchConfig::default()),
            Some(value) => serde_json::from_value(value.clone()).ok(),
        };
        let network = parse(network)?;
        if !hosted {
            return Some(Self::alone(network));
        }
        Some(Self {
            network: Some(network),
            own: parse(own)?,
            has_provider: providers.is_some_and(has_enabled_provider),
        })
    }

    /// The policy from the settings a page has read for the current site
    /// ([`SiteConfig::all_shown_here`]), `None` for settings that could not be
    /// read: a failed read refuses every AI feature, where an absent row would
    /// allow them all.
    pub(crate) fn from_shown(
        shown: Option<&std::collections::HashMap<String, serde_json::Value>>,
    ) -> Option<Self> {
        let shown = shown?;
        let hosted = crate::tenant_scope::job_tenant().is_some();
        let network = if hosted {
            crate::models::site_config::NETWORK_AI_SWITCH_KEY
        } else {
            "ai_switch"
        };
        Self::from_rows(
            hosted,
            shown.get(network),
            shown.get("ai_switch"),
            shown.get("ai_providers"),
        )
    }

    /// Whether the network's switch covers `feature`, or all AI for `None`:
    /// nothing a hosted site's administrator does can change what it covers.
    pub(crate) fn network_covers(&self, feature: Option<AiFeature>) -> bool {
        self.network
            .as_ref()
            .is_some_and(|network| network.covers(feature))
    }

    /// Whether a control for `feature` has a provider behind it. Agents that
    /// connect from outside bring their own model.
    pub(crate) fn can_serve(&self, feature: AiFeature) -> bool {
        self.has_provider || feature == AiFeature::ExternalAgents
    }

    /// Read the current site's rows, in one statement.
    async fn read<'e>(db: impl sqlx::PgExecutor<'e>) -> Result<Self> {
        let default = crate::models::tenant::DEFAULT_TENANT_ID;
        let site = crate::tenant_scope::write_tenant();
        let rows: Vec<(uuid::Uuid, String, serde_json::Value)> = sqlx::query_as(
            "SELECT tenant_id, key, value FROM site_config \
             WHERE (key = 'ai_switch' AND tenant_id IN ($1, $2)) \
             OR (key = 'ai_providers' AND tenant_id = $2 AND $1 <> $2)",
        )
        .bind(default)
        .bind(site)
        .fetch_all(db)
        .await
        .context("failed to read the AI switch")?;
        let row = |tenant: uuid::Uuid, key: &str| {
            rows.iter()
                .find(|(t, k, _)| *t == tenant && k == key)
                .map(|(_, _, value)| value)
        };
        Self::from_rows(
            site != default,
            row(default, "ai_switch"),
            row(site, "ai_switch"),
            row(site, "ai_providers"),
        )
        .context("the stored AI switch is not one this server can read")
    }
}

/// Whether a stored `ai_providers` value holds an enabled provider.
fn has_enabled_provider(value: &serde_json::Value) -> bool {
    serde_json::from_value::<Vec<super::ai_provider::AiProviderConfig>>(value.clone())
        .is_ok_and(|providers| providers.iter().any(|p| p.enabled))
}

/// Which restriction refused a call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiLevel {
    /// Startup environment.
    Operator,
    /// The network's switch, for a hosted site.
    Network,
    /// Site emergency setting.
    Emergency,
    /// Per feature site setting.
    Feature,
}

/// A policy refusal before a provider is contacted.
#[derive(Debug, Clone, thiserror::Error, Serialize, Deserialize)]
#[error("AI is turned off on this site.")]
pub struct AiDisabled {
    #[serde(skip)]
    pub(crate) unavailable: bool,
    /// Restriction that took precedence.
    pub level: AiLevel,
    /// The feature requested, absent for connectivity and generic HTTP.
    pub feature: Option<AiFeature>,
    /// Unix time the restriction was established.
    pub since: i64,
    /// Operator supplied explanation.
    pub reason: String,
}

impl axum::response::IntoResponse for AiDisabled {
    fn into_response(self) -> axum::response::Response {
        (
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            axum::Extension(self),
            DISABLED_MESSAGE,
        )
            .into_response()
    }
}

impl AiDisabled {
    /// The refusal used when the site setting cannot be read: fail closed.
    pub(crate) fn unavailable(feature: Option<AiFeature>) -> Self {
        Self {
            unavailable: true,
            level: AiLevel::Emergency,
            feature,
            since: 0,
            reason: UNAVAILABLE_REASON.into(),
        }
    }

    /// Record at most one warning per call type and feature per minute.
    pub(crate) fn warn(&self, call: &'static str) {
        type WarningTimes = HashMap<(&'static str, Option<AiFeature>), Instant>;
        static WARNINGS: std::sync::LazyLock<Mutex<WarningTimes>> =
            std::sync::LazyLock::new(Default::default);
        let mut warnings = WARNINGS.lock();
        let now = Instant::now();
        let key = (call, self.feature);
        if warnings
            .get(&key)
            .is_none_or(|at| now.duration_since(*at) >= Duration::from_secs(60))
        {
            warnings.insert(key, now);
            tracing::warn!(call,feature=?self.feature,level=?self.level,"AI is turned off on this site.");
        }
    }
}

/// Who set one restriction, when, and why.
#[derive(Default, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChangeMeta {
    /// Person or process that set it.
    pub changed_by: String,
    /// Epoch seconds it was set.
    pub changed_at: i64,
    /// Reason given.
    pub reason: String,
}

/// Durable site restrictions and their audit metadata.
#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SwitchConfig {
    /// Stop all AI interfaces.
    pub emergency_off: bool,
    /// Features explicitly disabled.
    pub features_off: BTreeSet<AiFeature>,
    /// Person making the last change.
    pub changed_by: String,
    /// Epoch seconds of the last change.
    pub changed_at: i64,
    /// Reason for the last change.
    pub reason: String,
    /// Who turned all AI off, when and why, while it is off. A row written
    /// before this was recorded has none; the last change stands in.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub emergency_set: Option<ChangeMeta>,
    /// Who turned each disabled feature off, when and why. A feature missing
    /// here falls back to the last change.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub features_set: std::collections::BTreeMap<AiFeature, ChangeMeta>,
}

impl SwitchConfig {
    /// Whether this setting turns `feature` off, or all AI for `None`.
    fn covers(&self, feature: Option<AiFeature>) -> bool {
        self.emergency_off || feature.is_some_and(|f| self.features_off.contains(&f))
    }

    /// The last change, standing in for a restriction with no record of its own.
    fn last_change(&self) -> ChangeMeta {
        ChangeMeta {
            changed_by: self.changed_by.clone(),
            changed_at: self.changed_at,
            reason: self.reason.clone(),
        }
    }

    /// Who turned all AI off, when and why.
    pub fn emergency_meta(&self) -> ChangeMeta {
        self.emergency_set
            .clone()
            .unwrap_or_else(|| self.last_change())
    }

    /// Who turned `feature` off, when and why.
    pub fn feature_meta(&self, feature: AiFeature) -> ChangeMeta {
        self.features_set
            .get(&feature)
            .cloned()
            .unwrap_or_else(|| self.last_change())
    }

    /// Record `now` against each restriction this change turned on, keep the
    /// record of each that stayed on (taken from `before`, so a row written
    /// before records were kept freezes its last change now), and drop the
    /// record of each that turned off.
    fn carry_meta(&mut self, before: &SwitchConfig, now: &ChangeMeta) {
        self.emergency_set = self.emergency_off.then(|| {
            if before.emergency_off {
                before.emergency_meta()
            } else {
                now.clone()
            }
        });
        self.features_set = self
            .features_off
            .iter()
            .map(|&feature| {
                let meta = if before.features_off.contains(&feature) {
                    before.feature_meta(feature)
                } else {
                    now.clone()
                };
                (feature, meta)
            })
            .collect();
    }
}

/// Effective restrictions from one snapshot of site policy.
#[derive(Debug, Serialize)]
pub struct SwitchStatus {
    /// Sitewide state: on, partial, off, or unknown when the site setting cannot be read.
    pub state: &'static str,
    /// Effective policy for each feature.
    pub features: std::collections::BTreeMap<AiFeature, FeatureStatus>,
}

/// A feature's effective state and the restriction responsible for it.
#[derive(Debug, Serialize)]
pub struct FeatureStatus {
    /// Whether a caller can use the feature.
    pub allowed: bool,
    /// Details of the effective restriction.
    pub refusal: Option<AiDisabled>,
}

static REVISION: std::sync::LazyLock<tokio::sync::watch::Sender<u64>> =
    std::sync::LazyLock::new(|| tokio::sync::watch::channel(0).0);

/// Notify ongoing plugin HTTP operations before they follow another redirect.
pub(crate) fn changes() -> tokio::sync::watch::Receiver<u64> {
    REVISION.subscribe()
}

/// Discard cached restrictions on local and replicated site configuration changes.
pub(crate) fn invalidate() {
    REVISION.send_modify(|current| *current = current.wrapping_add(1));
}

/// Values read from `site_config`, one for each site by its tenant, each valid
/// until its revision changes or it ages out. One site's is never another's.
type Cached<T> = std::sync::LazyLock<Mutex<HashMap<uuid::Uuid, (u64, Instant, T)>>>;

/// How long a cached read stands in for a change notification that never arrived.
const REFRESH: Duration = Duration::from_secs(1);

/// The restrictions last read by any switch in this process, by site. Every
/// switch reads the same rows, so sharing the read keeps one query per second
/// per site and process however many services and streams are checking.
static SITE: Cached<SitePolicy> = std::sync::LazyLock::new(Default::default);

/// Provider hosts last read, by site, kept when a later read fails so generic
/// HTTP can still tell a provider from any other destination while the database
/// is away.
static PROVIDER_HOSTS: Cached<std::sync::Arc<HashSet<String>>> =
    std::sync::LazyLock::new(Default::default);

static SITE_READS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How many times this process has read the switch row from the database, so
/// a test can show that frequent checks are answered from the cache.
#[doc(hidden)]
pub fn site_reads() -> u64 {
    SITE_READS.load(std::sync::atomic::Ordering::Relaxed)
}

fn cached<T: Clone>(cache: &Cached<T>, site: uuid::Uuid, version: u64) -> Option<T> {
    cache
        .lock()
        .get(&site)
        .filter(|(revision, at, _)| *revision == version && at.elapsed() < REFRESH)
        .map(|(_, _, value)| value.clone())
}

/// The `TROVATO_AI` value read once per process.
///
/// # Errors
///
/// Returns an error when the variable is not valid Unicode.
pub(crate) fn operator_setting() -> Result<&'static str> {
    static SETTING: std::sync::OnceLock<std::result::Result<String, String>> =
        std::sync::OnceLock::new();
    SETTING
        .get_or_init(|| match std::env::var("TROVATO_AI") {
            Ok(setting) => Ok(setting),
            Err(std::env::VarError::NotPresent) => Ok("on".into()),
            Err(e) => Err(format!("invalid TROVATO_AI: {e}")),
        })
        .as_deref()
        .map_err(|e| anyhow::anyhow!("{e}"))
}

/// Hosts of the current site's configured providers and of the network's, for
/// fencing generic plugin HTTP: a plugin working for a site must not reach
/// either around the switch.
pub(crate) async fn provider_hosts(db: &PgPool) -> std::sync::Arc<HashSet<String>> {
    let version = *REVISION.borrow();
    let site = crate::tenant_scope::write_tenant();
    if let Some(hosts) = cached(&PROVIDER_HOSTS, site, version) {
        return hosts;
    }
    let read = async {
        let values: Vec<serde_json::Value> = sqlx::query_scalar(
            "SELECT value FROM site_config WHERE key = 'ai_providers' AND tenant_id IN ($1, $2)",
        )
        .bind(site)
        .bind(crate::models::tenant::DEFAULT_TENANT_ID)
        .fetch_all(db)
        .await?;
        let mut providers: Vec<super::ai_provider::AiProviderConfig> = Vec::new();
        for value in values {
            providers.extend(serde_json::from_value::<
                Vec<super::ai_provider::AiProviderConfig>,
            >(value)?);
        }
        anyhow::Ok(
            providers
                .iter()
                .filter_map(|p| url::Url::parse(&p.base_url).ok())
                .filter_map(|u| u.host_str().map(normalize_host))
                .collect::<HashSet<_>>(),
        )
    };
    match read.await {
        Ok(hosts) => {
            let hosts = std::sync::Arc::new(hosts);
            PROVIDER_HOSTS
                .lock()
                .insert(site, (version, Instant::now(), hosts.clone()));
            hosts
        }
        Err(e) => {
            tracing::warn!(error = %e, "could not read AI provider hosts; using the last known set");
            PROVIDER_HOSTS
                .lock()
                .get(&site)
                .map(|(_, _, hosts)| hosts.clone())
                .unwrap_or_default()
        }
    }
}

/// Lowercase a host and drop a trailing root dot, so lookups match however a URL spells it.
pub(crate) fn normalize_host(host: &str) -> String {
    host.trim_end_matches('.').to_ascii_lowercase()
}

#[derive(Debug)]
pub(crate) struct AiSwitch {
    db: PgPool,
    #[cfg(test)]
    pub(crate) fixture: Option<SwitchConfig>,
    operator: SwitchConfig,
}

impl AiSwitch {
    pub(crate) fn new(db: PgPool, value: &str) -> Result<Self> {
        let mut operator = SwitchConfig {
            changed_at: chrono::Utc::now().timestamp(),
            reason: "TROVATO_AI".into(),
            ..Default::default()
        };
        match value {
            "on" => (),
            "off" => operator.emergency_off = true,
            _ => {
                let features = value
                    .strip_prefix("off:")
                    .context("invalid TROVATO_AI: expected on, off, or off:<features>")?;
                for name in features.split(',') {
                    operator.features_off.insert(
                        <AiFeature as clap::ValueEnum>::from_str(name, false)
                            .map_err(|_| anyhow::anyhow!("unknown TROVATO_AI feature {name:?}"))?,
                    );
                }
            }
        }
        Ok(Self {
            db,
            #[cfg(test)]
            fixture: None,
            operator,
        })
    }

    /// A switch honoring the process's `TROVATO_AI`, which startup has already validated.
    pub(crate) fn from_env(db: PgPool) -> Result<Self> {
        Self::new(db, operator_setting()?)
    }

    /// The settings deciding for the current site.
    pub(crate) async fn site(&self) -> Result<SitePolicy> {
        #[cfg(test)]
        if let Some(config) = &self.fixture {
            return Ok(SitePolicy::alone(config.clone()));
        }
        let site = crate::tenant_scope::write_tenant();
        // Read the revision before the row: a change committed during the read
        // bumps it afterwards, so the next check reads again.
        let version = *REVISION.borrow();
        if let Some(policy) = cached(&SITE, site, version) {
            return Ok(policy);
        }
        SITE_READS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let policy = SitePolicy::read(&self.db).await?;
        let mut policies = SITE.lock();
        policies.retain(|_, (_, at, _)| at.elapsed() < REFRESH);
        policies.insert(site, (version, Instant::now(), policy.clone()));
        Ok(policy)
    }

    fn operator_off(&self, feature: Option<AiFeature>) -> bool {
        self.operator.covers(feature)
    }

    fn refusal(&self, feature: Option<AiFeature>, site: Option<&SitePolicy>) -> Option<AiDisabled> {
        let (level, meta) = if self.operator_off(feature) {
            (AiLevel::Operator, self.operator.last_change())
        } else if let Some(policy) = site {
            let site = &policy.own;
            if policy.network_covers(feature) {
                // Who turned it off, when and why is the network's own record.
                (AiLevel::Network, ChangeMeta::default())
            } else if site.emergency_off {
                (AiLevel::Emergency, site.emergency_meta())
            } else {
                let f = feature.filter(|f| site.features_off.contains(f))?;
                (AiLevel::Feature, site.feature_meta(f))
            }
        } else {
            return Some(AiDisabled::unavailable(feature));
        };
        Some(AiDisabled {
            unavailable: false,
            level,
            feature,
            since: meta.changed_at,
            reason: meta.reason,
        })
    }

    /// The effective refusal for `feature`, if any, without logging it.
    pub(crate) async fn peek(&self, feature: Option<AiFeature>) -> Option<AiDisabled> {
        let site = if self.operator_off(feature) {
            None
        } else {
            self.site().await.ok()
        };
        self.refusal(feature, site.as_ref())
    }

    /// Refuse `call` when a restriction covers `feature`, logging the refusal
    /// at most once a minute per call type.
    pub(crate) async fn check(
        &self,
        feature: Option<AiFeature>,
        call: &'static str,
    ) -> Result<(), AiDisabled> {
        match self.peek(feature).await {
            Some(refusal) => {
                refusal.warn(call);
                Err(refusal)
            }
            None => Ok(()),
        }
    }

    pub(crate) async fn status(&self) -> SwitchStatus {
        let site = if self.operator.emergency_off {
            None
        } else {
            self.site().await.ok()
        };
        self.status_of(site.as_ref())
    }

    /// Whether the operator setting covers `feature`, or all AI for `None`.
    pub(crate) fn operator_covers(&self, feature: Option<AiFeature>) -> bool {
        self.operator_off(feature)
    }

    /// The restrictions in force with `site` as the stored settings (`None`
    /// when they could not be read), most sweeping first.
    pub(crate) fn notices(&self, site: Option<&SitePolicy>) -> Vec<OffNotice> {
        let operator = &self.operator;
        let as_notice = |level, features: Vec<AiFeature>, meta: ChangeMeta| OffNotice {
            level,
            features,
            changed_by: meta.changed_by,
            changed_at: meta.changed_at,
            reason: meta.reason,
        };
        let operator_notice = |features| OffNotice {
            changed_by: "TROVATO_AI".into(),
            ..as_notice(AiLevel::Operator, features, operator.last_change())
        };
        if operator.emergency_off {
            return vec![operator_notice(Vec::new())];
        }
        let mut notices = Vec::new();
        if !operator.features_off.is_empty() {
            notices.push(operator_notice(
                operator.features_off.iter().copied().collect(),
            ));
        }
        let Some(policy) = site else {
            notices.push(OffNotice {
                level: AiLevel::Emergency,
                features: Vec::new(),
                changed_by: String::new(),
                changed_at: 0,
                reason: UNAVAILABLE_REASON.into(),
            });
            return notices;
        };
        // What the network turned off, said without its who and why.
        let mut above = operator.features_off.clone();
        if let Some(network) = &policy.network {
            if network.emergency_off {
                notices.push(as_notice(
                    AiLevel::Network,
                    Vec::new(),
                    ChangeMeta::default(),
                ));
                return notices;
            }
            let off: Vec<AiFeature> = network.features_off.difference(&above).copied().collect();
            if !off.is_empty() {
                above.extend(&off);
                notices.push(as_notice(AiLevel::Network, off, ChangeMeta::default()));
            }
        }
        let site = &policy.own;
        if site.emergency_off {
            notices.push(as_notice(
                AiLevel::Emergency,
                Vec::new(),
                site.emergency_meta(),
            ));
        } else {
            // One notice per change: features turned off together share one.
            let mut groups: Vec<(ChangeMeta, Vec<AiFeature>)> = Vec::new();
            for &feature in site.features_off.difference(&above) {
                let meta = site.feature_meta(feature);
                match groups.iter_mut().find(|(m, _)| *m == meta) {
                    Some((_, features)) => features.push(feature),
                    None => groups.push((meta, vec![feature])),
                }
            }
            groups.sort_by_key(|(meta, _)| std::cmp::Reverse(meta.changed_at));
            for (meta, features) in groups {
                notices.push(as_notice(AiLevel::Feature, features, meta));
            }
        }
        notices
    }

    /// [`Self::status`] for stored settings the caller has already read.
    pub(crate) fn status_of(&self, site: Option<&SitePolicy>) -> SwitchStatus {
        let site = if self.operator.emergency_off {
            None
        } else {
            site
        };
        let mut features = std::collections::BTreeMap::new();
        for feature in AiFeature::ALL {
            let refusal = self.refusal(Some(feature), site);
            features.insert(
                feature,
                FeatureStatus {
                    allowed: refusal.is_none(),
                    refusal,
                },
            );
        }
        let state = if site.is_none() && !self.operator.emergency_off {
            "unknown"
        } else if self.refusal(None, site).is_some() {
            "off"
        } else if features.values().any(|f| !f.allowed) {
            "partial"
        } else {
            "on"
        };
        SwitchStatus { state, features }
    }

    pub(crate) async fn update(
        &self,
        off: bool,
        feature: Option<AiFeature>,
        actor: &str,
        reason: &str,
    ) -> Result<()> {
        if !off && self.operator_off(feature) {
            bail!("TROVATO_AI prevents enabling AI");
        }
        if off && reason.trim().is_empty() {
            bail!("turning AI off requires a reason");
        }
        let level = if feature.is_some() {
            "feature"
        } else {
            "emergency"
        };
        let change = serde_json::json!({"level":level,"feature":feature,"off":off});
        let turns_on = (!off).then_some(feature);
        self.write(actor, reason, change, turns_on, move |config| {
            if let Some(feature) = feature {
                if off {
                    config.features_off.insert(feature);
                } else {
                    config.features_off.remove(&feature);
                }
            } else {
                config.emergency_off = off;
            }
        })
        .await
    }

    pub(crate) async fn import(&self, desired: SwitchConfig, actor: &str) -> Result<()> {
        if !desired.emergency_off
            && (self.operator.emergency_off
                || !self.operator.features_off.is_subset(&desired.features_off))
        {
            bail!("TROVATO_AI prevents enabling AI");
        }
        let reason = desired.reason.clone();
        self.write(
            actor,
            &reason,
            serde_json::json!({"level":"site","source":"config import"}),
            None,
            move |config| {
                config.features_off = desired.features_off;
                config.emergency_off = desired.emergency_off;
            },
        )
        .await
    }

    /// Change the current site's own switch and record who did, in one
    /// transaction. `turns_on` is what the change turns back on (`Some(None)`
    /// for all AI), refused when the network turned it off.
    async fn write(
        &self,
        actor: &str,
        reason: &str,
        mut change: serde_json::Value,
        turns_on: Option<Option<AiFeature>>,
        edit: impl FnOnce(&mut SwitchConfig),
    ) -> Result<()> {
        let mut tx = self.db.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtext('trovato.ai_switch'))")
            .execute(&mut *tx)
            .await?;
        let tenant = crate::tenant_scope::write_tenant();
        let policy = SitePolicy::read(&mut *tx).await?;
        if turns_on.is_some_and(|feature| policy.network_covers(feature)) {
            bail!("the network has turned this AI off");
        }
        let before = policy.own;
        let mut config = before.clone();
        edit(&mut config);
        let now = ChangeMeta {
            changed_by: actor.into(),
            changed_at: chrono::Utc::now().timestamp(),
            reason: reason.into(),
        };
        config.carry_meta(&before, &now);
        config.changed_by = now.changed_by;
        config.changed_at = now.changed_at;
        config.reason = now.reason;
        let data = serde_json::to_value(&config)?;
        SiteConfig::set_in(&mut *tx, "ai_switch", data, tenant).await?;
        change["changed_by"] = actor.into();
        change["changed_at"] = config.changed_at.into();
        change["reason"] = reason.into();
        change["emergency_off"] = config.emergency_off.into();
        let features = config
            .features_off
            .iter()
            .filter_map(clap::ValueEnum::to_possible_value)
            .map(|name| name.get_name().to_owned())
            .collect::<Vec<_>>()
            .join(",");
        change["features_off"] = features.into();
        // Names the hosted site it was for; the network's own say nothing, as
        // every change recorded before sites had a switch does.
        if let Some(site) = crate::tenant_scope::job_tenant() {
            change["site"] = site.to_string().into();
        }
        sqlx::query("INSERT INTO system_log (level,log_type,message,context,created) VALUES ('warn','ai_switch','AI switch changed',$1,$2)")
            .bind(change).bind(config.changed_at).execute(&mut *tx).await?;
        tx.commit().await?;
        crate::models::site_config::bump_for_key("ai_switch");
        // Pages cached with an AI control on them must not outlive the change.
        crate::models::site_config::purge_for_key("ai_switch");
        Ok(())
    }
}

/// Recognize a policy refusal that has crossed a service context boundary.
pub(crate) fn is_disabled(error: &anyhow::Error) -> bool {
    error.downcast_ref::<AiDisabled>().is_some()
        || matches!(
            error.downcast_ref::<super::ai_provider::AiCallError>(),
            Some(super::ai_provider::AiCallError::Disabled(_))
        )
}

#[cfg(test)]
#[allow(clippy::expect_used)] // Tests may panic on a broken fixture.
mod tests {
    use super::*;

    fn unreachable_pool() -> PgPool {
        sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .acquire_timeout(Duration::from_millis(50))
            .connect_lazy("postgres://trovato:unused@127.0.0.1:1/unused")
            .expect("a lazy pool never connects here")
    }

    fn meta(by: &str, at: i64, reason: &str) -> ChangeMeta {
        ChangeMeta {
            changed_by: by.into(),
            changed_at: at,
            reason: reason.into(),
        }
    }

    /// Each restriction keeps who set it and why while it stays on, whatever
    /// later changes to other restrictions say.
    // A runtime only for the lazy pool the switch holds; nothing connects.
    #[tokio::test]
    async fn each_restriction_keeps_its_own_record_across_later_changes() {
        // A row written before records were kept: its last change stands in
        // for every restriction, and is frozen when the next change lands.
        let mut old = SwitchConfig {
            features_off: [AiFeature::Generation].into(),
            changed_by: "alice".into(),
            changed_at: 100,
            reason: "legal review".into(),
            ..Default::default()
        };
        assert_eq!(
            old.feature_meta(AiFeature::Generation),
            meta("alice", 100, "legal review")
        );
        let mut next = old.clone();
        next.features_off.insert(AiFeature::Search);
        next.carry_meta(&old, &meta("bob", 200, "index rebuild"));
        assert_eq!(
            next.feature_meta(AiFeature::Generation),
            meta("alice", 100, "legal review")
        );
        assert_eq!(
            next.feature_meta(AiFeature::Search),
            meta("bob", 200, "index rebuild")
        );
        assert_eq!(next.emergency_set, None);

        // Turned off and on again: a fresh record, not the old one.
        old = next.clone();
        next.features_off.remove(&AiFeature::Generation);
        next.carry_meta(&old, &meta("carol", 300, "back on"));
        assert!(!next.features_set.contains_key(&AiFeature::Generation));
        old = next.clone();
        next.features_off.insert(AiFeature::Generation);
        next.emergency_off = true;
        next.carry_meta(&old, &meta("dave", 400, "incident"));
        assert_eq!(
            next.feature_meta(AiFeature::Generation),
            meta("dave", 400, "incident")
        );
        assert_eq!(next.emergency_meta(), meta("dave", 400, "incident"));

        // The notices name each change by its own record, newest first.
        let switch = AiSwitch::new(unreachable_pool(), "on").expect("valid setting");
        next.emergency_off = false;
        let policy = SitePolicy::alone(next);
        let notices = switch.notices(Some(&policy));
        assert_eq!(notices.len(), 2, "{notices:?}");
        assert_eq!(notices[0].features, vec![AiFeature::Generation]);
        assert_eq!(notices[0].changed_by, "dave");
        assert_eq!(notices[1].features, vec![AiFeature::Search]);
        assert_eq!(notices[1].reason, "index rebuild");
        let refusal = switch
            .refusal(Some(AiFeature::Search), Some(&policy))
            .expect("search is off");
        assert_eq!(
            (refusal.since, refusal.reason.as_str()),
            (200, "index rebuild")
        );
    }

    /// The network's switch stands above a site's own and is told without the
    /// network's reasons; a site turns off for itself only; and an unreadable
    /// row of either refuses everything.
    #[tokio::test]
    async fn the_networks_switch_stands_above_a_sites_own() {
        let switch = AiSwitch::new(unreachable_pool(), "on").expect("valid setting");
        let network = serde_json::json!({
            "features_off": ["search"], "changed_by": "root", "changed_at": 9, "reason": "secret"
        });
        let own = serde_json::json!({
            "features_off": ["search", "generation"], "changed_by": "owner", "reason": "budget"
        });
        let policy =
            SitePolicy::from_rows(true, Some(&network), Some(&own), None).expect("both rows parse");
        assert!(policy.network_covers(Some(AiFeature::Search)));
        assert!(!policy.network_covers(Some(AiFeature::Generation)));
        assert!(!policy.network_covers(None));
        let level = |feature| {
            switch
                .refusal(Some(feature), Some(&policy))
                .map(|refusal| (refusal.level, refusal.reason))
        };
        assert_eq!(
            level(AiFeature::Search),
            Some((AiLevel::Network, String::new()))
        );
        assert_eq!(
            level(AiFeature::Generation),
            Some((AiLevel::Feature, "budget".into()))
        );
        assert_eq!(level(AiFeature::Assistant), None);
        let notices = switch.notices(Some(&policy));
        assert_eq!(notices.len(), 2, "{notices:?}");
        assert_eq!(notices[0].level, AiLevel::Network);
        assert!(notices[0].reason.is_empty() && notices[0].changed_by.is_empty());
        assert_eq!(notices[1].features, vec![AiFeature::Generation]);

        let all_off = serde_json::json!({"emergency_off": true});
        let policy = SitePolicy::from_rows(true, Some(&all_off), None, None).expect("parses");
        assert_eq!(switch.status_of(Some(&policy)).state, "off");
        assert_eq!(switch.notices(Some(&policy)).len(), 1);

        let broken = serde_json::Value::Null;
        assert!(SitePolicy::from_rows(true, Some(&broken), None, None).is_none());
        assert!(SitePolicy::from_rows(true, None, Some(&broken), None).is_none());
        assert!(SitePolicy::from_rows(false, Some(&broken), None, None).is_none());

        // Only a hosted site with no enabled provider has nothing to call.
        let alone = SitePolicy::from_rows(false, None, None, None).expect("parses");
        assert!(alone.can_serve(AiFeature::Generation));
        let hosted = SitePolicy::from_rows(true, None, None, None).expect("parses");
        assert!(!hosted.can_serve(AiFeature::Generation));
        assert!(hosted.can_serve(AiFeature::ExternalAgents));
    }

    #[tokio::test]
    async fn an_unreadable_setting_reports_unknown_not_off() {
        let switch = AiSwitch::new(unreachable_pool(), "on").expect("valid setting");
        let status = switch.status().await;
        assert_eq!(status.state, "unknown");
        assert!(status.features.values().all(|f| !f.allowed));
        let operator = AiSwitch::new(unreachable_pool(), "off").expect("valid setting");
        assert_eq!(operator.status().await.state, "off");
    }
}
