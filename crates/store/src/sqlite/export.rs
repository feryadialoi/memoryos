//! The export of `transfer.rs` from SQLite, in the form Postgres writes, so one import reads both.

use chrono::{DateTime, SecondsFormat};
use futures_util::TryStreamExt;
use memoryos_core::{Error, RequestContext, Result};
use serde_json::{json, Map, Value};
use sqlx::sqlite::SqliteRow;
use sqlx::{AssertSqlSafe, Column, Row, SqliteConnection, TypeInfo, ValueRef};
use tokio::sync::mpsc::Sender;

use super::{db, SqliteStore};
use crate::size::bytes_sql;
use crate::transfer::{first_line, last_line};
use crate::TENANT_TABLES;

/// Tables whose vectors are kept beside them, under the same row number.
const VECTORS: [(&str, &str); 4] = [
    ("entities", "entity_embeddings"),
    ("facts", "fact_embeddings"),
    ("page_sections", "page_section_embeddings"),
    ("insights", "insight_embeddings"),
];
const JSON_COLUMNS: [&str; 5] = [
    "metadata",
    "aliases",
    "alias_keys",
    "stale_reason",
    "detail",
];

impl SqliteStore {
    /// Sends everything the tenant holds, one JSON object per line, as of one moment. Stops quietly
    /// when the receiver is gone.
    pub async fn export_tenant(&self, ctx: &RequestContext, lines: Sender<String>) -> Result<()> {
        let mut tx = self.tenant_tx(ctx).await?;
        if lines.send(first_line()).await.is_err() {
            return Ok(());
        }
        let mut counts = Map::new();
        for table in TENANT_TABLES {
            let Some(count) = export_table(&mut tx, &ctx.tenant, table, &lines).await? else {
                return Ok(());
            };
            counts.insert(table.to_owned(), count.into());
        }
        // A closed receiver no longer matters: this was the last line.
        let _ = lines.send(last_line(counts)).await;
        Ok(())
    }

    /// What the tenant holds in bytes, text and vectors together. See `size.rs`.
    pub async fn memory_bytes(&self, ctx: &RequestContext) -> Result<i64> {
        let mut tx = self.tenant_tx(ctx).await?;
        sqlx::query_scalar(AssertSqlSafe(bytes_sql()))
            .bind(&ctx.tenant)
            .fetch_one(&mut *tx)
            .await
            .map_err(db)
    }
}

/// `None` when the receiver is gone.
async fn export_table(
    conn: &mut SqliteConnection,
    tenant: &str,
    table: &str,
    lines: &Sender<String>,
) -> Result<Option<u64>> {
    let vectors = VECTORS.iter().find(|(owner, _)| *owner == table);
    let sql = match vectors {
        Some((_, vectors)) => format!(
            "SELECT t.*, v.embedding FROM {table} t LEFT JOIN {vectors} v ON v.rowid = t.row_id \
             WHERE t.tenant = ?1"
        ),
        None => format!("SELECT * FROM {table} WHERE tenant = ?1"),
    };
    let mut rows = sqlx::query(AssertSqlSafe(sql)).bind(tenant).fetch(conn);
    let mut count = 0u64;
    while let Some(row) = rows.try_next().await.map_err(db)? {
        count += 1;
        let line = json!({"table": table, "row": row_json(&row)?}).to_string();
        if lines.send(line).await.is_err() {
            return Ok(None);
        }
    }
    Ok(Some(count))
}

fn row_json(row: &SqliteRow) -> Result<Value> {
    let mut object = Map::new();
    for column in row.columns() {
        let name = column.name();
        if name != "tenant" && name != "row_id" {
            object.insert(name.to_owned(), cell(row, name)?);
        }
    }
    Ok(Value::Object(object))
}

fn cell(row: &SqliteRow, name: &str) -> Result<Value> {
    let raw = row.try_get_raw(name).map_err(db)?;
    if raw.is_null() {
        return Ok(Value::Null);
    }
    let kind = raw.type_info().name().to_owned();
    if kind == "BLOB" {
        let bytes: Vec<u8> = row.try_get(name).map_err(db)?;
        return Ok(Value::String(vector_text(&bytes)));
    }
    if kind == "TEXT" {
        let text: String = row.try_get(name).map_err(db)?;
        return if JSON_COLUMNS.contains(&name) {
            serde_json::from_str(&text).map_err(|e| broken(name, &e.to_string()))
        } else {
            Ok(Value::String(text))
        };
    }
    let number: i64 = row.try_get(name).map_err(db)?;
    if name == "linked" {
        return Ok(Value::Bool(number != 0));
    }
    // Every moment is stored in microseconds.
    if name.ends_with("_at") || name == "valid_from" || name == "valid_to" {
        let time = DateTime::from_timestamp_micros(number)
            .ok_or_else(|| broken(name, "not a point in time"))?;
        return Ok(Value::String(
            time.to_rfc3339_opts(SecondsFormat::Micros, true),
        ));
    }
    Ok(number.into())
}

fn broken(column: &str, reason: &str) -> Error {
    Error::Storage(format!("column {column} holds a broken value: {reason}"))
}

/// As pgvector writes a vector. The shortest text that reads back as the same numbers.
fn vector_text(bytes: &[u8]) -> String {
    let numbers: Vec<String> = bytes
        .chunks_exact(4)
        .map(|four| f32::from_le_bytes([four[0], four[1], four[2], four[3]]).to_string())
        .collect();
    format!("[{}]", numbers.join(","))
}
