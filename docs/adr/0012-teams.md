# ADR 0012: A team is a tenant of its own, picked by the space a request names

Status: accepted

People share a memory in teams. Each team is the tenant `t_<id>`, so the row-level security that keeps
people apart also keeps teams apart. Tagging rows of one shared tenant with a team would put that
separation into every query instead, where one forgotten filter shows a team to everybody.

Agents see a team as the space `shared:team.<slug>`. No tool or client changes, and a project file can
name it. The server reads the person's teams on every request and gives the same key one more view per
team, with the rights of the person's role there. An operation picks the view by the space or id it is
given, then checks and queries in that one tenant. Reading teams costs one indexed query a request, and
removing someone takes effect on their next request without touching their keys.

A recall over several memories searches each one apart, merges the results by their raw scores, and then
ranks and reranks once. The raw scores, cosine similarity and `ts_rank`, mean the same in every tenant.
Merging ranked lists instead would give a poor match in a small team the place of a good one.

In a person's memory `shared:team.*` always means a team, also one they are not in. Otherwise a wrong
name would save quietly into their own memory. A search leaves such a team out and says so in
`scopes_skipped`, because a project file names a team for everyone who works there. Every other request
is refused, in the same words whether or not the team exists.

What an agent saves to a team waits for an owner or admin, by the rule every shared space has. One
member's agent that was tricked must not reach the others.

Invites are links people send themselves, so the server needs no email service. The secret is after the
`#` of the address, which browsers do not send, so it reaches no log.
