//! Build account archives on disk and publish their bounded volumes through the file store.

use crate::{
    content::ItemService,
    display::link_targets,
    file::FileStorage,
    models::{Role, SiteConfig, User, tenant::DEFAULT_TENANT_ID},
    permissions::PermissionService,
    plugin::field_guards,
    services::{
        email::{EmailService, NewMail},
        session_registry::SessionRegistry,
    },
    tap::UserContext,
    tenant_scope,
};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Postgres, Transaction};
use std::{
    collections::{HashMap, HashSet},
    io::{Seek, Write},
    sync::Arc,
};
use tokio_stream::StreamExt;
use trovato_sdk::types::FieldDefinition;
use uuid::Uuid;
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

/// What the document needs besides the database: the site's absolute address
/// for ids, and the plugin dispatch for `tap_user_export`.
pub(crate) struct ExportContext<'a> {
    /// Absolute site address.
    pub base_url: &'a str,
    /// Dispatcher for `tap_user_export`.
    pub dispatcher: &'a crate::tap::TapDispatcher,
    /// Host services a plugin's export call reaches.
    pub services: &'a crate::tap::RequestServices,
}

/// The path an uploaded file takes in the archive.
pub(crate) fn archive_path(id: Uuid, name: &str) -> String {
    let safe = crate::file::service::sanitize_filename(name);
    let safe = safe.trim_matches('.');
    format!("files/{id}/{}", if safe.is_empty() { "file" } else { safe })
}

fn stamp(row: &Value, key: &str) -> Option<String> {
    row[key]
        .as_i64()
        .and_then(|t| chrono::DateTime::from_timestamp(t, 0))
        .map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
}

fn render(value: &Value, default_format: &str) -> String {
    let (text, format) = match value {
        Value::Object(o) => (
            o.get("value").and_then(Value::as_str),
            o.get("format")
                .and_then(Value::as_str)
                .unwrap_or(default_format),
        ),
        Value::String(s) => (Some(s.as_str()), default_format),
        _ => (None, default_format),
    };
    text.map(|t| crate::content::FilterPipeline::for_format(format).process(t))
        .unwrap_or_default()
}

type OwnedFiles = std::collections::HashMap<Uuid, (String, String)>;

/// Shape one authored item as an ActivityStreams 2.0 object.
///
/// An attachment is a file the item references (`references::files_of`)
/// that the archive actually holds: `files` is the owner's uploads and
/// `unavailable` the ones whose bytes could not be read into the archive.
fn item_object(
    row: &Value,
    base: &str,
    profile: &str,
    files: &OwnedFiles,
    unavailable: &std::collections::HashSet<Uuid>,
) -> Value {
    let id = row["id"].as_str().unwrap_or_default();
    let title = row["title"].as_str().unwrap_or_default();
    // What only the kernel reads of a menu link is not the account's.
    let fields = if row["type"] == crate::content::menu_link_kind::MENU_LINK_TYPE {
        crate::models::menu_link_store::without_own_keys(&row["fields"])
    } else {
        std::borrow::Cow::Borrowed(&row["fields"])
    };
    let mut referenced: Vec<Uuid> = row["file_ids"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str()?.parse().ok())
        .filter(|file| !unavailable.contains(file))
        .collect();
    referenced.sort();
    referenced.dedup();
    let mut attachments: Vec<_> = referenced
        .iter()
        .filter_map(|file| files.get(file).map(|owned| (file, owned)))
        .map(|(file, (name, mime))| {
            let kind = if mime.starts_with("image/") {
                "Image"
            } else {
                "Document"
            };
            json!({"type": kind, "name": name, "mediaType": mime, "url": archive_path(*file, name)})
        })
        .collect();
    attachments.sort_by_key(|a| a["url"].as_str().map(str::to_owned));
    let mut object = json!({
        "type": if row["has_title"].as_bool().unwrap_or(true) { "Article" } else { "Note" },
        "id": format!("{base}/item/{id}"),
        "attributedTo": profile,
        "published": stamp(row, "created"),
        "updated": stamp(row, "changed"),
        "content": fields
            .get("body")
            .or_else(|| fields.get("field_body"))
            .map(|b| render(b, "plain_text"))
            .unwrap_or_default(),
        "mediaType": "text/html",
        "trovato:id": id,
        "trovato:type": row["type"],
        "trovato:revision_id": row["current_revision_id"],
        "trovato:status": row["status"],
        "trovato:language": row["language"],
        "trovato:fields": fields,
    });
    // A translation is the words of another item, which its fields follow.
    if let Some(original) = row["translation_of"].as_str() {
        object["trovato:translation_of"] = json!(format!("{base}/item/{original}"));
    }
    if !title.is_empty() {
        object["name"] = json!(title);
    }
    if !attachments.is_empty() {
        object["attachment"] = json!(attachments);
    }
    object
}

/// What a person may see of the fields their comments of one site and type hold
/// beside a comment's own.
#[derive(Debug, Clone, Default)]
pub(crate) struct Viewable {
    /// The fields.
    fields: Vec<FieldDefinition>,
    /// The items their links lead to that the person may open.
    linked: HashSet<Uuid>,
}

/// What a person may see of the fields their comments hold, as
/// [`viewable_fields`] decided it.
#[derive(Debug, Clone, Default)]
pub(crate) struct ViewableFields {
    /// By the site and the type of the comment.
    by_type: HashMap<(Uuid, String), Viewable>,
    /// Whether some of it could not be decided, and is not in `by_type`.
    undecided: bool,
}

/// How many of the items links lead to are read and decided at a time.
const LINKS_AT_ONCE: usize = 500;

/// Those of the items the links in `fields` lead to, in the comments of `user` of
/// the type `item_type` on `site`, that `viewer` may open.
async fn linked_items(
    pool: &PgPool,
    items: &ItemService,
    viewer: &UserContext,
    (site, item_type): (Uuid, &str),
    fields: &[FieldDefinition],
) -> Result<HashSet<Uuid>> {
    let links: Vec<&str> = link_targets::link_fields(fields).collect();
    let mut linked = HashSet::new();
    if links.is_empty() {
        return Ok(linked);
    }
    let named: Vec<String> = sqlx::query_scalar(crate::models::comment::EXPORT_LINKS_SQL)
        .bind(viewer.id)
        .bind(site)
        .bind(item_type)
        .bind(links)
        .fetch_all(pool)
        .await
        .context("failed to read what the links of comments lead to")?;
    let named: Vec<Uuid> = named.iter().filter_map(|id| id.parse().ok()).collect();
    for some in named.chunks(LINKS_AT_ONCE) {
        let some = some.iter().copied().collect();
        linked.extend(link_targets::try_viewable(items, viewer, &some).await?);
    }
    Ok(linked)
}

/// Decide what `user` may see of the fields their comments hold: once for each
/// type, with their own roles on the site the comments are on, whoever asked for
/// the export and whatever runs it. The items their links lead to are decided
/// with them, [`LINKS_AT_ONCE`] at a time.
///
/// Asked right before the document is written, which reads the comments as they
/// are then: what is decided earlier can be taken from the person before that.
/// What cannot be decided is withheld and logged by name, and the document says
/// that something was left out; so is everything while a plugin that guards fields
/// is missing or does not answer ([`crate::plugin::field_guards`]).
pub(crate) async fn viewable_fields(
    pool: &PgPool,
    items: Option<Arc<ItemService>>,
    permissions: &PermissionService,
    user: &User,
) -> ViewableFields {
    let mut viewable = ViewableFields::default();
    let held =
        sqlx::query_as::<_, (Uuid, String, Vec<String>)>(crate::models::comment::EXPORT_FIELDS_SQL)
            .bind(user.id)
            .bind(tenant_scope::tenant())
            .fetch_all(pool)
            .await;
    let held = match held {
        Ok(held) => held,
        Err(e) => {
            tracing::error!(error = %e, user_id = %user.id, "the added fields of comments are left out of a data export");
            viewable.undecided = true;
            return viewable;
        }
    };
    for (site, item_type, names) in held {
        let decide = async {
            let items = items.as_ref().context("no item service")?;
            let viewer = permissions.user_context_fresh(user).await?;
            let fields = items
                .viewable_added_fields(&viewer, &item_type, &names)
                .await?;
            let linked = linked_items(pool, items, &viewer, (site, &item_type), &fields).await?;
            anyhow::Ok((
                Viewable { fields, linked },
                items.hides_every_field(&viewer),
            ))
        };
        let decide = field_guards::noting_failures(decide);
        // A job over every site of a hosted install is in no site's scope.
        let (decided, unanswered) =
            if tenant_scope::current().is_none() && crate::background_fair::hosted() {
                let scope = tenant_scope::Scope {
                    tenant: site,
                    network_host: site == DEFAULT_TENANT_ID,
                };
                tenant_scope::scope(scope, decide).await
            } else {
                decide.await
            };
        match decided {
            Ok((fields, hidden)) => {
                viewable.undecided |= hidden || unanswered;
                viewable.by_type.insert((site, item_type), fields);
            }
            Err(e) => {
                viewable.undecided = true;
                tracing::error!(error = %e, user_id = %user.id, item_type, "the added fields of a comment type are left out of a data export");
            }
        }
    }
    viewable
}

/// What the comment `row` holds in the fields its type adds that are among
/// `viewable`, a link to an item that is not left out as on the comment's page;
/// `None` for nothing. A reference is the id stored, which a page's data give
/// whether the item is shown or not.
fn fields_shown(row: &Value, viewable: &ViewableFields) -> Option<Value> {
    let site = row["tenant_id"].as_str()?.parse().ok()?;
    let may = viewable
        .by_type
        .get(&(site, row["type"].as_str()?.to_string()))?;
    let shown: serde_json::Map<String, Value> = row["fields"]
        .as_object()?
        .iter()
        .filter(|(name, _)| may.fields.iter().any(|f| f.field_name == **name))
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    let mut shown = Value::Object(shown);
    link_targets::drop_hidden(&mut shown, &may.fields, &may.linked);
    shown
        .as_object()
        .is_some_and(|shown| !shown.is_empty())
        .then_some(shown)
}

/// Shape one authored comment as an ActivityStreams 2.0 `Note`.
fn comment_object(row: &Value, base: &str, profile: &str, viewable: &ViewableFields) -> Value {
    let id = row["id"].as_str().unwrap_or_default();
    let item = row["item_id"].as_str().unwrap_or_default();
    let reply = match row["parent_id"].as_str() {
        Some(parent) => format!("{base}/item/{item}#comment-{parent}"),
        None => format!("{base}/item/{item}"),
    };
    let mut object = json!({
        "type": "Note",
        "id": format!("{base}/item/{item}#comment-{id}"),
        "inReplyTo": reply,
        "attributedTo": profile,
        "published": stamp(row, "created"),
        "updated": stamp(row, "changed"),
        "content": render(&row["body"], row["body_format"].as_str().unwrap_or("filtered_html")),
        "mediaType": "text/html",
        "trovato:id": id,
        "trovato:item_id": item,
        "trovato:parent_id": row["parent_id"],
        "trovato:status": row["status"],
    });
    if let Some(subject) = row["subject"].as_str().filter(|s| !s.is_empty()) {
        object["name"] = json!(subject);
    }
    // What the comment holds in the fields its type adds, whoever put it there:
    // those the person may see. An item gives every field it stores.
    if let Some(fields) = fields_shown(row, viewable) {
        object["trovato:fields"] = fields;
    }
    object
}

/// What the plugins answered: data by plugin name, and the plugins that failed.
pub(crate) type PluginData = (serde_json::Map<String, Value>, Vec<Value>);

/// Ask every plugin that implements `tap_user_export` for the account's data.
///
/// Each answer lands under its own plugin's name, whatever name the answer
/// claims, so one plugin cannot overwrite another's key. A plugin that fails,
/// or answers with something that is not a list of data sets, is named in the
/// second value instead and the export carries on.
pub(crate) async fn plugin_data(context: &ExportContext<'_>, user_id: Uuid) -> PluginData {
    use crate::tap::DispatchOutcome;
    let input = json!({"user_id": user_id.to_string()}).to_string();
    let mut data = serde_json::Map::new();
    let mut errors = Vec::new();
    for plugin in context.dispatcher.handler_plugins("tap_user_export") {
        let state = crate::tap::RequestState::new(
            crate::tap::UserContext::authenticated(user_id, Vec::new()),
            context.services.clone(),
        );
        let outcome = Box::pin(context.dispatcher.dispatch_to_plugin_outcome(
            "tap_user_export",
            &input,
            &plugin,
            state,
        ))
        .await;
        let reason = match outcome {
            DispatchOutcome::Ok(result) => {
                match serde_json::from_str::<Vec<trovato_sdk::types::UserExportData>>(
                    &result.output,
                ) {
                    Ok(sets) => {
                        data.insert(
                            plugin,
                            sets.into_iter()
                                .map(|set| {
                                    json!({"data_type": set.data_type, "records": set.records})
                                })
                                .collect(),
                        );
                        continue;
                    }
                    Err(_) => "invalid JSON: expected a list of data sets",
                }
            }
            DispatchOutcome::NoHandler => continue,
            DispatchOutcome::CpuExhausted => "used its whole CPU budget",
            DispatchOutcome::WallClockExceeded => "timed out",
            DispatchOutcome::Failed(_) => "the call failed",
        };
        errors.push(json!({"plugin": plugin, "error": reason}));
    }
    add_rows_on_sites(context, user_id, &mut data, &mut errors).await;
    (data, errors)
}

/// Add to the audit log's data the rows the account left on sites as a network
/// administrator. The rows themselves name nobody, so the plugin, which reads by
/// account, does not find them; who left them is the kernel's own record, which
/// no plugin reads. They are left out of an archive asked for on a site's own host:
/// nobody is told there.
async fn add_rows_on_sites(
    context: &ExportContext<'_>,
    user_id: Uuid,
    data: &mut serde_json::Map<String, Value>,
    errors: &mut Vec<Value>,
) {
    use crate::services::audit::AUDIT_LOG_PLUGIN;
    let Some(Value::Array(sets)) = data.get_mut(AUDIT_LOG_PLUGIN) else {
        return;
    };
    if crate::tenant_scope::write_tenant() != crate::models::tenant::DEFAULT_TENANT_ID {
        return;
    }
    let rows: sqlx::Result<Vec<Value>> = sqlx::query_scalar(
        "SELECT to_jsonb(e) FROM ( \
           SELECT r.id, r.action, r.entity_type, n.entity_id, n.user_id, n.ip_address, \
                  n.details, r.created \
           FROM audit_network_actor n JOIN audit_log r ON r.id = n.row_id \
           WHERE n.user_id = $1 ORDER BY r.created DESC, r.id) e",
    )
    .bind(user_id)
    .fetch_all(&context.services.db)
    .await;
    match rows {
        Ok(rows) if rows.is_empty() => {}
        Ok(rows) => sets.push(json!({"data_type": "audit_log", "records": rows})),
        Err(error) => {
            tracing::error!(%error, "failed to read a network administrator's rows on sites");
            errors.push(json!({
                "plugin": AUDIT_LOG_PLUGIN,
                "error": "the rows left on sites could not be read",
            }));
        }
    }
}

/// Write the version two document, fetching authored content one row at a time.
/// `viewable` is what [`viewable_fields`] decided for `user`.
/// With `fields_withheld` an account that is no administrator's gets its items
/// without their fields: a plugin that guards fields is missing, and only it
/// knows which of them its author may not read ([`crate::plugin::field_guards`]).
#[allow(clippy::too_many_arguments)] // One document's parts, each from another source.
pub(crate) async fn write_document(
    conn: &mut sqlx::PgConnection,
    sessions: &SessionRegistry,
    base_url: &str,
    fields_withheld: bool,
    plugins: PluginData,
    viewable: &ViewableFields,
    unavailable: &std::collections::HashSet<Uuid>,
    user: &User,
    out: &mut (impl Write + Send),
) -> Result<()> {
    let held = Role::get_user_roles(&mut *conn, user.id).await?;
    // The export format keeps `account.is_admin`: true when the account holds
    // a role with the every permission setting.
    let administrator = held.iter().any(|r| r.is_admin);
    let fields_withheld = fields_withheld && !administrator;
    let roles: Vec<_> = held.into_iter().map(|r| r.name).collect();
    let sessions: Vec<_> = sessions
        .list(user.id)
        .await?
        .into_iter()
        .map(|session| {
            json!({
                "device_name": session.device_name,
                "user_agent": session.user_agent,
                "created_at": session.created_at,
                "last_seen": session.last_seen
            })
        })
        .collect();
    let (plugins, plugin_errors) = plugins;
    let base = base_url.trim_end_matches('/');
    let profile = format!("{base}/user/{}", user.id);
    let files: OwnedFiles = sqlx::query_as::<_, (Uuid, String, String)>(
        "SELECT id,filename,filemime FROM file_managed WHERE owner_id=$1 AND ($2::uuid IS NULL OR tenant_id=$2)",
    )
    .bind(user.id)
    .bind(crate::tenant_scope::tenant())
    .fetch_all(&mut *conn)
    .await?
    .into_iter()
    .map(|(id, name, mime)| (id, (name, mime)))
    .collect();
    let mut not_included = vec![
        "Content you only viewed: this site keeps no reading history.",
        "Session tokens and credential material.",
    ];
    // Without the names of the fields, which nobody decided the person may know.
    if viewable.undecided {
        not_included.push("Some fields of your comments.");
    }
    if fields_withheld {
        not_included.push(
            "The text and other fields of your content and your profile: they are unavailable at the moment. \
             Ask for another export later.",
        );
    }
    let head = json!({
        "@context": ["https://www.w3.org/ns/activitystreams", {"trovato": "https://trovato.rs/ns#"}],
        "export_format": "trovato-data-export-2",
        "site": {
            "name": SiteConfig::site_name_here(&mut *conn).await.unwrap_or_else(|_| "Trovato".into()),
            "exported_at": chrono::Utc::now().timestamp()
        },
        "account": {
            "id": user.id, "username": user.name, "email": user.mail, "url": profile,
            "created": user.created.timestamp(), "last_login": user.login.map(|t| t.timestamp()),
            "status": user.status, "is_admin": administrator
        },
        "consent": {
            "given": user.consent_given,
            "date": user.consent_date.map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)),
            "policy_version": user.consent_version,
            "data_retention_days": user.data_retention_days
        },
        "roles": roles,
        "sessions": sessions,
        "plugins": plugins,
        "plugin_errors": plugin_errors,
        "not_included": not_included
    });
    let mut prefix = serde_json::to_vec(&head)?;
    prefix.pop();
    out.write_all(&prefix)?;
    for (field, query) in [
        (
            "items",
            "SELECT to_jsonb(entry) FROM (SELECT id,current_revision_id,type,title,status,created,changed,language,fields,CASE WHEN kind=8 THEN host_id END AS translation_of,COALESCE((SELECT t.has_title FROM item_type_of(item.tenant_id,item.type) t),true) AS has_title,COALESCE((SELECT jsonb_agg(f.id) /*FILES*/),'[]'::jsonb) AS file_ids FROM item WHERE author_id=$1 AND /*WORDS*/ AND /*NO_PROFILE*/ AND ($2::uuid IS NULL OR tenant_id=$2) ORDER BY created DESC,id) entry",
        ),
        (
            // What the person says about themselves, and in which languages.
            "profile_fields",
            "SELECT to_jsonb(entry) FROM (SELECT id,changed,language,fields FROM item WHERE ((author_id=$1 AND kind=4) \
             OR (kind=8 AND host_id=(SELECT p.id FROM item p WHERE p.author_id=$1 AND p.kind=4))) \
             AND ($2::uuid IS NULL OR tenant_id=$2) ORDER BY kind,language) entry",
        ),
        ("comments", crate::models::comment::EXPORT_SQL),
        (
            "votes",
            // The user's own votes only. A vote carries no site column, so a site scoped
            // export keeps the votes on targets of that site.
            "SELECT to_jsonb(entry) FROM (SELECT kind,target_type,target_id,value,reaction,created,changed FROM vote WHERE user_id=$1 AND ($2::uuid IS NULL \
             OR EXISTS (SELECT 1 FROM item i WHERE vote.target_type='item' AND i.id=vote.target_id AND i.tenant_id=$2) \
             OR /*ON_SITE_COMMENT*/) ORDER BY created DESC,id) entry",
        ),
    ] {
        write!(out, ",\"{field}\":[")?;
        let query = query
            .replace("/*FILES*/", &crate::content::references::files_of("item"))
            .replace("/*WORDS*/", crate::content::kind::not_comment_predicate())
            .replace(
                "/*NO_PROFILE*/",
                crate::content::profile_kind::NO_PROFILE_SQL,
            )
            .replace(
                "/*ON_SITE_COMMENT*/",
                crate::models::comment::VOTE_IS_ON_SITE_SQL,
            );
        let mut rows = sqlx::query_scalar::<_, Value>(sqlx::AssertSqlSafe(query))
            .bind(user.id)
            .bind(crate::tenant_scope::tenant())
            .fetch(&mut *conn);
        let mut first = true;
        while let Some(row) = rows.next().await {
            if !first {
                out.write_all(b",")?;
            }
            let mut row = row?;
            if fields_withheld && matches!(field, "items" | "profile_fields") {
                row["fields"] = json!({});
                if field == "items" {
                    row["file_ids"] = json!([]);
                }
            }
            let object = if field == "items" {
                item_object(&row, base, &profile, &files, unavailable)
            } else if field == "comments" {
                comment_object(&row, base, &profile, viewable)
            } else {
                row
            };
            serde_json::to_writer(&mut *out, &object)?;
            first = false;
        }
        out.write_all(b"]")?;
    }
    out.write_all(b"}")?;
    Ok(())
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Part {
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
    /// Canonical addresses for jobs requested on a hosted site.
    pub domains: Arc<crate::middleware::TenantDirectory>,
    /// Maximum bytes per downloadable volume.
    pub part_max: usize,
    /// Lifetime of a completed archive.
    pub retention_hours: u32,
    /// Dispatcher for `tap_user_export`.
    pub dispatcher: Arc<crate::tap::TapDispatcher>,
    /// Host services a plugin's export call reaches.
    pub tap_services: crate::tap::RequestServices,
    /// What the account of an archive may do, for the fields of its comments.
    pub permissions: PermissionService,
}

impl ArchiveWorker {
    /// Expire due archives and process one waiting request.
    pub async fn run(&self) -> Result<()> {
        loop {
            let mut tx = self.pool.begin().await?;
            let due = sqlx::query_as::<_, (Uuid,Value)>(
                "SELECT id, parts FROM data_export_job
                 WHERE (status='ready' AND expires_at <= now()) OR (status='failed' AND parts <> '[]')
                 ORDER BY expires_at LIMIT 1 FOR UPDATE SKIP LOCKED",
            ).fetch_optional(&mut *tx).await?;
            let Some((id, parts)) = due else {
                break;
            };
            remove_parts(&*self.storage, parts).await?;
            sqlx::query(
                "UPDATE data_export_job SET parts='[]',
                 status=CASE WHEN status='ready' THEN 'expired' ELSE status END WHERE id=$1",
            )
            .bind(id)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
        }
        let mut tx = self.pool.begin().await?;
        let hosted = crate::background_fair::hosted();
        // On a `host` mode install the sites take turns: the job claimed is
        // the oldest of the first site after the one served last, in site
        // order, wrapping round (BG66b). Otherwise the oldest job.
        let turn: Uuid = if hosted {
            sqlx::query_scalar(
                "SELECT cursor FROM background_turn WHERE resource='export' FOR UPDATE",
            )
            .fetch_optional(&mut *tx)
            .await?
            .unwrap_or_default()
        } else {
            Uuid::nil()
        };
        let job = sqlx::query_as::<_, (Uuid,Uuid,Option<Uuid>,Value)>(
            "SELECT id,user_id,tenant_id,parts FROM data_export_job
             WHERE status='queued' OR (status='running' AND started_at < now() - interval '10 minutes')
             ORDER BY ($1 AND COALESCE(tenant_id, '00000000-0000-0000-0000-000000000000'::uuid) <= $2),
                      CASE WHEN $1 THEN COALESCE(tenant_id, '00000000-0000-0000-0000-000000000000'::uuid) END,
                      requested_at
             LIMIT 1 FOR UPDATE SKIP LOCKED",
        )
        .bind(hosted)
        .bind(turn)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((id, owner, tenant, old_parts)) = job else {
            return Ok(());
        };
        if hosted {
            sqlx::query(
                "INSERT INTO background_turn (resource, cursor) VALUES ('export', $1)
                 ON CONFLICT (resource) DO UPDATE SET cursor = EXCLUDED.cursor, updated = now()",
            )
            .bind(tenant.unwrap_or_default())
            .execute(&mut *tx)
            .await?;
        }
        remove_parts(&*self.storage, old_parts).await?;
        let attempt: i32 = sqlx::query_scalar(
            "UPDATE data_export_job SET status='running', started_at=clock_timestamp(),
             attempts=attempts+1, parts='[]' WHERE id=$1 RETURNING attempts",
        )
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        crate::tenant_scope::for_job(tenant, self.process(id, owner, attempt)).await
    }

    async fn lock_attempt(
        &self,
        id: Uuid,
        attempt: i32,
    ) -> Result<Option<Transaction<'_, Postgres>>> {
        let mut tx = self.pool.begin().await?;
        let owned = sqlx::query_scalar::<_, Uuid>(
            "SELECT id FROM data_export_job WHERE id=$1 AND status='running' AND attempts=$2 FOR UPDATE",
        ).bind(id).bind(attempt).fetch_optional(&mut *tx).await?;
        Ok(owned.map(|_| tx))
    }

    async fn process(&self, id: Uuid, owner: Uuid, attempt: i32) -> Result<()> {
        let Some(mut tx) = self.lock_attempt(id, attempt).await? else {
            return Ok(());
        };
        let user = sqlx::query_as::<_, User>("SELECT * FROM users WHERE id=$1")
            .bind(owner)
            .fetch_optional(&mut *tx)
            .await?
            .context("export owner disappeared")?;
        let archive = Box::pin(self.build(&mut tx, &user)).await;
        let (file, missing) = match archive {
            Ok(archive) => archive,
            Err(e) => {
                // A failed content query can leave its transaction aborted.
                tx.rollback().await?;
                if let Some(mut failure) = self.lock_attempt(id, attempt).await? {
                    self.fail(&mut failure, id, &user, &e).await?;
                    failure.commit().await?;
                }
                return Ok(());
            }
        };
        let cap = u64::try_from(self.part_max)?.max(1);
        let length = file.metadata()?.len();
        let prefix = hex::encode(rand::random::<[u8; 32]>());
        let parts: Vec<_> = (0..length.div_ceil(cap))
            .map(|n| Part {
                uri: crate::file::address::uri_of(&format!(
                    "data-export/{prefix}/part-{}.zip",
                    n + 1
                )),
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
        let Some(mut tx) = self.lock_attempt(id, attempt).await? else {
            return Ok(());
        };
        if let Err(e) = self.store_parts(file, &parts).await {
            self.fail(&mut tx, id, &user, &e).await?;
            tx.commit().await?;
            return Ok(());
        }
        sqlx::query(
            "UPDATE data_export_job SET status='ready', finished_at=clock_timestamp(),
             expires_at=clock_timestamp() + $2 * interval '1 hour', missing=$3 WHERE id=$1",
        )
        .bind(id)
        .bind(f64::from(self.retention_hours))
        .bind(missing)
        .execute(&mut *tx)
        .await?;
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

    async fn store_parts(&self, file: std::fs::File, parts: &[Part]) -> Result<()> {
        use tokio::io::AsyncReadExt;
        let mut file = tokio::fs::File::from_std(file);
        for part in parts {
            let mut bytes = vec![0; usize::try_from(part.size)?];
            file.read_exact(&mut bytes).await?;
            self.storage.write_bytes(&part.uri, bytes.into()).await?;
        }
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
            // A site's job gets the marker, filled with its primary domain when the
            // mail is sent; the network and a single site keep this worker's `SITE_URL`.
            let base = Some(mail.link_base())
                .filter(|base| base.contains(crate::services::email::SITE_URL_MARKER))
                .unwrap_or_else(|| self.site_url.clone());
            let text = format!(
                "{subject}. {message}\n\nSign in at {}/user/data-export",
                base.trim_end_matches('/')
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
        sqlx::query(
            "UPDATE data_export_job SET status='failed', finished_at=clock_timestamp(), error=$2 WHERE id=$1",
        )
        .bind(id)
        .bind(format!("{error:#}"))
        .execute(&mut **tx)
        .await?;
        self.notify(
            tx,
            id,
            user,
            "Your data archive could not be prepared",
            "You can request another archive.",
        )
        .await
    }

    async fn build(
        &self,
        conn: &mut sqlx::PgConnection,
        user: &User,
    ) -> Result<(std::fs::File, i64)> {
        let deflate = SimpleFileOptions::default()
            .large_file(true)
            .compression_method(CompressionMethod::Deflated);
        let stored = SimpleFileOptions::default()
            .large_file(true)
            .compression_method(CompressionMethod::Stored);
        let address = crate::tenant_scope::tenant().and_then(|id| self.domains.address_of(id));
        let base = crate::tenant_scope::base_url_for(&self.site_url, address.as_deref());
        let context = ExportContext {
            base_url: &base,
            dispatcher: &self.dispatcher,
            services: &self.tap_services,
        };
        let plugins = Box::pin(plugin_data(&context, user.id)).await;
        // The uploads go into the archive first, so the document can link
        // only to files it really holds.
        let mut rows=sqlx::query_as::<_,(Uuid,String,String,String,i64)>(
            "SELECT id,filename,uri,filemime,filesize FROM file_managed WHERE owner_id=$1 AND ($2::uuid
             IS NULL OR tenant_id=$2) ORDER BY id",
        ).bind(user.id).bind(crate::tenant_scope::tenant()).fetch(&mut *conn);
        let mut zip = ZipWriter::new(tempfile::tempfile()?);
        let mut manifest = tempfile::tempfile()?;
        let mut unavailable = std::collections::HashSet::new();
        while let Some(row) = rows.next().await {
            let (id, name, uri, mime, size) = row?;
            let path = archive_path(id, &name);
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
                unavailable.insert(id);
            }
            serde_json::to_writer(&mut manifest, &entry)?;
            manifest.write_all(b"\n")?;
        }
        drop(rows);
        let missing = unavailable.len() as i64;
        // Decided now and not before the uploads were copied, which can take long:
        // what is limited or unpublished meanwhile is not in the document. This
        // takes a second connection while `conn` holds the attempt, briefly. That is
        // no new kind of risk: the plugins asked above take theirs from the same
        // pool, with the attempt held just so.
        let items = self.tap_services.item_service();
        let viewable = Box::pin(viewable_fields(&self.pool, items, &self.permissions, user)).await;
        let mut document = ZipWriter::new(tempfile::tempfile()?);
        document.start_file("export.json", deflate)?;
        Box::pin(write_document(
            &mut *conn,
            &self.sessions,
            &base,
            self.dispatcher.runtime().guard_missing_here(),
            plugins,
            &viewable,
            &unavailable,
            user,
            &mut document,
        ))
        .await?;
        let document = document.finish_into_readable()?;
        let cap = self.part_max.max(1) as u64;
        // Final assembly copies every stored upload. Run that disk I/O off
        // the async executor so serving requests continues during a large job.
        let file = tokio::task::spawn_blocking(move || {
            assemble(document, zip.finish_into_readable()?, manifest, cap)
        })
        .await??;
        Ok((file, missing))
    }
}

fn assemble(
    document: zip::ZipArchive<std::fs::File>,
    mut files: zip::ZipArchive<std::fs::File>,
    mut manifest: std::fs::File,
    cap: u64,
) -> Result<std::fs::File> {
    let document_size = document.central_directory_start();
    let probe = manifest_archive(&mut manifest, &mut files, document_size, cap)?;
    let mut file_offset = document_size + probe.central_directory_start();
    drop(probe);

    // Manifest compression depends on the volume numbers it contains.
    // Reserve its measured size, then grow that reservation if encoding
    // the final numbers needs more space. ZIP directory offsets allow
    // unused bytes between local entries.
    let index = loop {
        let index = manifest_archive(&mut manifest, &mut files, file_offset, cap)?;
        let end = document_size + index.central_directory_start();
        if end <= file_offset {
            break index;
        }
        file_offset = end.checked_add(1024).context("archive offset overflow")?;
    };
    let mut zip = ZipWriter::new_append(document.into_inner())?;
    zip.merge_archive(index)?;
    let prefix = zip.finish_into_readable()?;
    let prefix_end = prefix.central_directory_start();
    let file = prefix.into_inner();
    let mut cursor = file.try_clone()?;
    let mut zip = ZipWriter::new_append(file)?;
    // Both handles share their position. Discard the temporary directory
    // and start the payload exactly where the manifest says it starts.
    cursor.set_len(prefix_end)?;
    cursor.seek(std::io::SeekFrom::Start(file_offset))?;
    zip.merge_archive(files)?;
    let mut file = zip.finish()?;
    file.rewind()?;
    Ok(file)
}

// Keep manifest records on disk while calculating each upload's volume.
fn manifest_archive(
    rows: &mut std::fs::File,
    files: &mut zip::ZipArchive<std::fs::File>,
    file_offset: u64,
    cap: u64,
) -> Result<zip::ZipArchive<std::fs::File>> {
    use std::io::{BufRead, BufReader};
    rows.rewind()?;
    let mut zip = ZipWriter::new(tempfile::tempfile()?);
    let options = SimpleFileOptions::default()
        .large_file(true)
        .compression_method(CompressionMethod::Deflated);
    zip.start_file("manifest.json", options)?;
    zip.write_all(b"[")?;
    for (i, line) in BufReader::new(rows).lines().enumerate() {
        let line = line?;
        let mut entry: Value = serde_json::from_str(&line)?;
        if i > 0 {
            zip.write_all(b",")?;
        }
        if let Some(path) = entry["path"].as_str() {
            entry["part"] = json!(1 + (file_offset + files.by_name(path)?.header_start()) / cap);
        }
        serde_json::to_writer(&mut zip, &entry)?;
    }
    zip.write_all(b"]")?;
    Ok(zip.finish_into_readable()?)
}

async fn remove_parts(storage: &dyn FileStorage, parts: Value) -> Result<()> {
    for part in serde_json::from_value::<Vec<Part>>(parts)? {
        storage.delete(&part.uri).await?;
    }
    Ok(())
}

pub(crate) async fn queue_account_parts(
    tx: &mut Transaction<'_, Postgres>,
    owner: Uuid,
) -> Result<()> {
    sqlx::query(
        "WITH jobs AS (SELECT parts FROM data_export_job WHERE user_id=$1 FOR UPDATE)
        INSERT INTO pending_file_erasure(uri) SELECT part->>'uri' FROM jobs
        CROSS JOIN LATERAL jsonb_array_elements(jobs.parts) part ON CONFLICT DO NOTHING",
    )
    .bind(owner)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What nothing was decided about is withheld: another type's or site's
    /// decision does not stand in for it.
    #[test]
    fn a_comment_whose_type_was_not_decided_gives_no_added_field() {
        let site = Uuid::now_v7();
        let row = json!({ "tenant_id": site, "type": "review", "fields": { "mood": "glad" } });
        let mood = Viewable {
            fields: vec![FieldDefinition::new(
                "mood",
                trovato_sdk::types::FieldType::TextLong,
            )],
            linked: HashSet::new(),
        };
        let decided = |site, name: &str| ViewableFields {
            by_type: HashMap::from([((site, name.to_string()), mood.clone())]),
            undecided: false,
        };
        for viewable in [
            ViewableFields::default(),
            decided(site, "comment"),
            decided(Uuid::now_v7(), "review"),
        ] {
            let object = comment_object(&row, "", "", &viewable);
            assert_eq!(object.get("trovato:fields"), None, "{viewable:?}");
        }
        let object = comment_object(&row, "", "", &decided(site, "review"));
        assert_eq!(object["trovato:fields"], json!({ "mood": "glad" }));
    }
}
