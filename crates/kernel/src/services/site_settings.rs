//! A hosted site's own settings, changed by its owner (BG146).
//!
//! The site's name, slogan, email address (where replies to its mail go),
//! front page, `llms.txt` text and privacy notice, with the notice's label. [`read`] says what a site
//! has and what it inherits from the network, and [`save`] checks and stores
//! a change for one site, by its id. The screen on a site's own host
//! (`routes::admin_site_settings`) and the tools `site_settings_get` and
//! `site_settings_save` (`tools::site_settings_ops`) both come here.
//!
//! The checks are shared with the network's settings form
//! (`routes::admin_config`), so the two forms refuse the same values in the
//! same words. Who may write these keys is decided by
//! [`ADMINISTER_SITE_SETTINGS`], never by
//! [`crate::models::site_config::SITE_ROLE_KEYS`], which is what the theme
//! screens may write.
//!
//! A site's value is plain text: one that begins `env:` or `literal:` is
//! stored, shown and sent as it was typed.

use std::collections::HashMap;

use anyhow::{Context, Result};
use axum::http::StatusCode;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

use crate::audit::{SecurityEvent, SecurityEventKind};
use crate::i18n::UiMessage;
use crate::models::SiteConfig;
use crate::models::site_config::{
    LLMS_TXT_KEY, PRIVACY_NOTICE_KEY, PRIVACY_NOTICE_VERSION_KEY, bump_for_key, purge_for_key,
};
use crate::models::tenant::DEFAULT_TENANT_ID;
// These values reach the headers of the site's mail.
use crate::services::email::has_control;
use crate::services::privacy_notice;
use crate::state::AppState;

/// The permission that changes a site's own settings, on its own host. Every
/// site's `owner` role is seeded with it.
pub const ADMINISTER_SITE_SETTINGS: &str = "administer site settings";

/// The permission that opens the settings page here: the network's on the
/// network host and a single site, the site's own on a site's own host.
pub fn permission_here() -> &'static str {
    if crate::services::people::site().is_some() {
        ADMINISTER_SITE_SETTINGS
    } else {
        "administer site"
    }
}

const NAME_KEY: &str = "site_name";
const SLOGAN_KEY: &str = "site_slogan";
const MAIL_KEY: &str = "site_mail";
const FRONT_PAGE_KEY: &str = "site_front_page";

/// The keys [`save`] writes.
const KEYS: [&str; 7] = [
    NAME_KEY,
    SLOGAN_KEY,
    MAIL_KEY,
    FRONT_PAGE_KEY,
    LLMS_TXT_KEY,
    PRIVACY_NOTICE_KEY,
    PRIVACY_NOTICE_VERSION_KEY,
];

/// The name an install that never stored one shows.
const DEFAULT_NAME: &str = "Trovato";

// =============================================================================
// Reading
// =============================================================================

/// A setting a site may have of its own or inherit from the network.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct Setting {
    /// What the site shows now.
    pub value: String,
    /// Whether it is the network's value, which the site follows until it is
    /// given one of its own.
    pub inherited: bool,
}

/// A site's settings as it shows them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct SiteSettings {
    /// The site's name.
    pub site_name: Setting,
    /// The site's slogan.
    pub site_slogan: Setting,
    /// Where replies to the site's mail go. Not the From address.
    pub site_mail: Setting,
    /// The path the front page shows, or empty for the promoted items
    /// listing. Never inherited.
    pub front_page: String,
    /// The text served at /llms.txt, or empty for none. Never inherited.
    pub llms_txt: String,
    /// Where the site's privacy notice is, or empty for none. Never
    /// inherited.
    pub privacy_notice: String,
    /// The label of the notice's present text, or empty for none. Never
    /// inherited.
    pub privacy_notice_version: String,
}

/// The rows of [`KEYS`] a site holds and the network's.
struct Stored {
    own: HashMap<String, Value>,
    network: HashMap<String, Value>,
}

impl Stored {
    async fn load<'e>(executor: impl sqlx::PgExecutor<'e>, site: Uuid) -> Result<Self> {
        let rows: Vec<(Uuid, String, Value)> = sqlx::query_as(
            "SELECT tenant_id, key, value FROM site_config \
             WHERE key = ANY($1) AND tenant_id IN ($2, $3)",
        )
        .bind(KEYS)
        .bind(site)
        .bind(DEFAULT_TENANT_ID)
        .fetch_all(executor)
        .await
        .context("failed to read a site's settings")?;
        let mut stored = Self {
            own: HashMap::new(),
            network: HashMap::new(),
        };
        for (tenant, key, value) in rows {
            if tenant == site {
                stored.own.insert(key, value);
            } else {
                stored.network.insert(key, value);
            }
        }
        Ok(stored)
    }

    fn own(&self, key: &str) -> Option<&str> {
        self.own.get(key).and_then(Value::as_str)
    }

    /// What a site with no `key` of its own shows; `None` for a key no site
    /// inherits.
    fn inherited(&self, key: &str) -> Option<&str> {
        let network = self.network.get(key).and_then(Value::as_str);
        match key {
            NAME_KEY => Some(network.unwrap_or(DEFAULT_NAME)),
            SLOGAN_KEY | MAIL_KEY => Some(network.unwrap_or_default()),
            _ => None,
        }
    }

    fn setting(&self, key: &str) -> Setting {
        // Whatever its type, a row of the site's own is what readers find.
        let inherited = !self.own.contains_key(key);
        let value = if inherited {
            self.inherited(key)
        } else {
            self.own(key)
        };
        Setting {
            value: value.unwrap_or_default().to_string(),
            inherited,
        }
    }
}

/// The settings of `site`, a hosted site.
///
/// # Errors
///
/// When the database cannot be read.
pub async fn read(pool: &PgPool, site: Uuid) -> Result<SiteSettings> {
    let stored = Stored::load(pool, site).await?;
    let own = |key: &str| stored.own(key).unwrap_or_default().to_string();
    Ok(SiteSettings {
        site_name: stored.setting(NAME_KEY),
        site_slogan: stored.setting(SLOGAN_KEY),
        site_mail: stored.setting(MAIL_KEY),
        front_page: own(FRONT_PAGE_KEY),
        llms_txt: own(LLMS_TXT_KEY),
        privacy_notice: own(PRIVACY_NOTICE_KEY),
        privacy_notice_version: own(PRIVACY_NOTICE_VERSION_KEY),
    })
}

// =============================================================================
// The checks, shared with the network's form
// =============================================================================

/// What is wrong with a site name (trimmed), if anything.
pub fn name_problem(name: &str) -> Option<&'static str> {
    if name.is_empty() {
        Some("Site name is required.")
    } else {
        has_control(name)
            .then_some("Site name may not contain line breaks or other control characters.")
    }
}

/// What is wrong with a site slogan (trimmed), if anything.
pub fn slogan_problem(slogan: &str) -> Option<&'static str> {
    has_control(slogan)
        .then_some("Site slogan may not contain line breaks or other control characters.")
}

/// What is wrong with a site email address (trimmed, not empty), if anything.
pub fn mail_problem(mail: &str) -> Option<&'static str> {
    if has_control(mail) {
        Some("Site email may not contain line breaks or other control characters.")
    } else {
        (!is_valid_email(mail)).then_some("Please enter a valid email address.")
    }
}

/// Basic email format validation (requires `@` with text on both sides).
fn is_valid_email(email: &str) -> bool {
    email.split_once('@').is_some_and(|(local, domain)| {
        !local.is_empty()
            && domain.contains('.')
            && !domain.starts_with('.')
            && !domain.ends_with('.')
    })
}

/// What is wrong with `path` (trimmed, not empty) as the front page of
/// `site`, a hosted site, or of the network or a single site (`None`).
///
/// Any internal route may be the front page, but only an internal one:
/// refused here as well as at serve time, so whoever sets it finds out at the
/// form rather than at the home page. And it has to resolve: the site itself
/// is asked for the path, anonymously, through the same router `/` will be
/// served by, so every route type counts and nothing here lists them. Only
/// "not found" is refused: a path an anonymous visitor may not see still
/// resolves, and `/` will answer them as that path does.
pub async fn front_page_problem(
    state: &AppState,
    site: Option<Uuid>,
    path: &str,
) -> Option<UiMessage> {
    if crate::routes::front::local_front_path(path).is_none() {
        return Some(UiMessage::new(
            "Front page must be a path on this site, beginning with \"/\" (for example /blog).",
        ));
    }
    let status = missing_here(state, site, path).await?;
    Some(
        UiMessage::new(
            "Front page {front_page} does not resolve: this site answers {status} there.",
        )
        .arg("front_page", path)
        .arg("status", status.to_string()),
    )
}

/// The status `site` answers `path` with when that says there is no such
/// page; `None` for a path that resolves.
pub(crate) async fn missing_here(
    state: &AppState,
    site: Option<Uuid>,
    path: &str,
) -> Option<StatusCode> {
    let status = state.front_page().probe(state, site, path).await?;
    matches!(status, StatusCode::NOT_FOUND | StatusCode::GONE).then_some(status)
}

/// The `llms.txt` text to store: a browser posts a textarea with `\r\n` line
/// ends, which are stored as `\n`, and the text ends with one newline.
/// `None` when it holds only white space: no text is stored.
pub fn llms_txt_to_store(posted: &str) -> Option<String> {
    let text = posted.replace("\r\n", "\n");
    let text = text.trim_end();
    (!text.is_empty()).then(|| format!("{text}\n"))
}

// =============================================================================
// Saving
// =============================================================================

/// A field of [`Changes`]: absent, `null`, or a value.
type Change = Option<Option<String>>;

fn present<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Change, D::Error> {
    Option::deserialize(deserializer).map(Some)
}

/// A change to a site's settings. A field left out is left as it is.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct Changes {
    /// The site's name. null follows the network's name again.
    #[serde(deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub site_name: Change,
    /// The site's slogan; an empty string for none. null follows the
    /// network's slogan again.
    #[serde(deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub site_slogan: Change,
    /// Where replies to the site's mail go. Not the From address. null or an
    /// empty string follows the network's address again.
    #[serde(deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub site_mail: Change,
    /// The path / shows, beginning with "/", which must exist on this site
    /// (`/item/<id>`, or an alias). null or an empty string shows the promoted
    /// items listing.
    #[serde(deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub front_page: Change,
    /// The text served at /llms.txt. null or an empty string for none.
    #[serde(deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub llms_txt: Change,
    /// Where the site's privacy notice is: a path beginning with "/", which
    /// must exist on this site, or an address beginning with https://. Every
    /// page then links it. null or an empty string for none.
    #[serde(deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub privacy_notice: Change,
    /// A short label for the notice's present text, such as "January 2027",
    /// at most 64 characters. Change it when the notice changes: the time is
    /// kept. null or an empty string for none.
    #[serde(deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub privacy_notice_version: Change,
}

impl Changes {
    /// Each field named, by its input name and what it is in words, with the
    /// key it is stored under and the text to store: `None` for no row of
    /// the site's own.
    fn normalized(&self) -> Vec<(Field, Option<String>)> {
        let trimmed = |text: &String| text.trim().to_string();
        let not_empty = |text: String| (!text.is_empty()).then_some(text);
        let mut changes = Vec::new();
        if let Some(name) = &self.site_name {
            changes.push((NAME, name.as_ref().map(trimmed)));
        }
        if let Some(slogan) = &self.site_slogan {
            changes.push((SLOGAN, slogan.as_ref().map(trimmed)));
        }
        if let Some(mail) = &self.site_mail {
            changes.push((MAIL, mail.as_ref().map(trimmed).and_then(not_empty)));
        }
        if let Some(path) = &self.front_page {
            changes.push((FRONT_PAGE, path.as_ref().map(trimmed).and_then(not_empty)));
        }
        if let Some(text) = &self.llms_txt {
            changes.push((LLMS, text.as_deref().and_then(llms_txt_to_store)));
        }
        if let Some(notice) = &self.privacy_notice {
            changes.push((NOTICE, notice.as_ref().map(trimmed).and_then(not_empty)));
        }
        if let Some(label) = &self.privacy_notice_version {
            changes.push((
                NOTICE_VERSION,
                label.as_ref().map(trimmed).and_then(not_empty),
            ));
        }
        changes
    }

    /// What the change touches, in words: for a sentence naming it.
    pub fn names(&self) -> Vec<&'static str> {
        self.normalized()
            .into_iter()
            .map(|(field, _)| field.words)
            .collect()
    }
}

/// One setting: its input name, the key it is stored under, and its name in
/// a sentence.
#[derive(Debug, Clone, Copy)]
struct Field {
    input: &'static str,
    key: &'static str,
    words: &'static str,
}

const NAME: Field = Field {
    input: "site_name",
    key: NAME_KEY,
    words: "site name",
};
const SLOGAN: Field = Field {
    input: "site_slogan",
    key: SLOGAN_KEY,
    words: "slogan",
};
const MAIL: Field = Field {
    input: "site_mail",
    key: MAIL_KEY,
    words: "email address",
};
const FRONT_PAGE: Field = Field {
    input: "front_page",
    key: FRONT_PAGE_KEY,
    words: "front page",
};
const LLMS: Field = Field {
    input: "llms_txt",
    key: LLMS_TXT_KEY,
    words: "llms.txt text",
};
const NOTICE: Field = Field {
    input: "privacy_notice",
    key: PRIVACY_NOTICE_KEY,
    words: "privacy notice",
};
const NOTICE_VERSION: Field = Field {
    input: "privacy_notice_version",
    key: PRIVACY_NOTICE_VERSION_KEY,
    words: "privacy notice label",
};

/// What is wrong with one field of a [`Changes`].
#[derive(Debug, Clone)]
pub struct Problem {
    /// The input field.
    pub field: &'static str,
    /// What is wrong with it.
    pub message: UiMessage,
}

/// Why [`save`] stored nothing.
#[derive(Debug)]
pub enum SaveError {
    /// The change breaks a rule.
    Invalid(Vec<Problem>),
    /// The database failed.
    Failed(anyhow::Error),
}

impl<E: Into<anyhow::Error>> From<E> for SaveError {
    fn from(error: E) -> Self {
        Self::Failed(error.into())
    }
}

/// Everything wrong with `changes` on `site`, each at its own field.
pub async fn problems(state: &AppState, site: Uuid, changes: &Changes) -> Vec<Problem> {
    let mut problems = Vec::new();
    for (field, value) in changes.normalized() {
        // No value of its own is always allowed.
        let Some(value) = value else { continue };
        let message = match field.key {
            NAME_KEY => name_problem(&value).map(UiMessage::new),
            SLOGAN_KEY => slogan_problem(&value).map(UiMessage::new),
            // And one the mail worker will use: it leaves out an address
            // that does not parse, so the site would have none.
            MAIL_KEY => mail_problem(&value)
                .or_else(|| {
                    value
                        .parse::<lettre::Address>()
                        .is_err()
                        .then_some("Please enter a valid email address.")
                })
                .map(UiMessage::new),
            FRONT_PAGE_KEY => front_page_problem(state, Some(site), &value).await,
            PRIVACY_NOTICE_KEY => privacy_notice::problem(state, Some(site), &value).await,
            PRIVACY_NOTICE_VERSION_KEY => {
                privacy_notice::version_problem(&value).map(UiMessage::new)
            }
            _ => None,
        };
        if let Some(message) = message {
            problems.push(Problem {
                field: field.input,
                message,
            });
        }
    }
    problems
}

/// Check `changes` and store them on `site`, a hosted site, as `actor`: the
/// keys that changed, sorted.
///
/// One transaction, which writes only what differs from what the site has
/// and records the changed keys in the security trail. A value equal to the
/// one the site inherits is not stored, so the site goes on following the
/// network. After the commit every server drops what it cached of the
/// settings; this one at once.
///
/// # Errors
///
/// [`SaveError::Invalid`] when a value is refused and [`SaveError::Failed`]
/// when the database fails. Nothing is stored either way.
pub async fn save(
    state: &AppState,
    site: Uuid,
    changes: &Changes,
    actor: Uuid,
) -> Result<Vec<&'static str>, SaveError> {
    if site == DEFAULT_TENANT_ID {
        return Err(anyhow::anyhow!("the network's settings are not a hosted site's").into());
    }
    let problems = problems(state, site, changes).await;
    if !problems.is_empty() {
        return Err(SaveError::Invalid(problems));
    }

    let mut tx = state.db().begin().await?;
    // One save of a site at a time, so each records what it really changed.
    sqlx::query("SELECT 1 FROM tenant WHERE id = $1 FOR NO KEY UPDATE")
        .bind(site)
        .fetch_optional(&mut *tx)
        .await?
        .context("no such site")?;
    let stored = Stored::load(&mut *tx, site).await?;
    let mut changed = Vec::new();
    for (Field { key, .. }, value) in changes.normalized() {
        let held = stored.own.get(key);
        match value {
            Some(value) => {
                let unchanged = match held {
                    Some(held) => held.as_str() == Some(value.as_str()),
                    None => stored.inherited(key).map(str::trim) == Some(value.as_str()),
                };
                if unchanged {
                    continue;
                }
                SiteConfig::set_in(&mut *tx, key, Value::String(value), site).await?;
            }
            None if held.is_none() => continue,
            None => {
                SiteConfig::delete_own_in(&mut *tx, key, site).await?;
            }
        }
        changed.push(key);
    }
    if changed.is_empty() {
        return Ok(changed);
    }
    changed.sort_unstable();
    state
        .audit_trail()
        .security_in(
            &mut tx,
            SecurityEvent::new(SecurityEventKind::SiteSettingsChanged)
                .actor(actor)
                .detail("site", site)
                .detail("keys", &changed),
        )
        .await?;
    tx.commit().await?;

    for key in &changed {
        bump_for_key(key);
        purge_for_key(key);
    }
    state.clear_site_config_caches();
    Ok(changed)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Absent, null and a value are three different things, through JSON and
    /// back.
    #[test]
    fn a_field_left_out_is_not_a_null_one() {
        let changes: Changes =
            serde_json::from_value(json!({ "site_name": null, "site_slogan": "S" })).unwrap();
        assert_eq!(changes.site_name, Some(None));
        assert_eq!(changes.site_slogan, Some(Some("S".to_string())));
        assert_eq!(changes.site_mail, None);
        assert_eq!(
            serde_json::to_value(&changes).unwrap(),
            json!({ "site_name": null, "site_slogan": "S" })
        );
        assert_eq!(changes.names(), ["site name", "slogan"]);
    }

    /// An emptied address, front page, text or notice is no row; an emptied slogan is
    /// a slogan of nothing; an emptied name is refused.
    #[test]
    fn an_empty_value_means_what_its_field_says() {
        let empty = || Some(Some(" ".to_string()));
        let changes = Changes {
            site_name: empty(),
            site_slogan: empty(),
            site_mail: empty(),
            front_page: empty(),
            llms_txt: empty(),
            privacy_notice: empty(),
            privacy_notice_version: empty(),
        };
        let values: Vec<Option<String>> =
            changes.normalized().into_iter().map(|(_, v)| v).collect();
        let nothing = Some(String::new());
        assert_eq!(
            values,
            [nothing.clone(), nothing, None, None, None, None, None]
        );
        assert!(name_problem("").is_some());
        assert!(slogan_problem("").is_none());
    }

    #[test]
    fn values_for_mail_headers_refuse_control_characters() {
        for bad in ["a\nb", "a\r\nb", "a\u{0}b", "a\u{7f}b", "a\u{85}b"] {
            assert!(name_problem(bad).is_some(), "{bad:?}");
            assert!(slogan_problem(bad).is_some(), "{bad:?}");
            assert!(mail_problem(&format!("{bad}@example.com")).is_some());
        }
        assert!(name_problem("Café & Söhne").is_none());
        assert!(mail_problem("a@example.com").is_none());
        for bad in ["a", "@example.com", "a@example", "a@.com", "a@example."] {
            assert!(mail_problem(bad).is_some(), "{bad}");
        }
    }
}
