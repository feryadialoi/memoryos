//! Moving and removing everything one tenant holds.

use futures_util::TryStreamExt;
use memoryos_core::{RequestContext, Result};
use serde_json::json;
use sqlx::{AssertSqlSafe, PgConnection};
use tokio::sync::mpsc::Sender;

use crate::{db, enter_tenant, PgStore};

/// Every table with a `tenant` column that holds memory, referenced tables first. A test compares it
/// with the schema, so a new table cannot be forgotten.
pub const TENANT_TABLES: [&str; 15] = [
    "episodes",
    "entities",
    "entity_alias_sources",
    "facts",
    "fact_sources",
    "fact_mentions",
    "blocks",
    "block_versions",
    "pages",
    "page_versions",
    "page_sections",
    "insights",
    "insight_sources",
    "reflect_declines",
    "audit_events",
];

/// Deletes every row of `tenant` inside the caller's transaction.
pub async fn delete_tenant(tx: &mut PgConnection, tenant: &str) -> Result<()> {
    // As memoryos_app, because row-level security hides these rows from an owner that is not a
    // superuser. The audit log is the reverse: memoryos_app may not delete from it.
    enter_tenant(tx, tenant).await?;
    for table in TENANT_TABLES.iter().rev() {
        if *table != "audit_events" {
            delete_rows(tx, table, tenant).await?;
        }
    }
    sqlx::query("RESET ROLE")
        .execute(&mut *tx)
        .await
        .map_err(db)?;
    delete_rows(tx, "audit_events", tenant).await
}

async fn delete_rows(tx: &mut PgConnection, table: &str, tenant: &str) -> Result<()> {
    sqlx::query(AssertSqlSafe(format!(
        "DELETE FROM {table} WHERE tenant = $1"
    )))
    .bind(tenant)
    .execute(&mut *tx)
    .await
    .map_err(db)?;
    Ok(())
}

/// The first line of an export names this format, and its last line counts the rows of each table,
/// so a file cut short is recognized.
const EXPORT_FORMAT: &str = "memoryos-export";
const EXPORT_VERSION: u32 = 1;

pub(crate) fn first_line() -> String {
    json!({"format": EXPORT_FORMAT, "version": EXPORT_VERSION}).to_string()
}

pub(crate) fn last_line(counts: serde_json::Map<String, serde_json::Value>) -> String {
    json!({"end": true, "counts": counts}).to_string()
}

impl PgStore {
    /// Sends everything the tenant holds, one JSON object per line, as of one moment. Stops quietly
    /// when the receiver is gone.
    pub async fn export_tenant(&self, ctx: &RequestContext, lines: Sender<String>) -> Result<()> {
        let mut tx = self
            .pool
            .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .await
            .map_err(db)?;
        enter_tenant(&mut tx, &ctx.tenant).await?;
        if lines.send(first_line()).await.is_err() {
            return Ok(());
        }
        let mut counts = serde_json::Map::new();
        for table in TENANT_TABLES {
            let generated: Vec<String> = sqlx::query_scalar(
                "SELECT attname::text FROM pg_attribute \
                 WHERE attrelid = to_regclass($1) AND attgenerated <> ''",
            )
            .bind(table)
            .fetch_all(&mut *tx)
            .await
            .map_err(db)?;
            let sql = format!(
                "SELECT jsonb_build_object('table', '{table}', \
                        'row', to_jsonb(t) - 'tenant' - $1::text[])::text FROM {table} t"
            );
            let mut rows = sqlx::query_scalar::<_, String>(AssertSqlSafe(sql))
                .bind(generated)
                .fetch(&mut *tx);
            let mut count = 0u64;
            while let Some(line) = rows.try_next().await.map_err(db)? {
                count += 1;
                if lines.send(line).await.is_err() {
                    return Ok(());
                }
            }
            counts.insert(table.to_owned(), count.into());
        }
        // A closed receiver no longer matters: this was the last line.
        let _ = lines.send(last_line(counts)).await;
        Ok(())
    }
}
