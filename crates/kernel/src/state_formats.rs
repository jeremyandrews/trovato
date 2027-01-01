//! The committed sample of every format two releases share through Redis and
//! Postgres, each read by the code that reads it in production
//! (`docs/design/upgrades-and-probes.md`, "Shared state across releases").
//!
//! A change that can no longer read a sample fails here. A format changes only
//! by adding a sample for its new version beside the old one. A `-unnumbered`
//! sample is the format as the release before numbering wrote it. The session
//! record, which only its store can decode, is read in `state_formats_test`.

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use serde::de::DeserializeOwned;
    use serde_json::Value;

    const DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/state-formats");

    /// Read in `state_formats_test`, against Redis.
    const READ_ELSEWHERE: &[&str] = &["session-record.msgpack"];

    type Reader = fn(&str) -> Result<(), String>;

    fn json<T: DeserializeOwned>(sample: &str) -> Result<(), String> {
        serde_json::from_str::<T>(sample)
            .map(drop)
            .map_err(|e| e.to_string())
    }

    fn value(sample: &str) -> Result<Value, String> {
        serde_json::from_str(sample).map_err(|e| e.to_string())
    }

    /// A cache value: this release's format, then `T`.
    fn cached<T: DeserializeOwned>(sample: &str) -> Result<(), String> {
        let start = crate::cache::value_start(sample).ok_or("in another format")?;
        json::<T>(&sample[start..])
    }

    /// A kernel job payload this release runs, naming what `names` reads from it.
    fn kernel_job(sample: &str, names: fn(&Value) -> bool) -> Result<(), String> {
        let payload = value(sample)?;
        if crate::batch::is_later_job(&payload) || !names(&payload) {
            return Err("not a job this release runs".into());
        }
        Ok(())
    }

    fn batch_job(sample: &str) -> Result<(), String> {
        kernel_job(sample, |p| crate::cron::batch_id_of(p).is_some())
    }

    fn gather_export_job(sample: &str) -> Result<(), String> {
        kernel_job(sample, |p| crate::batch::job_of(p).is_some())
    }

    fn search_vectors_job(sample: &str) -> Result<(), String> {
        kernel_job(sample, |p| {
            crate::services::catalogue_split::vectors_job_type(p).is_some()
        })
    }

    /// A bulk action batch, read as the executor reads it before a step.
    fn batch_operation(sample: &str) -> Result<(), String> {
        let operation: crate::batch::BatchOperation =
            serde_json::from_str(sample).map_err(|e| e.to_string())?;
        let actions = crate::batch::BulkActionRegistry::kernel_actions();
        let action = actions
            .get(&operation.operation_type)
            .ok_or("no bulk action has its name")?;
        action.parse_params(&operation.params)?;
        crate::batch::stored_scope(&operation.params).ok_or("no scope")?;
        Ok(())
    }

    /// Stored attachments; a field read under another name decodes empty.
    fn mail_attachments(sample: &str) -> Result<(), String> {
        let files = crate::services::mail_worker::decode_attachments(Some(&value(sample)?))
            .map_err(|e| e.message)?;
        if files.is_empty()
            || files
                .iter()
                .any(|f| f.filename.is_empty() || f.content_type.is_empty() || f.bytes.is_empty())
        {
            return Err("an attachment reads empty".into());
        }
        Ok(())
    }

    fn unique_check_job(sample: &str) -> Result<(), String> {
        kernel_job(sample, |p| {
            crate::content::unique_check::check_of(p).is_some()
        })
    }
    fn comment_delete_job(sample: &str) -> Result<(), String> {
        kernel_job(sample, |p| {
            serde_json::from_value::<crate::content::comment_kind::DeleteJob>(p.clone()).is_ok()
        })
    }

    fn mail_secret(sample: &str) -> Result<(), String> {
        if crate::services::email::is_later_secret(&value(sample)?) {
            return Err("in a later format".into());
        }
        json::<crate::services::email::MailSecret>(sample)
    }

    const READERS: &[(&str, Reader)] = &[
        (
            "admin-confirm-pending.json",
            json::<crate::routes::admin_confirm::Pending>,
        ),
        ("batch-operation.json", batch_operation),
        ("cache-generation-entry.json", |s| {
            crate::cache::generation::parse_entry(
                &serde_json::from_str::<Vec<String>>(s).map_err(|e| e.to_string())?,
            )
            .map(drop)
            .ok_or_else(|| "no kind and site".into())
        }),
        ("cache-value.txt", cached::<Vec<String>>),
        ("cache-value-unnumbered.txt", cached::<Vec<String>>),
        (
            "chat-history.json",
            json::<Vec<crate::services::ai_chat::ChatTurn>>,
        ),
        ("comment-delete-job.json", comment_delete_job),
        ("comment-delete-job-unnumbered.json", comment_delete_job),
        ("cron-last-run.json", json::<crate::cron::LastCronRun>),
        ("cron-tap-cron-resume.json", json::<Vec<uuid::Uuid>>),
        ("csrf-tokens.json", |s| {
            let tokens = serde_json::from_str::<Vec<String>>(s).map_err(|e| e.to_string())?;
            if tokens
                .iter()
                .any(|t| crate::form::csrf::token_parts(t).is_none())
            {
                return Err("a token does not parse".into());
            }
            Ok(())
        }),
        (
            "data-export-parts.json",
            json::<Vec<crate::services::data_export::Part>>,
        ),
        (
            "external-login-pending.json",
            json::<crate::routes::external_login::Pending>,
        ),
        (
            "flash-messages.json",
            json::<Vec<crate::routes::flash::Message>>,
        ),
        ("form-state.json", json::<crate::form::FormState>),
        ("form-state-comment.json", json::<crate::form::FormState>),
        ("gather-export-job.json", gather_export_job),
        ("gather-export-job-unnumbered.json", gather_export_job),
        ("gather-export-parts.json", |s| {
            if crate::batch::uris_of(&value(s)?).is_empty() {
                return Err("no part".into());
            }
            Ok(())
        }),
        (
            "geocode-answer.json",
            json::<trovato_sdk::types::GeocodeResponse>,
        ),
        ("group-grants.json", json::<crate::group::rules::TypeGrants>),
        ("import-report.json", |s| {
            crate::import::job::report_from_json(value(s)?, false)
                .map(drop)
                .map_err(|e| e.to_string())
        }),
        ("kernel-batch-job.json", batch_job),
        ("kernel-batch-job-unnumbered.json", batch_job),
        ("mail-attachments.json", mail_attachments),
        ("mail-secret.json", mail_secret),
        ("mail-secret-unnumbered.json", mail_secret),
        (
            "mcp-session.json",
            json::<rmcp::transport::streamable_http_server::session::SessionState>,
        ),
        ("oauth-code.json", json::<crate::services::oauth::CodeData>),
        (
            "oidc-ceremony.json",
            json::<crate::routes::external_login::Ceremony>,
        ),
        ("page-entry.txt", cached::<crate::cache::page::Entry>),
        (
            "page-entry-unnumbered.txt",
            cached::<crate::cache::page::Entry>,
        ),
        (
            "recovery-flow.json",
            json::<crate::services::recovery_flow::RecoveryFlow>,
        ),
        (
            "recovery-grant.json",
            json::<crate::services::recovery_flow::RecoveryGrant>,
        ),
        (
            "search-settings.json",
            json::<crate::search::settings::SearchSettings>,
        ),
        (
            "session-registry-entry.json",
            json::<crate::services::session_registry::SessionEntry>,
        ),
        ("search-vectors-job.json", search_vectors_job),
        ("search-vectors-job-unnumbered.json", search_vectors_job),
        (
            "sign-in-pending.json",
            json::<crate::routes::sign_in::Waiting>,
        ),
        (
            "sitemap-boundaries.json",
            json::<crate::routes::sitemap_items::BoundaryList>,
        ),
        (
            "stage-publish-record.json",
            json::<crate::stage::review::StagePublishRecord>,
        ),
        ("unique-check-job.json", unique_check_job),
        (
            "webauthn-authentication.json",
            json::<crate::services::webauthn::PendingAuthentication>,
        ),
        (
            "webauthn-passkey.json",
            json::<webauthn_rs::prelude::Passkey>,
        ),
        (
            "webauthn-registration.json",
            json::<crate::services::webauthn::PendingRegistration>,
        ),
    ];

    fn sample(name: &str) -> String {
        std::fs::read_to_string(format!("{DIR}/{name}")).unwrap_or_else(|e| panic!("{name}: {e}"))
    }

    /// Every sample, read with the code that reads its format, still reads.
    #[test]
    fn every_committed_sample_still_reads() {
        let failed: Vec<String> = READERS
            .iter()
            .filter_map(|(name, read)| read(&sample(name)).err().map(|e| format!("{name}: {e}")))
            .collect();
        assert!(failed.is_empty(), "{failed:#?}");
    }

    /// Every file in the directory is read, so no format goes unchecked.
    #[test]
    fn every_sample_has_a_reader() {
        let mut files: Vec<String> = std::fs::read_dir(DIR)
            .expect("the samples")
            .map(|e| {
                e.expect("an entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        files.sort();
        let mut read: Vec<String> = READERS
            .iter()
            .map(|(name, _)| (*name).to_string())
            .chain(READ_ELSEWHERE.iter().map(|n| (*n).to_string()))
            .collect();
        read.sort();
        assert_eq!(files, read);
    }

    /// A field a later release added is ignored: each JSON sample still reads
    /// with one more field in every object at its top level.
    #[test]
    fn a_field_from_a_later_release_is_ignored() {
        let failed: Vec<String> = READERS
            .iter()
            .filter(|(name, _)| name.ends_with(".json"))
            .filter_map(|(name, read)| {
                let mut v: Value = serde_json::from_str(&sample(name)).expect("JSON");
                let objects: Vec<&mut Value> = match &mut v {
                    Value::Array(items) => items.iter_mut().collect(),
                    other => vec![other],
                };
                for o in objects {
                    if let Some(fields) = o.as_object_mut() {
                        fields.insert("from_a_later_release".into(), Value::Bool(true));
                    }
                }
                read(&v.to_string()).err().map(|e| format!("{name}: {e}"))
            })
            .collect();
        assert!(failed.is_empty(), "{failed:#?}");
    }
}
