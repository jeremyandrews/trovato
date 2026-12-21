//! The `file.scan` slot (B321a, `docs/design/slots.md`).
//!
//! [`FileScanService`] is asked once for every file [`crate::file::FileService`]
//! stores (an upload on any route, a config import, `trovato import`), after
//! metadata stripping and the size check and before the storage write, so no
//! file is visible before its scan is done. It holds the providers the operator
//! chose (`SLOT_FILE_SCAN`) and asks every one of them (mode `all`); the fold is:
//!
//! - any `infected` answer refuses the file, whatever the others said;
//! - otherwise any `error` (a scanner's own error answer, a trap, a timeout,
//!   unreadable output) follows `FILE_SCAN_ON_ERROR`: `refuse` (the default)
//!   refuses the file, `accept` stores it and records the verdict `error`;
//! - otherwise every provider said `clean`.
//!
//! A provider's manifest says whether it needs the `bytes` or only the `hash`
//! (`[slots.input] "file.scan"`). Bytes go only to a provider that asks for them
//! and only for a file within `FILE_SCAN_MAX_BYTES`; a larger file follows
//! `FILE_SCAN_OVERSIZE`: `refuse` (the default), or `hash_only`, which asks only
//! the hash providers and refuses when there are none. The built in provider
//! answers `clean`, so with only it chosen nothing changes: no call is made and
//! no oversize rule applies.
//!
//! **Privacy.** A `bytes` provider receives the file. The bytes are never
//! logged and never put in an audit row; a refusal is audited with the file's
//! name, hash, provider and signature.

use std::sync::Arc;

use anyhow::{Result, bail};
use base64::Engine as _;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use trovato_sdk::types::{FILE_SCAN_REQUEST_VERSION, FileScanRequest, FileScanResponse};
use uuid::Uuid;

use crate::audit::{SecurityAudit, SecurityEvent, SecurityEventKind};
use crate::file::UploadRejected;
use crate::slots::{self, Provider};
use crate::tap::{DispatchOutcome, RequestServices, RequestState, TapDispatcher};

/// Default `FILE_SCAN_MAX_BYTES`: 5 MiB. Below [`FileScanConfig::max_possible_bytes`].
pub const DEFAULT_MAX_BYTES: u64 = 5 * 1024 * 1024;

/// Room in the 8 MiB tap input for the JSON around the bytes: the hash, the
/// type and a file name of any length.
const REQUEST_OVERHEAD: usize = 64 * 1024;

/// What a scanner error means (`FILE_SCAN_ON_ERROR`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanOnError {
    /// The file is refused.
    Refuse,
    /// The file is stored, with the verdict `error`.
    Accept,
}

/// What a file over the byte limit means (`FILE_SCAN_OVERSIZE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanOversize {
    /// The file is refused.
    Refuse,
    /// Only providers that need the hash are asked; refused when there are none.
    HashOnly,
}

/// The operator's scan policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileScanConfig {
    /// `FILE_SCAN_ON_ERROR`, `refuse` by default.
    pub on_error: ScanOnError,
    /// `FILE_SCAN_OVERSIZE`, `refuse` by default.
    pub oversize: ScanOversize,
    /// `FILE_SCAN_MAX_BYTES`, the most a provider is handed as bytes.
    pub max_bytes: u64,
}

impl Default for FileScanConfig {
    /// Strict: an operator who turns scanning on wants it to mean something.
    fn default() -> Self {
        Self {
            on_error: ScanOnError::Refuse,
            oversize: ScanOversize::Refuse,
            max_bytes: DEFAULT_MAX_BYTES,
        }
    }
}

impl FileScanConfig {
    /// The most `FILE_SCAN_MAX_BYTES` may be: the largest file whose base64
    /// request, with its JSON, fits the tap input limit
    /// ([`trovato_sdk::abi::PLUGIN_IO_MAX_BYTES`]), and that a plugin can hold a
    /// few times over within its memory limit
    /// ([`crate::plugin::limits::DEFAULT_MAX_MEMORY_BYTES`]).
    pub fn max_possible_bytes() -> u64 {
        Self::max_possible_bytes_within(crate::plugin::limits::DEFAULT_MAX_MEMORY_BYTES)
    }

    /// [`Self::max_possible_bytes`] for a plugin memory limit of `memory` bytes
    /// (`PLUGIN_LIMIT_MEMORY_BYTES`).
    pub fn max_possible_bytes_within(memory: usize) -> u64 {
        let by_input = (trovato_sdk::abi::PLUGIN_IO_MAX_BYTES - REQUEST_OVERHEAD) / 4 * 3;
        // The request string, its decoded copy and the parsed fields live in the
        // plugin at once: allow eight times the bytes.
        let by_memory = memory / 8;
        by_input.min(by_memory) as u64
    }

    /// Read the three settings through `get` (the environment, normally).
    ///
    /// # Errors
    ///
    /// A value that is not one of the words, a size that does not parse, or a
    /// limit above [`Self::max_possible_bytes`], naming the setting and, for the
    /// limit, the most it may be. Startup refuses it.
    pub fn from_settings(get: impl Fn(&str) -> Option<String>) -> Result<Self> {
        let word = |name: &str| get(name).map(|v| v.trim().to_ascii_lowercase());
        let on_error = match word("FILE_SCAN_ON_ERROR").as_deref() {
            None | Some("") | Some("refuse") => ScanOnError::Refuse,
            Some("accept") => ScanOnError::Accept,
            Some(other) => {
                bail!("FILE_SCAN_ON_ERROR is '{other}'; use 'refuse' or 'accept'")
            }
        };
        let oversize = match word("FILE_SCAN_OVERSIZE").as_deref() {
            None | Some("") | Some("refuse") => ScanOversize::Refuse,
            Some("hash_only") => ScanOversize::HashOnly,
            Some(other) => {
                bail!("FILE_SCAN_OVERSIZE is '{other}'; use 'refuse' or 'hash_only'")
            }
        };
        // The plugin memory limit in force, not the default: a smaller limit
        // lowers what a byte provider can be handed.
        let memory = get("PLUGIN_LIMIT_MEMORY_BYTES")
            .and_then(|v| v.trim().parse::<usize>().ok())
            .unwrap_or(crate::plugin::limits::DEFAULT_MAX_MEMORY_BYTES);
        let most = Self::max_possible_bytes_within(memory);
        let max_bytes = match get("FILE_SCAN_MAX_BYTES").filter(|v| !v.trim().is_empty()) {
            None => DEFAULT_MAX_BYTES.min(most),
            Some(raw) => crate::file::limits::parse_size(&raw)
                .map_err(|e| anyhow::anyhow!("FILE_SCAN_MAX_BYTES: {e}"))?,
        };
        if max_bytes == 0 || max_bytes > most {
            bail!(
                "FILE_SCAN_MAX_BYTES is {max_bytes} bytes; it must be between 1 and {most} bytes \
                 ({}): the bytes travel to a plugin as base64 inside one request of at most {} bytes",
                crate::file::format_size(most),
                trovato_sdk::abi::PLUGIN_IO_MAX_BYTES,
            );
        }
        Ok(Self {
            on_error,
            oversize,
            max_bytes,
        })
    }
}

/// What a provider is handed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanInput {
    /// The hash, the size, the type and the name.
    Hash,
    /// The same, and the bytes.
    Bytes,
}

impl ScanInput {
    /// Read a manifest's `[slots.input] "file.scan"` value; the hash is the
    /// default, the least a provider can be handed.
    pub fn from_manifest(value: Option<&str>) -> Self {
        match value {
            Some("bytes") => Self::Bytes,
            _ => Self::Hash,
        }
    }
}

/// One provider in the choice, with what its manifest asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanProvider {
    /// The operator's choice.
    pub provider: Provider,
    /// What it needs.
    pub input: ScanInput,
}

/// How a file was scanned, kept on its `file_managed` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanRecord {
    /// `clean`, or `error` for a scanner error the operator accepted.
    pub verdict: &'static str,
    /// The providers asked, as written in the setting, comma separated.
    pub provider: String,
}

impl ScanRecord {
    /// The record of the built in provider, which asks nothing.
    pub fn builtin() -> Self {
        Self {
            verdict: "clean",
            provider: "builtin".into(),
        }
    }
}

/// The file about to be stored.
#[derive(Debug, Clone, Copy)]
pub struct ScanFile<'a> {
    /// The name users see.
    pub filename: &'a str,
    /// The declared type.
    pub content_type: &'a str,
    /// The bytes that will be stored.
    pub data: &'a [u8],
    /// Who uploaded it (nil: nobody, as for a config import).
    pub owner_id: Uuid,
}

/// One provider's answer, or why it gave none.
enum Answer {
    Clean,
    Infected(String),
    Error(String),
}

/// The file scan service. Build one at startup and share it.
pub struct FileScanService {
    providers: Vec<ScanProvider>,
    dispatcher: Arc<TapDispatcher>,
    services: RequestServices,
    config: FileScanConfig,
    audit: SecurityAudit,
}

impl FileScanService {
    /// A service over `providers`. `services` is the background services
    /// template a plugin provider's host calls run with.
    pub fn new(
        db: PgPool,
        providers: Vec<ScanProvider>,
        dispatcher: Arc<TapDispatcher>,
        services: RequestServices,
        config: FileScanConfig,
    ) -> Self {
        Self {
            providers,
            dispatcher,
            services,
            config,
            audit: SecurityAudit::new(db),
        }
    }

    /// Whether any plugin provider is chosen (otherwise every file is clean).
    pub fn has_plugin_provider(&self) -> bool {
        self.providers
            .iter()
            .any(|p| matches!(p.provider, Provider::Plugin(_)))
    }

    /// Scan one file. Returns how it was scanned, or the refusal (an
    /// [`UploadRejected`]), which is audited.
    ///
    /// # Errors
    ///
    /// [`UploadRejected::Infected`] when any provider says so,
    /// [`UploadRejected::TooLarge`] for an oversize file under `refuse`, and
    /// [`UploadRejected::NotScanned`] for a scanner error under `refuse` or an
    /// oversize file nobody can scan.
    pub async fn scan(&self, file: ScanFile<'_>) -> Result<ScanRecord> {
        if !self.has_plugin_provider() {
            return Ok(ScanRecord::builtin());
        }
        let size = file.data.len() as u64;
        let sha256 = hex::encode(Sha256::digest(file.data));
        let oversize = size > self.config.max_bytes;
        if oversize && self.config.oversize == ScanOversize::Refuse {
            let message = format!(
                "The file is too large to scan: {size} bytes (FILE_SCAN_MAX_BYTES is {}).",
                self.config.max_bytes
            );
            self.refuse(&file, &sha256, "oversize", None, None).await;
            return Err(UploadRejected::TooLarge(message).into());
        }
        let asked: Vec<&ScanProvider> = self
            .providers
            .iter()
            .filter(|p| matches!(p.provider, Provider::Plugin(_)))
            .filter(|p| !oversize || p.input == ScanInput::Hash)
            .collect();
        if asked.is_empty() {
            // Oversize under `hash_only`, and nobody asks for the hash only.
            let message = format!(
                "The file could not be scanned: it is {size} bytes, over FILE_SCAN_MAX_BYTES, \
                 and no chosen scanner works from the hash alone."
            );
            self.refuse(&file, &sha256, "unscannable", None, None).await;
            return Err(UploadRejected::NotScanned(message).into());
        }

        // One serialized request per input mode, shared by every provider of it.
        let hash_request = Self::request(&file, &sha256, size, false);
        let bytes_request = (!oversize && asked.iter().any(|p| p.input == ScanInput::Bytes))
            .then(|| Self::request(&file, &sha256, size, true));
        let answers = slots::ask_all(&asked, |p| {
            let request = match (p.input, &bytes_request) {
                (ScanInput::Bytes, Some(r)) => r,
                _ => &hash_request,
            };
            async move { (p.provider.label(), self.ask(p, request).await) }
        })
        .await;

        let mut failed: Option<(String, String)> = None;
        for (_, (label, answer)) in &answers {
            match answer {
                Answer::Infected(signature) => {
                    self.refuse(&file, &sha256, "infected", Some(label), Some(signature))
                        .await;
                    return Err(UploadRejected::Infected(format!(
                        "The file was refused: it contains malware ({signature}, found by {label})."
                    ))
                    .into());
                }
                Answer::Error(message) if failed.is_none() => {
                    failed = Some((label.clone(), message.clone()));
                }
                Answer::Error(_) | Answer::Clean => {}
            }
        }
        // Only the providers that were asked: an oversize file under `hash_only`
        // was never shown to a bytes provider.
        let provider = asked
            .iter()
            .map(|p| p.provider.label())
            .collect::<Vec<_>>()
            .join(",");
        if let Some((label, message)) = failed {
            if self.config.on_error == ScanOnError::Accept {
                tracing::warn!(provider = %label, "file stored although its scan failed: {message}");
                return Ok(ScanRecord {
                    verdict: "error",
                    provider,
                });
            }
            self.refuse(&file, &sha256, "scan_error", Some(&label), None)
                .await;
            return Err(UploadRejected::NotScanned(format!(
                "The file could not be scanned ({label}: {message}), so it was refused."
            ))
            .into());
        }
        Ok(ScanRecord {
            verdict: "clean",
            provider,
        })
    }

    /// The serialized request for one input mode: with the bytes (base64) or
    /// without. The error says why it could not be built.
    fn request(
        file: &ScanFile<'_>,
        sha256: &str,
        size: u64,
        with_bytes: bool,
    ) -> Result<String, String> {
        let bytes = with_bytes.then(|| base64::engine::general_purpose::STANDARD.encode(file.data));
        let request = FileScanRequest {
            v: FILE_SCAN_REQUEST_VERSION,
            sha256: sha256.to_string(),
            size,
            content_type: file.content_type.to_string(),
            filename: file.filename.to_string(),
            bytes,
        };
        serde_json::to_string(&request).map_err(|e| format!("cannot encode the request: {e}"))
    }

    /// Ask one plugin provider. Every failure is an [`Answer::Error`].
    async fn ask(&self, p: &ScanProvider, input: &Result<String, String>) -> Answer {
        let Provider::Plugin(plugin) = &p.provider else {
            return Answer::Clean;
        };
        let input = match input {
            Ok(i) => i.as_str(),
            Err(e) => return Answer::Error(e.clone()),
        };
        if input.len() > trovato_sdk::abi::PLUGIN_IO_MAX_BYTES {
            return Answer::Error(
                "the request is over the limit on what a plugin is handed".into(),
            );
        }
        let Some(tap) = slots::slot(slots::FILE_SCAN).map(|s| s.tap) else {
            return Answer::Error("the file.scan slot is not registered".into());
        };
        let state = RequestState::new(
            crate::services::system_account::context_or_unloaded(&self.services.db).await,
            self.services.clone(),
        );
        let output = match self
            .dispatcher
            .dispatch_to_plugin_outcome(tap, input, plugin, state)
            .await
        {
            DispatchOutcome::Ok(result) => result.output,
            DispatchOutcome::NoHandler => {
                return Answer::Error(format!("{plugin} does not implement the tap"));
            }
            DispatchOutcome::CpuExhausted => {
                return Answer::Error(format!("{plugin} ran out of its CPU budget"));
            }
            DispatchOutcome::WallClockExceeded => {
                return Answer::Error(format!("{plugin} ran past its time limit"));
            }
            DispatchOutcome::Failed(e) => return Answer::Error(format!("{plugin} failed: {e}")),
        };
        match serde_json::from_str::<FileScanResponse>(&output) {
            Ok(FileScanResponse::Clean) => Answer::Clean,
            Ok(FileScanResponse::Infected { signature }) => {
                Answer::Infected(signature.chars().take(256).collect())
            }
            Ok(FileScanResponse::Error { message }) => {
                Answer::Error(message.chars().take(256).collect())
            }
            Err(e) => Answer::Error(format!("{plugin} gave an unreadable answer: {e}")),
        }
    }

    /// Record a refused upload: the file's name, hash, provider and signature,
    /// never its bytes.
    async fn refuse(
        &self,
        file: &ScanFile<'_>,
        sha256: &str,
        reason: &str,
        provider: Option<&str>,
        signature: Option<&str>,
    ) {
        let mut event = SecurityEvent::failure(SecurityEventKind::FileUploadRefused)
            .detail("filename", file.filename)
            .detail("sha256", sha256)
            .detail("size", file.data.len())
            .detail("reason", reason);
        if let Some(provider) = provider {
            event = event.detail("provider", provider);
        }
        if let Some(signature) = signature {
            event = event.detail("signature", signature);
        }
        if !file.owner_id.is_nil() {
            event = event.actor(file.owner_id);
        }
        self.audit.emit(event).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |k| {
            pairs
                .iter()
                .find(|(name, _)| *name == k)
                .map(|(_, v)| (*v).to_string())
        }
    }

    /// The limit is checked against the plugin memory limit in force, not the
    /// default one.
    #[test]
    fn the_byte_limit_follows_the_plugin_memory_limit() {
        // 4 MiB of plugin memory carries at most 512 KiB of file.
        let small = &[("PLUGIN_LIMIT_MEMORY_BYTES", "4194304")];
        match FileScanConfig::from_settings(settings(small)) {
            Ok(config) => assert_eq!(config.max_bytes, 512 * 1024, "the default clamps"),
            Err(e) => panic!("the default must clamp: {e}"),
        }
        let too_big = &[
            ("PLUGIN_LIMIT_MEMORY_BYTES", "4194304"),
            ("FILE_SCAN_MAX_BYTES", "5 MiB"),
        ];
        match FileScanConfig::from_settings(settings(too_big)) {
            Ok(_) => panic!("5 MiB cannot be carried"),
            Err(e) => assert!(e.to_string().contains("524288"), "{e}"),
        }
    }
}
