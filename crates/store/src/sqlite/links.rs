//! Mentions, the graph and its repair on SQLite. The PostgreSQL version in `crate::links` explains
//! each step; here the IMMEDIATE transaction of every writer replaces its scope lock.

use std::collections::{BTreeSet, HashMap};

use chrono::{DateTime, Utc};
use memoryos_core::{
    search_fragment, EntityNames, Error, Graph, GraphMerge, GraphRepair, Mention, RequestContext,
    Result, Scope,
};
use serde_json::json;
use sqlx::sqlite::SqliteRow;
use sqlx::{AssertSqlSafe, Row, SqliteConnection};
use uuid::Uuid;

use super::facts::{decode_json, optional_uuid, uuid};
use super::{db, facts, json_array, rows, uuid_strings, SqliteStore};
use crate::graph::{self, Candidate, LinkFact, Other, Tally, CATCH_UP_FACTS, LINK_CHUNK};

pub(super) async fn after_commit(
    conn: &mut SqliteConnection,
    ctx: &RequestContext,
    scope: &Scope,
    inserted: &[Uuid],
) -> Result<()> {
    let mut stale: BTreeSet<Uuid> = inserted.iter().copied().collect();
    let pending = sqlx::query(
        "SELECT id, normalized_name, alias_keys FROM entities \
         WHERE tenant = ?1 AND scope = ?2 AND linked = 0 ORDER BY id",
    )
    .bind(&ctx.tenant)
    .bind(scope.to_string())
    .fetch_all(&mut *conn)
    .await
    .map_err(db)?;
    let mut searched = Vec::new();
    for row in &pending {
        if stale.len() > CATCH_UP_FACTS {
            break;
        }
        let entity = names(row)?;
        stale.extend(facts_naming(conn, ctx, scope, &entity).await?);
        searched.push(entity.id);
    }
    relink(conn, ctx, scope, stale).await?;
    if !searched.is_empty() {
        sqlx::query(
            "UPDATE entities SET linked = 1 \
             WHERE tenant = ?1 AND id IN (SELECT value FROM json_each(?2))",
        )
        .bind(&ctx.tenant)
        .bind(json_array(&uuid_strings(searched))?)
        .execute(conn)
        .await
        .map_err(db)?;
    }
    Ok(())
}

fn names(row: &SqliteRow) -> Result<EntityNames> {
    Ok(EntityNames {
        id: uuid(row, "id")?,
        name: row.try_get("normalized_name").map_err(db)?,
        aliases: decode_json(row, "alias_keys")?,
    })
}

fn ids(texts: Vec<String>) -> Result<Vec<Uuid>> {
    texts
        .iter()
        .map(|text| Uuid::parse_str(text).map_err(|_| Error::Storage("invalid UUID".into())))
        .collect()
}

async fn facts_naming(
    conn: &mut SqliteConnection,
    ctx: &RequestContext,
    scope: &Scope,
    entity: &EntityNames,
) -> Result<Vec<Uuid>> {
    let fragments: Vec<&str> = entity.keys().map(search_fragment).collect();
    let found: Vec<String> = sqlx::query_scalar(
        "SELECT f.id FROM facts f WHERE f.tenant = ?1 AND f.scope = ?2 AND EXISTS (\
             SELECT 1 FROM json_each(?3) n WHERE instr(lower(f.statement), n.value) > 0)",
    )
    .bind(&ctx.tenant)
    .bind(scope.to_string())
    .bind(json_array(&fragments)?)
    .fetch_all(conn)
    .await
    .map_err(db)?;
    ids(found)
}

pub(super) async fn relink(
    conn: &mut SqliteConnection,
    ctx: &RequestContext,
    scope: &Scope,
    facts: impl IntoIterator<Item = Uuid>,
) -> Result<()> {
    let facts: Vec<Uuid> = facts.into_iter().collect();
    for chunk in facts.chunks(LINK_CHUNK) {
        let chunk = json_array(&uuid_strings(chunk.iter().copied()))?;
        let found = sqlx::query(
            "SELECT id, subject_id, object_id, statement FROM facts \
             WHERE tenant = ?1 AND scope = ?2 AND id IN (SELECT value FROM json_each(?3)) \
             ORDER BY id",
        )
        .bind(&ctx.tenant)
        .bind(scope.to_string())
        .bind(&chunk)
        .fetch_all(&mut *conn)
        .await
        .map_err(db)?;
        let facts = found
            .iter()
            .map(|row| {
                Ok(LinkFact {
                    id: uuid(row, "id")?,
                    subject_id: uuid(row, "subject_id")?,
                    object_id: optional_uuid(row, "object_id")?,
                    statement: row.try_get("statement").map_err(db)?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let text = facts
            .iter()
            .map(|fact| memoryos_core::normalize_name(&fact.statement))
            .collect::<Vec<_>>()
            .join("\n");
        let entities = sqlx::query(
            "SELECT id, normalized_name, alias_keys FROM entities e \
             WHERE tenant = ?1 AND scope = ?2 AND (instr(?3, normalized_name) > 0 OR EXISTS (\
                 SELECT 1 FROM json_each(e.alias_keys) a WHERE instr(?3, a.value) > 0))",
        )
        .bind(&ctx.tenant)
        .bind(scope.to_string())
        .bind(text)
        .fetch_all(&mut *conn)
        .await
        .map_err(db)?
        .iter()
        .map(names)
        .collect::<Result<Vec<_>>>()?;
        let mentions = graph::mentions_of(&facts, &entities);

        sqlx::query(
            "DELETE FROM fact_mentions \
             WHERE tenant = ?1 AND fact_id IN (SELECT value FROM json_each(?2))",
        )
        .bind(&ctx.tenant)
        .bind(&chunk)
        .execute(&mut *conn)
        .await
        .map_err(db)?;
        sqlx::query(
            "INSERT INTO fact_mentions (fact_id, entity_id, tenant) \
             SELECT value ->> 'fact_id', value ->> 'entity_id', ?1 FROM json_each(?2)",
        )
        .bind(&ctx.tenant)
        .bind(json_array(&mentions)?)
        .execute(&mut *conn)
        .await
        .map_err(db)?;
    }
    Ok(())
}

pub(super) async fn facts_mentioning(
    conn: &mut SqliteConnection,
    ctx: &RequestContext,
    entities: impl IntoIterator<Item = Uuid>,
) -> Result<Vec<Uuid>> {
    let found: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT fact_id FROM fact_mentions \
         WHERE tenant = ?1 AND entity_id IN (SELECT value FROM json_each(?2))",
    )
    .bind(&ctx.tenant)
    .bind(json_array(&uuid_strings(entities))?)
    .fetch_all(conn)
    .await
    .map_err(db)?;
    ids(found)
}

pub(super) async fn mentions_in(
    conn: &mut SqliteConnection,
    ctx: &RequestContext,
    facts: impl IntoIterator<Item = Uuid>,
) -> Result<Vec<Mention>> {
    let found = sqlx::query(
        "SELECT fact_id, entity_id FROM fact_mentions \
         WHERE tenant = ?1 AND fact_id IN (SELECT value FROM json_each(?2)) \
         ORDER BY fact_id, entity_id",
    )
    .bind(&ctx.tenant)
    .bind(json_array(&uuid_strings(facts))?)
    .fetch_all(conn)
    .await
    .map_err(db)?;
    found
        .iter()
        .map(|row| {
            Ok(Mention {
                fact_id: uuid(row, "fact_id")?,
                entity_id: uuid(row, "entity_id")?,
            })
        })
        .collect()
}

impl SqliteStore {
    pub async fn graph(&self, ctx: &RequestContext, scope: &Scope) -> Result<Graph> {
        let filter = rows::visible(3, 3);
        let sql = format!(
            "WITH current AS MATERIALIZED (\
                 SELECT f.id, f.subject_id, f.object_id, f.predicate, f.valid_from FROM facts f \
                 WHERE f.tenant = ?1 AND f.scope = ?2 AND {filter}) \
             SELECT subject_id, NULL AS object_id, NULL AS mention_id, NULL AS predicate, \
                 count(*) AS facts, min(valid_from) AS first_at FROM current GROUP BY subject_id \
             UNION ALL \
             SELECT subject_id, object_id, NULL, max(predicate), count(*), min(valid_from) \
                 FROM current WHERE object_id <> subject_id GROUP BY subject_id, object_id \
             UNION ALL \
             SELECT c.subject_id, NULL, m.entity_id, NULL, count(*), min(c.valid_from) \
                 FROM current c JOIN fact_mentions m ON m.tenant = ?1 AND m.fact_id = c.id \
                 GROUP BY c.subject_id, m.entity_id"
        );
        let mut tx = self.tenant_tx(ctx).await?;
        let found = sqlx::query(AssertSqlSafe(sql))
            .bind(&ctx.tenant)
            .bind(scope.to_string())
            .bind(rows::timestamp(Utc::now()))
            .fetch_all(&mut *tx)
            .await
            .map_err(db)?;
        let tallies = found
            .iter()
            .map(|row| {
                let first_at: i64 = row.try_get("first_at").map_err(db)?;
                Ok(Tally {
                    subject: uuid(row, "subject_id")?,
                    other: optional_uuid(row, "object_id")?
                        .map(Other::Object)
                        .or(optional_uuid(row, "mention_id")?.map(Other::Mention))
                        .unwrap_or(Other::None),
                    predicate: row.try_get("predicate").map_err(db)?,
                    facts: row.try_get("facts").map_err(db)?,
                    first_at: DateTime::from_timestamp_micros(first_at)
                        .ok_or_else(|| Error::Storage("invalid valid_from timestamp".into()))?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let shape = graph::shape(&tallies);
        let named = sqlx::query(
            "SELECT id, name, kind FROM entities \
             WHERE tenant = ?1 AND id IN (SELECT value FROM json_each(?2))",
        )
        .bind(&ctx.tenant)
        .bind(json_array(&uuid_strings(shape.node_ids()))?)
        .fetch_all(&mut *tx)
        .await
        .map_err(db)?;
        tx.commit().await.map_err(db)?;
        let names = named
            .iter()
            .map(|row| {
                let name = row.try_get("name").map_err(db)?;
                let kind = row.try_get("kind").map_err(db)?;
                Ok((uuid(row, "id")?, (name, kind)))
            })
            .collect::<Result<HashMap<_, _>>>()?;
        Ok(graph::name_nodes(shape, names))
    }

    pub async fn tenants(&self) -> Result<Vec<String>> {
        sqlx::query_scalar("SELECT DISTINCT tenant FROM api_keys ORDER BY tenant")
            .fetch_all(&self.pool)
            .await
            .map_err(db)
    }

    pub async fn repair_graph(&self, ctx: &RequestContext, dry_run: bool) -> Result<GraphRepair> {
        let mut tx = self.write_tx(ctx).await?;
        let mut report = GraphRepair {
            mentions_before: count_mentions(&mut tx, ctx).await?,
            ..GraphRepair::default()
        };
        let scopes: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT scope FROM entities WHERE tenant = ?1 ORDER BY scope",
        )
        .bind(&ctx.tenant)
        .fetch_all(&mut *tx)
        .await
        .map_err(db)?;
        for scope in &scopes {
            let scope: Scope = scope
                .parse()
                .map_err(|_| Error::Storage("entity has an invalid scope".into()))?;
            report
                .merges
                .extend(merge_scope(&mut tx, ctx, &scope).await?);
            let found: Vec<String> =
                sqlx::query_scalar("SELECT id FROM facts WHERE tenant = ?1 AND scope = ?2")
                    .bind(&ctx.tenant)
                    .bind(scope.to_string())
                    .fetch_all(&mut *tx)
                    .await
                    .map_err(db)?;
            report.facts += found.len() as i64;
            relink(&mut tx, ctx, &scope, ids(found)?).await?;
        }
        sqlx::query("UPDATE entities SET linked = 1 WHERE tenant = ?1 AND linked = 0")
            .bind(&ctx.tenant)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        report.mentions_after = count_mentions(&mut tx, ctx).await?;
        if dry_run {
            tx.rollback().await.map_err(db)?;
            return Ok(report);
        }
        let detail = json!({
            "merges": report.merges.len(),
            "facts": report.facts,
            "mentions": report.mentions_after,
        });
        facts::audit(&mut tx, ctx, "graph.repair", None, detail, Utc::now()).await?;
        tx.commit().await.map_err(db)?;
        Ok(report)
    }
}

async fn count_mentions(conn: &mut SqliteConnection, ctx: &RequestContext) -> Result<i64> {
    sqlx::query_scalar("SELECT count(*) FROM fact_mentions WHERE tenant = ?1")
        .bind(&ctx.tenant)
        .fetch_one(conn)
        .await
        .map_err(db)
}

async fn merge_scope(
    conn: &mut SqliteConnection,
    ctx: &RequestContext,
    scope: &Scope,
) -> Result<Vec<GraphMerge>> {
    let found = sqlx::query(
        "SELECT e.id, e.kind, e.name, e.normalized_name, \
             (SELECT count(*) FROM facts f WHERE f.tenant = e.tenant \
                 AND (f.subject_id = e.id OR f.object_id = e.id)) AS facts \
         FROM entities e WHERE e.tenant = ?1 AND e.scope = ?2 ORDER BY e.id",
    )
    .bind(&ctx.tenant)
    .bind(scope.to_string())
    .fetch_all(&mut *conn)
    .await
    .map_err(db)?;
    let entities = found
        .iter()
        .map(|row| {
            Ok(Candidate {
                id: uuid(row, "id")?,
                kind: row.try_get("kind").map_err(db)?,
                name: row.try_get("name").map_err(db)?,
                normalized_name: row.try_get("normalized_name").map_err(db)?,
                facts: row.try_get("facts").map_err(db)?,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let mut merges = Vec::new();
    for plan in graph::plan_merges(entities) {
        let gone = uuid_strings(plan.merge.iter().map(|entity| entity.id));
        for sql in [
            "UPDATE facts SET subject_id = ?2 \
             WHERE tenant = ?1 AND subject_id IN (SELECT value FROM json_each(?3))",
            "UPDATE facts SET object_id = ?2 \
             WHERE tenant = ?1 AND object_id IN (SELECT value FROM json_each(?3))",
            "INSERT INTO entity_alias_sources (entity_id, alias_key, episode_id, tenant, alias) \
             SELECT ?2, alias_key, episode_id, tenant, alias FROM entity_alias_sources \
             WHERE tenant = ?1 AND entity_id IN (SELECT value FROM json_each(?3)) \
             ON CONFLICT (entity_id, alias_key, episode_id) DO NOTHING",
            "UPDATE entities SET \
                 aliases = (SELECT json_group_array(value) FROM (\
                     SELECT DISTINCT a.value FROM entities e, json_each(e.aliases) a \
                     WHERE e.tenant = ?1 AND (e.id = ?2 OR e.id IN (SELECT value FROM json_each(?3))) \
                     ORDER BY a.value)), \
                 alias_keys = (SELECT json_group_array(value) FROM (\
                     SELECT DISTINCT a.value FROM entities e, json_each(e.alias_keys) a \
                     WHERE e.tenant = ?1 AND (e.id = ?2 OR e.id IN (SELECT value FROM json_each(?3))) \
                     ORDER BY a.value)) \
             WHERE tenant = ?1 AND id = ?2",
            // A decline names a subject's exact set of facts, which the merge changed. `?2` is
            // compared so that every statement here takes the same three values.
            "DELETE FROM reflect_declines WHERE tenant = ?1 AND topic_key <> ?2 \
                 AND topic_key IN (SELECT value FROM json_each(?3))",
            "DELETE FROM entity_embeddings WHERE rowid IN (\
                 SELECT rowid FROM entities WHERE tenant = ?1 AND id <> ?2 \
                     AND id IN (SELECT value FROM json_each(?3)))",
            "DELETE FROM entities WHERE tenant = ?1 AND id <> ?2 \
                 AND id IN (SELECT value FROM json_each(?3))",
        ] {
            sqlx::query(sql)
                .bind(&ctx.tenant)
                .bind(plan.keep.id.to_string())
                .bind(json_array(&gone)?)
                .execute(&mut *conn)
                .await
                .map_err(db)?;
        }
        facts::audit(
            conn,
            ctx,
            "entity.merge",
            Some(plan.keep.id),
            json!({ "merged": gone }),
            Utc::now(),
        )
        .await?;
        merges.push(GraphMerge {
            scope: scope.clone(),
            name: plan.keep.name,
            kept_kind: plan.keep.kind,
            merged_kinds: plan
                .merge
                .iter()
                .map(|entity| entity.kind.clone())
                .collect(),
            facts_moved: plan.merge.iter().map(|entity| entity.facts).sum(),
        });
    }
    Ok(merges)
}
