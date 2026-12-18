//! Reading a stored gather for a background export (BG11 part 15).
//!
//! [`GatherService::prepare_export`] makes the checks a page makes before it
//! reads (the site host, the definition, the base table, the contextual and
//! `url` filters, the ranked candidates) and builds the query builder the same
//! way a page does. [`GatherService::export_window`] then reads one keyset
//! window ([`GatherQueryBuilder::build_keyset_window`]) and decides every row
//! with [`access::ViewAccess`] and `apply_field_filtering`, the two pieces the
//! page's own access pass uses, so an export holds what the page would show the
//! same viewer and nothing else.
//!
//! What an export reads is narrower than a page: an `item` gather without
//! aggregation, joins, includes or a record type, on Live, in the site's
//! default language, with no exposed filter values. `docs/design/gather-batch-executor.md`
//! says why.

use super::*;
use crate::models::stage::LIVE_STAGE_ID;

/// Why a gather could not be prepared for export.
#[derive(Debug)]
pub enum ExportRefusal {
    /// The gather cannot be exported; the reason is for the requester.
    Unsupported(String),
    /// A read or a check failed.
    Failed(anyhow::Error),
}

impl From<anyhow::Error> for ExportRefusal {
    fn from(e: anyhow::Error) -> Self {
        Self::Failed(e)
    }
}

/// How many windows of `want` rows one job reads at most, whatever the viewer may
/// see of them.
const SCAN_WINDOWS: usize = 10;

/// A gather ready to be read in keyset windows as one viewer.
pub struct ExportPlan {
    builder: GatherQueryBuilder,
    viewer: UserContext,
    is_star: bool,
    field_map: Vec<(String, String)>,
    whole_fields_keys: Vec<String>,
    output_keys: Vec<String>,
}

/// One keyset window of an export.
#[derive(Debug)]
pub struct ExportWindow {
    /// The rows the viewer may see, field filtered, in item id order. At most
    /// as many as were asked for.
    pub rows: Vec<serde_json::Value>,
    /// How many rows were read and left out because the viewer may not see
    /// them.
    pub skipped: u64,
    /// The id of the last row read, seen or not: the next window starts after
    /// it. `None` when nothing was read.
    pub last: Option<Uuid>,
    /// Whether nothing is left after `last`.
    pub exhausted: bool,
}

impl GatherService {
    /// Check `definition` for an export as `context.viewer` and build the
    /// reader for it.
    ///
    /// Refused as [`ExportRefusal::Unsupported`]: a definition that is not
    /// over the `item` table (a record type, an entity table, a plugin's own
    /// table), that groups or selects `DISTINCT`, that joins another table
    /// (a join can repeat an item, which a keyset cannot page), that is network
    /// wide, or that needs the item of a page.
    pub async fn prepare_export(
        &self,
        definition: &QueryDefinition,
        context: &QueryContext,
    ) -> Result<ExportPlan, ExportRefusal> {
        let unsupported = |reason: &str| Err(ExportRefusal::Unsupported(reason.to_string()));
        // As `run_definition_inner` answers a definition not served here.
        if crate::tenant_scope::on_site_host()
            && (definition.network_wide
                || crate::tenant_scope::is_network_only_table(&definition.base_table))
        {
            return Err(ExportRefusal::Failed(anyhow::anyhow!("query not found")));
        }
        if definition.base_table != "item" || definition.record_type.is_some() {
            return unsupported(
                "Only a gather over content items can be exported, not a record type or an admin table.",
            );
        }
        if definition.aggregation.is_set() {
            return unsupported("A grouped or distinct gather cannot be exported.");
        }
        if !definition.includes.is_empty() {
            return unsupported("A gather with includes cannot be exported.");
        }
        // A field that borrows the name of a column the access pass reads
        // (the item id, type, status, author or stage) would stand in for it.
        let shadows_access_column = definition.fields.iter().any(|f| {
            access::ACCESS_COLUMNS.iter().any(|col| {
                (f.label.as_deref() == Some(col)
                    || f.field_name.strip_prefix("fields.") == Some(col)
                    || f.result_key() == *col)
                    && f.field_name != *col
            })
        });
        if shadows_access_column {
            return unsupported(
                "A field of this gather is named like an item column (id, type, status, author_id, stage_id).",
            );
        }
        if !definition.relationships.is_empty() {
            return unsupported("A gather that joins other tables cannot be exported.");
        }
        if definition.network_wide {
            return unsupported("A network wide gather cannot be exported.");
        }
        let errors = Self::validate_definition_with(definition, &[]);
        if !errors.is_empty() {
            return unsupported(&format!("Query validation failed: {}", errors.join("; ")));
        }
        let viewer = context
            .viewer
            .clone()
            .unwrap_or_else(UserContext::anonymous);
        // The same grant a page checks; the item base needs no more.
        self.check_base_table(definition, &viewer)?;
        // Without the item access seam nothing would be checked: refuse.
        if self.item_access.get().is_none() {
            return Err(ExportRefusal::Failed(anyhow::anyhow!(
                "item access is not available"
            )));
        }
        let provider_errors = Self::ranked_provider_errors(definition);
        if !provider_errors.is_empty() {
            return unsupported(&provider_errors.join("; "));
        }

        let resolved = self
            .resolve_exposed_filters(definition.clone(), HashMap::new())
            .await?;
        let (resolved, missing_current_item) = Self::resolve_contextual_values(resolved, context);
        if missing_current_item {
            return unsupported("This gather needs the item of the page it is shown on.");
        }
        let stage_ids = [LIVE_STAGE_ID];
        let resolved = self
            .resolve_url_filters(resolved, &stage_ids, context)
            .await?;
        let resolved = self.resolve_category_hierarchies(resolved).await?;
        let resolved = self.resolve_custom_filters(resolved).await?;
        let resolved = self.resolve_ranked_filters(resolved, &viewer).await?;

        // The projection metadata the field pass reads, as a page captures it.
        let is_star = resolved.fields.is_empty();
        let field_map = access::field_projection_map(&resolved.fields);
        let whole_fields_keys = access::whole_fields_projection_keys(&resolved.fields);
        let output_keys: Vec<String> = resolved
            .fields
            .iter()
            .map(|f| f.result_key().to_string())
            .collect();
        // Live only, whatever the definition says about stages.
        let builder_def = QueryDefinition {
            stage_aware: true,
            ..resolved
        };
        let (builder, _tag_fields) = self
            .query_builder(builder_def, None, false, &viewer, &stage_ids, context)
            .await?;
        Ok(ExportPlan {
            builder,
            viewer,
            is_star,
            field_map,
            whole_fields_keys,
            output_keys,
        })
    }

    /// Read the next `want` rows the viewer may see, after the item id `after`.
    ///
    /// Reads keyset windows of `want` rows until `want` rows pass item access,
    /// the source runs out, or `SCAN_WINDOWS` (ten) windows have been read (a part
    /// then holds fewer rows and the next job goes on from `last`); a row
    /// access refuses is counted in `skipped`. At most a window and `want` kept
    /// rows are held at once, and no statement has an `OFFSET`.
    pub async fn export_window(
        &self,
        plan: &ExportPlan,
        after: Option<Uuid>,
        want: usize,
    ) -> Result<ExportWindow> {
        let items = self
            .item_access
            .get()
            .context("item access is not available")?;
        let mut tx = self
            .pool
            .begin()
            .await
            .context("failed to begin the export window")?;
        sqlx::query("SET LOCAL statement_timeout = '60s'")
            .execute(&mut *tx)
            .await
            .context("failed to set statement timeout")?;
        let group_aware = items.groups_may_apply(&plan.viewer).await;

        let mut rows: Vec<serde_json::Value> = Vec::new();
        let mut ids: Vec<Uuid> = Vec::new();
        let mut cursor = after;
        let mut skipped = 0u64;
        let mut scanned = 0usize;
        let scan_cap = want.saturating_mul(SCAN_WINDOWS);
        let mut exhausted = false;
        // The read stopped inside a window: more rows are known to remain.
        let mut truncated = false;
        // Fixed size windows, so a viewer who may see little costs a few big
        // reads and not many one row reads, and a job reads at most
        // `scan_cap` rows: a viewer who may see almost nothing of a big table
        // gets short parts and a cursor that moves on, not one job that scans
        // the table.
        while rows.len() < want && scanned < scan_cap {
            let sql = plan.builder.build_keyset_window(cursor, want as u64);
            let mut batch: Vec<serde_json::Value> = sqlx::query_scalar(AssertSqlSafe(format!(
                "SELECT row_to_json(t) FROM ({sql}) t"
            )))
            .fetch_all(&mut *tx)
            .await
            .context("failed to execute export window")?;
            let got = batch.len();
            // Rebuilt before the internal columns are stripped: the declared
            // access fields ride in one of them.
            let batch_items: Vec<Option<crate::models::Item>> =
                batch.iter().map(access::access_item_from_row).collect();
            let row_ids: Vec<Option<Uuid>> = batch
                .iter()
                .map(|row| {
                    row.get("id")
                        .and_then(|id| id.as_str())
                        .and_then(|id| Uuid::parse_str(id).ok())
                })
                .collect();
            strip_copy_column(&mut batch);

            let access = Box::pin(access::ViewAccess::prepare(
                items,
                &plan.viewer,
                &mut tx,
                &batch_items,
                group_aware,
            ))
            .await;
            for ((row, item), row_id) in batch.into_iter().zip(&batch_items).zip(row_ids) {
                if rows.len() >= want {
                    truncated = true;
                    break;
                }
                let Some(row_id) = row_id else {
                    anyhow::bail!("an export row carries no item id");
                };
                cursor = Some(row_id);
                scanned += 1;
                match item {
                    Some(item) if Box::pin(access.allows(Some(item))).await => {
                        ids.push(item.id);
                        rows.push(row);
                    }
                    _ => skipped += 1,
                }
            }
            if truncated {
                break;
            }
            if got < want {
                exhausted = true;
                break;
            }
        }
        if !exhausted && !truncated {
            // The job's rows are read and the last window was full: is
            // anything left?
            let sql = plan.builder.build_keyset_window(cursor, 1);
            let more: Option<i32> =
                sqlx::query_scalar(AssertSqlSafe(format!("SELECT 1 FROM ({sql}) t")))
                    .fetch_optional(&mut *tx)
                    .await
                    .context("failed to probe the export window")?;
            exhausted = more.is_none();
        }

        Box::pin(self.apply_field_filtering(
            &mut tx,
            items,
            &plan.viewer,
            &mut rows,
            &ids,
            plan.is_star,
            &plan.field_map,
            &plan.whole_fields_keys,
            &plan.output_keys,
        ))
        .await;
        tx.commit()
            .await
            .context("failed to commit the export window")?;
        Ok(ExportWindow {
            rows,
            skipped,
            last: cursor,
            exhausted,
        })
    }
}
