# Clio

[![CI](https://github.com/withoutfanfare/clio/actions/workflows/ci.yml/badge.svg)](https://github.com/withoutfanfare/clio/actions/workflows/ci.yml)

<p align="center">
  <img src="crates/clio-tauri/icons/128x128@2x.png" alt="Clio app icon" width="144" height="144">
</p>

**Local-first shared memory for AI tooling.** One Rust core, one SQLite database, every AI agent you use.

It is for developers who use more than one AI coding agent and want them all to remember the same project decisions, on their own machine, without a cloud service.

## Quick Start

```sh
# Build and install
cargo install --path crates/clio-cli
cargo install --path crates/clio-mcp

# Initialise the database
clio init

# Connect your AI agent
clio setup claude-code   # or: codex, cursor, windsurf, gemini, copilot, opencode, kilo, kimi
```

For the [macOS desktop installer](docs/operations/deployment.md#optional-desktop-app),
use the existing private registry or set `CLIO_UI_TARBALL` to an authorised
archive matching the UI lockfile.

### Headless Linux server build

From the repository root, build the CLI and MCP server without local embeddings:

```sh
cargo build --locked --release --no-default-features -p clio-cli -p clio-mcp
```

Running from the repository root applies `.cargo/config.toml`, which enables SQLite maths. The resulting binaries keep `remember` and keyword recall. Local semantic embeddings are unavailable, but OpenAI embeddings remain available when configured.

### Share MCP memory over SSH

Keep the SQLite database private on a remote server and connect each computer through an SSH alias:

```sh
clio --db-path /remote/memory.db remote-mcp <ssh-alias> --remote-binary /remote/clio-mcp
```

The bridge detects project namespaces on the client computer. See [MCP Agent Setup](docs/mcp-agent-setup.md#shared-memory-over-ssh) for prerequisites, client configuration, and current limits.

## First Memory

```sh
# Store a decision
clio remember \
  --content "We use SQLite for persistence because it's zero-config and portable" \
  --title "SQLite decision" \
  --kind decision \
  --tags architecture,storage \
  --importance 4

# Recall it later
clio recall --query "storage"
```

## Why Clio?

AI coding assistants forget everything between sessions. You re-explain your project, preferences, and decisions every time. Clio fixes this by giving every agent you use access to the same persistent memory:

- **One memory, every agent** — Claude Code, Codex, Cursor, Windsurf, Gemini, Copilot, OpenCode, Kilo, Kimi all share the same knowledge over MCP. Automatic lifecycle capture (session-start context briefs + session-end distillation, including a per-session `receipt` of what was done) runs for Claude Code and Codex; other tools read and write via MCP.
- **Zero cloud dependency** — SQLite on your machine, embeddings run locally by default
- **Automatic scoping** — memories are scoped to projects via directory detection, with desktop workspace management when manual cleanup is needed
- **Semantic search** — find conceptually related context even when keywords don't match
- **Knowledge graph** — link related memories to build a navigable web of context

## Features

- **Full-text search** — FTS5 with BM25 ranking and temporal relevance scoring
- **Semantic search** — vector embeddings via local fastembed or OpenAI
- **Namespaces** — automatic project scoping from working directory
- **[Project continuity](docs/cli-reference.md#project-continuity)** — run `clio continuity --here` to review changes, open work and local evidence. Confirm progress in [Memory health](docs/guides/housekeeping.md#project-review).
- **Knowledge graph** — typed directional links between memories with auto-link inference
- **Selective capture** — keep new knowledge and explicit commitments. [Group inbox proposals](docs/guides/inbox.md) with `clio inbox groups` to compare changes with the current memory.
- **[Optional subscription capture on a Mac](docs/operations/deployment.md#subscription-capture-on-a-mac)** — use a signed-in Claude or Codex CLI for queued project checkpoints.
- **Corrections** — link a replacement to its predecessor with `supersedes`. Briefs flag disputes and stale claims, and prioritise ticket matches and useful feedback.
- **[Memory health](docs/guides/housekeeping.md)** — inspect delivery and feedback in Clio, mute unwanted suggestions or try a nine-question recall comparison. Review housekeeping suggestions separately before acting.
- **[Automatic briefs](docs/cli-reference.md#resume-pick-up-where-you-left-off)** — start with up to five items and add up to three per prompt. Check [recall quality offline](scripts/bench/resume-eval.md#offline-quality-comparison) on synthetic projects.
- **Optional recovery** — [encrypted off-host snapshots, isolated recovery drills and independent capture checks](docs/operations/deployment.md#off-host-backups-and-independent-checks)
- **Handoff briefs** — `clio brief --preset handoff --query <ticket-id>` assembles everything needed to pick up a ticket: relevant memories (including any tagged `ticket:<id>`), active constraints, and recent session receipts
- **Always-on daemon** — inbox watcher, background linking, health checks
- **10+ agent integrations** — Claude Code, Codex, Cursor, Windsurf, Gemini, Copilot, OpenCode, Kilo, Kimi, and any MCP-compatible client
- **Desktop UI** — Tauri-based paginated browsing, recoverable editing, Archive/Restore, attention and capture review, workspace shortcuts and durable context briefs; workspace deletion retains backup safeguards

## Documentation

| Document | Description |
|----------|-------------|
| [Getting Started](docs/getting-started.md) | Installation, setup, and first steps |
| [CLI Reference](docs/cli-reference.md) | All commands, flags, and examples |
| [MCP Agent Setup](docs/mcp-agent-setup.md) | Connecting AI agents to Clio |
| [Deployment Runbook](docs/operations/deployment.md) | Git-based Atlas releases and native Mac installation |
| [Operational Roadmap](docs/operations/roadmap.md) | Prioritised deployment and infrastructure work still to complete |
| [Settings Reference](docs/reference/settings.md) | All configuration keys and defaults |
| [Schema Reference](docs/reference/schema.md) | SQLite tables, indexes, FTS, triggers |
| [MCP Contract](docs/reference/mcp-contract.md) | Full MCP tool and resource definitions |
| [Architecture](context/ARCHITECTURE.md) | System diagram, crate boundaries, tech stack |

**More documentation:** [docs/README.md](docs/README.md)

## Architecture

```text
┌─────────────┐    ┌─────────────┐    ┌─────────────┐    ┌─────────────┐
│ Claude Code │    │   Codex     │    │   Cursor    │    │  Windsurf   │
└──────┬──────┘    └──────┬──────┘    └──────┬──────┘    └──────┬──────┘
       │                  │                  │                  │
       └──────────────────┴──────────────────┴──────────────────┘
                                  │
                          MCP (stdio)
                                  │
                          ┌───────▼───────┐
                          │   clio-mcp    │
                          │  MCP server   │
                          └───────┬───────┘
                                  │
                          ┌───────▼───────┐
                          │  clio-core    │
                          │ (Rust logic)  │
                          └───────┬───────┘
                                  │
                          ┌───────▼───────┐
                          │    SQLite     │
                          │  memory.db    │
                          └───────────────┘
```

Rust core library (`clio-core`) owns all business logic. CLI, MCP server, daemon, and desktop UI are thin adapters over the core.

```text
crates/
├── clio-core/     # All business logic, SQLite access, embeddings
├── clio-cli/      # Thin CLI wrapper (clap)
├── clio-mcp/      # MCP server adapter (stdio)
├── clio-daemon/   # Background processes (inbox, auto-link)
└── clio-tauri/    # Desktop UI (Vue 3 + Tauri 2)
```

## How this was built

Clio was built with the help of AI coding agents, mainly Claude Code and Codex. Every change was reviewed and tested by Danny Harding before it was merged.

## Licence

MIT. See [LICENSE](LICENSE).
