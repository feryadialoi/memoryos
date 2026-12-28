# ADR 0009: The graph links what a fact only mentions

Status: accepted

A link in the graph came only from a fact's `object`, and agents rarely fill it in: on 2026-12-28, 14
of 1,014 current facts had one, and 16 of 91 nodes had a link, while 861 facts named another known
entity in their text. Asking agents for `object` more clearly helps new facts only.

The store therefore records mentions: the known entities a fact's statement names. A mention is kept
apart from `object`, in `fact_mentions`, because it has no predicate and no direction, and because it
is derived: it can be deleted and computed again from the facts and the entities.

Matching is plain text on names and aliases, in `crates/core/src/mentions.rs`, with no model. The
longest name wins, generic and very short names never match, and an entity's own name wins over
another entity's alias. It runs inside the commit's transaction, one commit per scope at a time, so
the graph never disagrees with the facts. An entity added later is searched for in the older facts at
the next commit.

The same thing was also stored under several kinds (project, tool, product), which split its links. An
equal name in one family of kinds is now one entity. `memoryos graph repair` applies both rules to
what was stored before. A merge cannot be undone, so it has a dry run.

The cost is wrong links where a name is also a common word or stands inside another name, about 4 in
50 when read by hand. Mentions therefore do not change recall. Using them there needs an eval run that
shows a gain.
