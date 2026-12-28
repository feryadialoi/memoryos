# Cloud and moving a memory to it

MemoryOS runs at a public address with accounts (`specs/accounts.md`), and a person moves the memory of
their computer into their account. Decided by 兴来大人 on 2026-12-28: the cloud becomes the one source of
truth after the move, and the data on the computer is never deleted by it.

## Requirements

- R-001: `memoryos cloud import [url]` copies the memory of this computer's server, SQLite or
  Postgres, into the person's account: episodes, entities with their aliases, facts with their whole
  history, sources, mentions, blocks and pages with every version, insights with their sources, and
  declined reflect topics. Ids, times, trust, status and vectors are kept. The audit log stays behind.
  - AC-001: Given a memory with every kind of row, when it is imported, then each copied table holds
    the same rows in the account, and recall with `as_of` and `known_at` answers the same on both.
- R-002: The import only reads the data on this computer.
- R-003: Running it again is safe and continues where it stopped: a row already there is left as it is.
  - AC-003: Given an import that stopped halfway, when it runs again, then the account ends the same as
    after one run.
  - AC-004: Given a fact replaced in the cloud after the import, when the import runs again, then the
    fact stays replaced.
- R-004: Something the account already has under the same name is not doubled. An entity with the same
  scope, kind and name takes the imported facts. A block or page with the same name keeps the cloud's
  text and history, and the command names it.
- R-005: The server takes an import only from a key of the person's own device with review rights, and
  only into that person's personal memory.
  - AC-005: Given rows that point at another person's entity, fact, episode or page, when they are
    sent, then the request is refused and nothing of it is stored.
- R-006: The server refuses rows it does not understand (another table, an unknown column, a malformed
  scope, vectors of another model) instead of dropping what it cannot store.
- R-007: The command ends by comparing counts per table between this computer and the account. Agents
  move to the cloud only after they match: when it had to log in first, the keys are saved last.
- R-008: Failed tokens and sign-in attempts are limited per client address. The address comes from the
  proxy's header only when `MEMORYOS_CLIENT_IP_HEADER` is set and the request comes from a private
  address, which is where the proxy is.
  - AC-008: Given one address that spent its budget, when another address sends a wrong or a new valid
    token, then it is answered as usual.
- R-009: On https, every answer tells the browser to use only https (HSTS).
- R-010: The VPS writes a database dump every day, keeps 14, and a script proves that a dump restores.
- R-011: An import ends with the graph repaired in the account (`specs/graph-links.md` R-009), so a
  memory from a computer that never ran `memoryos graph repair` arrives with its links and without
  things stored twice. The person runs nothing for it.
  - AC-011: Given a memory without mentions and with one thing stored as project and tool, when it is
    imported, once or twice, then the account holds the mentions and one entity.

## Out of scope

- Keeping both sides in sync, and import into a team.
- Importing a file made by "Download your memory".
