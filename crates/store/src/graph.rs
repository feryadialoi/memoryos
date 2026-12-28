//! What both stores share about the graph (specs/graph-links.md): which mentions a batch of facts
//! has, how counted links become a [`Graph`], and which entities a repair merges.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use chrono::{DateTime, Utc};
use memoryos_core::{
    find_mentions, kind_family, EntityNames, Graph, GraphLink, GraphNode, Mention, GRAPH_LINKS_MAX,
    GRAPH_NODES_MAX,
};
use uuid::Uuid;

/// Facts linked per round trip.
pub(crate) const LINK_CHUNK: usize = 200;
/// A commit that finds entities not yet searched for in older facts links at most about this many of
/// those facts, and leaves the remaining entities to the next commit, so no commit takes long.
pub(crate) const CATCH_UP_FACTS: usize = 5000;

/// The columns of a fact that linking reads.
pub(crate) struct LinkFact {
    pub(crate) id: Uuid,
    pub(crate) subject_id: Uuid,
    pub(crate) object_id: Option<Uuid>,
    pub(crate) statement: String,
}

pub(crate) fn mentions_of(facts: &[LinkFact], entities: &[EntityNames]) -> Vec<Mention> {
    facts
        .iter()
        .flat_map(|fact| {
            let own: Vec<Uuid> = std::iter::once(fact.subject_id)
                .chain(fact.object_id)
                .collect();
            find_mentions(&fact.statement, &own, entities)
                .into_iter()
                .map(|entity_id| Mention {
                    fact_id: fact.id,
                    entity_id,
                })
        })
        .collect()
}

/// Current facts of one shape, grouped by the entities they connect.
pub(crate) struct Tally {
    pub(crate) subject: Uuid,
    pub(crate) other: Other,
    /// Set for [`Other::Object`].
    pub(crate) predicate: Option<String>,
    pub(crate) facts: i64,
    pub(crate) first_at: DateTime<Utc>,
}

pub(crate) enum Other {
    /// All facts about `subject`, whatever else they name.
    None,
    Object(Uuid),
    Mention(Uuid),
}

#[derive(Default)]
struct NodeTally {
    facts: i64,
    first_at: Option<DateTime<Utc>>,
    neighbors: BTreeSet<Uuid>,
}

impl NodeTally {
    fn add(&mut self, facts: i64, first_at: DateTime<Utc>) {
        self.facts += facts;
        self.first_at = Some(self.first_at.map_or(first_at, |at| at.min(first_at)));
    }
}

/// The capped graph of `tallies`, without names: [`name_nodes`] adds those for the nodes kept.
pub(crate) struct Shape {
    nodes: Vec<(Uuid, i64, DateTime<Utc>)>,
    links: Vec<GraphLink>,
    facts: i64,
    total_nodes: i64,
    total_links: i64,
}

impl Shape {
    pub(crate) fn node_ids(&self) -> Vec<Uuid> {
        self.nodes.iter().map(|(id, ..)| *id).collect()
    }
}

pub(crate) fn shape(tallies: &[Tally]) -> Shape {
    let mut nodes: BTreeMap<Uuid, NodeTally> = BTreeMap::new();
    let mut links: BTreeMap<(Uuid, Uuid), GraphLink> = BTreeMap::new();
    let mut facts = 0;
    for tally in tallies {
        let (other, mentioned) = match tally.other {
            Other::None => {
                facts += tally.facts;
                nodes
                    .entry(tally.subject)
                    .or_default()
                    .add(tally.facts, tally.first_at);
                continue;
            }
            Other::Object(id) => (id, false),
            Other::Mention(id) => (id, true),
        };
        let node = nodes.entry(other).or_default();
        node.add(tally.facts, tally.first_at);
        node.neighbors.insert(tally.subject);
        nodes
            .entry(tally.subject)
            .or_default()
            .neighbors
            .insert(other);
        let forward = tally.subject < other;
        let (source, target) = if forward {
            (tally.subject, other)
        } else {
            (other, tally.subject)
        };
        let link = links.entry((source, target)).or_insert(GraphLink {
            source,
            target,
            forward: 0,
            backward: 0,
            mentions: 0,
            predicate: None,
            first_at: tally.first_at,
        });
        link.first_at = link.first_at.min(tally.first_at);
        // The forward one when facts state the link both ways.
        if forward || link.predicate.is_none() {
            link.predicate = tally.predicate.clone().or(link.predicate.take());
        }
        if mentioned {
            link.mentions += tally.facts;
        } else if forward {
            link.forward += tally.facts;
        } else {
            link.backward += tally.facts;
        }
    }
    let (total_nodes, total_links) = (nodes.len() as i64, links.len() as i64);

    let mut nodes: Vec<(Uuid, NodeTally)> = nodes.into_iter().collect();
    // Stable, so nodes and links that tie stay in id order.
    nodes.sort_by_key(|(_, node)| std::cmp::Reverse((node.neighbors.len(), node.facts)));
    nodes.truncate(GRAPH_NODES_MAX);
    let kept: BTreeSet<Uuid> = nodes.iter().map(|(id, _)| *id).collect();
    let mut links: Vec<GraphLink> = links
        .into_values()
        .filter(|link| kept.contains(&link.source) && kept.contains(&link.target))
        .collect();
    links.sort_by_key(|link| std::cmp::Reverse(link.forward + link.backward + link.mentions));
    links.truncate(GRAPH_LINKS_MAX);
    Shape {
        nodes: nodes
            .into_iter()
            .filter_map(|(id, node)| Some((id, node.facts, node.first_at?)))
            .collect(),
        links,
        facts,
        total_nodes,
        total_links,
    }
}

/// `names` holds the name and kind of each entity in `shape`.
pub(crate) fn name_nodes(shape: Shape, mut names: HashMap<Uuid, (String, String)>) -> Graph {
    Graph {
        nodes: shape
            .nodes
            .into_iter()
            .filter_map(|(id, facts, first_at)| {
                let (name, kind) = names.remove(&id)?;
                Some(GraphNode {
                    id,
                    name,
                    kind,
                    facts,
                    first_at,
                })
            })
            .collect(),
        links: shape.links,
        facts: shape.facts,
        total_nodes: shape.total_nodes,
        total_links: shape.total_links,
    }
}

pub(crate) struct Candidate {
    pub(crate) id: Uuid,
    pub(crate) kind: String,
    pub(crate) name: String,
    pub(crate) normalized_name: String,
    /// Facts about or pointing at it.
    pub(crate) facts: i64,
}

pub(crate) struct MergePlan {
    pub(crate) keep: Candidate,
    pub(crate) merge: Vec<Candidate>,
}

/// Groups the entities of one scope that R-008 would have made one. The entity with the most facts
/// is kept, and the oldest on a tie.
pub(crate) fn plan_merges(entities: Vec<Candidate>) -> Vec<MergePlan> {
    let mut groups: BTreeMap<(&'static str, String), Vec<Candidate>> = BTreeMap::new();
    for entity in entities {
        if let Some(family) = kind_family(&entity.kind).first() {
            groups
                .entry((*family, entity.normalized_name.clone()))
                .or_default()
                .push(entity);
        }
    }
    groups
        .into_values()
        .filter(|group| group.len() > 1)
        .map(|mut group| {
            group.sort_by_key(|entity| (std::cmp::Reverse(entity.facts), entity.id));
            let keep = group.remove(0);
            MergePlan { keep, merge: group }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: usize) -> Uuid {
        Uuid::from_u128(n as u128)
    }

    fn tally(subject: usize, other: Other, facts: i64) -> Tally {
        Tally {
            subject: id(subject),
            predicate: matches!(other, Other::Object(_)).then(|| format!("from_{subject}")),
            other,
            facts,
            first_at: DateTime::UNIX_EPOCH,
        }
    }

    // spec: graph-links.R-010
    #[test]
    fn facts_between_two_entities_become_one_link_with_a_count_per_direction() {
        let graph = shape(&[
            tally(1, Other::None, 5),
            tally(2, Other::None, 2),
            tally(1, Other::Object(id(2)), 3),
            tally(2, Other::Object(id(1)), 1),
            tally(2, Other::Mention(id(1)), 1),
        ]);
        assert_eq!(
            (graph.facts, graph.total_nodes, graph.total_links),
            (7, 2, 1)
        );
        let link = &graph.links[0];
        assert_eq!((link.source, link.target), (id(1), id(2)));
        assert_eq!((link.forward, link.backward, link.mentions), (3, 1, 1));
        assert_eq!(link.predicate.as_deref(), Some("from_1"));
        let facts: Vec<i64> = graph.nodes.iter().map(|(_, facts, _)| *facts).collect();
        assert_eq!(facts, [7, 5]);
    }

    // spec: graph-links.R-010
    #[test]
    fn the_caps_keep_the_best_linked_nodes_and_no_link_without_both_ends() {
        let mut tallies = vec![tally(0, Other::None, 1)];
        for n in 1..=600 {
            tallies.push(tally(n, Other::None, 1));
            if n % 2 == 0 {
                tallies.push(tally(n, Other::Mention(id(0)), 1));
            }
        }
        let graph = shape(&tallies);
        assert_eq!(graph.total_nodes, 601);
        assert_eq!(graph.nodes.len(), GRAPH_NODES_MAX);
        assert_eq!(graph.nodes[0].0, id(0));
        assert_eq!(graph.links.len(), 300);
    }
}
