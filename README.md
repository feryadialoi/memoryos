<div align="center">

# 🧠 MemoryOS

**Long-term memory for AI agents that stays current, traceable and hard to poison.**

![Status: pre-release](https://img.shields.io/badge/status-pre--release-orange)
![Rust 1.94+](https://img.shields.io/badge/rust-1.94%2B-b7410e?logo=rust)
![Postgres + pgvector](https://img.shields.io/badge/postgres-pgvector-336791?logo=postgresql&logoColor=white)
![SQLite + sqlite-vec](https://img.shields.io/badge/sqlite-sqlite--vec-003b57?logo=sqlite&logoColor=white)
![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue)

[Why MemoryOS](#-why-memoryos) · [Quickstart](#-quickstart) · [How it works](#-how-it-works) · [Reranker](#-reranker) · [Security](#-security) · [Agent hooks](#-agent-hooks) · [Roadmap](#-roadmap) · [Docs](#-documentation)

</div>

> [!NOTE]
> **Pre-release.** The server, REST API, MCP endpoint and Rust SDK run, and `memoryos setup` is tested
> end to end on macOS with Docker Desktop. It has not been run on Linux or Windows. No model has yet
> used these tools in a real agent session, so what an agent actually remembers is untested. The
> release targets below are goals, not results. Track the work in [`docs/PROGRESS.md`](docs/PROGRESS.md).

## ✨ Why MemoryOS

Most agent memory stops at "store text, search it later". Real memory also has to handle facts that
change and sources that lie.

| Capability | What you get |
|---|---|
| 👤 **Personal memory** | Facts scoped per user, reconciled so new information adds to, replaces or repeats what is known |
| 🕰️ **Memory over time** | A replaced fact is closed, not deleted, so you can ask what is true now or what was true then |
| ✍️ **Self-editing agents** | Size-limited, versioned blocks that agents edit through tools, with conflict detection |
| 📖 **Knowledge pages** | Agents write and read how-to and reference pages, such as runbooks. Pages are split into sections for recall, versioned, and reviewed before an agent's edit reaches a shared scope |
| 💡 **Insights** | Your agent writes what several facts mean together, from who someone is to how to work with them. Each insight cites its facts and goes stale the moment one of them changes |
| 🕸️ **Shared knowledge graph** | Every fact is also an edge between entities, shared across agents through scoped access |
| 🛡️ **Poisoning defense** | Low-trust content is quarantined, and every fact traces back to its source |
| 🔁 **One-call saving** | A repeated fact is matched on the server and counted as another source, and the response lists `related` facts, so the agent rarely needs a lookup before saving |
| 🔄 **Values that change** | Predicates such as `lives_in` or `has_nickname` hold one value at a time, so a new value replaces the old one without the agent asking ([`MEMORYOS_SINGLE_VALUED_PREDICATES`](docs/SPEC.md#10-configuration)) |
| ⏳ **Facts that expire** | A fact can carry `expires_at`, such as "on leave until Friday", and leaves recall after that date while staying in history |
| 🔐 **Secret redaction** | API keys, tokens and passwords in a commit are stored as `[redacted]`, and the response says when that happened |
| 🎯 **Reranked recall** | A local cross-encoder reorders the top results, in English and Chinese, with no API call |

## 🚀 Quickstart

One line on macOS (Apple silicon) or Linux (x86_64, arm64, glibc 2.38 or newer), with no Docker,
no Rust and no API key:

```bash
curl -fsSL https://raw.githubusercontent.com/feryadialoi/memoryos/main/install.sh | bash
```

It puts `memoryos` in `~/.local/bin` and runs `memoryos setup --local`: SQLite in
`~/.local/share/memoryos`, the server on `127.0.0.1:6366` with a reranker, two keys, and Claude
Code's hooks and MCP. In a terminal it asks once which [reranker](#-reranker) to use; Enter keeps the
default, `bge-reranker-base`. The first start downloads about 760 MB of models. After a reboot, the
`memoryos mcp` that Claude Code launches starts the server again. See your memory at
<http://localhost:6366>, with [nothing to sign in to](#on-one-computer-without-a-login).
`MEMORYOS_AGENT=opencode`, `pi`, `codex`, `agy` or `agentos` connects another agent, and
`MEMORYOS_INSTALL_RERANKER=<model or off>` picks the reranker without asking.

| | |
|---|---|
| Update to the latest release | `memoryos update` (migrates and restarts the server too) |
| Start, stop, restart the server | `memoryos start`, `memoryos stop`, `memoryos restart` |
| Remove it | `memoryos uninstall` removes every agent's hooks and MCP, the nightly reflect, the running server and the program, and keeps your memories. Add `--delete-data` to delete the database, keys, models and state too, or `--dry-run` to see what it would remove |
| Read and write knowledge pages | `memoryos page list`, `read`, `write` (markdown from a file or stdin), `edit` (opens your editor, such as `MEMORYOS_EDITOR="code --wait"`), `delete` |
| Keep knowledge in git | `memoryos page sync docs/knowledge --scope shared:team` writes changed `.md` files, `memoryos page pull` writes MemoryOS edits back. Commit `.memoryos-sync.json` with the pages |
| See what your agent learned | `memoryos insight list`, `read`, `retire`. See [Insights](#-insights) |
| Let your agent reflect every night | `memoryos reflect --schedule nightly`, and `--schedule off` to stop |
| See saves queued during an outage | `memoryos outbox`, and `memoryos outbox --flush` to send them now |

When the server cannot take an agent's `commit_facts` call (it is down, unreachable, or its database
or embedder fails), `memoryos mcp` keeps the call in `~/.local/state/memoryos/outbox` and tells the
agent it was queued. It sends the queue again, with the same idempotency key, after the server next
answers, so a call that did arrive is not saved twice. A call the server refuses, or one that fails on
the server 20 times, moves to `outbox/failed` and stays there for you to read.

### With Docker and Postgres

Needs Docker running, and nothing else: no API key, no `.env`, no provider account. The agent's own
model decides what to remember, and embeddings run locally in the container.

```bash
cargo install --path crates/server
cd your-project
memoryos setup --agent claude-code   # or: opencode, pi, codex, agy, agentos (with --global)
```

The first run builds the image, which takes several minutes, and downloads a 481 MB embedding model,
about 2.5 minutes on a fast connection and much longer on a slow one. The server is ready once that
model loads; a 279 MB reranking model then downloads in the background, and recall uses it from then
on. Later runs start in seconds and keep your data and keys.

The container's memory limit is `MEMORYOS_MEM_LIMIT` (default `2560m`), so Docker needs room for that
next to Postgres. What each reranker needs is in [Reranker](#-reranker); `MEMORYOS_RERANKER=off`
fits in `1536m`. Both settings are in [SPEC section 10](docs/SPEC.md#10-configuration).

`setup` starts Postgres and the server through Compose, creates two keys, and connects the agent over
`memoryos mcp`, a local stdio proxy. Agent configuration holds no key and no reference to one.

The checkout's Makefile has one set of commands for each way of running it on macOS. Run `make` to
list them.

| | Docker | Local (Homebrew Postgres on localhost:6432, no Docker) |
|---|---|---|
| Once per machine | `make docker-setup` | `make local-setup`, then `make local-import` to copy a Docker install's data and keys |
| Start, also after a reboot | Docker restarts it | `make local-start` |
| After pulling new code | `make docker-upgrade` | `make local-upgrade` |

To move a Docker install to local with its data, run this with Docker running:

```bash
make local-setup local-import local-start
```

It copies every fact, episode, entity, API key and audit event, prints how many facts it copied, and
starts the local server on the same address, so hooks, MCP and `credentials.json` keep working
unchanged. The Docker containers are stopped and their volumes kept as they were at the move;
nothing saved after it goes back to Docker.

The local server reads its settings from `~/.config/memoryos/server.env`. To choose the reranking
model, see [Reranker](#-reranker).

| | |
|---|---|
| 📁 **Where things live** | `~/.config/memoryos`: `credentials.json` (mode 0600), the database and the generated password |
| 🔑 **Agent key** | Used by hooks and MCP. Scopes `agent:*`, `user:*`, `shared:*`, not an admin |
| 🛡️ **Admin key** | Used only by `memoryos quarantine` |
| 🎯 **Scope** | The current project by default, or `--global` for every agent except Pi |
| 🧹 **Removing it** | `memoryos setup --uninstall` keeps your data. Add `--delete-data` to erase it |

> [!WARNING]
> Both keys are in one file your user account can read. This stops an injected agent approving its own
> facts through MCP, but an agent with shell access can read that file or run `memoryos quarantine`.

Review what agents wrote outside their own scope:

```bash
memoryos quarantine list --scope user:alice
memoryos quarantine approve <fact-id>
```

Backups, upgrades and incidents are in the [runbook](docs/runbook.md).

### SQLite embedded backend

`memoryos setup` remains PostgreSQL-based. For a local SQLite database without a PostgreSQL server:

```bash
mkdir -p data
export MEMORYOS_STORE=sqlite
export DATABASE_URL="sqlite://$PWD/data/memoryos.db"
cargo run --package memoryos-server -- migrate
cargo run --package memoryos-server -- serve
```

Or use the isolated Compose stack, which persists the database in the `sqlite-data` volume:

```bash
docker compose -f deploy/docker-compose.sqlite.yml up -d --build
```

SQLite uses one writer connection, FTS5 and exact sqlite-vec cosine scans. It is intended for a
single server process, not a multi-instance or HNSW-scale deployment.

### On one computer, without a login

```bash
memoryos standalone          # starts the local server, connects your agents to it, opens its page
memoryos standalone --off    # back to the connection used before, without signing in again
```

The page is at <http://localhost:6366>. New installs of the one-line installer start this way. If this
computer was logged in to a server, that login is kept for `--off`. The two memories stay separate:
what is saved in one does not appear in the other, and `memoryos cloud import` copies the local one to
an account, one way.

> [!WARNING]
> Any program on this computer can use that page's address to read your memory and approve facts, also
> one of another user. Use `--off` on a computer you share. Other computers and websites cannot reach it.

### One memory on every computer

A MemoryOS server can have accounts: people sign in with Google, and each gets a private memory. To
connect a computer to such a server:

```bash
memoryos login https://memory.example                    # opens the browser; you approve there
memoryos login https://memory.example --agent codex      # also adds the hooks and MCP to an agent
memoryos logout                                          # returns to the connection used before
```

Without an address, `memoryos login` uses `https://memoryos.feryadi.dev`. Open the server's address in
a browser to see your memory, the computers and browsers that are connected, a download of everything,
and a way to delete the account. Already have a memory on this computer? `memoryos cloud import` copies it
into your account with its whole history. Setting up such a server is in the [runbook](docs/runbook.md#accounts).

### Share a memory with a team

On a server with accounts, "New team" in the browser makes a memory that several people and their agents
share. Invite people with a link, then name the team in a project's `.memoryos.toml`:

```toml
spaces = ["team.praja"]
```

Agents in that project now also read the team's memory, and save to it as `shared:team.praja`. What an
agent saves there waits until an owner or admin approves it. Everyone's own memory stays private.

### With a Claude Agent SDK harness

A custom harness built on the Claude Agent SDK runs the same engine as Claude Code, so it uses
MemoryOS's Claude Code hooks and MCP server unchanged. There is no separate agent to install.

1. Install MemoryOS. The one-line installer above sets up Claude Code's hooks and MCP in
   `~/.claude` (user settings). To keep them in one project instead, run this in the project:

   ```bash
   memoryos hook install --agent claude-code --project
   ```

2. Tell the SDK to read those settings. It reads no `settings.json` or `.mcp.json` unless asked:

   ```ts
   import { query } from "@anthropic-ai/claude-agent-sdk";

   for await (const message of query({
     prompt,
     options: {
       cwd: projectDir,
       settingSources: ["project"],  // ["user"] after the one-line installer
     },
   })) {
     // ...
   }
   ```

   ```python
   from claude_agent_sdk import ClaudeAgentOptions, query

   options = ClaudeAgentOptions(cwd=project_dir, setting_sources=["project"])  # ["user"] after the installer
   ```

3. Keep sessions persisted (do not set `persistSession: false`). The session-end hook reads the
   transcript file to keep unsaved prompts.

To check it, start a session with `includeHookEvents: true`. You should see a `hook_response` for
`SessionStart` carrying a `<memoryos-memories>` block, and `memoryos` listed as `connected` in the
`init` message's `mcp_servers`. With `["user"]`, the harness also loads your other user hooks,
plugins and MCP servers.

## 👀 See your memory

```bash
memoryos ui
```

This opens a page in your browser showing what is remembered. It needs no extra install, and it keeps
running until you press Ctrl+C.

![Every fact is a point of light, gathered around the thing it is about](docs/images/ui-sky.png)

Every fact is a point of light. A brighter one is newer, a gray one was replaced. The same points
take three forms:

| Form | What it shows |
|---|---|
| **By thing** | A cluster per person or thing, with lines between those that share facts. Drag a cluster to where you want it |
| **By time** | When each fact became true, from left to right |
| **By link** | All things in a ring, with lines across it |

Click a cluster, a line or a point to read its facts, with their history and source. What you open
comes in windows you can move, resize and put side by side: all facts, knowledge pages, insights,
review and more. **Play history** shows the memory growing, and the slider shows it as it was on a day.
Ask a question in the box at the bottom to get the facts your agent would get.

Keys: `/` asks, `1` to `3` change the form, `+` and `-` zoom, `Esc` closes the window in front. **View**
has the colors, what to show, and a switch for less movement.

![A thing and one of its facts, side by side](docs/images/ui-windows.png)

![An edit to a page, waiting for review](docs/images/ui-review.png)

In a terminal, or over SSH with no browser, run `memoryos tui` instead. It has the Facts, Review, Ask,
Timeline and Map views. Keys: `1` to `5` switch views, `[` and `]` switch scope, `Enter` opens
a fact, `/` filters or asks, `a` and `r` approve or reject in Review, and `q` quits. On the Map, the
arrow keys hop between people and things, `+` and `-` zoom, `0` fits the whole map, `/` finds a name,
and `Enter` lists the selected one's facts. It makes only the
requests the page can make, so it can read and review but never delete or write facts.

Facts saved before the map used mentions have no such links yet. After an update, back up the database
and run `memoryos graph repair --dry-run` to see what would change, then `memoryos graph repair`. It
also merges things that were stored twice, such as one project saved as both `project` and `tool`.

### Is my agent using it?

```bash
memoryos stats            # last 14 days of Claude Code sessions; --days N, --json
```

It reads Claude Code's local transcripts and prints counts only, never their text: how often the
agent recalled and saved, how many sessions got memories from the hooks, and how much of the input was
read from the prompt cache.

The page is on your machine only. It never receives an API key: it calls a small local proxy that
forwards a fixed list of reads plus approve and reject, and it cannot purge, retract or write facts.
After upgrading from an older install, update the server with `make docker-upgrade` or `make local-upgrade`.

## 💡 Insights

Facts say what happened. An insight says what several facts mean together. Your agent writes it,
with its own model, from facts it recalled. MemoryOS never runs a model: it checks each insight,
keeps it linked to its evidence, and takes it out of use when that evidence changes.

| Level | Answers | Example |
|---|---|---|
| `context` | Who or what this is | "Ada is a backend engineer on payment systems." |
| `understanding` | What it means | "Ada values operational simplicity over clever abstractions." |
| `guidance` | What to do about it | "Before proposing a new abstraction, cover failure modes." |

- **Evidence.** An insight cites 2 to 50 current facts, or insights of a lower level, all in its own
  scope. `memoryos insight read` shows them as they are now, and the insights it replaced.
- **Staleness.** When a cited fact is replaced, retracted, expires or is purged, the insight turns
  stale in the same write, and so does every insight built on it, up to guidance. A stale insight
  is never shown to the agent until it confirms it with current facts, rewrites it, or retires it.
- **Trust.** An insight is never trusted more than its weakest source. Insights in `user:` or
  `shared:` scopes, guidance included, wait for review as facts do.
- **Use.** Recall returns the best matching active insights as a separate list (`insight_limit`,
  default 3). Session start prints guidance first, labelled as learned from memory, which you and
  `CLAUDE.md` override.

Reflecting is how insights get written, and it runs through your agent:

- The stop hook asks for a reflect instead of the save reminder when there is a backlog: 3 or more
  stale insights, or subjects with at least 3 facts no insight cites yet
  (`MEMORYOS_REFLECT_BACKLOG` and `MEMORYOS_REFLECT_MIN_FACTS` change the two numbers).
- `memoryos reflect --schedule nightly` installs an opt-in job that runs your agent's CLI at 02:00 to
  work through the backlog, and `--schedule off` removes it. It uses your agent's usage, which is
  why it is off by default. `memoryos reflect` prints the current batch.
- `memoryos ui` has an Insights view: insights by level with their sources and history, what changed
  for the stale ones, and approve or reject for the held ones.

The MCP tools are `reflect_batch`, `insight_write`, `insight_read`, `insight_confirm`,
`insight_retire` and `reflect_decline`. Design: [`docs/memory-into-knowledge-design.md`](docs/memory-into-knowledge-design.md).

## 🔍 Example

This uses the Rust SDK. The user says *"I moved to Bandung"* after previously living in Jakarta, and the
agent's own model decides that this is a fact to save:

```rust
let mem = MemoryOs::connect(url, api_key).await?;
let user = Scope::user("u_123");

let fact = CommitFact::new("Ada moved to Bandung", EntityRef::new("Ada", "person"), "lives_in");
mem.commit(&Commit::new(user.clone(), "chat", "I moved to Bandung", vec![fact])).await?;

// Current answer: Bandung
let now = mem.recall(user.clone(), "where does the user live?").await?;

// Answer as of January 2025: Jakarta
let then = mem.recall(user, "where does the user live?")
    .as_of(date(2025, 1, 1))
    .await?;
```

## ⚙️ How it works

```mermaid
flowchart TD
    A[Agents and apps] -->|REST or MCP| S[memoryos-server<br/>auth, scopes, limits, telemetry]
    S -->|commit| G[Trust gate]
    S -->|read| R[Hybrid retrieval<br/>vector + text + graph,<br/>then a local reranker]
    G --> DB[(Postgres + pgvector<br/>or SQLite + sqlite-vec)]
    R --> DB
```

Everything reads from **one data model**, so text search, vector search and the graph cannot
disagree:

- **Episodes:** immutable raw input, the source of everything else.
- **Entities:** the people, places and things that facts connect.
- **Facts:** statements with two timelines, when they were true and when we learned them.
- **Blocks:** versioned working notes that an agent edits directly.
- **Pages:** versioned markdown knowledge, such as runbooks, searched by section.
- **Insights:** what facts mean together, written by the agent, citing those facts.

## 🎯 Reranker

Recall first finds candidate facts with vector, text and graph search and fuses the three lists. A
reranker then reads each candidate together with the question and puts the one that actually answers
it first. It is a small cross-encoder model that runs on the CPU inside the server, with no API call
and no key.

```mermaid
flowchart LR
    Q[Question] --> F[Vector + text + graph,<br/>fused]
    F -->|top min of limit x 2 and MEMORYOS_RERANK_TOP| X[Reranker<br/>question, fact pairs]
    X --> O[Reordered facts]
    F -.->|off, loading, busy or over 2 s| O
```

- It reorders only the first `min(limit * 2, MEMORYOS_RERANK_TOP)` facts (10 by default). Facts past
  that keep their fused order behind them.
- Page sections get a second, separate call, so long sections never slow the facts' call.
- It never blocks recall. While the model loads, when it is off or fails, when it waits more than
  1.5 s for its turn, or when a call takes over 2 s, recall returns the fused order instead.
- It never stops the server from starting: the model loads after the embedder, in the background.

### Supported models

Each model is the int8 ONNX export, pinned to one Hugging Face revision, so every machine downloads
the same files. Only these names are accepted; no setting takes a URL.

| Model | Download | Languages | Bench (15 questions) | Median | Server memory (peak) |
|---|---|---|---|---|---|
| `bge-reranker-base` (default) | 279 MB | English, Chinese | 15/15 | 48 ms | 1328 MB (1806 MB) |
| `bge-reranker-v2-m3` | 571 MB | multilingual | 15/15 | 146 ms | 1662 MB (2668 MB) |
| `jina-reranker-v1-turbo-en` | 38 MB | English | 13/15 | 12 ms | 938 MB (1314 MB) |
| `ms-marco-minilm-l6` | 23 MB | English | 12/15 | 10 ms | 882 MB (1307 MB) |
| `laya-multilingual` (experimental) | 873 MB | multilingual | 11/15 | 687 ms | 5539 MB (6955 MB) |
| `off` | | | | | 828 MB (1307 MB) |

Measured on an Apple M1 Pro (10 cores) on 2026-12-07: the bench with `memoryos reranker bench`, and
memory as the whole server's physical footprint after start and three recalls, on an empty SQLite
database. The embedding model and ONNX Runtime alone take the 828 MB of `off`. Speed and score depend
on the machine, so run the bench on yours before choosing. The bench mixes English and Chinese
questions: the two English-only models miss the Chinese ones.

`laya-multilingual` is [Laya](https://huggingface.co/convaiinnovations/laya-multilingual), a
decision model rather than a reranker, in a
[community ONNX export](https://huggingface.co/techtheist/laya-onnx). MemoryOS asks it, for each
fact, whether the text answers the question, and ranks by how much it prefers yes. Its authors
publish no reranking results, and here it ranks worse than every cross-encoder, needs about four
times the memory of the default, takes 15 s to load, and its slowest bench call (2.4 s) passes
recall's 2 s limit, where recall keeps the fused order. Use it only to experiment: the installer does
not offer it, so choose it with `memoryos reranker use laya-multilingual`.

Which one to pick:

| Situation | Model |
|---|---|
| English and Chinese, most machines | `bge-reranker-base`, the default |
| Many languages, memory to spare | `bge-reranker-v2-m3`. Its load peaks past 2.5 GB |
| English only, a small VPS | `jina-reranker-v1-turbo-en` |
| Tightest memory | `ms-marco-minilm-l6`, or `off` |

### Install and switch

The model downloads on first use into the model cache (`MEMORYOS_MODEL_CACHE`, by default
`memoryos/models` in the user cache directory, such as `~/Library/Caches` on macOS). There is nothing
to install by hand: choosing a model downloads it.

At install time, the one-line installer asks in a terminal, or takes the choice without asking:

```bash
curl -fsSL https://raw.githubusercontent.com/feryadialoi/memoryos/main/install.sh \
  | MEMORYOS_INSTALL_RERANKER=jina-reranker-v1-turbo-en bash
memoryos setup --local --agent claude-code --reranker off   # the same through setup
```

Later, on a local install (the one-line installer or `setup --local`):

```bash
memoryos reranker list                     # the models this version accepts, with size and languages
memoryos reranker bench                    # score and speed of every model on this machine
memoryos reranker bench bge-reranker-base  # or only the ones you name
memoryos reranker use bge-reranker-base    # saves to server.env and restarts the server
memoryos reranker status                   # the saved settings, and the model the running server uses
memoryos reranker top 5                    # rerank fewer facts per recall, faster
memoryos reranker use off                  # turn it off; recall keeps the fused order
```

`use` and `top` take `--no-restart` to only save the setting. `bench` downloads models that are not
cached yet and loads one at a time, so it never holds two in memory.

On a Docker install, pass the setting to Compose (not run live; the Compose file reads these three
variables):

```bash
MEMORYOS_RERANK_MODEL=bge-reranker-base docker compose -p memoryos \
  -f ~/.config/memoryos/docker-compose.yml --env-file ~/.config/memoryos/.env up -d
```

Running `memoryos setup` again starts the stack without it, so set the variable again after that.

### Settings

| Variable | Default | Meaning |
|---|---|---|
| `MEMORYOS_RERANKER` | `local` | `local` or `off` |
| `MEMORYOS_RERANK_MODEL` | `bge-reranker-base` | One of the names above |
| `MEMORYOS_RERANK_TOP` | `10` | Most facts one recall reranks, as `min(limit * 2, this)`. Below 2 nothing is reranked |
| `MEMORYOS_MODEL_CACHE` | user cache directory | Where the embedder's and reranker's models are kept |

### Is it working?

- `memoryos reranker status` ends with the running server's model and state: `loading`, `ready`,
  `failed` or `off`. `/readyz` reports the same as `reranker`, without letting it change readiness.
- `/metrics` counts every call in `memoryos_rerank_total` by list (`facts`, `pages`) and outcome:
  `done`, `skipped` (busy past 1.5 s), `timed_out` (over 2 s) or `failed`. Many `skipped` or
  `timed_out` means the model is too slow for the load: pick a faster one or lower `top`.

The full recall order is in [SPEC section 7](docs/SPEC.md), and load measurements in
[eval results](docs/eval-results.md).

## 🛡️ Security

Research shows a poisoned memory survives across sessions, unlike ordinary prompt injection. So:

| Source | What happens to its facts |
|---|---|
| `external` content, such as web pages and documents | Quarantined until approved |
| `agent` writes to user or shared memory | Quarantined until approved |
| `agent` writes to its own scope | Active |
| Lower-trust statement contradicting higher-trust fact | Quarantined, and the original stays in place |
| `user` or `system` statements otherwise | Active |

- **Tenant isolation:** Postgres row-level security enforces it independently of query filters. The
  embedded SQLite backend uses explicit tenant predicates and tenant-aware foreign keys, covered by
  two-tenant integration tests; it does not claim RLS.
- **Purging:** removing one bad source deletes what was derived only from it and restores any fact
  it had replaced.
- **Audit trail:** approvals, rejections, retractions and purges are all recorded.

## 🪝 Agent hooks

The agent reads and saves memories through MCP tools: `recall`, `recall_candidates`, `commit_facts`,
`graph_neighbors`, `block_read`, `block_replace`, and for knowledge pages `page_read`, `page_write` and
`page_list`. `recall` also returns the best matching page sections. Hooks only load memories and
remind the agent to save, and they cannot bypass validation or quarantine. `memoryos setup` installs
them for you.

```mermaid
flowchart LR
    A[Session start] -->|hook: load memories| B[Each prompt]
    B -->|hook: related memories, save nudge| C[During work]
    C -->|recall_candidates, commit_facts| C
    C --> B
    C --> D[Before stop]
    D -->|hook: fallback reminder to save| E[Done]
    E -->|hook: keep unsaved prompts on disk| A
```

| Hook | What it does |
|---|---|
| `memoryos hook session-start` | Recalls with the folder name and with a fixed query about the user (name, nickname, preferences, how they work), merges the two, and prints the agent's memory blocks for each `agent:<id>` hook scope. Output stays under 9,000 characters. |
| `memoryos hook prompt` | Recalls up to 5 facts with the prompt as the query, and prints only those this session has not shown yet. Prompts under 3 words skip recall. When the prompt looks like the user stating a fact ("my ", "I'm", "call me", "we decided", "remember", ...), it adds one line asking the agent to save it now. Prints nothing when there is nothing new. |
| `memoryos hook stop` | A fallback: once every 20 turns per session, asks the agent to save what it learned. |
| `memoryos hook session-end`, `memoryos hook pre-compact` | When the part of the session since the last capture has no `commit_facts` call, keeps the user's typed prompts in a local file for the next session start, which shows them once. Needs no server and prints nothing. |

Facts and blocks are printed inside a `<memoryos-memories>` block labelled as data, with stored text
escaped so it cannot close the block. The fact ids already shown are kept per session in
`~/.local/state/memoryos/hook-turns`, reset at each session start; files idle for 7 days are removed.

When a session ends, or is about to be compacted, without saving anything, its typed prompts would
be lost. No model is called and nothing leaves the machine. Instead, the capture hooks read the
transcript (`transcript_path` from the host), keep only what the user typed (not tool results, not
hook or system-reminder text, not `<memoryos-memories>` blocks), mask strings that look like secrets
(`sk-`, `ghp_`, `AKIA`, `mos_`, `xoxb-` keys, private key blocks, `password=...`, long hex or base64
runs) as `[redacted]`, and write the newest 4,000 characters to
`~/.local/state/memoryos/hook-turns/pending/<sha256 of session id>.txt` with mode 0600. The next
session start prints them, oldest first and under 4,000 characters, in a separate
`<memoryos-unsaved>` data block after the memories, followed by one line asking the agent to save any
durable fact with `commit_facts` and otherwise ignore them. The model of that session decides what is
worth saving. A file is deleted once shown, and after 14 days if it never is.

`MEMORYOS_HOOK_SCOPES` (default `agent:coding-agent`) names the scopes the hooks recall from, and
`MEMORYOS_HOOK_STOP_EVERY` (default 20) the stop interval. `memoryos mcp` also uses the hook scopes as
defaults: when the model omits `scopes` in `recall`, `recall_candidates` or `graph_neighbors`, or `scope`
in `commit_facts`, the proxy fills in every hook scope, or the first one for `commit_facts`. Its
`tools/list` marks those fields optional and names the defaults. A value the model sends is never
changed.

A project picks the shared knowledge its agents read with a `.memoryos.toml` at its root:

```toml
spaces = ["ops"]   # same as "shared:ops"
```

The hooks and `memoryos mcp` add those spaces after the hook scopes when the agent works anywhere
under that folder. Only `shared:` spaces count. Without the file, agents read only the hook scopes,
so one project's runbooks never fill another project's context.

Without hooks, memory still works, but saving depends on the agent choosing to do it. A hook may
not run if the agent crashes or is killed, so agents should also save during work.

<details>
<summary><b>Claude Code setup</b></summary>

`.claude/settings.json`:

```json
{
  "hooks": {
    "SessionStart": [
      {
        "matcher": "startup|resume|clear|compact",
        "hooks": [{ "type": "command", "command": "memoryos hook session-start" }]
      }
    ],
    "UserPromptSubmit": [
      {
        "hooks": [{ "type": "command", "command": "memoryos hook prompt" }]
      }
    ],
    "Stop": [
      {
        "hooks": [{ "type": "command", "command": "memoryos hook stop" }]
      }
    ],
    "SessionEnd": [
      {
        "hooks": [{ "type": "command", "command": "memoryos hook session-end" }]
      }
    ],
    "PreCompact": [
      {
        "hooks": [{ "type": "command", "command": "memoryos hook pre-compact" }]
      }
    ]
  }
}
```

When a save is due, `memoryos hook stop` prints:

```json
{
  "decision": "block",
  "reason": "Before stopping, call commit_facts for durable facts learned in this session. If you worked out a procedure or found a knowledge page wrong, save or fix it with page_write. If there is nothing to save, stop."
}
```

`Stop` fires at the end of every turn, so the command limits itself to once every 20 turns per
session. The prompt hook's nudge is the main save prompt; this is the fallback. `SessionEnd` cannot
ask the agent to save, because it has no decision control. It only keeps the unsaved prompts for the
next session.

</details>

<details>
<summary><b>Install as a Claude Code plugin</b></summary>

`integrations/claude-code` packages the same hooks, the `memoryos` MCP server and a short skill on
when to recall and what to save, as one Claude Code plugin. The repository root is its marketplace.
The `memoryos` binary must still be on `PATH`, and the server running (`memoryos setup` does both).

```text
/plugin marketplace add /path/to/memoryos
/plugin install memoryos@memoryos
```

The plugin replaces the settings edits that `memoryos setup --agent claude-code` makes. Use one or
the other: with both, every hook runs twice. To switch to the plugin, run
`memoryos hook uninstall --agent claude-code` (add `--global` if you installed globally) first. As a
plugin, the MCP tools are named `mcp__plugin_memoryos_memoryos__*` instead of `mcp__memoryos__*`.

</details>

<details>
<summary><b>OpenCode setup</b></summary>

`.opencode/plugins/memoryos.ts` and an `mcp.memoryos` entry in `opencode.json`. The plugin runs the same
`memoryos hook` commands as Claude Code: recalled memories go into compaction; each user message gets
the facts `hook prompt` recalls for it, and its save nudge, for the length of that turn; and when a turn
ends, `hook stop` counts it and every `MEMORYOS_HOOK_STOP_EVERY` turns sends the save reminder back so the
agent continues. Run `memoryos setup --agent opencode` again to replace an older plugin.

</details>

<details>
<summary><b>Pi setup</b></summary>

`.pi/mcp.json` in the project, plus a short block in `AGENTS.md` that says when to recall and save. Pi
has no hooks here. Pi reads the project file only in a trusted project, so run `/trust` in Pi once.
Project scope only: `setup` does not touch `~/.pi/agent/mcp.json`.

</details>

<details>
<summary><b>Codex setup</b></summary>

`.codex/hooks.json` and an `[mcp_servers.memoryos]` table in `.codex/config.toml`, or with `--global` the
same files in `$CODEX_HOME` (default `~/.codex`). Codex reads Claude Code's hook format, so it gets all
five hooks, run as `memoryos hook <event> --agent codex` so that capture reads Codex's rollout
transcript. Only the memoryos table of `config.toml` is edited, and comments stay. Codex runs a new
hook only after you trust it, so open `/hooks` in Codex once after setup. It reads a project's `.codex`
folder only when the project's trust is saved in `~/.codex/config.toml` (Codex asks the first time you
open the folder); a `-c projects...` override for one run is not enough.

</details>

<details>
<summary><b>agy (Antigravity CLI) setup</b></summary>

A `memoryos` group in `.agents/hooks.json` and an entry in `.agents/mcp_config.json`, or with `--global`
the same files in `~/.gemini/config`. agy has no prompt, session end or pre-compact event, and it reads
JSON from hooks, so `--agent agy` rewrites the hook's input and output:

| agy event | Runs | Difference |
|---|---|---|
| SessionStart | `hook session-start` | Text is sent as an `injectSteps` system message |
| PreInvocation | `hook prompt` | Runs before every model call, so it recalls only when the user's input is new |
| Stop | `hook stop`, then capture | Only when `fullyIdle`. Capture runs at the end of each turn, not of the session, so a turn without a save keeps its prompts even when a later turn saves. A stop with `executionNum` above 0 counts as already continued, because agy 1.5.18 sends `continuationActive` false even then |

</details>

<details>
<summary><b>AgentOS setup</b></summary>

`memoryos setup --agent agentos --global` writes `~/.config/agentos/extensions/memoryos.jsonc` and adds
two hooks to `~/.config/agentos/agentos.jsonc`, where your comments stay. With `AGENTOS_USER_CONFIG`
set, it uses that file and the `extensions` folder beside it. AgentOS takes neither from a project, so
there is no project setup.

| Moment | What runs |
|---|---|
| A session opens | `memoryos hook session-start` |
| You send a message | The extension calls `recall`, shown as a row in the chat |
| A turn ends | `memoryos hook stop`, with the save reminder every `MEMORYOS_HOOK_STOP_EVERY` turns |

AgentOS gives hooks no transcript and has no pre-compact event, so prompts of a session that saved
nothing are not kept for the next one. `agentos serve` runs no hooks and loads no extensions.
`memoryos reflect --run --agent agentos` runs in a workspace of its own that allows only the insight
tools and `recall`. AgentOS refuses to start there when your own file has a `permissions` section, since
the two differ.

</details>

<details>
<summary><b>Agent configuration only</b></summary>

For a server you already run. Set `MEMORYOS_URL` and `MEMORYOS_API_KEY`, which override the stored
credentials for every command:

```bash
memoryos hook install --agent claude-code   # or: opencode, pi, codex, agy, agentos (with --global)
memoryos hook uninstall --agent claude-code
```

</details>

The `memoryos hook` commands never fail the host: on an error they log to stderr and exit 0.

| Agent | Checked against the real program, with no model turn |
|---|---|
| OpenCode 2.2.5 | The plugin loads, and MCP connects through `memoryos mcp` with 6 tools. In an `opencode run` turn, the prompt hook added recalled memories, and at the end of the turn the save reminder made the agent continue once and then stop |
| Pi 1.4.0 | `pi mcp list` connects through `memoryos mcp` with 6 tools, in a trusted project |
| Codex 0.172.0 | In a trusted project, a `codex exec` turn saw the session-start memories, Stop counted the turn, and SessionEnd kept the typed prompt from the rollout. `codex exec` with the reflect job's approval override called `recall` without asking |
| agy 1.5.18 | A `agy -p` turn saw the session-start memories, the workspace MCP server loaded all its tools, and the save reminder continued the turn once and then let it stop. `agy -p` with the reflect job's `--settings` called `recall` without asking |
| AgentOS 0.1.48 | An `agentos run` turn saw the session-start memories, the extension called `recall` for the message, and the save reminder continued the turn once and then let it stop. In the reflect job's workspace an insight tool ran without asking, and outside it the same call was denied |
| Claude Code | Not run. Only the written files and the proxy are tested |
| Claude Agent SDK 0.3.337 (TypeScript) | A `query()` with `settingSources: ["project"]` ran SessionStart, UserPromptSubmit and Stop, the model saw the session-start memories, MCP connected and `recall` answered, and SessionEnd kept the typed prompt. With `settingSources: []` none of them ran |

Untested: OpenCode, Pi and Claude Code models calling the tools, the OpenCode compaction hook firing,
Pi following its `AGENTS.md` block, Codex's PreCompact hook, and a real agy `commit_facts` call in
capture (its transcript form is checked against other servers' calls).

References:
[Claude Code hooks](https://code.claude.com/docs/en/hooks),
[Codex hooks](https://learn.chatgpt.com/docs/hooks),
[agy hooks](https://antigravity.google/docs/hooks),
[OpenCode plugins](https://opencode.ai/v2/docs/build/plugins/).

## 🗺️ Roadmap

- [x] **Wave 0:** specification, core contracts, database schema, API contract
- [x] **Wave 1:** Postgres store, embedding client, eval harness
- [x] **Wave 2:** ingest, hybrid retrieval
- [ ] **Wave 3:** server, MCP, SDK, deployment
- [ ] **Wave 4:** integration, load test, restore drill, independent review

### Release targets

These are goals, not measured results:

| Gate | Target |
|---|---|
| ⚡ Recall latency | p95 under 200 ms at 1M facts, excluding embedding |
| 🕰️ Staleness | At least 95% of replaced facts absent from current recall |
| 🛡️ Poisoning | 0 poisoned facts in recall without approval |
| 🔒 Isolation | 0 cross-tenant reads |

## 📚 Documentation

| Document | Contents |
|---|---|
| [`docs/runbook.md`](docs/runbook.md) | Install, upgrades, backup and restore, keys, monitoring, incidents |
| [`docs/vps-deployment.md`](docs/vps-deployment.md) | Running it privately on a VPS, deployed on every merge |
| [`docs/SPEC.md`](docs/SPEC.md) | Behavior and contracts |
| [`docs/comparison.md`](docs/comparison.md) | How MemoryOS differs from Mem0 and Graphiti |
| [`docs/PLAN.md`](docs/PLAN.md) | Development waves and ownership |
| [`docs/PROGRESS.md`](docs/PROGRESS.md) | Status, with proof for each task |
| [`docs/openapi.yaml`](docs/openapi.yaml) | REST API contract |
| [`docs/adr/`](docs/adr/) | Architecture decisions |

## 🧪 Development

Requires Rust 1.94+ and Docker for PostgreSQL integration tests. SQLite integration tests use local
temporary files and need no Docker. Do not use `cargo test --all-features`, which downloads the
embedding model. The test feature list is in [`scripts/check.sh`](scripts/check.sh).

```bash
scripts/check.sh        # format, clippy, and every test program, three at a time, as CI does
scripts/check.sh lint   # or only one of the two
scripts/check.sh test
cargo deny check
```

## 📄 License

Apache-2.0. The full text is in [`LICENSE`](LICENSE).
