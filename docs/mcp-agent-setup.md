# MCP Agent Setup

> For the full MCP tool and resource contract, see [MCP Contract](reference/mcp-contract.md).

Clio exposes an MCP (Model Context Protocol) server that gives AI coding agents persistent, structured memory across sessions. The server runs over stdio and provides tools for reading, writing, searching, and linking memories.

This section covers connection setup for supported AI agents, then explains
**how to actually use Clio** once connected — workflows, prompting patterns,
and practical examples.

**New to Clio?** Start with the [Getting Started Guide](getting-started.md) to install and initialise the database first.

---

### How it works

```text
┌──────────────┐    stdio (JSON-RPC)    ┌──────────┐    rusqlite    ┌───────────┐
│  AI Agent    │ ◄─────────────────────► │ clio-mcp │ ◄────────────► │ SQLite DB │
│ (Claude,     │                         │ (MCP     │               │ memory.db │
│  Codex, etc) │                         │  server) │               └───────────┘
└──────────────┘                         └──────────┘
```

The MCP server is a thin adapter over `clio-core`. Its tools map directly to the same functions the CLI uses. Memories stored by one agent are immediately available to every other agent and the CLI.

---

### One-command setup

Each command auto-installs Clio into the correct config file. No paths to copy, no JSON to paste.

```sh
clio setup claude-code   # → ~/.claude.json
clio setup claude-desktop # → ~/Library/Application Support/Claude/claude_desktop_config.json
clio setup codex         # → ~/.codex/config.toml
clio setup opencode      # → ~/.config/opencode/opencode.json
clio setup copilot       # → ~/.copilot/mcp-config.json
clio setup gemini        # → ~/.gemini/settings.json
clio setup kilo          # → ~/.kilocode/mcp.json
clio setup kimi          # → ~/.kimi/mcp.json
clio setup cursor        # → ~/.cursor/mcp.json
clio setup windsurf      # → ~/.windsurf/mcp.json
clio setup generic       # prints config snippet (no file write)
```

- Reads the existing config file, merges Clio in, writes it back
- Preserves all your other MCP servers
- Safe to run multiple times — detects if Clio is already configured
- Preview with `--dry-run` before writing
- Use `--json` to get a raw config snippet instead of auto-installing
- Use `--force` to replace an existing JSON Clio entry while preserving the
  rest of the client configuration

---

### Shared memory over SSH

To share one Clio database across computers, install `clio-mcp` on a remote
server and use the local CLI as an SSH bridge:

```sh
clio --db-path /remote/memory.db remote-mcp <ssh-alias> \
  --remote-binary /remote/clio-mcp
```

`--db-path` is the database path on the remote server. The bridge requires:

- `clio` installed on each client computer
- `clio-mcp` and the SQLite database on the remote server
- an SSH alias with non-interactive key authentication configured locally

The bridge uses `BatchMode=yes`, so password prompts are not supported. It also
sets `ServerAliveInterval=15`, `ServerAliveCountMax=3`, and
`ClearAllForwardings=yes` to detect dead connections and prevent inherited SSH
forwarding configuration. The database and MCP server remain private behind
SSH; neither needs a public network listener. Each client connection starts its
own remote `clio-mcp` process, which exits when the client disconnects; no
long-running server is required. A single newline-delimited request may be at
most 8 MiB — sized for the worst-case JSON-escaped encoding of the 1 MiB
payload limit plus framing; the bridge rejects a larger line instead of
buffering it without a bound.

For a headless Linux server, build without local embeddings from the repository
root so the project SQLite configuration is applied:

```sh
cargo build --locked --release --no-default-features -p clio-mcp
```

To retain local semantic search on a Linux host that supplies its own ONNX
Runtime library, use the dynamic feature:

```sh
cargo build --locked --release --no-default-features \
  --features local-embeddings-dynamic -p clio-mcp
```

At runtime, either set `ORT_DYLIB_PATH` to the library's absolute path or place
it beside the resolved executable as `libonnxruntime.so`. The dynamic loader
checks that executable directory independently of the process working
directory:

```sh
ORT_DYLIB_PATH=/absolute/path/to/libonnxruntime.so \
  CLIO_DB_PATH=/remote/memory.db /remote/clio-mcp
```

For the SSH bridge, make that variable available to non-interactive SSH
commands, place the library beside the remote executable, or point
`--remote-binary` at a wrapper that exports it before running `clio-mcp`. A
loader path configured by the operating system is also valid.

For the managed Atlas installation, use the
[Deployment Runbook](operations/deployment.md) instead of copying a manual
build. Its release script builds both Linux binaries with dynamic local
embeddings, packages the configured ONNX Runtime beside them, and exercises a
semantic-search probe before activation.

For Codex, add the bridge to `~/.codex/config.toml`:

```toml
[mcp_servers.clio]
command = "/path/to/clio"
args = ["--db-path", "/remote/memory.db", "remote-mcp", "atlas", "--remote-binary", "/remote/clio-mcp"]
```

For an MCP client that uses JSON configuration:

```json
{
  "mcpServers": {
    "clio": {
      "command": "/path/to/clio",
      "args": [
        "--db-path",
        "/remote/memory.db",
        "remote-mcp",
        "atlas",
        "--remote-binary",
        "/remote/clio-mcp"
      ]
    }
  }
}
```

Replace `atlas` and the three paths with values for your computers and server.
The bridge uses each tool call's `cwd` to detect the namespace locally, then
forwards the request without that client path. Explicit namespaces and
`global: true` still take precedence, and scoped recall still searches the
project namespace before filling from `global`.

To make Atlas the default for all supported adapters on a client computer,
persist the route once:

```sh
clio settings use-remote \
  --host atlas \
  --remote-db-path /home/ubuntu/.local/share/clio/memory.db \
  --mcp-binary /home/ubuntu/.local/bin/clio-mcp \
  --cli-binary /home/ubuntu/.local/bin/clio \
  --bridge-command /absolute/local/path/to/clio
```

Normal data commands then execute through the remote CLI, so session hooks that
invoke `clio` use Atlas too. `clio setup <client>` generates the matching SSH
bridge configuration, and Tauri reads the same route when opened from Finder.
Use `clio --local ...` only for deliberate local maintenance. The daemon cannot
use the SSH bridge and should remain disabled on shared-memory clients.

#### Current capability boundary

| Capability | Remote bridge status |
|---|---|
| MCP reads, writes, recall, archive, links, stats, inbox and context | Shared through the remote database |
| Project namespace detection | Runs locally, then sends the detected namespace to the remote MCP server |
| Keyword recall | Works without an embedding provider |
| Semantic search and auto-embedding | Requires an embedding provider configured on the remote server |
| LLM capture | Requires capture credentials and settings on the remote server |
| Tauri desktop memory, archive, link, namespace, statistics and semantic-search workflows | Can use the same SSH/MCP bridge when remote mode is configured |
| Tauri bulk operations, import/export, maintenance, deduplication and namespace administration | Remain local only and are hidden in remote mode |
| Direct CLI commands and session hooks | Shared when `settings use-remote` is configured |
| Daemon | Local only; keep disabled on shared-memory clients |
| Offline use and later synchronisation | Not implemented |

SQLite remains suitable for this topology because every database connection is
opened on the remote server; the database file is never mounted across the
network. PostgreSQL is therefore not required for multi-computer MCP access.
Changing database engines is not required for the current topology.

#### Tauri desktop remote mode

The desktop app reuses the bridge instead of mounting the remote SQLite file.
Configure the persistent route with `clio settings use-remote`; the app then
connects to Atlas when opened from Finder. Environment variables can still
override the persisted route for development:

```sh
CLIO_REMOTE_HOST=atlas \
CLIO_REMOTE_DB_PATH=/home/ubuntu/.local/share/clio/memory.db \
CLIO_REMOTE_BINARY=/home/ubuntu/.local/bin/clio-mcp \
CLIO_REMOTE_COMMAND=/Users/you/.cargo/bin/clio \
./dev.sh
```

`CLIO_REMOTE_DB_PATH` and `CLIO_REMOTE_BINARY` are required.
`CLIO_REMOTE_COMMAND` defaults to `clio`. Leave `CLIO_REMOTE_HOST` unset for
local mode. The app bar identifies the active backend and reports whether the
bridge is connected. A broken remote configuration is reported as disconnected;
the app does not silently open a local database. Restart the app to reconnect
after the bridge process or SSH connection exits. Connection setup times out
after 10 seconds; MCP operations have a 60-second timeout. Connection status is
the passive transport/service state, not an MCP health probe, so UI polling
cannot queue behind or cancel an in-flight operation. If a mutating operation
times out, its outcome is unknown, so check the memory before retrying. A
timed-out bridge is stopped. Desktop edits send partial patches guarded by the
record's last observed `updated_at` value.

#### Temporary bridge diagnostics

The bridge has privacy-safe diagnostics behind Rust's standard `RUST_LOG`
filter. To record the tool name and resolved namespace without logging memory
content, add this temporary environment entry to the MCP client configuration:

```toml
[mcp_servers.clio.env]
RUST_LOG = "clio_remote_mcp=debug"
```

Bridge and remote-server logs are written to stderr so stdout remains reserved
for MCP JSON-RPC. Remove the entry and restart the client to disable the extra
diagnostics.

---

### Connection: Claude Code

Add to `~/.claude.json` (not `~/.claude/settings.json`):

```json
{
  "mcpServers": {
    "clio": {
      "type": "stdio",
      "command": "/path/to/clio-mcp",
      "env": {
        "CLIO_DB_PATH": "/path/to/memory.db"
      }
    }
  }
}
```

Merge into the existing `mcpServers` object if you already have other servers configured. Restart Claude Code after adding.

Or run `clio setup claude-code` for the exact paths on your machine.

---

### Connection: OpenAI Codex CLI

Add to `~/.codex/config.toml` (global) or `.codex/config.toml` (project-scoped):

```toml
[mcp_servers.clio]
command = "/path/to/clio-mcp"

[mcp_servers.clio.env]
CLIO_DB_PATH = "/path/to/memory.db"
```

Or use the CLI:

```sh
codex mcp add clio -- /path/to/clio-mcp
```

Run `clio setup generic --json` to get your exact paths, then substitute them into the config above.

Reference: [Codex MCP documentation](https://developers.openai.com/codex/mcp/)

---

### Connection: OpenCode

Add to `~/.config/opencode/opencode.json` (global) or `opencode.json` (project-scoped):

```json
{
  "mcp": {
    "clio": {
      "type": "local",
      "command": ["/path/to/clio-mcp"],
      "environment": {
        "CLIO_DB_PATH": "/path/to/memory.db"
      }
    }
  }
}
```

**Gotchas:** OpenCode uses `"type": "local"` (not `"stdio"`), `"command"` is an **array** (not a string), and environment variables go under `"environment"` (not `"env"`).

Or use the CLI:

```sh
opencode mcp add
```

and follow the interactive prompts.

Reference: [OpenCode MCP servers](https://opencode.ai/docs/mcp-servers/)

---

### Connection: Kilo Code

Edit the global `mcp_settings.json` (accessible from Kilo Code Settings) or create `.kilocode/mcp.json` in your project root:

```json
{
  "mcpServers": {
    "clio": {
      "command": "/path/to/clio-mcp",
      "args": [],
      "env": {
        "CLIO_DB_PATH": "/path/to/memory.db"
      },
      "alwaysAllow": [],
      "disabled": false
    }
  }
}
```

To auto-approve all Clio tools without prompting, add the tool names to `alwaysAllow`:

```json
"alwaysAllow": [
  "memory_remember", "memory_recall", "memory_get",
  "memory_recent", "memory_search", "memory_capture",
  "memory_link", "memory_get_links", "memory_suggest_links",
  "memory_archive", "memory_unarchive", "memory_namespaces",
  "memory_stats", "memory_activity"
]
```

Project-level config in `.kilocode/mcp.json` takes precedence over global settings and can be committed to version control.

Reference: [Kilo Code MCP documentation](https://kilo.ai/docs/automate/mcp/using-in-kilo-code)

---

### Connection: Cursor

Add to `~/.cursor/mcp.json`:

```json
{
  "mcpServers": {
    "clio": {
      "command": "/path/to/clio-mcp",
      "env": {
        "CLIO_DB_PATH": "/path/to/memory.db"
      }
    }
  }
}
```

Or run `clio setup cursor` for exact paths.

---

### Connection: Windsurf

Add to `~/.windsurf/mcp.json`:

```json
{
  "mcpServers": {
    "clio": {
      "command": "/path/to/clio-mcp",
      "env": {
        "CLIO_DB_PATH": "/path/to/memory.db"
      }
    }
  }
}
```

Or run `clio setup windsurf` for exact paths.

---

### Connection: Kimi Code CLI

Add to `~/.kimi/mcp.json`:

```json
{
  "mcpServers": {
    "clio": {
      "command": "/path/to/clio-mcp",
      "args": [],
      "env": {
        "CLIO_DB_PATH": "/path/to/memory.db"
      }
    }
  }
}
```

Or use the CLI:

```sh
kimi mcp add --transport stdio clio -- /path/to/clio-mcp
```

You can also pass a config file on launch:

```sh
kimi --mcp-config-file /path/to/mcp.json
```

Other useful commands:

```sh
kimi mcp list              # list configured servers
kimi mcp remove clio       # remove a server
```

Run `clio setup generic --json` to get your exact paths, then substitute them into the config above.

Reference: [Kimi Code CLI MCP documentation](https://moonshotai.github.io/kimi-cli/en/customization/mcp.html)

---

### Connection: GitHub Copilot CLI

Add to `~/.copilot/mcp-config.json`:

```json
{
  "mcpServers": {
    "clio": {
      "type": "stdio",
      "command": "/path/to/clio-mcp",
      "args": [],
      "env": {
        "CLIO_DB_PATH": "/path/to/memory.db"
      }
    }
  }
}
```

Or use the interactive command inside Copilot CLI:

```text
/mcp add
```

Then select **STDIO** as the transport type and enter the command path.

Other useful commands:

```sql
/mcp show          # list all configured servers
/mcp show clio     # view server details and available tools
/mcp edit clio     # edit configuration
/mcp delete clio   # remove server
```

**Note:** The `type` field accepts both `"local"` and `"stdio"`. Use `"stdio"` for compatibility with VS Code and other MCP clients. Only `PATH` is inherited automatically — all other environment variables must be set explicitly in `env`.

You can also pass a temporary config for a single session:

```sh
copilot --additional-mcp-config /path/to/extra-mcp.json
```

Reference: [Copilot CLI MCP documentation](https://docs.github.com/en/copilot/how-tos/copilot-cli/customize-copilot/add-mcp-servers)

---

### Connection: Gemini CLI

Add to `~/.gemini/settings.json` (global) or `.gemini/settings.json` (project-scoped):

```json
{
  "mcpServers": {
    "clio": {
      "command": "/path/to/clio-mcp",
      "args": [],
      "env": {
        "CLIO_DB_PATH": "/path/to/memory.db"
      }
    }
  }
}
```

Or use the CLI:

```sh
gemini mcp add clio /path/to/clio-mcp -e CLIO_DB_PATH=/path/to/memory.db
```

**Optional fields:**

| Field | Default | Description |
|---|---|---|
| `cwd` | — | Working directory for the server process |
| `timeout` | 600000 | Request timeout in milliseconds |
| `trust` | false | Bypass tool confirmation prompts |

To auto-approve all Clio tool calls without prompting:

```json
{
  "mcpServers": {
    "clio": {
      "command": "/path/to/clio-mcp",
      "env": {
        "CLIO_DB_PATH": "/path/to/memory.db"
      },
      "trust": true
    }
  }
}
```

**Environment variable expansion:** Gemini CLI supports `$VAR_NAME` and `${VAR_NAME}` syntax in env values, so you can reference existing environment variables:

```json
"env": {
  "CLIO_DB_PATH": "$HOME/Library/Application Support/clio/memory.db"
}
```

**Security note:** Gemini CLI redacts sensitive environment variables by default. Any variable your MCP server needs must be explicitly listed in `env`.

Reference: [Gemini CLI MCP documentation](https://google-gemini.github.io/gemini-cli/docs/tools/mcp-server.html)

---

### Connection: Any MCP-compatible client

Run `clio setup generic` to get a ready-to-paste JSON block with your exact binary and database paths. Adapt the format to match your client's configuration schema.

---

## MCP Tools Reference

Once connected, AI agents have access to Clio's MCP tools. Each read or list tool returns either Markdown or JSON where its contract exposes `response_format`. There are three values. `markdown` is the default and the one to read: cards of id, namespace, kind, creation date, title and a short excerpt. `compact` is for structured processing: the same fields as one-line JSON, at about the same size. `json` returns whole records and is several times larger; use it only when a program needs them (the desktop app does). To read one whole memory, call `memory_get`.

When the session or prompt hook supplies a numbered brief with a receipt,
use [memory_rate_suggestions](reference/mcp-contract.md#memory_rate_suggestions)
once before replying. Rate only items that helped or were clearly irrelevant.
Clients without the hook or tool can continue without a rating.

### A smaller tool list (`CLIO_MCP_TOOLS`)

Many clients load every tool definition into the model's context at the start of each session. Clio's full list is 32 tools. Set the environment variable `CLIO_MCP_TOOLS=core` on the `clio-mcp` process to offer only the twelve everyday tools.

`memory_recall`, `memory_search`, `memory_get`, `memory_remember`, `memory_update`, `memory_resume`, `memory_context`, `memory_action`, `memory_feedback`, `memory_rate_suggestions`, `memory_archive`, `memory_unarchive`

| Value | Tools offered |
|---|---|
| unset, empty or `full` | All 32 by default |
| `core` | The twelve above. The others are not listed, and calling one is an unknown-tool error |
| anything else | The server refuses to start and names the two valid values |

```json
{
  "mcpServers": {
    "clio": {
      "command": "/path/to/clio-mcp",
      "env": {
        "CLIO_DB_PATH": "/path/to/memory.db",
        "CLIO_MCP_TOOLS": "core"
      }
    }
  }
}
```

The core list leaves out housekeeping (statistics, namespaces, links, the capture inbox, hard delete, work reports). Use the CLI or the desktop app for those, or run a second server entry with the full list. The session hooks and the desktop app are unaffected: the hooks use the CLI, and the desktop app needs the full list, which is the default.

The SSH bridge forwards local `CLIO_MCP_TOOLS` after validating it as `core`, `full` or empty (full). Set it in the Mac client’s MCP environment; no remote wrapper is needed. Keep the desktop connection on the full profile because it calls administrative tools.

### Write tools

| Tool | Purpose | Key parameters |
|---|---|---|
| `memory_remember` | Store or upsert a memory. Returns the whole record; pass `response_format: "compact"` for a short receipt (`id`, `namespace`, `title`, `updated_at`) | `content` (required), `kind`, `title`, `summary`, `tags`, `namespace`, `cwd`, `importance`, `upsert`, `source`, `source_ref` |
| `memory_update` | Patch a known memory while rejecting stale edits; `compact` returns the same receipt | `memory_id`, `expected_updated_at`, changed fields |
| `memory_capture` | Classify text, then return a `Stored` or `Queued` outcome | `text` (required), `namespace`, `cwd` |
| `memory_session_checkpoint` | Distil one session delta with exact-once replay | `text`, `source`, `session_id`, `cursor`, `namespace`, `cwd` |
| `memory_link` | Create a typed directional link between two memories | `from_memory_id`, `to_memory_id`, `relationship` |
| `memory_archive` | Soft-archive a memory (reversible) | `memory_id` |
| `memory_unarchive` | Restore an archived memory | `memory_id` |
| `memory_delete` | Permanently delete a memory | `memory_id` |
| `memory_move` | Move a memory to another namespace | `memory_id`, `namespace` |
| `memory_inbox` | List, approve, reject, or edit queued captures | `action`, `review_id` for mutations |
| `memory_action` | Manage follow-up attention and its audit history | `action`, `id`/`memory_id`, action-specific fields, `cwd` |
| `memory_cache_clear` | Clear this process's namespace-list cache | — |

### Read tools

| Tool | Purpose | Key parameters |
|---|---|---|
| `memory_recall` | Full-text search (keyword matching via FTS5). Every word must match; a multi-word query that matches nothing is retried on any key word, and the reply says so | `query`, `namespace`, `cwd`, `kind`, `tags`, `match_all_tags`, `include_archived`, `limit`, `offset` |
| `memory_search` | Semantic search (cosine similarity over embeddings) | `query` (required), `namespace`, `cwd`, `include_archived`, `limit` |
| `memory_get` | Fetch one memory by ID | `memory_id` |
| `memory_recent` | Deprecated compatibility listing; prefer no-query `memory_recall` | `namespace`, `limit` |
| `memory_get_links` | Get outgoing, incoming, or both edge directions | `memory_id`, `direction` |
| `memory_suggest_links` | Find semantically similar but unlinked memories | `memory_id`, `threshold`, `limit` |
| `memory_namespaces` | List all namespaces in the database | — |
| `memory_stats` | Aggregate statistics (counts, breakdowns, coverage) | `namespace` |
| `memory_activity` | Recent activity feed (creates, updates, archives) | `namespace`, `limit` |
| `memory_context` | Assemble a preset-scoped context brief | `namespace`, `cwd`, `preset`, `query` |
| `memory_resume` | Assemble evidence-backed pickup context. It does not count as use for ranking; with `session_id` it records what it showed, to suppress repeats | `namespace`, `cwd`, `query`, `session_id` |

Individual-memory, recall, recent and embedding reads go directly to SQLite so
separate MCP processes observe committed changes. Only the namespace list is
cached, with a 30-second TTL; `memory_cache_clear` clears that entry only in the
current process.

### Namespace auto-detection

Eight tools accept a `cwd` (working directory) parameter: `memory_remember`,
`memory_recall`, `memory_capture`, `memory_session_checkpoint`, `memory_search`,
`memory_context`, `memory_resume`, and `memory_action`. When `cwd` is provided
and `namespace` is omitted, the server:

1. Searches every ancestor for `.clio-namespace`; the nearest valid file wins, including over a nested package manifest.
2. Otherwise uses the nearest `.git` marker to derive `project:<repo-name>`.
3. Otherwise uses the nearest `Cargo.toml` or `package.json` to derive `project:<dir-name>`.
4. Falls back to `global`.

Most AI agents pass `cwd` automatically, so memories are scoped to the right project without any explicit configuration.

---

## Agent Workflows

These are practical patterns for how AI agents should use Clio during a session.

### Session start — load context

At the beginning of a session, an agent should orient itself by loading existing project context:

```bash
1. memory_resume            → load open work, constraints, decisions and recent activity
2. memory_recall            → search for context relevant to the current task
3. memory_search            → find conceptually related memories when embeddings are configured
```

This gives the agent awareness of prior decisions, known facts, and existing preferences without the user needing to re-explain everything.

### During work — store decisions and discoveries

As an agent works, it should store important context that would be useful in future sessions:

```bash
memory_remember with:
  kind: "decision"   → architectural choices, trade-offs made
  kind: "fact"       → discovered constraints, API behaviours, version requirements
  kind: "snippet"    → useful code patterns, configuration fragments
  kind: "preference" → user preferences for style, tooling, workflow
  kind: "process"    → defined workflows, deployment steps, debugging procedures
```

**Good things to store:**
- Architectural decisions and the rationale behind them
- Bug root causes and their fixes
- User preferences ("always use British English", "prefer Pinia over Vuex")
- Environment-specific configuration
- API quirks and undocumented behaviours
- Build and deployment procedures

**Bad things to store:**
- Temporary debugging state
- In-progress work that will change
- Speculative conclusions from reading a single file
- Information that duplicates what's in the codebase itself

### After a batch of work — enrich the knowledge graph

```sql
1. memory_suggest_links     → find connections between recent and existing memories
2. memory_link              → create the links that make sense
```

This builds a web of connected knowledge that makes future recall richer.

### Idempotent writes

For memories that get updated over time (e.g., a project's deployment process), use `upsert: true` with a stable `source` + `source_ref` pair:

```json
{
  "content": "Deploy with: cargo build --release && scp ...",
  "kind": "process",
  "source": "codex",
  "source_ref": "deploy-process-v1",
  "upsert": true
}
```

The same `source_ref` will update the existing memory rather than creating a duplicate.

### Capture for unstructured input

When a user dumps unstructured text, notes, or stream-of-consciousness into a session, `memory_capture` routes it through an LLM classifier that assigns kind, title, summary, tags, namespace, importance, and confidence automatically:

```json
{
  "text": "We decided to move auth to a separate service because the monolith builds were taking 12 minutes and auth changes were blocking frontend deploys",
  "cwd": "/Users/alice/code/my-project"
}
```

The capture pipeline requires an OpenAI-compatible API key configured via `clio settings use-capture`.

The response includes `outcome: "Stored"` with a full memory, or
`outcome: "Queued"` with a pending review item when confidence is below the
configured threshold. Approving a queued item preserves its capture source,
`source_ref`, and metadata, then embeds the memory when auto-embedding is
enabled.

---

## Prompting Patterns

These are patterns you can put in your CLAUDE.md, Codex instructions, or agent system prompts to make AI agents use Clio effectively.

### Basic: recall before answering

```bash
Before answering questions about this project, search Clio for relevant context:
- Use memory_recall for keyword searches
- Use memory_search for conceptual/semantic searches
- Check memory_recent to see what was worked on recently
```

### Intermediate: store decisions automatically

```bash
When you make an architectural decision or discover an important fact:
1. Store it with memory_remember using kind "decision" or "fact"
2. Include relevant tags for discoverability
3. Set importance 4-5 for critical decisions, 1-2 for minor notes
4. Pass cwd so the namespace is auto-detected
```

### Advanced: full lifecycle

```bash
Session start:
- Call memory_resume with cwd (and query for the substantive task)
- Call memory_recall with keywords when more detail is needed

During work:
- Store decisions with memory_remember (kind: decision, importance: 4+)
- Store discovered facts with memory_remember (kind: fact)
- Store user preferences with memory_remember (kind: preference, importance: 5)
- Use memory_capture for unstructured notes

After completing work:
- Call memory_suggest_links on newly created memories
- Create links with memory_link where suggestions are relevant
- Call memory_stats to verify the knowledge base is growing

Always:
- Pass cwd for namespace auto-detection
- Use upsert with source_ref for evolving information
- Use tags for cross-cutting concerns (e.g., "performance", "security")
```

### Example CLAUDE.md snippet

```markdown
## Memory

This project uses Clio for persistent memory across sessions.

- Before starting work, check `memory_recent` and `memory_recall` for prior context
- Store architectural decisions as kind: decision with importance 4+
- Store user preferences as kind: preference with importance 5
- Always pass `cwd` to auto-detect the project namespace
- After completing a feature, run `memory_suggest_links` on new memories
```

### Example Codex instructions

```bash
Use the Clio MCP server for persistent memory:
- memory_recall: search by keywords before answering project questions
- memory_search: find conceptually related context when keywords aren't enough
- memory_remember: store important decisions, facts, and preferences
- Always include cwd in calls so namespace detection works
```

---

## Tool Parameters — Full Reference

### memory_remember

```json
{
  "content": "Required. The memory content.",
  "namespace": "Optional. Overrides auto-detection.",
  "cwd": "Optional. Working directory for namespace auto-detection.",
  "kind": "note | fact | decision | snippet | preference | process. Default: note",
  "title": "Optional. Short descriptive label.",
  "summary": "Optional. Concise preview.",
  "tags": ["optional", "array", "of", "strings"],
  "source": "Optional. Identifier for the writing system (e.g., 'claude', 'codex').",
  "source_ref": "Optional. External idempotency key. Required for upsert.",
  "confidence": "Optional. 0.0-1.0.",
  "importance": "1-5. Default: 3.",
  "metadata": {},
  "upsert": "false. When true, updates if source+source_ref match."
}
```

### memory_update

```json
{
  "memory_id": "Required. The memory to patch.",
  "title": "Optional changed value; null clears it.",
  "content": "Optional changed value.",
  "tags": ["optional", "replacement", "set"],
  "metadata": {},
  "expected_updated_at": "Required and non-empty. Copy the record's last observed updated_at value."
}
```

Omitted fields remain unchanged. JSON `null` clears nullable fields (`title`,
`summary`, `source`, `source_ref`, `confidence`, `valid_from`, and
`valid_until`). Send `{}` to clear metadata. Updates do not use `cwd` or
namespace auto-detection; omit `namespace` to preserve it. Every public update
requires `expected_updated_at`; a stale value returns a conflict without
changing the record.

### memory_recall

```json
{
  "query": "Optional. FTS5 keyword search. Omit for recent memories.",
  "namespace": "Optional. Filter to one namespace.",
  "cwd": "Optional. Auto-detect namespace. Uses scoped recall: project first, then global.",
  "kind": "Optional. Filter by kind.",
  "tags": ["optional", "filter", "by", "tags"],
  "match_all_tags": "true. Set false to match ANY tag.",
  "include_archived": "false.",
  "limit": "10.",
  "offset": "0.",
  "response_format": "markdown | json. Default: markdown."
}
```

### memory_search

```json
{
  "query": "Required. Natural language query — embedded and compared by cosine similarity.",
  "namespace": "Optional.",
  "cwd": "Optional.",
  "include_archived": "false.",
  "limit": "10.",
  "response_format": "markdown | json."
}
```

### memory_capture

```json
{
  "text": "Required. Unstructured text to classify.",
  "namespace": "Optional. Override auto-detection and LLM suggestion.",
  "cwd": "Optional."
}
```

### memory_session_checkpoint

```json
{
  "text": "Required. Redacted session-delta digest.",
  "source": "Required. Capturing agent identifier.",
  "session_id": "Required. Stable client session identifier.",
  "cursor": "Required. Zero-or-positive monotonic transcript cursor.",
  "namespace": "Optional explicit override for every extracted memory.",
  "cwd": "Optional default-namespace detection and provenance.",
  "branch": "Optional Git branch.",
  "ticket": "Optional issue identifier; stored as a lowercase ticket:<id> tag."
}
```

Retries of the same `source + session_id + cursor` replay the stored result.
Model work happens without holding the SQLite mutex; accepted memories, review
items and the checkpoint envelope still commit atomically.

### memory_link

```json
{
  "from_memory_id": "Required.",
  "to_memory_id": "Required.",
  "relationship": "relates_to | supports | contradicts | supersedes | derived_from | custom. Default: relates_to.",
  "metadata": {}
}
```

### memory_suggest_links

```json
{
  "memory_id": "Required.",
  "threshold": "0.7. Cosine similarity threshold.",
  "limit": "5.",
  "response_format": "markdown | json."
}
```

### memory_get / memory_archive / memory_unarchive / memory_get_links

```json
{
  "memory_id": "Required.",
  "response_format": "markdown | json. (get only)"
}
```

### memory_recent

```json
{
  "namespace": "Optional.",
  "limit": "10.",
  "response_format": "markdown | json."
}
```

### memory_stats

```json
{
  "namespace": "Optional. Omit for all namespaces.",
  "response_format": "markdown | json."
}
```

Returns: total/active/archived counts, breakdown by namespace and kind, weekly timeline, top tags, embedding coverage percentage, total links, and link density.

### memory_activity

```json
{
  "namespace": "Optional.",
  "limit": "20.",
  "response_format": "markdown | json."
}
```

Returns: feed of recent creates, updates, and archives with memory ID, title, namespace, kind, action, and timestamp.

### memory_namespaces

No parameters. Returns a sorted array of all namespace strings in the database.

### memory_delete

```json
{
  "memory_id": "Required."
}
```

### memory_move

```json
{
  "memory_id": "Required.",
  "namespace": "Required target namespace."
}
```

### memory_context

```json
{
  "namespace": "Optional. Explicit namespace scope.",
  "cwd": "Optional. Working directory for namespace auto-detection.",
  "preset": "project-brief (default) | person-brief | decision-history | active-constraints | recent-activity | handoff | custom.",
  "query": "FTS query. Required by the handoff preset (ticket id or topic); used with custom.",
  "max_items": "20.",
  "char_budget": "Optional. Character budget for the whole brief.",
  "include_links": "false.",
  "response_format": "markdown | json."
}
```

The `handoff` preset assembles a ticket-pickup brief: Directly Relevant
(FTS on the query, which includes memories tagged `ticket:<id>`), Active
Constraints, and Recent Receipts matching the query or ticket tag. See
`reference/mcp-contract.md` for the full contract.

### memory_resume

```json
{
  "query": "Optional substantive task context.",
  "namespace": "Optional explicit scope.",
  "cwd": "Optional namespace auto-detection.",
  "session_id": "Optional repeat-suppression scope.",
  "max_items": "20.",
  "char_budget": "Optional.",
  "response_format": "markdown | json."
}
```

Returns open work, blockers, constraints, decisions, query-relevant knowledge
and recent activity, each with a reason for inclusion. Reads are untracked.

### memory_action

```json
{
  "action": "add | list | eligible | overview | complete | snooze | cancel | attach_external | history. Required.",
  "id": "Required for complete, snooze, cancel, attach_external and history.",
  "content": "New task content for add; alternative to memory_id.",
  "memory_id": "Existing memory for add.",
  "namespace": "Optional scope.",
  "cwd": "Optional namespace auto-detection.",
  "scope": "Optional repeat-suppression scope for eligible/overview.",
  "evidence": "Optional completion evidence memory ID.",
  "until": "Required ISO-8601 UTC value for snooze."
}
```

See the MCP contract for owner, due/reminder, trigger, external-reference and
status-filter fields.

### memory_inbox

```json
{
  "action": "list | approve | reject | edit. Required.",
  "review_id": "Required for approve, reject, and edit.",
  "limit": "20. List only.",
  "response_format": "markdown | json. List only.",
  "namespace": "Optional edit override.",
  "kind": "Optional edit override.",
  "title": "Optional edit override.",
  "summary": "Optional edit override.",
  "tags": ["optional", "edit", "override"],
  "importance": "Optional edit override, 1-5.",
  "confidence": "Optional edit override, 0.0-1.0."
}
```

Approval preserves the queued item's source, `source_ref`, and metadata. It
auto-embeds the promoted memory when enabled.

### memory_cache_clear

No parameters. Clears only the current MCP process's 30-second namespace-list
cache; record, recall and embedding reads are not cached.

---

## Recall vs Search — When to Use Which

| Scenario | Tool | Why |
|---|---|---|
| You know specific words that appear in the memory | `memory_recall` | FTS5 keyword matching is fast and precise |
| You want conceptually related content | `memory_search` | Semantic embeddings find meaning, not just words |
| "What did we decide about caching?" | `memory_recall` with query "caching" | The word "caching" likely appears in the content |
| "What performance decisions have we made?" | `memory_search` with query "performance optimisation decisions" | Broader concept — may not match exact keywords |
| You want the most recent activity | `memory_recent` | Sorted by update time, no query needed |
| You know the exact memory ID | `memory_get` | Direct lookup |
| You want everything in a namespace | `memory_recall` with no query, just namespace | Returns recent memories filtered by namespace |

### Scoped recall behaviour

When `cwd` is provided and `namespace` is omitted, `memory_recall` uses a two-pass strategy:

1. Search within the auto-detected project namespace first
2. Fill remaining result slots from `global`

Project-scoped results appear before global ones. This means an agent working in a project directory automatically gets project-relevant context first, with broader knowledge as a fallback.
If auto-detection falls back to `global`, default recall is global-only; use `global: true` for an all-namespace search.

---

## Shared Database — Cross-Agent Memory

All agents share the same SQLite database. A memory stored by Claude Code is immediately available to Codex, OpenCode, Kilo, and the CLI. This is the core value of Clio: **one memory, every agent**.

Use the `source` field to track which agent wrote a memory:

```json
{ "source": "claude-code", ... }
{ "source": "codex", ... }
{ "source": "kilo", ... }
{ "source": "desktop", ... }
```

Use `source_ref` for idempotency across agents:

```json
{ "source": "codex", "source_ref": "auth-decision-001", "upsert": true }
```

Any agent can later update this memory by providing the same `source` + `source_ref` with `upsert: true`.

---

## MCP Resources

In addition to tools, the MCP server exposes resources for inspection-oriented clients:

| Resource URI | Returns |
|---|---|
| `memory://schema` | Summary of database tables, migrations, and indexes |
| `memory://item/{id}` | A single memory rendered for human reading |
| `memory://recent/{namespace}` | Recent memories for a namespace — useful for quick project context loading |

Resources are read-only and return Markdown content suitable for embedding in agent context.

---

## Related Documentation

- [Getting Started](getting-started.md) — installation and initial setup
- [CLI Reference](cli-reference.md) — all CLI commands and flags
- [MCP Contract](reference/mcp-contract.md) — full tool and resource definitions
- [Schema Reference](reference/schema.md) — database structure
- [Documentation Index](README.md) — all available documentation
