# Graph links

The graph links two entities when a fact connects them, also when the agent only named the second
one in the statement. Asked by 兴来大人 on 2026-12-28 ("notice some related nodes was not graphed").
On that day 14 of 1,014 current facts had an `object`, so 16 of 91 nodes had a link.

An explicit link is a fact's `object`. A mention is an entity whose name stands in a fact's statement.

## Requirements

- R-001: The matcher finds the entities a statement names, by name or alias, ignoring case and
  whitespace runs. A name edge that is a Latin letter, digit or `_` must not touch another one. A
  Chinese, Japanese or Korean edge needs no boundary, because those scripts put no space between words.
  - AC-001: Given entities "Rex" and "兴来大人", when the statement is "昨天兴来大人用REX", then both
    are found. When it is "Rexburg", then neither is.
- R-002: The longest name wins where names overlap.
  Why: "Claude Code" is not a statement about "Claude".
  - AC-002: Given "Claude", "Claude Code" and "Mac", "兴来大人's Mac", "兴来大人", when the statement is
    "Claude Code runs on 兴来大人's Mac", then only "Claude Code" and "兴来大人's Mac" are found.
- R-003: A name never matches when it is a generic word such as `main` or `user`, is shorter than 3
  characters in a script with spaces, or is a single character.
  - AC-003: Given "main", "pi" and "人", when a statement contains all three, then none is found.
- R-004: A fact does not mention its own subject or object, nor another entity with the same name.
  - AC-004: Given "Rex" as a tool and "Rex" as an event, when a fact about the tool says "Rex", then
    the event is not mentioned.
- R-005: `apply_commit` stores the mentions of each new fact in the same transaction.
  - AC-005: Given entity GateOS, when a fact about MemoryOS that names GateOS is committed without an
    `object`, then the graph links the two.
- R-006: A new entity, or a new alias, also links the facts stored before it, at the next commit in
  its scope. Links the longer name takes over are removed.
  - AC-006: Given a fact that names "Claude Code" linked to "Claude", when an entity "Claude Code" is
    committed, then that fact mentions "Claude Code" and no longer "Claude".
- R-007: Mentions never cross a scope or a tenant, and purging a fact, episode or scope removes them.
  A purge that deletes an entity links its facts again, so a shorter name can take over.
  - AC-007: Given the same names in two tenants and two scopes, when each graph is read, then it holds
    only its own nodes and links.
- R-008: A new entity whose name another entity of the scope already has reuses that entity when both
  kinds are in one family: {project, tool, software, product, app, application, cli},
  {machine, computer, device, laptop} or {server, deployment, host, vps}. Other kinds stay separate.
  - AC-008: Given project "Rex", when a fact about tool "rex" is committed, then its subject is the
    project. When a fact about person "Rex" is committed, then a second entity is created.
- R-009: `memoryos graph repair` merges the entities R-008 would have reused and links every stored
  fact. `--dry-run` prints the same report and changes nothing. A second run changes nothing.
  - AC-009: Given "Rex" stored as project, tool and product, when repair runs, then one entity holds
    the facts of all three, and the report names the merge.
- R-010: `GET /v1/graph?scope=` returns the nodes and grouped links of all current facts of the scope:
  at most 500 nodes, those with the most links first, and 2,000 links, those with the most facts first.
  Each link says how many facts state it each way and how many mention it. The key must allow the scope.
  - AC-010: Given 350 current facts, when the graph is read, then all 350 are counted. Superseded,
    expired, retracted and quarantined facts are not.
- R-011: `GET /v1/facts` takes `entity`, and with it `other`: the facts about, pointing at or
  mentioning `entity`, and also `other`.
  - AC-011: Given two linked entities, when their facts are listed, then every fact behind the link
    is returned and no other.
- R-012: The web map and the terminal map draw `GET /v1/graph`. A mention link has no arrow and is
  thinner than an explicit one, and gets thicker with its number of facts. The web map can hide mention
  links and links with fewer than N facts, and clicking a link lists its facts. The terminal map draws
  the mention links of the selected node only, because all of them would fill every cell, and leaves
  out a name that would cover another one.
- R-013: `graph_neighbors` and `GET /v1/entities/{id}/neighbors` also walk mentions, and list them in
  `mentions`, apart from `object_id`.
  - AC-013: Given a fact that only mentions GateOS, when the neighbors of GateOS are read, then the
    fact, its subject and the mention are returned.
- R-014: Recall ranks as before: its graph expansion does not use mentions.
  - AC-014: Given a fact reachable only through a mention, when recall expands the graph, then the
    fact is not added by that expansion.
- R-015: Text that is one entity's name and another's alias names the first only.
  Why: "Claude Code" was an alias of "Claude Code mods", which gave that node 78 wrong links of 82.
  - AC-015: Given "Claude Code mods" with the alias "Claude Code" and an entity "Claude Code", when a
    fact says "Claude Code", then only the entity "Claude Code" is mentioned.

## Out of scope

- Mentions as a signal in recall. That needs an eval run that shows a gain.
- Links between entities that no single fact names together.
