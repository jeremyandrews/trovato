//! Operator and site restrictions shared by AI callers.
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

/// The site setting as stored, or `None` when it does not parse: a value a
/// switch would refuse everything for.
pub(crate) fn parse_site(value: Option<&serde_json::Value>) -> Option<SwitchConfig> {
    match value {
        None => Some(SwitchConfig::default()),
        Some(value) => serde_json::from_value(value.clone()).ok(),
    }
}

/// Which restriction refused a call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiLevel {
    /// Startup environment.
    Operator,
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

/// A value read from `site_config`, valid until its revision changes or it ages out.
type Cached<T> = Mutex<Option<(u64, Instant, T)>>;

/// How long a cached read stands in for a change notification that never arrived.
const REFRESH: Duration = Duration::from_secs(1);

/// The site restrictions last read by any switch in this process. Every switch
/// reads the same row, so sharing the read keeps one query per second per
/// process however many services and streams are checking.
static SITE: Cached<SwitchConfig> = Mutex::new(None);

/// Provider hosts last read, kept when a later read fails so generic HTTP can
/// still tell a provider from any other destination while the database is away.
static PROVIDER_HOSTS: Cached<std::sync::Arc<HashSet<String>>> = Mutex::new(None);

static SITE_READS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How many times this process has read the switch row from the database, so
/// a test can show that frequent checks are answered from the cache.
#[doc(hidden)]
pub fn site_reads() -> u64 {
    SITE_READS.load(std::sync::atomic::Ordering::Relaxed)
}

fn cached<T: Clone>(cache: &Cached<T>, version: u64) -> Option<T> {
    cache
        .lock()
        .as_ref()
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

/// Hosts of the configured providers, for fencing generic plugin HTTP.
pub(crate) async fn provider_hosts(db: &PgPool) -> std::sync::Arc<HashSet<String>> {
    let version = *REVISION.borrow();
    if let Some(hosts) = cached(&PROVIDER_HOSTS, version) {
        return hosts;
    }
    let read = async {
        let value = SiteConfig::get(db, "ai_providers").await?;
        let providers: Vec<super::ai_provider::AiProviderConfig> = value
            .map(serde_json::from_value)
            .transpose()?
            .unwrap_or_default();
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
            *PROVIDER_HOSTS.lock() = Some((version, Instant::now(), hosts.clone()));
            hosts
        }
        Err(e) => {
            tracing::warn!(error = %e, "could not read AI provider hosts; using the last known set");
            PROVIDER_HOSTS
                .lock()
                .as_ref()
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

    async fn site(&self) -> Result<SwitchConfig> {
        #[cfg(test)]
        if let Some(config) = &self.fixture {
            return Ok(config.clone());
        }
        // Read the revision before the row: a change committed during the read
        // bumps it afterwards, so the next check reads again.
        let version = *REVISION.borrow();
        if let Some(config) = cached(&SITE, version) {
            return Ok(config);
        }
        SITE_READS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let config: SwitchConfig = SiteConfig::get(&self.db, "ai_switch")
            .await?
            .map(serde_json::from_value)
            .transpose()?
            .unwrap_or_default();
        *SITE.lock() = Some((version, Instant::now(), config.clone()));
        Ok(config)
    }

    fn operator_off(&self, feature: Option<AiFeature>) -> bool {
        self.operator.emergency_off
            || feature.is_some_and(|f| self.operator.features_off.contains(&f))
    }

    fn refusal(
        &self,
        feature: Option<AiFeature>,
        site: Option<&SwitchConfig>,
    ) -> Option<AiDisabled> {
        let (level, meta) = if self.operator_off(feature) {
            (AiLevel::Operator, self.operator.last_change())
        } else if let Some(site) = site {
            if site.emergency_off {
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

    /// The restrictions in force with `site` as the site setting (`None`
    /// when it could not be read), most sweeping first.
    pub(crate) fn notices(&self, site: Option<&SwitchConfig>) -> Vec<OffNotice> {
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
        let Some(site) = site else {
            notices.push(OffNotice {
                level: AiLevel::Emergency,
                features: Vec::new(),
                changed_by: String::new(),
                changed_at: 0,
                reason: UNAVAILABLE_REASON.into(),
            });
            return notices;
        };
        if site.emergency_off {
            notices.push(as_notice(
                AiLevel::Emergency,
                Vec::new(),
                site.emergency_meta(),
            ));
        } else {
            // One notice per change: features turned off together share one.
            let mut groups: Vec<(ChangeMeta, Vec<AiFeature>)> = Vec::new();
            for &feature in site.features_off.difference(&operator.features_off) {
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

    /// [`Self::status`] for a site setting the caller has already read.
    pub(crate) fn status_of(&self, site: Option<&SwitchConfig>) -> SwitchStatus {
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
        self.write(actor, reason, change, move |config| {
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
            move |config| {
                config.features_off = desired.features_off;
                config.emergency_off = desired.emergency_off;
            },
        )
        .await
    }

    async fn write(
        &self,
        actor: &str,
        reason: &str,
        mut change: serde_json::Value,
        edit: impl FnOnce(&mut SwitchConfig),
    ) -> Result<()> {
        let mut tx = self.db.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtext('trovato.ai_switch'))")
            .execute(&mut *tx)
            .await?;
        let tenant = crate::models::tenant::DEFAULT_TENANT_ID;
        let old = SiteConfig::get_own_for_tenant(&mut *tx, "ai_switch", tenant).await?;
        let before: SwitchConfig = old
            .map(serde_json::from_value)
            .transpose()?
            .unwrap_or_default();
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
        let notices = switch.notices(Some(&next));
        assert_eq!(notices.len(), 2, "{notices:?}");
        assert_eq!(notices[0].features, vec![AiFeature::Generation]);
        assert_eq!(notices[0].changed_by, "dave");
        assert_eq!(notices[1].features, vec![AiFeature::Search]);
        assert_eq!(notices[1].reason, "index rebuild");
        let refusal = switch
            .refusal(Some(AiFeature::Search), Some(&next))
            .expect("search is off");
        assert_eq!(
            (refusal.since, refusal.reason.as_str()),
            (200, "index rebuild")
        );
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
