# Teams

People share a memory with others. Decided by 兴来大人 on 2026-12-28: private accounts, plus teams.

A team is the space `shared:team.<slug>`, for people and agents alike. Its memory is its own tenant,
`t_<id>`, so the database keeps teams apart as it keeps people apart. A person's key or browser
session reaches the person's own memory and the teams they are in, and the space named in a request
decides which.

## Requirements

- R-001: A signed-in person creates a team with a name and a slug, and becomes its owner. The slug is
  2 to 40 lowercase letters, digits and dashes, unique on the server, and never changes.
- R-002: Members read and save in `shared:team.<slug>` with the agents, commands and pages they
  already use. `spaces = ["team.<slug>"]` in a project's `.memoryos.toml` adds it to that project.
  - AC-002: Given a member and a fact approved in their team, when they recall with their own space
    and the team's, then one ranked list holds facts of both.
- R-003: Nobody else reaches a team's memory, and refusing does not tell whether the team exists. Only
  creating a team tells that its slug is taken. A search that names a team the person is not in answers
  the rest and lists that space in `scopes_skipped`.
  - AC-003: Given an outsider, a member of another team and a removed member, when each goes through
    every route and MCP tool with the team's space and ids, then they see and change nothing.
- R-004: Membership is read on every request, so removing someone takes effect on their next one, for
  their browsers and all their keys.
- R-005: What an agent saves to a team waits for review, as in every shared space. Only an owner or
  admin approves, rejects, ends or deletes there. A member sees neither the queue nor its size.
  - AC-005: Given a member's review key, when it approves, rejects, invalidates, deletes or writes a
    page with `approve` in the team, then it is refused.
- R-006: An owner can do everything. An admin invites, removes members and reviews. A member reads and
  saves. A team always has an owner: the last one cannot leave, step down or delete their account
  before passing the role on or deleting the team.
- R-007: An owner or admin makes an invite link for a role up to admin, and sends it themselves. It
  works once, for 7 days, can be withdrawn, and is shown once, because only its hash is stored. The
  person who opens it signs in, sees the team, their role and who invited them, and accepts.
  - AC-007: Given an invite, when it was used, withdrawn, is older than 7 days, or its team is gone,
    then opening it adds nobody and says that the link does not work.
- R-008: An owner deletes the team after typing its slug. Everything in it is deleted in one
  transaction. What members have in their own memory is unchanged.
- R-009: The web page lists teams beside a person's own spaces, shows members, roles and invites, and
  opens the team's memory and review like any space.
- R-010: A person is in at most 50 teams, and a team has at most 200 people and 50 open invites.
- R-011: Joining, leaving, role changes and invites are in the team's audit log.

## Out of scope

- Sending invites by email, moving or importing memory into a team, a download of a team's
  memory, teams inside teams.
- An invite does not open sign-up: with sign-up closed, a new person must also be on the list.
