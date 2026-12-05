//! Build account archives on disk and publish their bounded volumes through the file store.

use crate::{
    file::FileStorage,
    models::{Role, SiteConfig, User},
    services::{
        email::{EmailService, NewMail},
        session_registry::SessionRegistry,
    },
};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Postgres, Transaction};
use std::{
    io::{Read, Seek, Write},
    sync::Arc,
};
use tokio_stream::StreamExt;
use uuid::Uuid;
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

/// Write the version one document, fetching authored content one row at a time.
pub(crate) async fn write_document(
    pool: &PgPool,
    sessions: &SessionRegistry,
    user: &User,
    out: &mut (impl Write + Send),
) -> Result<()> {
    let roles: Vec<_> = Role::get_user_roles(pool, user.id)
        .await?
        .into_iter()
        .map(|r| r.name)
        .collect();
    let sessions:Vec<_>=sessions.list(user.id).await?.into_iter().map(|s|json!({"device_name":s.device_name,"user_agent":s.user_agent,"created_at":s.created_at,"last_seen":s.last_seen})).collect();
    let head = json!({"export_format":"trovato-data-export-1","site":{"name":SiteConfig::site_name(pool).await.unwrap_or_else(|_|"Trovato".into()),"exported_at":chrono::Utc::now().timestamp()},
        "account":{"id":user.id,"username":user.name,"email":user.mail,"created":user.created.timestamp(),"last_login":user.login.map(|t|t.timestamp()),"status":user.status,"is_admin":user.is_admin},
        "roles":roles,"sessions":sessions,"not_included":["Content you only viewed: this site keeps no reading history.","Session tokens and credential material."]});
    let mut prefix = serde_json::to_vec(&head)?;
    prefix.pop();
    out.write_all(&prefix)?;
    for (field, query) in [
        (
            "items",
            "SELECT to_jsonb(entry) FROM (SELECT id,type,title,status,created,changed,language,fields FROM item WHERE author_id=$1 AND ($2::uuid IS NULL OR tenant_id=$2) ORDER BY created DESC,id) entry",
        ),
        (
            "comments",
            "SELECT to_jsonb(entry) FROM (SELECT id,item_id,parent_id,subject,body,CASE status WHEN 0 THEN 'Unpublished' WHEN 1 THEN 'Published' WHEN 2 THEN 'Pending review' WHEN 3 THEN 'Spam' ELSE 'unknown ('||status||')' END AS status,created,changed FROM comment WHERE author_id=$1 AND ($2::uuid IS NULL OR tenant_id=$2) ORDER BY created DESC,id) entry",
        ),
    ] {
        write!(out, ",\"{field}\":[")?;
        let mut rows = sqlx::query_scalar::<_, Value>(query)
            .bind(user.id)
            .bind(crate::tenant_scope::tenant())
            .fetch(pool);
        let mut first = true;
        while let Some(row) = rows.next().await {
            if !first {
                out.write_all(b",")?;
            }
            serde_json::to_writer(&mut *out, &row?)?;
            first = false;
        }
        out.write_all(b"]")?;
    }
    out.write_all(b"}")?;
    Ok(())
}

#[derive(Serialize, Deserialize)]
struct Part {
    uri: String,
    size: u64,
}

/// The resources used to process jobs, shared by scheduled and manual cron runs.
#[derive(Clone)]
pub struct ArchiveWorker {
    /// Database holding the jobs and account content.
    pub pool: PgPool,
    /// Storage holding uploaded files and archive volumes.
    pub storage: Arc<dyn FileStorage>,
    /// Account session metadata.
    pub sessions: Arc<SessionRegistry>,
    /// Outbox when mail is configured.
    pub mail: Option<Arc<EmailService>>,
    /// Site address used in notifications.
    pub site_url: String,
    /// Maximum bytes per downloadable volume.
    pub part_max: usize,
    /// Lifetime of a completed archive.
    pub retention_hours: u32,
}

impl ArchiveWorker {
    /// Expire due archives and process one waiting request.
    pub async fn run(&self) -> Result<()> {
        loop {
            let mut tx = self.pool.begin().await?;
            let due=sqlx::query_as::<_,(Uuid,Value)>("SELECT id,parts FROM data_export_job WHERE status='ready' AND expires_at<=now() ORDER BY expires_at LIMIT 1 FOR UPDATE SKIP LOCKED").fetch_optional(&mut *tx).await?;
            let Some((id, parts)) = due else { break };
            remove_parts(&*self.storage, parts).await?;
            sqlx::query("UPDATE data_export_job SET status='expired',parts='[]' WHERE id=$1")
                .bind(id)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
        }
        let mut tx = self.pool.begin().await?;
        let job=sqlx::query_as::<_,(Uuid,Uuid,Option<Uuid>,Value)>("SELECT id,user_id,tenant_id,parts FROM data_export_job WHERE status='queued' OR (status='running' AND started_at<now()-interval '10 minutes') ORDER BY requested_at LIMIT 1 FOR UPDATE SKIP LOCKED").fetch_optional(&mut *tx).await?;
        let Some((id, owner, tenant, old_parts)) = job else {
            return Ok(());
        };
        remove_parts(&*self.storage, old_parts).await?;
        let user = User::find_by_id(&self.pool, owner)
            .await?
            .context("export owner disappeared")?;
        sqlx::query("UPDATE data_export_job SET status='running',started_at=now(),attempts=attempts+1,parts='[]' WHERE id=$1").bind(id).execute(&mut *tx).await?;
        let archive = crate::tenant_scope::for_job(tenant, self.build(&user)).await;
        let (mut file, missing) = match archive {
            Ok(archive) => archive,
            Err(e) => {
                self.fail(&mut tx, id, &user, &e).await?;
                tx.commit().await?;
                return Ok(());
            }
        };
        let cap = u64::try_from(self.part_max)?.max(1);
        let length = file.metadata()?.len();
        let prefix = hex::encode(rand::random::<[u8; 32]>());
        let parts: Vec<_> = (0..length.div_ceil(cap))
            .map(|n| Part {
                uri: format!("local://data-export/{prefix}/part-{}.zip", n + 1),
                size: (length - n * cap).min(cap),
            })
            .collect();
        // Persist the complete cleanup list before the first external write.
        sqlx::query("UPDATE data_export_job SET parts=$2,started_at=clock_timestamp() WHERE id=$1")
            .bind(id)
            .bind(serde_json::to_value(&parts)?)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        let mut tx = self.pool.begin().await?;
        if sqlx::query_scalar::<_,Uuid>("SELECT id FROM data_export_job WHERE id=$1 AND status='running' AND parts=$2 FOR UPDATE").bind(id).bind(serde_json::to_value(&parts)?).fetch_optional(&mut *tx).await?.is_none(){return Ok(());}
        for part in &parts {
            let mut bytes = vec![0; usize::try_from(part.size)?];
            file.read_exact(&mut bytes)?;
            if let Err(e) = self.storage.write(&part.uri, &bytes).await {
                remove_parts(&*self.storage, serde_json::to_value(&parts)?).await?;
                self.fail(&mut tx, id, &user, &e).await?;
                tx.commit().await?;
                return Ok(());
            }
        }
        sqlx::query("UPDATE data_export_job SET status='ready',finished_at=now(),expires_at=now()+$2*interval '1 hour',missing=$3 WHERE id=$1").bind(id).bind(f64::from(self.retention_hours)).bind(missing).execute(&mut *tx).await?;
        self.notify(
            &mut tx,
            id,
            &user,
            "Your data archive is ready",
            &format!("Missing files: {missing}."),
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn notify(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        id: Uuid,
        user: &User,
        subject: &str,
        message: &str,
    ) -> Result<()> {
        if let Some(mail) = &self.mail
            && !user.mail.trim().is_empty()
        {
            let text = format!(
                "{subject}. {message}\n\nSign in at {}/user/data-export",
                self.site_url.trim_end_matches('/')
            );
            mail.queue(
                &mut **tx,
                NewMail::account("data_export", &user.mail, subject, &text)
                    .dedupe(format!("data-export-{id}")),
            )
            .await?;
        }
        Ok(())
    }

    async fn fail(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        id: Uuid,
        user: &User,
        error: &anyhow::Error,
    ) -> Result<()> {
        sqlx::query("UPDATE data_export_job SET status='failed',finished_at=now(),error=$2,parts='[]' WHERE id=$1").bind(id).bind(format!("{error:#}")).execute(&mut **tx).await?;
        self.notify(
            tx,
            id,
            user,
            "Your data archive could not be prepared",
            "You can request another archive.",
        )
        .await
    }

    async fn build(&self, user: &User) -> Result<(std::fs::File, i64)> {
        let file = tempfile::tempfile()?;
        let mut zip = ZipWriter::new(file);
        let deflate = SimpleFileOptions::default()
            .large_file(true)
            .compression_method(CompressionMethod::Deflated);
        let stored = SimpleFileOptions::default()
            .large_file(true)
            .compression_method(CompressionMethod::Stored);
        zip.start_file("export.json", deflate)?;
        write_document(&self.pool, &self.sessions, user, &mut zip).await?;
        let mut rows=sqlx::query_as::<_,(Uuid,String,String,String,i64)>("SELECT id,filename,uri,filemime,filesize FROM file_managed WHERE owner_id=$1 AND ($2::uuid IS NULL OR tenant_id=$2) ORDER BY id").bind(user.id).bind(crate::tenant_scope::tenant()).fetch(&self.pool);
        let mut manifest = Vec::new();
        let mut missing = 0;
        while let Some(row) = rows.next().await {
            let (id, name, uri, mime, size) = row?;
            let safe: String = name
                .chars()
                .map(|c| {
                    if c.is_alphanumeric() || c == '-' || c == '_' || c == '.' {
                        c
                    } else {
                        '_'
                    }
                })
                .collect();
            let safe = safe.trim_matches('.');
            let path = format!("files/{id}/{}", if safe.is_empty() { "file" } else { safe });
            let mut entry = json!({"id":id,"original_name":name,"mime_type":mime,"size":size,"path":null,"part":null,"sha256":null});
            if let Ok(mut source) = self.storage.read_stream(&uri, None).await {
                zip.start_file(&path, stored)?;
                let mut digest = Sha256::new();
                let mut count = 0u64;
                let mut complete = true;
                while let Some(chunk) = source.stream.next().await {
                    let Ok(bytes) = chunk else {
                        complete = false;
                        break;
                    };
                    zip.write_all(&bytes)?;
                    digest.update(&bytes);
                    count += bytes.len() as u64;
                }
                if complete && count == source.total {
                    entry["sha256"] = json!(hex::encode(digest.finalize()));
                    entry["path"] = json!(path);
                    entry["size"] = json!(count);
                } else {
                    zip.abort_file()?;
                }
            }
            if entry["path"].is_null() {
                entry["missing"] = json!(true);
                missing += 1;
            }
            manifest.push(entry);
        }
        let mut archive = zip.finish_into_readable()?;
        for entry in &mut manifest {
            if let Some(path) = entry["path"].as_str() {
                let start = archive.by_name(path)?.header_start();
                entry["part"] = json!(1 + start / self.part_max.max(1) as u64);
            }
        }
        let mut zip = ZipWriter::new_append(archive.into_inner())?;
        zip.start_file("manifest.json", deflate)?;
        serde_json::to_writer(&mut zip, &manifest)?;
        let mut file = zip.finish()?;
        file.rewind()?;
        Ok((file, missing))
    }
}

async fn remove_parts(storage: &dyn FileStorage, parts: Value) -> Result<()> {
    for part in serde_json::from_value::<Vec<Part>>(parts)? {
        if storage.exists(&part.uri).await? {
            storage.delete(&part.uri).await?;
        }
    }
    Ok(())
}

pub(crate) async fn remove_for_user(
    tx: &mut Transaction<'_, Postgres>,
    storage: &dyn FileStorage,
    owner: Uuid,
) -> Result<()> {
    let rows = sqlx::query_scalar::<_, Value>(
        "SELECT parts FROM data_export_job WHERE user_id=$1 FOR UPDATE",
    )
    .bind(owner)
    .fetch_all(&mut **tx)
    .await?;
    for parts in rows {
        remove_parts(storage, parts).await?;
    }
    Ok(())
}
