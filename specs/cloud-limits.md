# Limits and open sign-up

Lets a server be opened to anyone with a Google account, on a small machine, without one person taking
it from the others. Decided by 兴来大人 on 2026-12-28: anyone with Google may sign up, after the load
test. The limits hold for people and teams. Other tenants of the same server have none of them.

## Requirements

- R-001: A memory, a person's or a team's, holds up to `MEMORYOS_MEMORY_MAX_MB` (100). The size counts
  all text and the vectors, in every table. At the limit saving is refused with the code `memory_full`
  and what to do. Reading, recall, review, download and deleting still work.
  - AC-001: Given a full memory, when an agent saves a fact, page, insight or block, or an import adds
    rows, then it is refused and nothing is stored, while recall, export and deleting work, and after
    enough is deleted saving works again.
- R-002: `memoryos cloud import` compares the size of the local memory with what an account can
  hold before it sends anything, and says both numbers when it does not fit.
- R-003: A person sends up to `MEMORYOS_PERSON_RPS` (30) requests a second, over all their keys,
  computers and browsers together. More get 429 with when to try again.
  - AC-003: Given a person with two computers, when one spends the budget, then the other waits too, and
    another person does not.
- R-004: A person has up to `MEMORYOS_PERSON_PARALLEL` (4) requests that need a model running at once:
  recall, candidates and everything that saves. A further one waits up to 2 seconds for its turn, then
  gets 429.
- R-005: A person owns at most 5 teams.
- R-006: With `MEMORYOS_SIGNUP=open`, up to `MEMORYOS_SIGNUP_PER_DAY` (50) accounts are created in 24
  hours. Then sign-in says that new accounts are paused until later. Addresses in
  `MEMORYOS_SIGNUP_EMAILS` and people with an account are not affected.
  - AC-006: Given the cap is reached, when a new person signs in, then no account is created, and one
    from the list and an existing one still get in.
- R-007: Before signing in, a person reads what is stored, that the operator of the server can
  technically read it, and how to download and delete it.
- R-008: The account page and the team page show how much of the memory is used.
- R-009: Load on many small memories is measured with the numbers in `docs/loadtest-results.md`: what
  recall takes with 1, 8 and 32 clients, and how good it is against exact search.

## Out of scope

- Payment and bigger plans, a limit per person set by hand, limits shared by several server processes.
- Encrypting memory so that the operator cannot read it: search needs the text.
