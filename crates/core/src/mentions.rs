//! Which entities a statement names (specs/graph-links.md). Pure text matching, shared by both
//! stores, which call it inside the transaction that writes the fact.

use std::collections::BTreeSet;

use uuid::Uuid;

use crate::types::normalize_name;

/// Names too general to identify one thing. Compared after `normalize_name`.
const GENERIC: [&str; 24] = [
    "agent",
    "api",
    "app",
    "assistant",
    "backend",
    "branch",
    "cli",
    "client",
    "code",
    "database",
    "frontend",
    "main",
    "master",
    "production",
    "project",
    "repo",
    "repository",
    "server",
    "staging",
    "system",
    "test",
    "tool",
    "user",
    "users",
];
/// Shorter names in a script with spaces are mostly parts of other words or abbreviations.
const MIN_SPACED_CHARS: usize = 3;
const MIN_CHARS: usize = 2;

/// An entity and every name it goes by, each under `normalize_name`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntityNames {
    pub id: Uuid,
    pub name: String,
    pub aliases: Vec<String>,
}

impl EntityNames {
    pub fn keys(&self) -> impl Iterator<Item = &str> {
        std::iter::once(&self.name)
            .chain(&self.aliases)
            .map(String::as_str)
    }
}

/// Scripts written without spaces between words: Han, kana, Hangul and their extensions.
fn is_unspaced(c: char) -> bool {
    matches!(c, '\u{3040}'..='\u{30ff}' | '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}'
        | '\u{ac00}'..='\u{d7af}' | '\u{f900}'..='\u{faff}' | '\u{20000}'..='\u{323af}')
}

/// A character that continues a word, so a name must not touch one with its own word edge.
fn is_word(c: char) -> bool {
    (c.is_alphanumeric() || c == '_') && !is_unspaced(c)
}

/// Whether a normalized name is specific enough to be looked for in text.
pub fn is_linkable(key: &str) -> bool {
    let chars = key.chars().count();
    let min = if key.chars().any(is_unspaced) {
        MIN_CHARS
    } else {
        MIN_SPACED_CHARS
    };
    chars >= min && key.chars().any(char::is_alphanumeric) && !GENERIC.contains(&key)
}

/// The longest part of a normalized name that a database can look for with a plain substring search
/// after its own `lower`, which may lowercase ASCII only and leaves whitespace runs alone. Every
/// statement that names the entity contains it. Empty when there is none, which matches every text.
pub fn search_fragment(key: &str) -> &str {
    key.split(|c: char| c.is_whitespace() || !(c.is_ascii() || is_unspaced(c)))
        .max_by_key(|part| part.len())
        .unwrap_or_default()
}

struct Span {
    start: usize,
    end: usize,
    entity: Uuid,
    alias: bool,
}

fn occurrences<'a>(text: &'a str, key: &'a str) -> impl Iterator<Item = (usize, usize)> + 'a {
    let starts_word = key.chars().next().is_some_and(is_word);
    let ends_word = key.chars().next_back().is_some_and(is_word);
    text.match_indices(key).filter_map(move |(start, found)| {
        let end = start + found.len();
        let joined_before = starts_word && text[..start].chars().next_back().is_some_and(is_word);
        let joined_after = ends_word && text[end..].chars().next().is_some_and(is_word);
        (!joined_before && !joined_after).then_some((start, end))
    })
}

/// The entities `statement` names, without `own`, the fact's subject and object. Where names
/// overlap the longest wins. Of the same text, an entity's name wins over another's alias, and then
/// one of `own` wins over other entities.
pub fn find_mentions(statement: &str, own: &[Uuid], entities: &[EntityNames]) -> BTreeSet<Uuid> {
    let text = normalize_name(statement);
    let mut spans: Vec<Span> = entities
        .iter()
        .flat_map(|entity| entity.keys().map(move |key| (entity, key)))
        .filter(|(_, key)| is_linkable(key))
        .flat_map(|(entity, key)| {
            occurrences(&text, key).map(move |(start, end)| Span {
                start,
                end,
                entity: entity.id,
                alias: key != entity.name,
            })
        })
        .collect();
    spans.sort_by_key(|span| {
        let length = span.end - span.start;
        (
            std::cmp::Reverse(length),
            span.start,
            span.alias,
            !own.contains(&span.entity),
        )
    });
    let mut taken: Vec<Span> = Vec::new();
    for span in spans {
        let free = taken.iter().all(|other| {
            let apart = span.end <= other.start || other.end <= span.start;
            let same = span.start == other.start && span.end == other.end;
            apart || (same && span.alias == other.alias && !own.contains(&other.entity))
        });
        if free {
            taken.push(span);
        }
    }
    taken
        .into_iter()
        .map(|span| span.entity)
        .filter(|entity| !own.contains(entity))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn world(names: &[&str]) -> Vec<EntityNames> {
        names
            .iter()
            .enumerate()
            .map(|(index, name)| EntityNames {
                id: Uuid::from_u128(index as u128),
                name: normalize_name(name),
                aliases: vec![],
            })
            .collect()
    }

    fn found(statement: &str, names: &[&'static str]) -> Vec<&'static str> {
        find_mentions(statement, &[], &world(names))
            .into_iter()
            .map(|id| names[id.as_u128() as usize])
            .collect()
    }

    // spec: graph-links.R-001 graph-links.AC-001
    #[test]
    fn whole_words_match_in_any_case_and_chinese_needs_no_space() {
        let names = ["Rex", "兴来大人"];
        assert_eq!(found("昨天兴来大人用REX", &names), names);
        assert!(found("Rexburg and T_rex", &names).is_empty());
        assert_eq!(found("(rex): `rex-panes`", &names), ["Rex"]);
        assert_eq!(
            found("Ada\n  Lovelace wrote it", &["Ada Lovelace"]),
            ["Ada Lovelace"]
        );
        assert_eq!(found("ÉCOLE rouvre", &["École"]), ["École"]);
    }

    // spec: graph-links.R-002 graph-links.AC-002
    #[test]
    fn the_longest_name_wins() {
        let names = ["Claude", "Claude Code", "Mac", "兴来大人's Mac", "兴来大人"];
        assert_eq!(
            found("Claude Code runs on 兴来大人's Mac", &names),
            ["Claude Code", "兴来大人's Mac"]
        );
        assert_eq!(
            found("Claude Code is made by Claude", &names),
            ["Claude", "Claude Code"]
        );
    }

    // spec: graph-links.R-003 graph-links.AC-003
    #[test]
    fn generic_and_very_short_names_never_match() {
        assert!(found(
            "pi merged 人 into main for the user",
            &["main", "pi", "人", "user"]
        )
        .is_empty());
        assert!(!is_linkable("---"));
        assert!(is_linkable("agy"));
    }

    // spec: graph-links.R-004 graph-links.AC-004
    #[test]
    fn text_naming_the_subject_counts_for_no_other_entity() {
        let entities = world(&["Rex", "Rex", "FleetOS"]);
        let own = [entities[0].id];
        let mentions = find_mentions("Rex runs FleetOS", &own, &entities);
        assert_eq!(mentions, BTreeSet::from([entities[2].id]));
    }

    #[test]
    fn an_alias_counts_as_a_name() {
        let entity = EntityNames {
            id: Uuid::from_u128(7),
            name: "fleetos".into(),
            aliases: vec!["comos".into()],
        };
        let mentions = find_mentions("ComOS was renamed", &[], std::slice::from_ref(&entity));
        assert_eq!(mentions, BTreeSet::from([entity.id]));
    }

    // spec: graph-links.R-015 graph-links.AC-015
    #[test]
    fn a_name_wins_over_the_alias_of_another_entity() {
        let mut entities = world(&["Claude Code mods", "Claude Code", "Rex"]);
        entities[0].aliases = vec!["claude code".into()];
        let [mods, code, rex] = [0, 1, 2].map(|at: usize| entities[at].id);
        for own in [rex, mods] {
            let mentions = find_mentions("Claude Code runs in it", &[own], &entities);
            assert_eq!(mentions, BTreeSet::from([code]));
        }
    }

    #[test]
    fn the_search_fragment_is_in_every_statement_that_names_the_entity() {
        for (key, fragment) in [
            ("claude code", "claude"),
            ("兴来大人's mac", "兴来大人's"),
            ("école", "cole"),
            ("москва", ""),
        ] {
            assert_eq!(search_fragment(key), fragment, "{key}");
        }
    }
}
