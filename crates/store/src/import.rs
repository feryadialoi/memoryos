//! Takes the rows another MemoryOS exported into one tenant (specs/cloud-import.md).
//!
//! A person's own server sends these rows, so they are untrusted: every column must be known, and
//! every id they point at must be a row of the same tenant. Foreign keys do not check the second,
//! because PostgreSQL ignores row-level security when it checks them.

use std::collections::BTreeSet;

use memoryos_core::{Error, RequestContext, Result, Scope};
use serde::Serialize;
use serde_json::{Map, Value};
use sqlx::{AssertSqlSafe, PgConnection};
use uuid::Uuid;

use crate::size::bytes_sql;
use crate::{db, PgStore, TENANT_TABLES};

/// The links between facts, sent after all facts, because a fact can point at one sent later.
pub const FACT_LINKS: &str = "fact_links";

/// Sent last, without rows: the sender may never have repaired its graph (specs/graph-links.md).
pub const GRAPH: &str = "graph";

struct Table {
    name: &'static str,
    key: &'static [&'static str],
    /// Columns that hold the id of a row, and its table.
    points_at: &'static [(&'static str, &'static str)],
    /// What names a row to a person or a client. The account may have the name under another id.
    name_key: &'static [&'static str],
}

const fn table(
    name: &'static str,
    key: &'static [&'static str],
    points_at: &'static [(&'static str, &'static str)],
) -> Table {
    Table {
        name,
        key,
        points_at,
        name_key: &[],
    }
}

const fn named(name: &'static str, name_key: &'static [&'static str]) -> Table {
    Table {
        name,
        key: &["id"],
        points_at: &[],
        name_key,
    }
}

/// The order of `TENANT_TABLES`, without the audit log, which stays with the server that wrote it.
const TABLES: [Table; 14] = [
    named("episodes", &["idempotency_key"]),
    named("entities", &["scope", "kind", "normalized_name"]),
    table(
        "entity_alias_sources",
        &["entity_id", "alias_key", "episode_id"],
        &[("entity_id", "entities"), ("episode_id", "episodes")],
    ),
    table(
        "facts",
        &["id"],
        &[
            ("subject_id", "entities"),
            ("object_id", "entities"),
            ("closed_by_episode", "episodes"),
        ],
    ),
    table(
        "fact_sources",
        &["fact_id", "episode_id"],
        &[("fact_id", "facts"), ("episode_id", "episodes")],
    ),
    table(
        "fact_mentions",
        &["fact_id", "entity_id"],
        &[("fact_id", "facts"), ("entity_id", "entities")],
    ),
    named("blocks", &["agent_id", "label"]),
    table(
        "block_versions",
        &["block_id", "version"],
        &[("block_id", "blocks")],
    ),
    named("pages", &["scope", "slug"]),
    table(
        "page_versions",
        &["page_id", "version"],
        &[("page_id", "pages")],
    ),
    table("page_sections", &["id"], &[("page_id", "pages")]),
    table("insights", &["id"], &[]),
    table(
        "insight_sources",
        &["insight_id", "source_kind", "source_id"],
        &[("insight_id", "insights")],
    ),
    table("reflect_declines", &["scope", "topic_key"], &[]),
];

/// What the client must apply to the rows it sends after these.
#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub struct Imported {
    /// The account already had these under another id, which later rows must use.
    pub mapped: Vec<(Uuid, Uuid)>,
    /// Blocks and pages the account keeps as they are. Their versions must not follow.
    pub kept: Vec<Uuid>,
}

impl PgStore {
    /// Stores rows of one table, all or none. Rows that are there already stay as they are, except
    /// that something closed or edited since an earlier import is brought up to date.
    pub async fn import_rows(
        &self,
        ctx: &RequestContext,
        table: &str,
        rows: Vec<Value>,
    ) -> Result<Imported> {
        if table == GRAPH {
            self.repair_graph(ctx, false).await?;
            return Ok(Imported::default());
        }
        let mut tx = self.tenant_tx(ctx).await?;
        let imported = if table == FACT_LINKS {
            link_facts(&mut tx, rows).await?
        } else {
            let known = TABLES.iter().find(|known| known.name == table);
            let table = known.ok_or_else(|| {
                Error::InvalidInput(format!("{table} is not a table that can be imported"))
            })?;
            store_rows(&mut tx, ctx, table, rows).await?
        };
        tx.commit().await.map_err(refused)?;
        Ok(imported)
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

    /// Rows of the tenant per table, in the order of an export.
    pub async fn count_rows(&self, ctx: &RequestContext) -> Result<Vec<(&'static str, i64)>> {
        let mut tx = self.tenant_tx(ctx).await?;
        let mut counts = Vec::with_capacity(TENANT_TABLES.len());
        for table in TENANT_TABLES {
            let sql = format!("SELECT count(*) FROM {table}");
            let count = sqlx::query_scalar(AssertSqlSafe(sql))
                .fetch_one(&mut *tx)
                .await
                .map_err(db)?;
            counts.push((table, count));
        }
        Ok(counts)
    }
}

/// A value the schema refuses is the sender's mistake, not a failure of this server.
fn refused(error: sqlx::Error) -> Error {
    if let sqlx::Error::Database(found) = &error {
        let code = found.code().unwrap_or_default();
        if code.starts_with("22") || code == "23502" {
            return Error::InvalidInput(format!("a row cannot be stored: {}", found.message()));
        }
    }
    db(error)
}

async fn store_rows(
    tx: &mut PgConnection,
    ctx: &RequestContext,
    table: &Table,
    mut rows: Vec<Value>,
) -> Result<Imported> {
    let columns = columns(tx, table).await?;
    for row in &mut rows {
        let row = row
            .as_object_mut()
            .ok_or_else(|| Error::InvalidInput("a row must be an object".into()))?;
        check_row(table, &columns, row)?;
        row.insert("tenant".into(), Value::String(ctx.tenant.clone()));
    }
    let rows = Value::Array(rows);
    check_references(tx, table, &rows).await?;
    bring_up_to_date(tx, table, &rows).await?;

    let name = table.name;
    let columns = columns.into_iter().collect::<Vec<_>>().join(", ");
    run(
        tx,
        format!(
            "INSERT INTO {name} (tenant, {columns}) SELECT tenant, {columns} \
             FROM jsonb_populate_recordset(NULL::{name}, $1) ON CONFLICT DO NOTHING"
        ),
        &rows,
    )
    .await?;

    let imported = same_names(tx, table, &rows).await?;
    // What is still missing has its id in a tenant this one cannot see.
    let matches = equal(table.key, "t", "r");
    let taken = imported.mapped.iter().map(|(from, _)| *from);
    let settled: Vec<Uuid> = taken.chain(imported.kept.iter().copied()).collect();
    let first_key = table.key[0];
    let missing: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT count(*) FROM jsonb_populate_recordset(NULL::{name}, $1) r \
         WHERE r.{first_key}::text <> ALL($2::uuid[]::text[]) \
           AND NOT EXISTS (SELECT 1 FROM {name} t WHERE {matches})"
    )))
    .bind(&rows)
    .bind(settled)
    .fetch_one(&mut *tx)
    .await
    .map_err(refused)?;
    if missing > 0 {
        return Err(Error::InvalidInput(format!(
            "{missing} rows of {name} have an id that is already in use"
        )));
    }
    Ok(imported)
}

/// `a.x = b.x AND a.y = b.y`.
fn equal(columns: &[&str], a: &str, b: &str) -> String {
    let pairs: Vec<String> = columns
        .iter()
        .map(|column| format!("{a}.{column} = {b}.{column}"))
        .collect();
    pairs.join(" AND ")
}

async fn run(tx: &mut PgConnection, sql: String, rows: &Value) -> Result<()> {
    sqlx::query(AssertSqlSafe(sql))
        .bind(rows)
        .execute(tx)
        .await
        .map_err(refused)?;
    Ok(())
}

/// Every column a row must have: all but the tenant and what the database computes.
async fn columns(tx: &mut PgConnection, table: &Table) -> Result<BTreeSet<String>> {
    let columns: Vec<String> = sqlx::query_scalar(
        "SELECT attname::text FROM pg_attribute WHERE attrelid = to_regclass($1) \
         AND attnum > 0 AND NOT attisdropped AND attgenerated = '' AND attname <> 'tenant'",
    )
    .bind(table.name)
    .fetch_all(tx)
    .await
    .map_err(db)?;
    Ok(columns.into_iter().collect())
}

fn check_row(table: &Table, columns: &BTreeSet<String>, row: &Map<String, Value>) -> Result<()> {
    let name = table.name;
    if let Some(unknown) = row.keys().find(|key| !columns.contains(*key)) {
        return Err(Error::InvalidInput(format!(
            "{name} has no column {unknown} on this server"
        )));
    }
    if let Some(absent) = columns.iter().find(|column| !row.contains_key(*column)) {
        return Err(Error::InvalidInput(format!(
            "a row of {name} has no {absent}"
        )));
    }
    if let Some(scope) = row.get("scope") {
        scope.as_str().unwrap_or_default().parse::<Scope>()?;
    }
    let is_set = |column: &str| row.get(column).is_some_and(|value| !value.is_null());
    if name == "facts" && (is_set("superseded_by") || is_set("pending_supersede_of")) {
        return Err(Error::InvalidInput(format!(
            "links between facts are sent as {FACT_LINKS}"
        )));
    }
    Ok(())
}

async fn check_references(tx: &mut PgConnection, table: &Table, rows: &Value) -> Result<()> {
    for (column, target) in table.points_at {
        let name = table.name;
        let missing: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT count(*) FROM jsonb_populate_recordset(NULL::{name}, $1) r \
             WHERE r.{column} IS NOT NULL \
               AND NOT EXISTS (SELECT 1 FROM {target} t WHERE t.id = r.{column})"
        )))
        .bind(rows)
        .fetch_one(&mut *tx)
        .await
        .map_err(refused)?;
        if missing > 0 {
            return Err(Error::InvalidInput(format!(
                "{missing} rows of {name} point at {target} this account does not have"
            )));
        }
    }
    Ok(())
}

/// For a second import after more work on the computer. What was closed on either side stays closed,
/// and of a block or page the higher version stays.
async fn bring_up_to_date(tx: &mut PgConnection, table: &Table, rows: &Value) -> Result<()> {
    let statements: &[&str] = match table.name {
        "facts" => &["UPDATE facts t SET status = r.status, trust = r.trust, \
                 valid_to = r.valid_to, invalidated_at = r.invalidated_at, \
                 closed_by_episode = r.closed_by_episode \
             FROM jsonb_populate_recordset(NULL::facts, $1) r \
             WHERE t.id = r.id AND ((t.valid_to IS NULL AND r.valid_to IS NOT NULL) \
                 OR (t.invalidated_at IS NULL AND r.invalidated_at IS NOT NULL) \
                 OR (t.status = 'quarantined' AND r.status <> 'quarantined'))"],
        "insights" => &["UPDATE insights t SET status = r.status, trust = r.trust, \
                 stale_reason = r.stale_reason, valid_to = r.valid_to, \
                 superseded_by = r.superseded_by \
             FROM jsonb_populate_recordset(NULL::insights, $1) r \
             WHERE t.id = r.id AND ((t.valid_to IS NULL AND r.valid_to IS NOT NULL) \
                 OR (t.status = 'active' AND r.status = 'stale') \
                 OR (t.status = 'quarantined' AND r.status <> 'quarantined'))"],
        "blocks" => &[
            "UPDATE blocks t SET content = r.content, max_chars = r.max_chars, \
                 version = r.version, updated_at = r.updated_at \
             FROM jsonb_populate_recordset(NULL::blocks, $1) r \
             WHERE t.id = r.id AND t.version < r.version",
        ],
        // Only one version may be active, so the old one steps back before the new one arrives.
        "pages" => &[
            "UPDATE page_versions v SET status = 'superseded' \
             FROM jsonb_populate_recordset(NULL::pages, $1) r JOIN pages t ON t.id = r.id \
             WHERE v.page_id = t.id AND v.status = 'active' \
               AND t.current_version < r.current_version",
            "UPDATE pages t SET current_version = r.current_version \
             FROM jsonb_populate_recordset(NULL::pages, $1) r \
             WHERE t.id = r.id AND COALESCE(t.current_version, 0) < r.current_version",
        ],
        // An entity the account knows under the same name learns the other names.
        "entities" => &[
            // Imported facts may name it, and only a commit that finds it unlinked looks for that.
            "UPDATE entities t SET linked = false \
             FROM jsonb_populate_recordset(NULL::entities, $1) r \
             WHERE t.id <> r.id AND t.scope = r.scope AND t.kind = r.kind \
               AND t.normalized_name = r.normalized_name",
            "UPDATE entities t SET aliases = t.aliases || more.aliases, \
                 alias_keys = t.alias_keys || more.keys \
             FROM (SELECT e.id, array_agg(a.alias) AS aliases, array_agg(a.key) AS keys \
                   FROM jsonb_populate_recordset(NULL::entities, $1) r \
                   JOIN entities e USING (scope, kind, normalized_name) \
                   CROSS JOIN LATERAL unnest(r.aliases, r.alias_keys) AS a (alias, key) \
                   WHERE a.key <> ALL (e.alias_keys) GROUP BY e.id) more \
             WHERE t.id = more.id",
        ],
        _ => &[],
    };
    for statement in statements {
        run(tx, (*statement).to_owned(), rows).await?;
    }
    Ok(())
}

/// Finds what the account has under the same name but another id, and what it holds in a newer
/// version than the one sent.
async fn same_names(tx: &mut PgConnection, table: &Table, rows: &Value) -> Result<Imported> {
    if table.name_key.is_empty() {
        return Ok(Imported::default());
    }
    let name = table.name;
    let same_name = equal(table.name_key, "t", "r");
    let newer = match name {
        "blocks" => "t.version > r.version",
        "pages" => "COALESCE(t.current_version, 0) > COALESCE(r.current_version, 0)",
        _ => "false",
    };
    let found: Vec<(Uuid, Uuid)> = sqlx::query_as(AssertSqlSafe(format!(
        "SELECT r.id, t.id FROM jsonb_populate_recordset(NULL::{name}, $1) r \
         JOIN {name} t ON (t.id <> r.id AND {same_name}) OR (t.id = r.id AND {newer})"
    )))
    .bind(rows)
    .fetch_all(tx)
    .await
    .map_err(refused)?;
    Ok(match name {
        "blocks" | "pages" => Imported {
            kept: found.into_iter().map(|(sent, _)| sent).collect(),
            ..Imported::default()
        },
        _ => Imported {
            mapped: found,
            ..Imported::default()
        },
    })
}

async fn link_facts(tx: &mut PgConnection, rows: Vec<Value>) -> Result<Imported> {
    const LINKS: &str = "jsonb_to_recordset($1) \
        AS r (id uuid, superseded_by uuid, pending_supersede_of uuid)";
    let rows = Value::Array(rows);
    let missing: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT count(*) FROM {LINKS}, unnest(ARRAY[r.id, r.superseded_by, r.pending_supersede_of]) \
             AS wanted (id) \
         WHERE wanted.id IS NOT NULL AND NOT EXISTS (SELECT 1 FROM facts f WHERE f.id = wanted.id)"
    )))
    .bind(&rows)
    .fetch_one(&mut *tx)
    .await
    .map_err(refused)?;
    if missing > 0 {
        return Err(Error::InvalidInput(format!(
            "{missing} links name facts this account does not have"
        )));
    }
    // A fact approved in the account no longer waits to replace anything.
    run(
        tx,
        format!(
            "UPDATE facts f SET superseded_by = COALESCE(f.superseded_by, r.superseded_by), \
                 pending_supersede_of = CASE WHEN f.status = 'active' THEN f.pending_supersede_of \
                     ELSE COALESCE(f.pending_supersede_of, r.pending_supersede_of) END \
             FROM {LINKS} WHERE f.id = r.id"
        ),
        &rows,
    )
    .await?;
    Ok(Imported::default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_table_but_the_audit_log_is_taken_in_export_order() {
        let taken: Vec<&str> = TABLES.iter().map(|table| table.name).collect();
        let exported: Vec<&str> = TENANT_TABLES
            .into_iter()
            .filter(|table| *table != "audit_events")
            .collect();
        assert_eq!(taken, exported);
    }
}
