//! Mentions, the graph and its repair on PostgreSQL (specs/graph-links.md). Every function runs in
//! the caller's tenant transaction, so row-level security limits it to that tenant.

use std::collections::{BTreeSet, HashMap};

use chrono::{DateTime, Utc};
use memoryos_core::{
    search_fragment, EntityNames, Error, Graph, GraphMerge, GraphRepair, Mention, RequestContext,
    Result, Scope,
};
use serde_json::json;
use sqlx::{AssertSqlSafe, PgConnection, Row};
use uuid::Uuid;

use crate::graph::{self, Candidate, LinkFact, Other, Tally, CATCH_UP_FACTS, LINK_CHUNK};
use crate::{db, facts, rows, PgStore};

/// Serializes what changes the links of one scope until the transaction ends. Without it, a commit
/// storing a fact and one linking a new entity to older facts would each miss the other's row.
pub(crate) async fn lock_scope(
    conn: &mut PgConnection,
    ctx: &RequestContext,
    scope: &Scope,
) -> Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("graph {} {scope}", ctx.tenant))
        .execute(conn)
        .await
        .map_err(db)?;
    Ok(())
}

/// Links the facts a commit inserted, and the older facts that name an entity or alias added since
/// they were stored.
pub(crate) async fn after_commit(
    conn: &mut PgConnection,
    ctx: &RequestContext,
    scope: &Scope,
    inserted: &[Uuid],
) -> Result<()> {
    let mut stale: BTreeSet<Uuid> = inserted.iter().copied().collect();
    let pending = sqlx::query(
        "SELECT id, normalized_name, alias_keys FROM entities \
         WHERE scope = $1 AND NOT linked ORDER BY id",
    )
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
        stale.extend(facts_naming(conn, scope, &entity).await?);
        searched.push(entity.id);
    }
    relink(conn, ctx, scope, stale).await?;
    if !searched.is_empty() {
        sqlx::query("UPDATE entities SET linked = true WHERE id = ANY($1)")
            .bind(&searched)
            .execute(conn)
            .await
            .map_err(db)?;
    }
    Ok(())
}

fn names(row: &sqlx::postgres::PgRow) -> Result<EntityNames> {
    Ok(EntityNames {
        id: row.try_get("id").map_err(db)?,
        name: row.try_get("normalized_name").map_err(db)?,
        aliases: row.try_get("alias_keys").map_err(db)?,
    })
}

/// Facts whose statement may name `entity`. The matcher decides.
async fn facts_naming(
    conn: &mut PgConnection,
    scope: &Scope,
    entity: &EntityNames,
) -> Result<Vec<Uuid>> {
    let fragments: Vec<&str> = entity.keys().map(search_fragment).collect();
    sqlx::query_scalar(
        "SELECT f.id FROM facts f WHERE f.scope = $1 AND EXISTS ( \
             SELECT 1 FROM unnest($2::text[]) AS n(fragment) \
             WHERE strpos(lower(f.statement), n.fragment) > 0)",
    )
    .bind(scope.to_string())
    .bind(&fragments)
    .fetch_all(conn)
    .await
    .map_err(db)
}

/// Replaces the mentions of `ids`, all facts of `scope`, by what their statements name now.
pub(crate) async fn relink(
    conn: &mut PgConnection,
    ctx: &RequestContext,
    scope: &Scope,
    ids: impl IntoIterator<Item = Uuid>,
) -> Result<()> {
    let ids: Vec<Uuid> = ids.into_iter().collect();
    for chunk in ids.chunks(LINK_CHUNK) {
        let found = sqlx::query(
            "SELECT id, subject_id, object_id, statement FROM facts \
             WHERE scope = $1 AND id = ANY($2) ORDER BY id",
        )
        .bind(scope.to_string())
        .bind(chunk)
        .fetch_all(&mut *conn)
        .await
        .map_err(db)?;
        let facts = found
            .iter()
            .map(|row| {
                Ok(LinkFact {
                    id: row.try_get("id").map_err(db)?,
                    subject_id: row.try_get("subject_id").map_err(db)?,
                    object_id: row.try_get("object_id").map_err(db)?,
                    statement: row.try_get("statement").map_err(db)?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        // One text for the whole chunk. No name holds a newline, so none matches across two facts.
        let text = facts
            .iter()
            .map(|fact| memoryos_core::normalize_name(&fact.statement))
            .collect::<Vec<_>>()
            .join("\n");
        let entities = sqlx::query(
            "SELECT id, normalized_name, alias_keys FROM entities e \
             WHERE scope = $1 AND (strpos($2, normalized_name) > 0 OR EXISTS ( \
                 SELECT 1 FROM unnest(e.alias_keys) AS a(name) WHERE strpos($2, a.name) > 0))",
        )
        .bind(scope.to_string())
        .bind(text)
        .fetch_all(&mut *conn)
        .await
        .map_err(db)?
        .iter()
        .map(names)
        .collect::<Result<Vec<_>>>()?;
        let mentions = graph::mentions_of(&facts, &entities);

        sqlx::query("DELETE FROM fact_mentions WHERE fact_id = ANY($1)")
            .bind(chunk)
            .execute(&mut *conn)
            .await
            .map_err(db)?;
        let fact_ids: Vec<Uuid> = mentions.iter().map(|m| m.fact_id).collect();
        let entity_ids: Vec<Uuid> = mentions.iter().map(|m| m.entity_id).collect();
        sqlx::query(
            "INSERT INTO fact_mentions (fact_id, entity_id, tenant) \
             SELECT m.fact_id, m.entity_id, $3 \
             FROM unnest($1::uuid[], $2::uuid[]) AS m(fact_id, entity_id)",
        )
        .bind(&fact_ids)
        .bind(&entity_ids)
        .bind(&ctx.tenant)
        .execute(&mut *conn)
        .await
        .map_err(db)?;
    }
    Ok(())
}

/// Facts that mention any of `entities`. Read before a purge changes or deletes those entities.
pub(crate) async fn facts_mentioning(
    conn: &mut PgConnection,
    entities: &[Uuid],
) -> Result<Vec<Uuid>> {
    sqlx::query_scalar("SELECT DISTINCT fact_id FROM fact_mentions WHERE entity_id = ANY($1)")
        .bind(entities)
        .fetch_all(conn)
        .await
        .map_err(db)
}

/// The mentions of `facts`, for a graph walk.
pub(crate) async fn mentions_in(conn: &mut PgConnection, facts: &[Uuid]) -> Result<Vec<Mention>> {
    let found = sqlx::query(
        "SELECT fact_id, entity_id FROM fact_mentions WHERE fact_id = ANY($1) \
         ORDER BY fact_id, entity_id",
    )
    .bind(facts)
    .fetch_all(conn)
    .await
    .map_err(db)?;
    found
        .iter()
        .map(|row| {
            Ok(Mention {
                fact_id: row.try_get("fact_id").map_err(db)?,
                entity_id: row.try_get("entity_id").map_err(db)?,
            })
        })
        .collect()
}

impl PgStore {
    /// The graph of every current fact of `scope`. Scans the scope's facts, so it is for drawing
    /// and not a hot path.
    pub async fn graph(&self, ctx: &RequestContext, scope: &Scope) -> Result<Graph> {
        let filter = rows::visible_now();
        let sql = format!(
            "WITH current AS MATERIALIZED ( \
                 SELECT f.id, f.subject_id, f.object_id, f.predicate, f.valid_from FROM facts f \
                 WHERE f.scope = $1 AND {filter}) \
             SELECT subject_id, NULL::uuid AS object_id, NULL::uuid AS mention_id, \
                 NULL::text AS predicate, count(*) AS facts, min(valid_from) AS first_at \
                 FROM current GROUP BY subject_id \
             UNION ALL \
             SELECT subject_id, object_id, NULL, max(predicate), count(*), min(valid_from) \
                 FROM current WHERE object_id <> subject_id GROUP BY subject_id, object_id \
             UNION ALL \
             SELECT c.subject_id, NULL, m.entity_id, NULL, count(*), min(c.valid_from) \
                 FROM current c JOIN fact_mentions m ON m.fact_id = c.id \
                 GROUP BY c.subject_id, m.entity_id"
        );
        let mut tx = self.tenant_tx(ctx).await?;
        let found = sqlx::query(AssertSqlSafe(sql))
            .bind(scope.to_string())
            .fetch_all(&mut *tx)
            .await
            .map_err(db)?;
        let tallies = found
            .iter()
            .map(|row| {
                let object: Option<Uuid> = row.try_get("object_id").map_err(db)?;
                let mention: Option<Uuid> = row.try_get("mention_id").map_err(db)?;
                Ok(Tally {
                    subject: row.try_get("subject_id").map_err(db)?,
                    other: object
                        .map(Other::Object)
                        .or(mention.map(Other::Mention))
                        .unwrap_or(Other::None),
                    predicate: row.try_get("predicate").map_err(db)?,
                    facts: row.try_get("facts").map_err(db)?,
                    first_at: row.try_get::<DateTime<Utc>, _>("first_at").map_err(db)?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let shape = graph::shape(&tallies);
        let named: Vec<(Uuid, String, String)> =
            sqlx::query_as("SELECT id, name, kind FROM entities WHERE id = ANY($1)")
                .bind(shape.node_ids())
                .fetch_all(&mut *tx)
                .await
                .map_err(db)?;
        tx.commit().await.map_err(db)?;
        let names: HashMap<_, _> = named
            .into_iter()
            .map(|(id, name, kind)| (id, (name, kind)))
            .collect();
        Ok(graph::name_nodes(shape, names))
    }

    /// Every tenant that has or had an API key. Keys are readable before a tenant is known.
    pub async fn tenants(&self) -> Result<Vec<String>> {
        sqlx::query_scalar("SELECT DISTINCT tenant FROM api_keys ORDER BY tenant")
            .fetch_all(&self.pool)
            .await
            .map_err(db)
    }

    /// Merges the entities that one name and kind family make one, then links every fact of the
    /// tenant. A dry run does the same work and rolls it back, so its report is what a run does.
    pub async fn repair_graph(&self, ctx: &RequestContext, dry_run: bool) -> Result<GraphRepair> {
        let mut tx = self.tenant_tx(ctx).await?;
        let mut report = GraphRepair {
            mentions_before: count(&mut tx, "SELECT count(*) FROM fact_mentions").await?,
            ..GraphRepair::default()
        };
        let scopes: Vec<String> =
            sqlx::query_scalar("SELECT DISTINCT scope FROM entities ORDER BY scope")
                .fetch_all(&mut *tx)
                .await
                .map_err(db)?;
        for scope in &scopes {
            let scope: Scope = scope
                .parse()
                .map_err(|_| Error::Storage("entity has an invalid scope".into()))?;
            lock_scope(&mut tx, ctx, &scope).await?;
            report
                .merges
                .extend(merge_scope(&mut tx, ctx, &scope).await?);
            let ids: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM facts WHERE scope = $1")
                .bind(scope.to_string())
                .fetch_all(&mut *tx)
                .await
                .map_err(db)?;
            report.facts += ids.len() as i64;
            relink(&mut tx, ctx, &scope, ids).await?;
            sqlx::query("UPDATE entities SET linked = true WHERE scope = $1 AND NOT linked")
                .bind(scope.to_string())
                .execute(&mut *tx)
                .await
                .map_err(db)?;
        }
        report.mentions_after = count(&mut tx, "SELECT count(*) FROM fact_mentions").await?;
        if dry_run {
            tx.rollback().await.map_err(db)?;
            return Ok(report);
        }
        let detail = json!({
            "merges": report.merges.len(),
            "facts": report.facts,
            "mentions": report.mentions_after,
        });
        facts::audit(&mut tx, ctx, "graph.repair", None, detail).await?;
        tx.commit().await.map_err(db)?;
        Ok(report)
    }
}

async fn count(conn: &mut PgConnection, sql: &'static str) -> Result<i64> {
    sqlx::query_scalar(sql).fetch_one(conn).await.map_err(db)
}

async fn merge_scope(
    conn: &mut PgConnection,
    ctx: &RequestContext,
    scope: &Scope,
) -> Result<Vec<GraphMerge>> {
    let found = sqlx::query(
        "SELECT e.id, e.kind, e.name, e.normalized_name, \
             (SELECT count(*) FROM facts f WHERE f.subject_id = e.id OR f.object_id = e.id) \
                 AS facts \
         FROM entities e WHERE e.scope = $1 ORDER BY e.id FOR UPDATE OF e",
    )
    .bind(scope.to_string())
    .fetch_all(&mut *conn)
    .await
    .map_err(db)?;
    let entities = found
        .iter()
        .map(|row| {
            Ok(Candidate {
                id: row.try_get("id").map_err(db)?,
                kind: row.try_get("kind").map_err(db)?,
                name: row.try_get("name").map_err(db)?,
                normalized_name: row.try_get("normalized_name").map_err(db)?,
                facts: row.try_get("facts").map_err(db)?,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let mut merges = Vec::new();
    for plan in graph::plan_merges(entities) {
        let gone: Vec<Uuid> = plan.merge.iter().map(|entity| entity.id).collect();
        // Deleting an entity deletes the facts that still point at it, so these come first.
        for sql in [
            "UPDATE facts SET subject_id = $1 WHERE subject_id = ANY($2)",
            "UPDATE facts SET object_id = $1 WHERE object_id = ANY($2)",
            "INSERT INTO entity_alias_sources (entity_id, alias_key, episode_id, tenant, alias) \
             SELECT $1, alias_key, episode_id, tenant, alias FROM entity_alias_sources \
             WHERE entity_id = ANY($2) ON CONFLICT DO NOTHING",
            "UPDATE entities k SET \
                 aliases = ARRAY(SELECT DISTINCT a FROM entities e, unnest(e.aliases) a \
                     WHERE e.id = $1 OR e.id = ANY($2) ORDER BY a), \
                 alias_keys = ARRAY(SELECT DISTINCT a FROM entities e, unnest(e.alias_keys) a \
                     WHERE e.id = $1 OR e.id = ANY($2) ORDER BY a) \
             WHERE k.id = $1",
        ] {
            sqlx::query(sql)
                .bind(plan.keep.id)
                .bind(&gone)
                .execute(&mut *conn)
                .await
                .map_err(db)?;
        }
        // A decline names a subject's exact set of facts, which the merge changed.
        sqlx::query("DELETE FROM reflect_declines WHERE topic_key = ANY($1)")
            .bind(&gone)
            .execute(&mut *conn)
            .await
            .map_err(db)?;
        sqlx::query("DELETE FROM entities WHERE id = ANY($1)")
            .bind(&gone)
            .execute(&mut *conn)
            .await
            .map_err(db)?;
        facts::audit(
            conn,
            ctx,
            "entity.merge",
            Some(plan.keep.id),
            json!({ "merged": gone }),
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
