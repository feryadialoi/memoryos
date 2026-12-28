# ADR 0010: Accounts are an optional layer in front of tenants

Status: accepted

MemoryOS isolates tenants and authorizes by API key. Accounts add who a person is, and nothing below
that changes: a person has one tenant, `u_<id>`, and a browser session acts as a key of that tenant
with a person's rights. The browser's `/api` therefore runs the same handlers as `/v1`, behind the
same list of allowed operations as `memoryos ui`, and one set of checks covers both.

Sign-in is ported from GateOS: the OpenID Connect code flow through the `openidconnect` crate, with
state, nonce and PKCE stored on the server, and sessions stored as hashes. Two rules differ. An
unverified email is refused, because closed sign-up decides by address. Email is not unique, because
the Google `sub` is the identity and an address can move to another person.

`memoryos login` gives a computer ordinary API keys, not a session, so hooks, MCP and the SDK need no
change and a device can be revoked alone.

Accounts live in their own crate and in Postgres only. SQLite serves one computer, where the person is
whoever owns the file. The serving role has no rights on the account tables, so a flaw in a memory
query cannot read sessions or addresses.

`openidconnect` brings in `rsa`, which has an open timing advisory (RUSTSEC-2023-0071) about private
keys. Here it only checks Google's signatures with public keys.
