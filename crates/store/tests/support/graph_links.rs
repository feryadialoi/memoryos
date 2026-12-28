//! Graph link tests shared by the PostgreSQL and SQLite suites (specs/graph-links.md). Each backend
//! expands `graph_link_tests!` once with a fresh, migrated store.

use std::collections::{BTreeMap, BTreeSet};

use chrono::Utc;
use memoryos_core::{
    FactFilter, FactListState, FactOp, FactStatus, FactsAbout, Graph, MemoryStore, NewEntity,
    NewEpisode, NewFact, RequestContext, Scope, Trust, EMBEDDING_DIMS,
};
use memoryos_store::Store;
use serde_json::json;
use uuid::Uuid;

type Res<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// `$make` is an expression yielding a future of `Res<(Store, impl Sized)>`. The second value keeps
/// the database alive.
macro_rules! graph_link_tests {
    ($make:expr; $($name:ident),* $(,)?) => {
        $(
            #[tokio::test]
            async fn $name() -> TestResult {
                let (store, _database) = $make.await?;
                graph_link_suite::$name(&store).await
            }
        )*
    };
}

fn ctx(tenant: &str) -> RequestContext {
    RequestContext {
        tenant: tenant.into(),
        actor: "tester".into(),
    }
}

fn scope() -> Scope {
    Scope::agent("a1")
}

fn axis(i: usize) -> Vec<f32> {
    let mut vector = vec![0.0; EMBEDDING_DIMS];
    vector[i] = 1.0;
    vector
}

async fn entity(
    store: &Store,
    c: &RequestContext,
    scope: &Scope,
    kind: &str,
    name: &str,
) -> Res<Uuid> {
    let new = NewEntity {
        scope: scope.clone(),
        kind: kind.into(),
        name: name.into(),
        aliases: vec![],
        embedding: axis(1),
    };
    Ok(store.upsert_entity(c, new).await?.id)
}

fn fact(scope: &Scope, subject_id: Uuid, object_id: Option<Uuid>, statement: &str) -> NewFact {
    NewFact {
        scope: scope.clone(),
        subject_id,
        predicate: "uses".into(),
        object_id,
        statement: statement.into(),
        embedding: axis(0),
        trust: Trust::Agent,
        status: FactStatus::Active,
        valid_from: Utc::now() - chrono::Duration::days(1),
        valid_to: None,
        expires_at: None,
    }
}

/// Commits `ops` from a new episode. Returns the episode and the inserted facts.
async fn commit(
    store: &Store,
    c: &RequestContext,
    scope: &Scope,
    ops: Vec<FactOp>,
) -> Res<(Uuid, Vec<Uuid>)> {
    let episode = NewEpisode {
        scope: scope.clone(),
        source: "test".into(),
        trust: Trust::Agent,
        content: "said".into(),
        occurred_at: None,
        metadata: json!({}),
        idempotency_key: None,
    };
    let (episode, _) = store.claim_episode(c, episode).await?;
    let ids = store.apply_commit(c, episode.id, ops).await?;
    Ok((episode.id, ids))
}

async fn say(
    store: &Store,
    c: &RequestContext,
    scope: &Scope,
    subject: Uuid,
    statement: &str,
) -> Res<(Uuid, Uuid)> {
    let op = FactOp::Add(fact(scope, subject, None, statement));
    let (episode, ids) = commit(store, c, scope, vec![op]).await?;
    Ok((episode, ids[0]))
}

/// `(name, name) -> mentions`, with the names of a link in alphabetical order.
fn mentions(graph: &Graph) -> BTreeMap<(String, String), i64> {
    let names: BTreeMap<Uuid, &str> = graph
        .nodes
        .iter()
        .map(|node| (node.id, node.name.as_str()))
        .collect();
    graph
        .links
        .iter()
        .map(|link| {
            let mut pair = [names[&link.source], names[&link.target]];
            pair.sort_unstable();
            ((pair[0].to_owned(), pair[1].to_owned()), link.mentions)
        })
        .collect()
}

fn pair(a: &str, b: &str) -> (String, String) {
    (a.to_owned(), b.to_owned())
}

// spec: graph-links.R-005 graph-links.AC-005
pub(crate) async fn a_named_entity_is_linked_by_the_commit(store: &Store) -> Res<()> {
    let (c, scope) = (ctx("t1"), scope());
    entity(store, &c, &scope, "project", "GateOS").await?;
    let memory = entity(store, &c, &scope, "project", "MemoryOS").await?;
    say(
        store,
        &c,
        &scope,
        memory,
        "MemoryOS copies the login of GateOS",
    )
    .await?;
    let graph = store.graph(&c, &scope).await?;
    assert_eq!(
        mentions(&graph),
        BTreeMap::from([(pair("GateOS", "MemoryOS"), 1)])
    );
    assert_eq!(
        (graph.facts, graph.total_nodes, graph.total_links),
        (1, 2, 1)
    );
    Ok(())
}

// spec: graph-links.R-006 graph-links.AC-006
pub(crate) async fn a_later_entity_or_alias_links_older_facts(store: &Store) -> Res<()> {
    let (c, scope) = (ctx("t1"), scope());
    entity(store, &c, &scope, "agent", "Claude").await?;
    let rex = entity(store, &c, &scope, "project", "Rex").await?;
    say(
        store,
        &c,
        &scope,
        rex,
        "Rex shows Claude Code, once named Comos",
    )
    .await?;
    let before = store.graph(&c, &scope).await?;
    assert_eq!(
        mentions(&before),
        BTreeMap::from([(pair("Claude", "Rex"), 1)])
    );

    entity(store, &c, &scope, "product", "Claude Code").await?;
    say(store, &c, &scope, rex, "Rex is a terminal").await?;
    let longer = store.graph(&c, &scope).await?;
    assert_eq!(
        mentions(&longer),
        BTreeMap::from([(pair("Claude Code", "Rex"), 1)])
    );

    let fleet = entity(store, &c, &scope, "project", "FleetOS").await?;
    say(store, &c, &scope, rex, "Rex is fast").await?;
    store.add_entity_alias(&c, fleet, "Comos", None).await?;
    say(store, &c, &scope, rex, "Rex is written in Go").await?;
    let aliased = store.graph(&c, &scope).await?;
    assert_eq!(mentions(&aliased)[&pair("FleetOS", "Rex")], 1);
    Ok(())
}

// spec: graph-links.R-007 graph-links.AC-007
pub(crate) async fn mentions_stay_in_their_tenant_and_scope(store: &Store) -> Res<()> {
    let other_scope = Scope::agent("a2");
    for (c, scope) in [
        (ctx("t1"), scope()),
        (ctx("t1"), other_scope.clone()),
        (ctx("t2"), scope()),
    ] {
        entity(store, &c, &scope, "project", "GateOS").await?;
        let memory = entity(store, &c, &scope, "project", "MemoryOS").await?;
        say(store, &c, &scope, memory, "MemoryOS follows GateOS").await?;
    }
    let mut seen = BTreeSet::new();
    for (c, scope) in [
        (ctx("t1"), scope()),
        (ctx("t1"), other_scope),
        (ctx("t2"), scope()),
    ] {
        let graph = store.graph(&c, &scope).await?;
        assert_eq!(
            mentions(&graph),
            BTreeMap::from([(pair("GateOS", "MemoryOS"), 1)])
        );
        assert!(
            graph.nodes.iter().all(|node| seen.insert(node.id)),
            "a node of another graph"
        );
    }
    assert!(store.graph(&ctx("t3"), &scope()).await?.nodes.is_empty());
    Ok(())
}

// spec: graph-links.R-007
pub(crate) async fn a_purge_removes_mentions_and_links_facts_again(store: &Store) -> Res<()> {
    let (c, scope) = (ctx("t1"), scope());
    entity(store, &c, &scope, "agent", "Claude").await?;
    let rex = entity(store, &c, &scope, "project", "Rex").await?;
    say(store, &c, &scope, rex, "Rex shows Claude Code").await?;
    let code = entity(store, &c, &scope, "product", "Claude Code").await?;
    let (episode, _) = say(store, &c, &scope, code, "Claude Code is a CLI for Rex").await?;
    let graph = store.graph(&c, &scope).await?;
    assert_eq!(
        mentions(&graph),
        BTreeMap::from([(pair("Claude Code", "Rex"), 2)])
    );

    // The purge deletes the entity with its only episode, so the shorter name takes over.
    store.purge_episode(&c, episode).await?;
    let graph = store.graph(&c, &scope).await?;
    assert_eq!(
        mentions(&graph),
        BTreeMap::from([(pair("Claude", "Rex"), 1)])
    );

    store.purge_scope(&c, &scope).await?;
    assert!(store.graph(&c, &scope).await?.nodes.is_empty());
    Ok(())
}

// spec: graph-links.R-009 graph-links.AC-009
pub(crate) async fn repair_merges_duplicates_once_and_a_dry_run_changes_nothing(
    store: &Store,
) -> Res<()> {
    let (c, scope) = (ctx("t1"), scope());
    let ada = entity(store, &c, &scope, "person", "Ada").await?;
    let person = entity(store, &c, &scope, "person", "Rex").await?;
    say(store, &c, &scope, person, "He is a dog").await?;
    for (kind, times) in [("project", 2), ("tool", 1), ("product", 1)] {
        let rex = entity(store, &c, &scope, kind, "Rex").await?;
        for at in 0..times {
            say(
                store,
                &c,
                &scope,
                rex,
                &format!("It has {kind} feature {at}"),
            )
            .await?;
        }
        let op = FactOp::Add(fact(
            &scope,
            ada,
            Some(rex),
            &format!("Ada uses the {kind}"),
        ));
        commit(store, &c, &scope, vec![op]).await?;
    }
    let before = store.graph(&c, &scope).await?;
    assert_eq!(before.nodes.len(), 5);

    let dry = store.repair_graph(&c, true).await?;
    assert_eq!(
        store.graph(&c, &scope).await?,
        before,
        "a dry run changes nothing"
    );
    let done = store.repair_graph(&c, false).await?;
    assert_eq!(dry, done, "a dry run reports what a run does");
    assert_eq!(done.merges.len(), 1);
    assert_eq!(done.merges[0].kept_kind, "project");
    assert_eq!(done.merges[0].facts_moved, 4);

    let after = store.graph(&c, &scope).await?;
    assert_eq!(after.nodes.len(), 3, "Ada, the project and the dog");
    assert_eq!(after.facts, before.facts);
    let project = after
        .nodes
        .iter()
        .find(|node| node.kind == "project")
        .expect("kept");
    assert_eq!(project.facts, 7);
    assert!(store.repair_graph(&c, false).await?.merges.is_empty());
    assert_eq!(
        store.graph(&c, &scope).await?,
        after,
        "a second run changes nothing"
    );
    Ok(())
}

// spec: graph-links.R-010 graph-links.AC-010
pub(crate) async fn the_graph_counts_every_current_fact_and_no_other(store: &Store) -> Res<()> {
    let (c, scope) = (ctx("t1"), scope());
    let ada = entity(store, &c, &scope, "person", "Ada").await?;
    let acme = entity(store, &c, &scope, "company", "Acme").await?;
    let adds = (0..350).map(|at| FactOp::Add(fact(&scope, ada, Some(acme), &format!("fact {at}"))));
    let (_, ids) = commit(store, &c, &scope, adds.collect()).await?;
    let graph = store.graph(&c, &scope).await?;
    assert_eq!(graph.facts, 350);
    let link = &graph.links[0];
    assert_eq!(link.forward + link.backward, 350);
    assert_eq!(
        (link.mentions, link.predicate.as_deref()),
        (0, Some("uses"))
    );

    let mut expired = fact(&scope, ada, Some(acme), "expired");
    expired.expires_at = Some(Utc::now() - chrono::Duration::hours(1));
    let mut held = fact(&scope, ada, Some(acme), "held");
    held.status = FactStatus::Quarantined;
    let mut newer = fact(&scope, ada, None, "newer");
    newer.valid_from = Utc::now();
    let ops = vec![
        FactOp::Add(expired),
        FactOp::Add(held),
        FactOp::Supersede {
            old_fact_id: ids[0],
            new: newer,
        },
    ];
    commit(store, &c, &scope, ops).await?;
    store.invalidate_fact(&c, ids[1], "wrong").await?;
    let graph = store.graph(&c, &scope).await?;
    assert_eq!(
        graph.facts, 349,
        "350, less one superseded and one retracted, plus the newer one"
    );
    assert_eq!(graph.links[0].forward + graph.links[0].backward, 348);
    Ok(())
}

// spec: graph-links.R-011 graph-links.AC-011
pub(crate) async fn the_facts_behind_a_link_can_be_listed(store: &Store) -> Res<()> {
    let (c, scope) = (ctx("t1"), scope());
    let gate = entity(store, &c, &scope, "project", "GateOS").await?;
    let memory = entity(store, &c, &scope, "project", "MemoryOS").await?;
    let (_, named) = say(store, &c, &scope, memory, "MemoryOS follows GateOS").await?;
    let (_, alone) = say(store, &c, &scope, memory, "MemoryOS is in Rust").await?;
    let op = FactOp::Add(fact(&scope, gate, Some(memory), "It reads from it"));
    let (_, stated) = commit(store, &c, &scope, vec![op]).await?;
    say(store, &c, &scope, gate, "GateOS has a login").await?;
    let listed = async |entity, other| -> Res<BTreeSet<Uuid>> {
        let about = Some(FactsAbout { entity, other });
        let views = store
            .list_facts(&c, &scope, FactListState::Current, about, 50, None)
            .await?;
        Ok(views.into_iter().map(|view| view.fact.id).collect())
    };
    let both = BTreeSet::from([named, stated[0]]);
    assert_eq!(listed(gate, Some(memory)).await?, both);
    assert_eq!(listed(memory, Some(gate)).await?, both);
    assert_eq!(
        listed(memory, None).await?,
        BTreeSet::from([named, alone, stated[0]])
    );
    Ok(())
}

// spec: graph-links.R-013 graph-links.AC-013 graph-links.R-014 graph-links.AC-014
pub(crate) async fn only_the_walk_that_asks_follows_mentions(store: &Store) -> Res<()> {
    let (c, scope) = (ctx("t1"), scope());
    let gate = entity(store, &c, &scope, "project", "GateOS").await?;
    let memory = entity(store, &c, &scope, "project", "MemoryOS").await?;
    let (_, named) = say(store, &c, &scope, memory, "MemoryOS follows GateOS").await?;
    let scopes = [scope];
    let filter = FactFilter::default();
    let walk = store
        .neighbors_with_mentions(&c, &scopes, gate, 1, &filter, 50)
        .await?;
    assert_eq!(
        walk.edges.iter().map(|edge| edge.id).collect::<Vec<_>>(),
        [named]
    );
    assert!(walk.entities.iter().any(|entity| entity.id == memory));
    assert_eq!(walk.mentions.len(), 1);
    assert_eq!(
        (walk.mentions[0].fact_id, walk.mentions[0].entity_id),
        (named, gate)
    );

    // Recall expands with this one.
    let plain = store.neighbors(&c, &scopes, gate, 1, &filter, 50).await?;
    assert!(plain.edges.is_empty() && plain.mentions.is_empty());
    Ok(())
}
