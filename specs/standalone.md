# Standalone mode

MemoryOS on one computer, for the person who owns it, with nothing to sign in to. Decided by 兴来大人
on 2026-12-29. `memoryos standalone` starts the local server, points this computer's agents at it and
opens its page. `memoryos standalone --off` returns to the connection used before.

```mermaid
stateDiagram-v2
    [*] --> Standalone: setup --local, new install
    Cloud --> Standalone: memoryos standalone (login is kept)
    Standalone --> Cloud: memoryos standalone --off (no sign-in)
    Standalone --> Cloud: memoryos login (new login, the kept one is revoked)
    Cloud --> Local: memoryos logout (login is revoked)
    Local --> Standalone: memoryos standalone
    Standalone --> Local: standalone --off, when no login was kept
```

## Requirements

- R-001: With `MEMORYOS_STANDALONE=true` the server serves the page of `memoryos ui` at `/`, with no
  sign-in and no token, on the memory of the tenant `local`. Without it `/` answers 404 as before.
- R-002: Standalone mode is for this computer only. When `MEMORYOS_BIND` is not a loopback address, or
  accounts are configured, the server does not start and says why.
- R-003: Another website cannot use the page. A request must name this server in `Host`, which stops DNS
  rebinding, and `/api` needs the header `X-MemoryOS-UI`, which another site cannot send without a CORS
  preflight that is never approved.
  - AC-003: Given a request with another `Host`, or to `/api` without the header, then it gets 403.
- R-004: `/api` allows exactly what `memoryos ui` allows. `/v1` and `/mcp` still need a key, so an agent
  still cannot approve through MCP what it wrote.
- R-005: `memoryos standalone` works on a new computer, on a local install and on one that is logged in.
  It creates the settings and keys that are missing, and opens the page unless `--no-open` is given.
- R-006: Going standalone keeps the login of this computer, without revoking it, and `--off` returns to
  it without a sign-in. A failure on the way leaves the agents on the connection they had.
  - AC-006: Given a computer that is logged in, when it goes standalone and off again, then its keys are
    the ones it had, and `memoryos logout` still returns to the local server.
- R-007: `--off` also turns the page off, restarting the server only if it runs.
- R-008: A new `memoryos setup --local` install is standalone. An existing one keeps what it has.
- R-009: While a login is kept, `memoryos login` and `memoryos logout` revoke it, so no key is forgotten
  while it still works.
- R-010: A restart succeeds when a service manager, such as launchd, starts the server first.

## The page's request

```http
GET /api/scopes HTTP/1.1
Host: localhost:6366
X-MemoryOS-UI: page
```

## What this does not protect against

A program that runs on this computer can send that request, and so read and approve memories, also as
another user of the computer. Turn it off on a computer you share.

## Out of scope

- Syncing the local memory with an account. `memoryos cloud import` copies it, one way.
- "Open in editor" on this page: the server runs in the background and has no editor. `memoryos ui` and
  `memoryos page edit` have it.
