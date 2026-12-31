# Deploying Clio

Clio uses Git as the source of deployable code. Atlas owns the shared runtime
data, while each Mac builds and installs native binaries from the same exact Git
commit.

This runbook covers the current private deployment. It does not describe a
public, automatically updating product installer.

## Current topology

```text
Mac AI client
  -> local `clio remote-mcp`
  -> SSH
  -> Atlas `/home/ubuntu/.local/bin/clio-mcp`
  -> Atlas SQLite database
```

Atlas has the following responsibilities:

- `/home/ubuntu/src/clio` is its checkout of this repository.
- `/home/ubuntu/.local/bin/clio-mcp` is the active MCP executable.
- `/home/ubuntu/.local/bin/libonnxruntime.so` is the default ONNX Runtime source
  copied into each managed release for local MiniLM embeddings.
- `/home/ubuntu/.local/share/clio/memory.db` is the shared system of record.
- The settings beside the database control server-side embeddings, capture,
  scoring and maintenance.

There is no long-running `clio-mcp` service and no systemd unit to deploy.
Every `clio remote-mcp` SSH connection starts one `clio-mcp` child process.
That process exits when its client disconnects.

Long-lived `remote-mcp` bridges deliberately bypass SSH connection sharing.
Short-lived CLI and hook commands still honour the host's `ControlMaster`
configuration, but giving each persistent MCP client its own connection keeps
those clients from exhausting Atlas's per-connection SSH session limit.
Remote CLI forwarding also honours an explicit `CLIO_CONTEXT_CWD`, allowing a
retained capture job to record its original path after that worktree is gone.

Changing the executable link alone leaves existing processes using the old
executable inode. After activation, the release script therefore sends SIGTERM
to existing `clio-mcp` processes owned by the deploying user. This terminates
them immediately; an in-flight request may receive a transport error. Clients
must reconnect to use the new executable, automatically where supported or by
restarting their MCP integration. Set `CLIO_KEEP_MCP_SESSIONS=1` deliberately to
skip this termination; those sessions retain the old executable until they
disconnect.

The optional macOS daemon is separate. It operates on a Mac's local database;
it does not provide or maintain the Atlas MCP connection.

### Recovering a broken SSH connection

After a successful initialisation, the updated `clio remote-mcp` bridge
keeps the client open if SSH drops. On the next request it tries once to
reconnect and repeat the MCP handshake within 12 seconds. It never replays
interrupted tool calls.

- **Outcome unknown** means a write may have reached the server. Read back
  the affected record or refresh the project review before retrying.
- **Request was not sent** means the new call did not reach Clio. Retry
  after connectivity returns.

If the initial handshake failed, restart the MCP integration. Set
`CLIO_MCP_RECONNECT=0` on the bridge to let a client manage reconnects.
The desktop app already does this. A fresh read can reopen its connection.

## What belongs in Git

Keep these in this repository:

- Rust, Vue and Tauri source;
- `Cargo.lock`, npm lockfiles and build configuration;
- SQLite migrations;
- deployment and installation scripts;
- documentation and non-secret configuration examples.

Never commit:

- `memory.db`, `memory.db-wal` or `memory.db-shm`;
- `clio-settings.json`;
- SSH private keys or host credentials;
- API keys, signing certificates, notarisation credentials or environment
  files containing secrets;
- downloaded embedding model caches or ONNX Runtime libraries;
- database backups;
- compiled binaries, `.app` bundles or DMGs unless a formal release process
  later publishes them as release artefacts.

Atlas does not need a separate source repository. Its
`/home/ubuntu/src/clio` directory should be a clean checkout of this repository,
updated to an exact commit rather than edited directly. Runtime data remains
outside that checkout.

## Atlas infrastructure boundary

The application checkout, migrations and release scripts belong in this
repository. The database, settings, ONNX Runtime, model cache, SSH keys,
installed releases and backups are host state and must not be committed.

The remaining machine provisioning is not yet automated: the Ubuntu user,
system packages, Rust toolchain, SSH policy, firewall and ONNX Runtime are
configured directly on Atlas. The MacBook Pro pulls encrypted
snapshots using the recovery jobs below.
Do not create a second repository merely to hold a copy of those live files.
When Atlas must be rebuildable from scratch, a second server is added, or host
changes become regular, capture that provisioning in the existing private
infrastructure repository if there is one, otherwise create a small private
Ansible repository. Keep encrypted secrets in its secret store, not in Git.

## Release requirements

Before deploying:

1. Push the intended commit to the remote repository.
2. Record its full 40-character SHA:

   ```sh
   git rev-parse HEAD
   ```

3. Confirm CI or local verification is green for that commit.
4. Confirm Atlas has enough disk space for a source checkout, release binary
   and backup.
5. Ensure no database restore or other maintenance operation is in progress.

Deploy by SHA, not by a moving branch name. A branch may identify what should
be released, but the SHA records what was actually released. Both release
scripts also require that SHA to be reachable from an approved remote ref. The
default is `origin/develop`; set `CLIO_REMOTE_REF` deliberately when releasing
from a different remote branch.

The release scripts deliberately do not pull or change branches. Update each
checkout explicitly, then leave it clean and detached at the intended commit:

```sh
git fetch --prune origin
git checkout --detach <full-sha>
git status --short
git rev-parse HEAD
```

The last two commands must report no changes and the expected full SHA.
`origin/develop` must also contain that commit unless `CLIO_REMOTE_REF` was
explicitly changed for both the preflight and deployment.

## Atlas releases

Run `scripts/atlas-release.sh` on Atlas. The script:

- validates a clean `/home/ubuntu/src/clio` checkout at the requested commit;
- creates an online SQLite backup before activation;
- builds the Linux `clio` and `clio-mcp` binaries from the requested SHA;
- retains local MiniLM support and copies the configured ONNX Runtime into each
  versioned release;
- installs them in a versioned release directory;
- atomically activates both binaries through one `current` release link;
- supports status checks and binary rollback.

Deploy and rollback take a non-blocking lock at
`~/.local/lib/clio/deploy.lock`. A second operation fails immediately instead
of waiting or modifying a release concurrently.

The backup uses Python's SQLite online-backup API and runs `PRAGMA quick_check`
against the result. It retains a standalone database snapshot and a copy of the
settings file, when present, under `~/.local/lib/clio/backups`. Do not copy only
`memory.db` while Clio is running: recent committed data may still be in the
WAL file.

### Check, deploy, inspect and roll back

Use the full commit SHA in every command that accepts one:

```sh
cd /home/ubuntu/src/clio

# Confirm that the commit and host are ready without changing the active release
scripts/atlas-release.sh check <full-sha>

# Back up, build and atomically activate that commit
scripts/atlas-release.sh deploy <full-sha>

# Show stable-link targets, binary hashes and running MCP process versions
scripts/atlas-release.sh status

# Reactivate an existing versioned release; do not restore the database
scripts/atlas-release.sh rollback <full-sha>
```

The Atlas defaults are:

| Purpose | Default | Override |
|---|---|---|
| Git checkout | `/home/ubuntu/src/clio` | `CLIO_REPO_DIR` |
| SQLite database | `~/.local/share/clio/memory.db` | `CLIO_DB_PATH` |
| Settings file | beside the database | `CLIO_SETTINGS_PATH` |
| Versioned releases | `~/.local/lib/clio` | `CLIO_INSTALL_ROOT` |
| Approved Git ref | `origin/develop` | `CLIO_REMOTE_REF` |
| ONNX Runtime | `~/.local/bin/libonnxruntime.so` | `CLIO_ORT_DYLIB` |

Set an override in the environment for both the check and the corresponding
deploy. Do not use an override to place the database or settings inside the Git
checkout.

The stable links are `~/.local/bin/clio` and `~/.local/bin/clio-mcp`. They
normally point through `~/.local/lib/clio/current`, while releases are retained
under `~/.local/lib/clio/releases/<full-sha>/bin`. Each release also contains
the ONNX Runtime needed by its dynamically linked local-embedding build. Deploy
and rollback replace the single `current` symlink atomically, so the CLI and
MCP server cannot be activated from different releases. The first managed
release also preserves any previous binaries and ONNX Runtime in a timestamped
legacy directory.

### Capture model changes

From a Mac configured to use Atlas, change only the shared capture model with:

```sh
clio settings show-capture
clio settings set-capture-model gpt-5.6-luna
```

The command preserves Atlas's API key, endpoint and review threshold. The
benchmarked GPT-5.6 Luna and Terra models use `reasoning_effort: none` and omit
`temperature`; GPT-4.1, GPT-4o and GPT-4o mini use their supported temperature
and token-limit parameters. Other recognised GPT-5 family models keep
`max_completion_tokens` without assuming support for `reasoning_effort: none`.
Genuinely unrecognised compatible models receive only common request fields
until their capabilities are added explicitly.

The signed desktop app provides the same switch under **Settings > Capture
model**. It requires the persisted route created by `clio settings use-remote`;
environment-only Tauri development routes remain read/write memory connections
but do not authorise operational settings changes. Other MCP processes reload
the capture model within 30 seconds.

Compare models without changing the shared setting by running the same text
through each model:

```sh
for model in gpt-4.1 gpt-5.6-luna gpt-5.6-terra; do
  clio --json capture "Decision: use Atlas as Clio's canonical backend." \
    --dry-run --model "$model" --metrics
done

clio --json distill - --dry-run --model gpt-5.6-luna --metrics \
  < session-digest.txt
```

Dry runs call the provider but never write a memory. Keep the input and rubric
unchanged between runs, and record model, latency, input/output/reasoning tokens,
classification and confidence before changing the shared setting. Compare the
result with the [capture model benchmark baseline](capture-model-benchmark.md).

`status` reports the resolved binary paths and SHA-256 hashes. It also counts
running `clio-mcp` processes and identifies processes still using an older or
deleted executable.

### Migration gate

After taking the online backup, deploy copies that snapshot and its settings to
a disposable directory and lets the candidate CLI apply its migrations there.
It also runs keyword-recall and semantic-search smoke checks, exercising the
live embedding configuration, repository SQLite maths configuration and
dynamically loaded ONNX Runtime. The live database is touched only after the
probe succeeds, and its resulting migration set must match the probe.

If the probe finds pending migrations, deploy records the candidate SHA and
temporarily gates the stable MCP entry point. Every MCP process holds a shared
database maintenance lease before opening SQLite; deploy must acquire the
exclusive lease before migration. This closes the startup race between gating
the entry point and detecting an old process. Existing processes are not
killed. If any remain, deploy stops before changing the live database or active
release. The normal response is to disconnect the clients, deploy, then
reconnect them.

Only after confirming that the old MCP binary is compatible with the proposed
schema may an operator deliberately allow a live migration:

```sh
CLIO_ALLOW_LIVE_MIGRATION=1 \
  scripts/atlas-release.sh deploy <full-sha>
```

With the override, existing processes keep running but new sessions remain
gated until the migration and release activation finish. Do not make this a
persistent environment setting. The override applies to a specific, reviewed
migration; it is not a general deployment convenience. If live migration may
have started but activation fails, the script deliberately leaves new MCP
sessions gated so an incompatible old binary cannot reopen the database.
Re-running the exact candidate SHA recognises that gate and switches `current`
to the candidate before admitting new sessions. A different SHA is rejected;
inspect the live migration state and roll the recorded candidate forward before
reconnecting clients.

After activation, confirm each AI client's MCP integration reconnects; restart
the integration where reconnection is not automatic. If old sessions were
retained with `CLIO_KEEP_MCP_SESSIONS=1`, reconnect them explicitly because a
symlink change affects new processes only.

### Atlas rollback boundary

Binary rollback atomically changes the `current` release link to an earlier
version. It does not reverse:

- SQLite migrations;
- settings changes;
- memories written after deployment;
- embedding model or capture-provider changes.

Clio migrations are forward-only. If a release has changed the schema, only
roll back to a binary that remains compatible with the migrated database.
The rollback command fails closed while the MCP entry point is migration-gated;
complete the roll-forward deployment before considering a later binary
rollback.

A database restore is a separate recovery operation. Stop or disconnect every
writer first, validate the selected backup, preserve the failed database, then
restore it during a controlled outage. Restart all clients afterwards so no
old process retains an open connection to the replaced database.

## Installing on a Mac

Run `scripts/macos-install.sh` on each Mac. Building on the destination creates
the correct native binary for both Apple Silicon (`arm64`) and Intel
(`x86_64`) Macs and avoids moving incompatible binaries between machines.

The normal shared-memory client requires only `clio`. The default install
builds that lightweight bridge without local embedding features and installs it
at `$CARGO_HOME/bin/clio`, or `~/.cargo/bin/clio` when `CARGO_HOME` is unset. It
does not install a local `clio-mcp`; that binary is useful only for a
local-database configuration.

From a checkout of this repository:

```sh
# Validate the host and requested commit without installing
scripts/macos-install.sh check <full-sha>

# Install the native `clio` SSH bridge
scripts/macos-install.sh install <full-sha>

# Also install the local daemon and reload an existing LaunchAgent
scripts/macos-install.sh install <full-sha> --with-daemon

# Also build, ad-hoc sign and install the desktop app
scripts/macos-install.sh install <full-sha> --with-app

# Install both optional components
scripts/macos-install.sh install <full-sha> --with-daemon --with-app
```

Use the same full SHA deployed to Atlas unless deliberately testing a
compatible client change.

The source checkout is the repository containing the script. Optional paths
can be changed with:

| Purpose | Default | Override |
|---|---|---|
| Git checkout | repository containing the script | `CLIO_REPO_DIR` |
| CLI and daemon directory | `$CARGO_HOME/bin`, or `~/.cargo/bin` when unset | `CLIO_BIN_DIR` |
| Desktop app | `/Applications/Clio.app` | `CLIO_APP_PATH` |
| Daemon LaunchAgent | `~/Library/LaunchAgents/com.clio.daemon.plist` | `CLIO_PLIST_PATH` |
| Approved Git ref | `origin/develop` | `CLIO_REMOTE_REF` |

Before replacement, existing binaries and apps are retained under
`~/Library/Application Support/Clio Deploy Backups/<full-sha>`.

### Optional daemon

Install the daemon only on a Mac that needs local inbox watching, local
auto-linking or local maintenance. A daemon always uses local storage; keep it
disabled on a Mac whose normal tooling should use Atlas.

Inbox acknowledgement is durable: non-empty files within the 10 MiB limit move
to `_processed/` only after capture/queueing or fallback note storage succeeds.
Failed database writes leave the source file in place for retry. Daemon status
reports enabled backup and integrity schedulers separately. The retained
`http_port` setting is reserved and starts no listener.

With `--with-daemon`, the installer reads an existing LaunchAgent to preserve
its executable and database paths. It uses `launchctl bootout` before
replacement, then `launchctl bootstrap` and Clio health checks. If the new
daemon fails activation or health checks, the installer restores the previous
binary and starts it again. If restoration also fails, it reports the retained
backup path for manual recovery. An interruption or termination signal during
replacement triggers the same restoration path.

If the plist does not exist, the binary is installed but is not started;
configure it with:

```sh
clio daemon install
```

For a manual reload of an existing plist, use:

```sh
launchctl bootout "gui/$(id -u)" \
  "$HOME/Library/LaunchAgents/com.clio.daemon.plist" 2>/dev/null || true
launchctl bootstrap "gui/$(id -u)" \
  "$HOME/Library/LaunchAgents/com.clio.daemon.plist"
clio daemon status
clio daemon doctor
```

For local development, `./build.sh daemon` uses the same
`launchctl bootout`/`bootstrap` sequence when a plist exists. It now exits with
an error if `launchctl` does not report a daemon PID after restart.

Do not run a local daemon merely because a Mac uses Atlas.

### Optional desktop app

Build the Tauri app only on Macs where the visual interface is wanted.
Quit Clio before using `--with-app`. The installer creates both an `.app` and a
DMG, verifies the signature, installs the app at `/Applications/Clio.app` by
default, and retains the DMG with the deployment backups. It runs locked
`npm ci` installation from the committed UI lockfile before building. If app
installation fails or is interrupted after the previous app is moved aside,
the installer restores that previous version.

The committed lockfile pins the private `@stuntrocket/ui` package. Use the
existing Verdaccio registry or supply an authorised local archive for the
`--with-app` build. Set `sha` to the full release commit and supply an absolute path.

```sh
CLIO_UI_TARBALL=/path/to/authorised-ui.tgz scripts/macos-install.sh install "$sha" --with-app
```

The installer checks a staged copy against the SHA-512 integrity value in
`ui/package-lock.json` before adding those same bytes to the npm cache
offline. A missing or mismatched archive stops the build. Public dependencies
still require npm access or a populated cache. CLI-only installs need neither
the registry nor the archive.

For personal Macs, ad-hoc signing identifies the bundle consistently without
requiring an Apple Developer certificate:

```sh
cd crates/clio-tauri
APPLE_SIGNING_IDENTITY=- cargo tauri build --ci --bundles app,dmg
```

The repository and Mac installer use `-` as the default signing identity.
`APPLE_SIGNING_IDENTITY` can select a different identity. An ad-hoc signature
is not suitable for public distribution and does not satisfy Gatekeeper's
Developer ID assessment. A public release needs a Developer ID Application
certificate, hardened runtime, notarisation and stapling. Signing certificates
and notarisation credentials must stay outside Git.

Configure the shared route before opening the app:

```sh
clio settings use-remote \
  --host atlas \
  --remote-db-path /home/ubuntu/.local/share/clio/memory.db \
  --mcp-binary /home/ubuntu/.local/bin/clio-mcp \
  --cli-binary /home/ubuntu/.local/bin/clio \
  --bridge-command /absolute/local/path/to/clio
```

Finder-launched Tauri reads this persisted route. `CLIO_REMOTE_HOST`,
`CLIO_REMOTE_DB_PATH`, `CLIO_REMOTE_BINARY` and optionally
`CLIO_REMOTE_COMMAND` override it for development. A broken remote
configuration is reported as disconnected and never falls back to local
storage.

## macOS rollback boundary

Re-run the installer for a previously verified SHA. This rebuilds native
binaries from that commit.

- Restart every AI client after replacing `clio`.
- If the optional daemon is installed, reload its LaunchAgent and check its
  status.
- If the optional app is installed, quit it fully before replacing the bundle.
- A Mac rollback does not roll back Atlas data or settings.

### Returning to the 12-attempt subscription adapter

The Mac installer leaves `~/bin/clio-subscription` in place. Keep the current
adapter if the target CLI supports its checkpoint format. The older adapter
rejects counts above 12 **before** checking the UTC day, even after midnight.
If the adapter itself must go back, repeat these steps on each affected Mac.

1. Pause every capture hook and wait for any drain to finish. In
   `~/Library/Application Support/clio/subscription/`, save a private copy
   of `budget.json` (mode `0600`) if it exists. Keep the queued jobs.
2. Set `CLIO_CAPTURE_DAILY_LIMIT` for every drain to the lowest of 12, the
   Mac's configured limit and any existing lower override. The old adapter
   ignores `daily-limit`. Preserve a disabled limit of zero.
3. If the saved count exceeds 12, change only `attempts` to 12 in a private
   temporary file in the same directory and rename it over `budget.json`
   atomically. Keep `day` unchanged. Leave smaller counts alone. Stop on
   malformed state. Never delete the counter or reset it to zero.
4. Install the older adapter and run `--check-subscription` with the hook's
   provider and override before resuming drains. A full allowance today
   stays exhausted until midnight UTC.

When upgrading again, pause drains first. If the saved and active budgets
both belong to today (UTC), retain the higher attempt count using the same
private atomic replacement. Never overwrite a newer day. Restore the usual
overrides, check the effective allowance and resume drains.

## Acceptance checklist

Complete this after an Atlas or client release:

- [ ] The Git commit exists on the remote and its full SHA was recorded.
- [ ] The SHA is reachable from the selected `CLIO_REMOTE_REF`.
- [ ] Atlas reports a clean source checkout at that SHA.
- [ ] Atlas created and validated an online backup before activation.
- [ ] The migration probe passed; any live-migration override has a recorded
      compatibility review.
- [ ] `atlas-release.sh status` reports the expected release paths and hashes.
- [ ] No `clio-mcp` systemd service was introduced.
- [ ] Every AI client was restarted after Atlas or local bridge activation.
- [ ] `macos-install.sh check` reports the intended native architecture and SHA.
- [ ] A remote keyword recall succeeds from each Mac.
- [ ] A memory written from one Mac can be recalled from another.
- [ ] Project namespace detection is correct on both machines.
- [ ] Direct CLI commands and session-start hooks use Atlas on shared clients.
- [ ] Generated MCP entries point to the Atlas SSH bridge.
- [ ] A Finder-launched Tauri app reports the Atlas backend as connected.
- [ ] Semantic search and capture are checked only if their server-side
      providers are configured.
- [ ] The optional daemon, if installed, reports healthy after reload.
- [ ] The optional app, if installed, passes `codesign --verify --deep --strict`.
- [ ] No background build, development server or unexpected service remains.

## Scheduled work on Atlas and its liveness signal

Two cron entries run as `ubuntu`. Both are hand-installed and are **not yet managed
by Ansible**, which matters because Ansible already owns part of this crontab — see
roadmap item CLIO-OPS-003.

| When | Command | Log |
|---|---|---|
| `:17` hourly | `clio auto-link` | `~/.local/share/clio/auto-link.log` |
| `:47` hourly | `clio-healthcheck` | `~/.local/share/clio/healthcheck.log` |

The canonical entries, with binary paths adjusted to the install locations:

```cron
17 * * * * HOME=/home/ubuntu /home/ubuntu/.local/bin/clio auto-link >> /home/ubuntu/.local/share/clio/auto-link.log 2>&1
47 * * * * HOME=/home/ubuntu /home/ubuntu/.local/bin/clio-healthcheck >> /home/ubuntu/.local/share/clio/healthcheck.log 2>&1
```

The `2>&1` on the auto-link entry is load-bearing: the CLI writes its summary and
warnings to stderr, and the healthcheck decides "did the last run finish cleanly?"
by requiring the summary line at the end of that log. Run it plain, not `--json`.
`scripts/clio-healthcheck-selftest.sh` exercises the healthcheck's alert state
machine (delivery failure, retry, dedup, recovery) against a local fake webhook and
verifies that provider/log details are not copied into Slack alerts.

Auto-linking runs from the CLI rather than the daemon, so `atlas-release.sh` keeps it
current: a separately installed daemon would drift out of step, which is how link
inference came to be dead for roughly a week in July 2026 without anyone noticing.

`clio-healthcheck` exists because of that incident. It checks that auto-link has run
recently, that **its own cron entry still exists**, that SQLite integrity passes, that
live-memory and link counts are non-zero, and — where a capture spool is present — that
nothing has dead-lettered and the queue is draining.

It is silent when healthy and alerts to Slack **only on a state change**, so a
persistent fault does not repeat hourly and recovery is reported once. The webhook
lives in `~/.config/clio/alerting.env` at mode `0600` and is read by the script; it is
never passed on a command line. Send a deliberate test with:

```sh
clio-healthcheck --test
```

Alerts currently go to a shared alerts channel borrowed from another application.
CLIO-OPS-006 covers moving Clio onto its own channel.

### Optional weekly project digests

The [working-set preview](../guides/housekeeping.md#preview-the-50-memory-working-set)
can run against a verified snapshot before migration. It requires the new
CLI. Keep `scoring.working_memory` disabled until the proposed changes
have been reviewed. Update the recovery helpers on Atlas and the recovery
Mac before migrating to schema 020 or 021.

After activation, this optional crontab entry on the database host would
refresh eligible local digests each Sunday at 05:35 in the host's time zone.
It is separate from the Mac's read-only housekeeping schedule.

```cron
35 5 * * 0 "$HOME/.local/bin/clio" --local --db-path "$HOME/.local/share/clio/memory.db" housekeeping digest --all-projects --if-due
```

The sweep writes only the derived cache and never calls a provider.
Read a project's current result with
`clio --local --db-path "$HOME/.local/share/clio/memory.db" housekeeping digest --namespace project:clio --show`.
An empty or stale selection has no current result.

## Off-host backups and independent checks

Deployment snapshots stay on Atlas. The following jobs are opt-in. The
[latest release](roadmap.md) records the verified MacBook Pro deployment.
Never synchronise the live SQLite and WAL files.

Install the pair together on each participating host from the same release.
They require Bash and Python 3.9 or later with SQLite. Keep the existing alert
configuration private and use a dedicated Clio webhook. Each job reports a
failure and recovery independently, with retry on the next run if delivery fails.
Each recovery check holds a lock from sampling through notification and
alert state publication. Its state and lock live under `~/.local/state/clio`.
If a check cannot acquire its lock, it attempts to send a warning and exits
without updating state.

```sh
install -d -m 700 "$HOME/bin"
install -m 700 scripts/clio-healthcheck.sh "$HOME/bin/clio-healthcheck"
install -m 600 scripts/clio-recovery.py "$HOME/bin/clio-recovery.py"
```

### Atlas and the recovery host

Install `age` and `rclone`. Provision a private, dedicated prefix on a separate
storage provider or host. Configure a named rclone remote on each machine and
confirm it really leaves Atlas. A name alone cannot prove physical separation.
Use a direct `s3`, `b2`, `sftp`, `azureblob`, `drive`, `dropbox`, `onedrive` or
`webdav` backend. Wrappers such as `alias` and `crypt` are rejected because
they can point back to the same host.
Give Atlas create, read and list access. Reserve deletion for the recovery
host. Keep the age identity on the recovery host at mode 0600 with a separate
offline copy. Only its public recipient goes to Atlas.

On each host create `~/.config/clio/recovery.env` at mode 0600. Use exported
shell assignments. Set a PATH containing the tools if cron needs one. Supply
only the variables for that host.

| Variable | Where | Value |
|---|---|---|
| `CLIO_BACKUP_REMOTE` | Both | A dedicated prefix such as `vault:backups/clio`, without a trailing slash |
| `CLIO_BACKUP_ENDPOINT` | Direct rclone routes only | Independently confirmed destination hostname for SFTP, WebDAV or custom endpoints. For a provider's built-in endpoint use `service:<type>`, for example `service:s3`. |
| `CLIO_DB_PATH` | Atlas | Defaults to `$HOME/.local/share/clio/memory.db` |
| `CLIO_BACKUP_RECIPIENT` | Atlas | Public age recipient beginning with `age1` |
| `CLIO_BACKUP_IDENTITY` | Recovery host | Absolute path to the matching private identity |
| `CLIO_BACKUP_KEEP` | Recovery host | Generations to retain when rotating, for example 30. Minimum 2 |
| `TMPDIR` | Both | Absolute, private (0700) encrypted scratch folder with room for three database copies |
| `CLIO_SCRATCH_DEVICE` | Both | Device number recorded while the encrypted volume is mounted |

Record the number once with `python3 -c 'import os; print(os.stat(os.environ["TMPDIR"]).st_dev)'`.
If the device changes after a restart, verify the mount before updating the
recorded value. Do not calculate it inside the scheduled job. Recovery rejects
a named local or wrapped rclone backend. Only isolated tests may set `CLIO_RECOVERY_LOCAL_TEST=1`.

For direct uploads, set the endpoint on both machines from the recovery
provisioning record. Clio compares the named configuration against that
setting before uploading, checking or rotating backups. It refuses local
addresses, SFTP command overrides, proxies configured on the SFTP backend
and environment overrides of the selected remote. This check cannot prove
where a remote provider physically stores its data. The Mac pull route below
does not use this setting.

For a Mac that can reach Atlas over SSH, set `CLIO_PULL_ATLAS=1` on the
Mac instead of granting Atlas access to the destination. Install the helper
under `~/.local/bin` on Atlas with Python 3.11 or newer, SQLite
serialisation support and age. The Mac pins the existing SSH host key and
supplies the public recipient. If SSH exits with code 255 before any
snapshot bytes arrive, the Mac retries after 15, 45 and 90 seconds. This
gives networking time to return after wake. A partial stream fails immediately.
All attempts share one 30-minute limit.
Atlas takes the online copy in locked
process memory, validates it and pipes the bytes to age for encryption.
The SSH account's locked memory limit must allow four times the database
size plus 128 MiB. The helper checks the limit before copying and during
growth. It refuses a database above 1 GiB or a failed memory lock. Check
`ulimit -l` in a non-interactive SSH session before deploying. The helper
keeps its lock in `/dev/shm` and removes old interrupted snapshots there.
It waits up to five minutes if another snapshot is in progress.

If Atlas uses swap, its SSH account also needs a running user systemd
manager with the cgroup v2 memory controller delegated. The helper runs
age in a temporary user scope with `MemorySwapMax=0` and checks the
effective limit before age reads plaintext. The backup fails if that
protection is unavailable. Hosts without active swap run age directly.
Use a recipient supported by the installed version of age on Atlas.

The private key stays on the Mac. This mode requires a Mac with a named local rclone backend on a separate encrypted
volume. Use an absolute destination such as
`vault:/Users/dannyharding/.local/share/clio-recovery/generations`. Update
the helpers on both hosts together. The destination folder must already
exist. After independently verifying the mounted volume, create a private
file named `.clio-recovery-volume` inside that folder, owned by the recovery
user at mode 0600. Its contents are the single line `clio-recovery-v1`
with a trailing newline. Do this once at provisioning. Never recreate a
missing marker in a scheduled job. The Mac checks the marker, folder and
device before and after each rclone operation. The Mac sends its configured
database path over SSH and Atlas verifies that it matches the active database.
Set both the recipient and identity on the Mac. It verifies decryption
before publishing each generation. Schedule all four jobs there, with no backup cron on Atlas.
Use a separate offline copy of the identity for disaster recovery.

Run the jobs manually before scheduling. Source the corresponding environment
file, then use `$HOME/bin/clio-healthcheck` with one option per invocation.

- `--backup` takes a read-only SQLite online backup, checks the independent
  file for integrity, references, a supported schema (018 through 021),
  stored knowledge (archived included) and working inbox, tag, link, attention, checkpoint and search queries, encrypts
  it, uploads just the ciphertext and checks the downloaded bytes against
  the original ciphertext digest. A transient readback failure keeps the
  ciphertext in a private `.clio-upload-*` directory for that route under
  scratch. A retry verifies the same generation, then takes a fresh
  snapshot even if the earlier copy is still recent. A damaged pending file or
  a completed readback with mismatched bytes quarantines the local
  ciphertext for inspection and triggers one fresh attempt. Each route
  keeps at most two quarantined files. Earlier remote copies remain untouched.
  Generation timestamps include microseconds. Older names remain valid.
  Settings, credentials and hooks stay out
  of the copy. Provision those separately for recovery.
- `--check-backup` uses the same locked private scratch directory to download
  and check the newest ciphertext against its SHA-256 digest from outside Atlas. Missing or corrupt
  generations, a newest snapshot older than 36 hours or a timestamp more than
  five minutes ahead all fail. Only the drill proves that a copy decrypts.
- `--drill` reports the age of the newest generation and tests it even if it is
  over 36 hours old. It still rejects an invalid future timestamp. A successful
  drill on an older copy leaves the freshness alert in place. It verifies the ciphertext
  digest, decrypts it in a private temporary directory and repeats the
  standalone SQLite checks. It never opens the live database or writes back.
  Temporary files are removed on exit. After a hard stop the next locked
  backup, check, drill or rotation clears abandoned work under `.clio-recovery-scratch`.
  The preview scheduler does the same under `.clio-health-scratch`.
  Reserve these two directories for the helpers. A real restore is a separate
  human operation during a controlled outage. To test a previous copy
  when the newest is damaged, run `python3 "$HOME/bin/clio-recovery.py" --drill "$generation"`
  with the exact encrypted filename. Only that generation's clock is checked.
  The healthcheck wrapper keeps separate alert state for each named drill.
  A successful drill does not clear a failed freshness check.
- `--rotate-backups` refuses duplicate generation names before any deletion.
  It requires a fresh newest generation and checks both
  newest generations as in the drill before
  expiring older matching `clio-v1-<UTC>-<digest>.db.age` objects beyond
  `CLIO_BACKUP_KEEP`. Other names and subdirectories are ignored. Run only
  on a dedicated prefix with a confirmed retention policy. Mac rotation
  checks the volume marker and removes old generations through the same
  open directory handle.

Example schedules for the two machines. Add only the lines for each role
to its existing crontab. Retain local job output for diagnostics.

```cron
# Atlas
10 2 * * * . "$HOME/.config/clio/recovery.env" && "$HOME/bin/clio-healthcheck" --backup
# Independent recovery host
35 * * * * . "$HOME/.config/clio/recovery.env" && "$HOME/bin/clio-healthcheck" --check-backup
10 6 * * 1 . "$HOME/.config/clio/recovery.env" && "$HOME/bin/clio-healthcheck" --drill
10 6 * * 4 . "$HOME/.config/clio/recovery.env" && "$HOME/bin/clio-healthcheck" --rotate-backups
```

### Subscription capture on a Mac

This opt-in adapter covers project checkpoints from the Mac capture queue.
The installer does not enable it. Both the Mac and remote `clio` binaries
must support [two-stage checkpoints](../cli-reference.md#checkpoint-exact-once-session-capture).
Sign in to `~/.local/bin/claude` with Claude.ai or `~/.local/bin/codex`
with ChatGPT. Check the chosen sign-in and local budget from the repository
root without sending a prompt.

```bash
CLIO_CAPTURE_PROVIDER=claude scripts/clio_subscription.py --check-subscription
```

To opt in, set these variables in the environment of the process that
drains the queue on each Mac.

| Variable | Value |
|---|---|
| `CLIO_BIN` | Absolute path to the executable `scripts/clio_subscription.py` in a stable checkout. |
| `CLIO_CAPTURE_PROVIDER` | `claude` or `codex`, matching the sign-in check. |
| `CLIO_REAL_BIN` | Optional absolute path to Clio. Defaults to `~/.cargo/bin/clio`. |
| `CLIO_CAPTURE_DAILY_LIMIT` | Optional limit of 0–120 model attempts per UTC day for this invocation. The lower of this and the Mac account's limit applies. |

Set one limit for all capture hooks on a Mac in
`~/Library/Application Support/clio/subscription/daily-limit`. The file
contains a single whole number from 0 to 120. With neither a file nor an
environment setting, the default is 12. Invalid values pause capture.
Use a regular file of at most 64 bytes. A link or named pipe pauses
capture before a provider is contacted.
Remove any old `CLIO_CAPTURE_DAILY_LIMIT=12` assignments from hook commands
when moving to a higher shared limit.

For example, after checking the sign-in, set the Mac's limit and confirm
the effective allowance without making a model call.

```bash
(
  set -e
  umask 077
  state="$HOME/Library/Application Support/clio/subscription"
  tmp=$(mktemp "$state/.daily-limit.XXXXXX")
  printf '%s\n' 30 > "$tmp"
  mv "$tmp" "$state/daily-limit"
  CLIO_CAPTURE_PROVIDER=codex "$HOME/bin/clio-subscription" --check-subscription
)
```

Claude and Codex share the same counter on each Mac account. Changing the
limit preserves attempts already used today. The counter resets at midnight
UTC. With the updated queue, reaching the limit keeps the next job pending
with its retries intact, even if the preceding job used the last slot. A
session hook can try again after an hour or at midnight UTC, whichever comes
first. A completed checkpoint can be replayed without a new model call.

The queue passes the original job time to the subscription adapter in
`CLIO_SESSION_REPORTED_AT`. Only the adapter dates a `session` reading.
On the first retry of an older pending extraction, the adapter replaces
any guessed session time with the queue time and saves that correction.
If the queue first supplies the job time on a later retry, the adapter
fills a missing session time before writing to Clio. Further retries keep
that timestamp. An explicitly dated observation retains its own time.
The provider never receives the queue environment.
Update the adapter and the queue on each Mac, then check a disposable
checkpoint and its replay. No daily limit change is required.

The provider receives the prepared prompt, including redacted session
evidence and any prior titles. The adapter accepts digests up to 128 KiB
and prompts up to 48,000 characters. Failed model attempts count towards the
limit. Zero pauses new model calls. Sign-in failures and exhausted limits
pause processing without switching to a paid API. **Check provider overage
settings separately.** A subscription sign-in cannot guarantee zero cost.

If SSH fails, retry the same queued job. Clio first checks for a completed
checkpoint. The adapter keeps unconfirmed extractions privately under
`~/Library/Application Support/clio/subscription/` for reuse. It removes
them on confirmation and clears entries older than 24 hours on the next
checkpoint run.

The adapter skips `consolidate --if-due`. Other commands pass through,
including explicit consolidation, which may incur API charges. Restoring
the previous `CLIO_BIN` resumes the original capture and billing settings.

### Mac capture monitors

On each Mac, configure the alert file and install the pair above.
To use local notifications without a webhook, set `CLIO_MAC_NOTIFICATIONS=1`
in the alert file. Notification visibility depends on macOS permissions. The
LaunchAgent checks every 15 minutes while logged in, independently of chat
sessions. It reads the local capture spool without retrying or editing jobs.
It flags a missing queue, dead letters, expired 30-minute processing leases,
25 pending captures, a capture stuck for over an hour or one dated in the
future. A stalled capture that becomes a dead letter alerts again. Jobs waiting for a
transcript get their usual 24 hours. For a non-default spool, supply the same
`CLIO_CAPTURE_SPOOL` to the LaunchAgent as to the hooks.

```sh
"$HOME/bin/clio-healthcheck" --check-spool
install -m 600 scripts/com.clio.capture-health.plist "$HOME/Library/LaunchAgents/"
launchctl bootstrap "gui/$(id -u)" "$HOME/Library/LaunchAgents/com.clio.capture-health.plist"
launchctl print "gui/$(id -u)/com.clio.capture-health"
```

Before rollout, run `python3 scripts/test_clio_recovery.py` with age, age-keygen
and rclone installed, and `scripts/clio-healthcheck-selftest.sh`. These use
synthetic data, a local rclone destination and a loopback webhook.

## Next automation threshold

The checked-in scripts are the appropriate current installer: they build each
Mac for its native architecture and make Atlas releases auditable by Git SHA.
Move to CI-produced release artefacts when releases become frequent or more
than a few Macs need updates. That release should publish a checksummed Linux
`x86_64` bundle containing Clio and its compatible ONNX Runtime, plus macOS
`arm64` and macOS `x86_64` artefacts. It should sign and notarise the Mac app,
and keep Atlas database migration as an explicit operator step rather than an
unattended auto-update. Until then, native builds avoid a signing and
cross-compilation pipeline without weakening the database gate.

## Deferred work

The canonical register for unfinished deployment and infrastructure work is the
[operational roadmap](roadmap.md). Review it after every Atlas deployment and
on the first working day of each month. Keep status and completion evidence in
that one file so the runbook and roadmap cannot drift apart.
