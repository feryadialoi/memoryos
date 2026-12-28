# Accounts

A person signs in to a MemoryOS server with Google and gets a private memory. Decided by 兴来大人 on
2026-12-28: anyone with a Google account may have one, people have private memory, and teams come
after (`specs/teams.md`). A server without the settings of R-001 has no accounts and works as before.

A device is one computer connected with `memoryos login`. It holds two keys, as `memoryos setup`
creates: one for agents and one for the person's own review.

## Requirements

- R-001: Accounts are on when `MEMORYOS_PUBLIC_URL`, `MEMORYOS_GOOGLE_CLIENT_ID` and
  `MEMORYOS_GOOGLE_CLIENT_SECRET` are all set, and need Postgres. With some of them, with SQLite, or
  with a public URL that is neither https nor loopback, the server does not start and says why.
  - AC-001: Given none is set, when `/` or any account route is requested, then the answer is 404.
- R-002: Sign-in is the OpenID Connect code flow with state, nonce and PKCE. The browser holds only a
  random reference to them, usable once, for 10 minutes.
  - AC-002: Given a sign-in in progress, when the callback has another state, another browser, a used
    or expired reference, or an ID token with a wrong nonce, audience, signature or an expiry in the
    past, then no session is created and the page says that sign-in failed.
- R-003: A person is their Google `sub`. Email is display data. An unverified email is refused.
  - AC-003: Given a person whose Google email changed, when they sign in again, then they have the
    same account with the new email.
- R-004: `MEMORYOS_SIGNUP` is `closed` by default: only the addresses in `MEMORYOS_SIGNUP_EMAILS`
  get a new account. With `open` anyone does. People who have an account can always sign in.
  - AC-004: Given closed sign-up, when an address not in the list signs in, then no account is
    created and the page says that sign-up is closed.
- R-005: Each person has the tenant `u_<id>`, which nobody else can reach. Existing tenants and keys
  keep working.
  - AC-005: Given two people, when each reads through every route with the other's ids, then neither
    sees anything of the other.
- R-006: A session is a random token in an HttpOnly, SameSite cookie, Secure on https. The database
  holds its hash. It lasts 30 days, and ending it takes effect on the next request.
- R-007: `/api` and `/account` need the session and the header `X-MemoryOS-UI`, which another site
  cannot send. `/api` allows exactly what `memoryos ui` allows.
  - AC-007: Given a signed-in browser, when a request has no such header, or asks for an operation the
    local page cannot do, then it is refused.
- R-008: `memoryos login [url]` opens the browser, the person approves, and this computer's keys are
  written to `credentials.json`. The code that comes back works once, for 2 minutes, and only with the
  secret of the program that asked. The connection used before is kept.
  - AC-008: Given an approved code, when it is used twice, late, or with another secret, then no key
    is created.
- R-009: `memoryos logout` revokes this computer's keys and returns to the connection used before.
  When the server cannot be reached it changes nothing, unless `--force` is given.
- R-010: The account page lists sessions and devices with when each was last used, and can end each.
  "Sign out everywhere" ends all of them.
- R-011: A person can download everything in their memory as one file, with a line of JSON per row.
- R-012: Deleting the account removes the person, their keys, sessions and every row of their tenant,
  in one transaction, after they type their email.
  - AC-012: Given an account with every kind of row, when it is deleted, then no table holds a row of
    its tenant, and other tenants are unchanged.
- R-013: The role that serves memory (`memoryos_app`) cannot read the account tables.

## Out of scope

- Other login providers, OAuth for remote MCP clients, and sending email.
- Limits per address and per person: `specs/cloud-import.md` and `specs/cloud-limits.md`.
