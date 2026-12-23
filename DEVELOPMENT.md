# Developing Pinch

Setup, local previews, installation, and release tooling. For agent integration,
see [agent instructions](docs/agent-instructions.md). Read [AGENTS.md](AGENTS.md)
for project conventions before editing code.

## Requirements

- macOS 13 or later and Xcode Command Line Tools (`xcode-select --install`).
- Rust with the toolchain and components in `rust-toolchain.toml`.
- Python 3 for the development watcher and script tests.
- Node.js 24 and the pnpm version in `package.json` for release tooling and
  the `pnpm dev` shortcut.

```sh
pnpm install --frozen-lockfile
cargo build --workspace --locked
```

The UI uses [Rune](https://github.com/anomalyco/rune), pinned to a `dev`
revision. Cargo does not inherit Rune's `[patch.crates-io]` forks, so the root
`Cargo.toml` repeats them at the same revision; bump them together. Retain
license notices when porting code or assets.

## Local preview

```sh
pnpm dev
# Or, without pnpm:
python3 scripts/dev.py
```

Reuse the watcher for this checkout; it rejects duplicates. It watches Rust
sources, Cargo configuration, and `assets/brand`, builds incrementally, and
runs a standalone UI with a headless engine. The preview stays open on blur.
UI-only edits retain the engine. Engine changes re-adopt managed processes;
failed builds leave the last working preview running.

Preview state is isolated in `target/pinch-dev/state`. Use its CLI to inspect
or populate it:

```sh
PINCH_HOME="$PWD/target/pinch-dev/state" target/pinch-dev/pinch ps
PINCH_HOME="$PWD/target/pinch-dev/state" target/pinch-dev/pinch ensure \
  --harness terminal --name web --wait -- pnpm dev
```

Run the second command from a project with a dev-server script, using absolute
paths to the preview CLI and state directory when switching directories.

Ctrl-C stops the watcher, preview UI, and preview engine. Managed servers survive;
stop any test servers through the preview CLI before finishing. Temporary UI
state, such as the selected log view, resets when the UI restarts. The preview
does not exercise menu bar, notification, signing, or packaging behavior.

## Screenshot and interaction fixtures

Launch the installed app's real UI with disposable sample data:

```sh
python3 scripts/fixture.py
```

Use a bundle built from this checkout so its UI and fixture protocol match.
The default scene lists Servers (two agent workspaces, one with a running test
job and one with a stale server, and two servers started outside Pinch, one
recognized) and Apps (heavy apps, an agent's automated Chrome beside the user's
own, and Raycast with the server it runs) on the Running tab, and sample agent
leftovers on the Disk tab, which the DISK meter also opens. Hover rows, open
logs or Configuration, and try recognize, undo, Stop, Stop stale, Close, and
Delete.
Actions change the sample data; restarting the command resets it.

The runner starts a fixture socket in a temporary `PINCH_HOME` and launches the
bundled `pinch-ui --dev`, which stays open on blur. It never starts the real engine,
signals fixture PIDs, or changes installed state. Pressing Escape in the window or
Ctrl-C stops the session and removes its temporary files. The regular app can
keep running alongside it. This exercises the real UI and RPC client with a fake
engine; it does not exercise process discovery, actual termination, native
notifications, or Sparkle.

```sh
python3 scripts/fixture.py --app dist/Pinch.app
python3 scripts/fixture.py --scenario empty
python3 scripts/fixture.py --scenario notifications-disabled
python3 scripts/fixture.py --scenario updates-available
python3 scripts/fixture.py --scenario busy
```

The `busy` scenario shows red CPU and RAM meters under critical memory
pressure, with **Your Mac is out of memory** listing the heaviest commands and
apps above Servers. Stopping a command there removes it from the sample data
and records it for `pinch load`. **All apps ›** or either meter opens the usage
view of apps and commands. Closing the automated Chrome removes it from the
sample data; Quit asks the real app and fails because the fixture PIDs are fake.

For native automation, use a named fixture bundle so tools can select its window
separately from the running regular app:

```sh
PROFILE=debug scripts/bundle.sh --variant fixture
python3 scripts/fixture.py --app "dist/Pinch Fixture.app"
```

`--serve-only` prints the temporary `PINCH_HOME` without opening a window, for
CLI or socket tests. Keep it running and use the printed directory with the
bundled CLI, for example `PINCH_HOME=/tmp/pinch-fixture-… pinch ps --json`.
Add `--verbose` to print the request types received from the UI.
Debug builds of `pinch-ui` also render headlessly through Rune's tooling, with
no window or Screen Recording access. Point one at a `--serve-only` fixture:

```sh
PINCH_HOME=/tmp/pinch-fixture-… target/debug/pinch-ui --dev \
  --snap out.png --settle --size 400x700 [--theme dark]
```

`--tree tree.json` dumps the element tree instead; `--help` lists the other flags.
The checked-in snapshot and logs live in `scripts/fixtures/process-list.json`.
Timestamps are rebased when read so uptime and quiet durations stay consistent
across screenshots. macOS screenshot capture still requires Screen Recording
access in the capture tool.

## Build and install the app

```sh
PROFILE=debug scripts/bundle.sh
scripts/install.sh --app "$PWD/dist/Pinch.app" --no-modify-path
open "$HOME/Applications/Pinch.app"
```

Omit `PROFILE=debug` for a release build. The bundle contains `pinch`, `pinchd`,
and `pinch-ui`, and receives an ad hoc signature. Before delivering a feature,
install and verify the bundled app as required by [AGENTS.md](AGENTS.md).
Preserve installed state and running managed servers during updates.

## Install and update

The [README](README.md#get-pinch) has the public installer command. It installs
`~/Applications/Pinch.app`, links `pinch` into `~/.local/bin`, and can add that
directory to zsh/bash PATH configuration. Open a new terminal afterward.
The first CLI command starts the engine and menu bar on demand.

The app checks for updates daily and offers **Update…** under the popover header
when a published stable release is available. The **cog button** in the header
opens the configuration panel, where **Automatic updates** controls background checks and **Check for
Updates…** opens the update dialog manually.
Installation always requires approval. Sparkle verifies the archive's Ed25519
signature, replaces the bundle, and relaunches Pinch. Managed servers keep their
PIDs and are re-adopted after restart. The CLI symlink and saved state stay put.
Existing installations need one installer upgrade to gain the updater.

A line under the popover header offers an available update. Otherwise, after an
update, it offers **What's new**: the `CHANGELOG.md` entries newer than the last
version whose notes were opened or dismissed. The UI embeds the changelog at build
time and records that version in `seen-version` in the state directory. A fresh
install records its version without showing notes. Configuration shows the
installed version with a **What's new** button.

You can also rerun the installer to update. It shuts down the matching engine
before replacing the bundle; managed servers and saved state survive. The installed skill only
points agents at `pinch guide`, which ships with the CLI, so updates reach agents
without rerunning `pinch setup`. Installer options include:

- `--no-modify-path`: leave shell configuration alone.
- `--version v0.1.0`: choose a published version.
- `--app /path/to/Pinch.app`: install a local bundle.

For a downloaded installer, pass options after `bash -s --`.

Public builds are currently ad hoc signed, without Apple notarization. If macOS
blocks Pinch, try opening `~/Applications/Pinch.app`, then use **System Settings →
Privacy & Security → Open Anyway** if offered. See
[Apple's approval instructions](https://support.apple.com/102445).
The installer does not remove quarantine or disable Gatekeeper.

To uninstall, run `pinch quit`, then remove `~/Applications/Pinch.app` and the
`~/.local/bin/pinch` symlink. State and logs remain in `~/.pinch`; installed
agent skills also remain. Linux and Windows are not supported, and published
builds currently target Apple Silicon.

## Separate installations

Use a named variant to test beside the normal installation:

```sh
PROFILE=debug scripts/bundle.sh --variant ui-test
scripts/install.sh --app "$PWD/dist/Pinch Ui Test.app" --no-modify-path
open "$HOME/Applications/Pinch Ui Test.app"
pinch-ui-test ps
```

This creates a separate app, bundle ID `sh.pinch.Pinch.ui-test`, CLI command,
and state directory `~/.pinch-ui-test`. Its registry, socket, logs, decisions,
onboarding, and notification permission are separate. The menu bar and popover
show the variant name. Reinstalling the same variant preserves its state and
servers; updating or quitting one installation leaves the others running.

Names start with a lowercase letter, use lowercase letters, digits, and single
hyphens, and have at most 32 characters. The installer reads the identity from
the signed bundle; optional `--variant ui-test` verifies the expected name.
Without a variant, the app uses `Pinch.app`, `pinch`, and `~/.pinch`.

`PINCH_HOME` overrides state for explicit CLI/engine testing; omit it for normal
variant use. The installer ignores an inherited override when shutting down an
installation. Variants share machine ports, so give test servers distinct ports.
They can discover one another's listeners but manage only their own registry.
Public release packaging uses the default `dist/Pinch.app`.

## Code and runtime

| Directory | Responsibility |
| --- | --- |
| `crates/proto` | Versioned newline-delimited JSON RPC and shared types |
| `crates/client` | Client requests, installation identity, engine startup, onboarding |
| `crates/engine` | Engine library plus the `pinchd` composition binary |
| `crates/macos` | Native menu bar and actionable notifications |
| `crates/cli` | Agent and terminal commands |
| `crates/ui` | Rune process list and log detail view |
| `assets/brand` | Daemon, wordmark, menu-bar artwork, and app icon |

Managed children run in their own sessions and write to log files. There is no
PTY or per-process shim. State is persisted in `state.json`; the engine re-adopts
processes by PID and start time. An adopted process's exit code may be unknown.
Managed Stop signals the process group, escalating from SIGTERM to SIGKILL after
five seconds. Quitting Pinch leaves managed processes running.

Jobs (`--job`) run to completion instead of serving a port. The engine records
each job's peak CPU and memory and keeps one run per project and name in
`job-runs.json`: the latest success, or the latest failure until one succeeds.
A project is the main checkout that its worktrees share. `settings.json` holds
**Let agents wait for each other's jobs** from Configuration, off by default;
`pinch load` reports it so agents hold a job back only when the user allows it.

The engine prewarms a resident UI and forwards menu-bar clicks over stdin. The
resident UI keeps one popover panel for its lifetime, hidden between clicks
and refreshing its snapshot every second, so a click shows it without waiting
for the engine. The panel is non-activating: it takes keyboard focus without
activating `pinch-ui`. Opening a hidden panel skips window creation, so hide it
rather than close it. The window's height follows its content, animated.
Each sampling pass scans every process outside the registry lock and groups
them by app bundle (or process name) for the whole-computer usage view. The log view strips
ANSI sequences and is not virtualized. The engine starts on demand; a launchd
agent is not implemented. The bundled macOS layer owns Sparkle updates; headless
engines and source previews do not check for updates.

### Engine and desktop boundaries

The engine library owns supervision, metrics, decisions, persistence, and Unix
socket RPC. `EngineRuntime` owns the RPC executor; it must remain alive for the
whole daemon lifetime. The `pinchd` binary selects headless operation or the
macOS shell in `crates/engine/src/desktop/`. That shell owns menu-bar handles,
notification actions, UI launching, and window anchor coordinates. Native types
must not enter the library or shared protocol.

The optional, macOS-targeted `desktop` feature is enabled by default. Building
`pinch-engine` and `pinch-cli` with `--no-default-features` excludes the desktop
shell; the daemon then runs headless even without `--headless`. Normal builds
continue to support runtime `--headless`. This is a dependency boundary, not a
Linux release or a supported Linux build.

RPC receives notification status through a supplied reader and update actions
through a supplied service. Headless mode returns `Unavailable` notifications
and rejects update actions. Engine decision callbacks only enqueue work because
they execute under the registry lock. The desktop shell synchronizes restored decisions with
banner suppression before starting sampling, then forwards subsequent changes.
Notification actions revalidate through the engine away from the native UI thread.

Socket inspection commands, executable paths, and parsing stay in
`crates/engine/src/discovery/`. The engine consumes listeners and connected ports.
The current backend remains macOS's bundled `lsof`; process supervision and
termination semantics are unchanged. Installation variant metadata remains owned
by `pinch-client::installation`, including its existing app-bundle reader.

`python3 scripts/check_architecture.py` enforces source ownership and checks the
headless CLI/engine dependency graph, including indirect dependencies, for desktop
packages. Native metrics dependencies used by `sysinfo` are allowed. CI also
compiles the CLI and engine with desktop features disabled. Source checks are
conservative text checks, including feature-gated code; keep native references
inside the owning module. Intentional ownership changes require corresponding
updates to checks and agent instructions, with a review explanation.

### Workloads and strain

Each sampling pass also groups every process into workloads, in
`crates/engine/src/workloads.rs`. A workload is one command and what it
started: a process group, since shells and agents give each command its own
group and the group survives the shell exiting. A group whose leader was
started by a non-leader process of another workload joins it, so a test
runner's detached web server belongs to the test run; group leaders that start
groups (shells, agents, terminals) stay separate. Groups led by an app bundle,
by macOS (`/System`, `/usr/libexec`, `/usr/sbin`, `/sbin`), or by another user
are not workloads; apps keep their own rows. Groups never join through an agent
CLI, so an agent's commands stay separate from its session, which is itself a
workload. Workloads Pinch started take their
managed name and agent; others name the nearest agent CLI or app above the
command, learned while its parents are alive. An engine restart forgets who
started a workload whose shell has exited.

The Mac is strained while the kernel reports warning or critical memory
pressure, or after five samples (about ten seconds) of at least 85% CPU; five
calm samples end it. The menu bar icon turns orange, red under critical
pressure, and the popover leads with the three heaviest workloads or closable
apps by the short resource. Thresholds are constants in `workloads.rs`; to
see strain locally, keep every core busy, as `pinch load` reports.

Stopping a workload is the user's click. It rechecks that each process group
still holds a process it measured (a group id is reused only once the group is
empty), SIGTERMs every group, and SIGKILLs groups still present after five
seconds. This applies whoever started the command; a
workload Pinch started is also marked stopped. Pinch keeps the last 20 stops in
`stopped-workloads.json`, and `pinch load` shows those from the last day so
agents learn why their command ended.

### Process identity

`run` and `ensure` require `--harness` or `PINCH_HARNESS`. Supported values are
`claude-code`, `codex`, `cursor`, `gemini-cli`, `copilot`, `opencode`, `zeron`,
and `terminal`. Optional `--thread-id` / `PINCH_THREAD_ID` and `--agent-id` /
`PINCH_AGENT_ID` identify sessions; Codex also reads `CODEX_THREAD_ID`.
Workspace and branch come from the working directory. Reusing a process preserves
its original attribution. Legacy unattributed entries must be stopped and
registered with a harness before they can be restarted.

`ensure` reuses an equivalent running command within the repo and rejects a
same-name process with a different command. Registered processes and discovered
listeners have separate controls. A runtime name or port does not establish
that a listener is a dev server. Stopping a discovered server from its row
requires a separate identity confirmation and rechecks PID/start time before
sending SIGTERM to that PID alone. Stopping its whole command, including
SIGKILL, goes through workloads (see above).

### Recognized processes

A server started outside Pinch belongs to an installed app, directly inside
`/Applications` or `~/Applications`, when its executable or its direct parent's
executable is inside that app. Such servers are expected without asking: they
appear in **Apps** on that app's row with their ports. Apps that start servers
themselves, such as Raycast starting `node`, qualify; terminals and editors put
a shell between themselves and what you run, so your servers stay in **Servers**.
Processes inside a repository never belong to an app. Runtimes are not apps:
bundles outside an Applications folder, such as the system `Python.app`, and
Xcode's developer tools in `Xcode.app/Contents/Developer`, which include
`/usr/bin/python3`.

Any other server started outside Pinch can be recognized until it exits. It
stays in **Servers** marked expected. Rules match PID and start time, so a
restarted process is unrecognized again; they live in `recognized.json` and
survive engine updates. Undo recognition from the row. Recognized processes still
count toward the header's running count and RAM total. Recognizing never hides
processes or changes cleanup decisions; only processes started through Pinch can
become stale.

### Cleanup suggestions

A managed process becomes eligible after two quiet hours. Log output, observed
TCP connections, process-tree CPU usage of at least 5%, and `ensure` reuse each
reset the quiet interval. Connections and metrics are sampled every two seconds,
so brief requests may be missed. RAM estimates use process-tree RSS.

The popover shows only live processes. Pending cleanup decisions appear once in
its **Stale** section, above the regular workspace groups, ordered by estimated
reclaimable RAM. A subtle heading shows the memory total and a single Stop all
action; indented rows open their logs, where individual stop controls remain.
Stop all applies to the decisions listed when clicked; new
suggestions are not included. Each answer rechecks activity; stopping also
revalidates process identity.
Stopped processes leave the list immediately; their history and logs remain
available through the CLI.

Stop all in the Stale section resolves the same decisions as Stop in
notifications and `pinch inbox`. Keep running remains available through
notifications and the CLI. Renewed activity removes the suggestion
and its notification and returns the process to its regular workspace group.
Keep lasts until the process restarts. Decisions and answers persist across
engine updates; restored decisions do not produce duplicate banners. Processes
without a pending decision receive a fresh observation interval after startup.
Discovered listeners never receive automatic stop suggestions.

macOS notification permission is required for banners. When notifications are
off, suggestions remain in the popover and `pinch inbox`. To test the quiet
interval, set `PINCH_STALE_AFTER_SECS=30` when starting an isolated engine; changing
it does not affect an already-running engine.

### Agent leftovers on disk

The engine scans for what coding agents leave on disk one minute after it
starts, every six hours, and on request (`pinch disk --refresh`, **Scan** in the
popover). It looks in each agent app's own folder (`~/.t3/worktrees`,
`~/.codex/worktrees`, `~/conductor/workspaces`, `~/.cursor/worktrees`,
`~/.grok/worktrees`, `~/.sculptor/workspaces`, vibe-kanban's temporary
worktrees, and `.claude/worktrees` in their repositories), T3 Code's chat
scratch folders, Claude Code's per-session temporary folders, and Docker
Compose containers started from an agent's folder that is now gone. Docker is
queried only when its engine already runs.

A worktree is safe to delete when nothing could be lost and its work is finished.
It is kept with uncommitted or untracked changes, detached commits no ref
contains, ignored files that tools do not recreate (`.env.local`, but not
`node_modules`), a git lock, an open or pinned thread, an agent database Pinch
could not read, activity in the last day, a process running inside it, or a
running container started from it or from its session's temporary folder.
Otherwise its thread being settled, archived or deleted (T3 Code, Codex) makes
it finished, or else a week without commits, checkouts, or staging. A scratch
folder needs its chat archived or deleted and a quiet week; a session's
temporary folder needs its session folder gone and a quiet day. Thread state
comes from the apps' private SQLite databases, read with `/usr/bin/sqlite3` in
read-only mode; a failed read keeps everything.

Verdicts publish first; sizes fill in afterwards, measured four folders at a
time at throttled disk priority and cached until a folder's fingerprint
(folder, `node_modules`, `target`, `.next`, index, and reflog times) changes.
A size is what removal frees: hard-linked files, such as pnpm's store, count
only when all their links are inside. APFS clones are not detected, so a
cloned checkout overstates. Results persist in `disk.json`. In the popover's
Disk tab, one Compose project's containers and all session folders share a row.

Deleting checks each item again first; a refusal shows as the item's reason
until the next scan. The popover hides the row as soon as the user confirms. A
worktree with changes, submodules, or a lock is refused, and its branch always
stays. Others move to `deleting/` in the state directory, `git worktree remove`
without `--force` drops git's record of them, and a background thread then
deletes their files, so space frees up shortly after the reply; the next engine
start finishes an interrupted deletion. On another volume the move fails and git
deletes the files itself. That has no short deadline, since stopping it halfway
would leave a broken checkout, and the client waits for `DeleteLeftovers`
without a read timeout. Folders move to the
Trash through macOS's `/usr/bin/trash`, so Finder's Put Back works; containers
go through `docker rm` without `-f`, keeping their volumes. A scan requested
while one runs starts again once it finishes. Discovery, judging, and removal
live in `crates/engine/src/disk/`.

`PINCH_DISK_HOME` points every scanned location at a test directory and turns
Docker off, so deleting can be tried on throwaway repositories; the
`delete_checks_again_and_removes_only_what_is_still_safe` test builds such a
home. Without it, a development engine scans and deletes in the real home:

```sh
PINCH_HOME="$PWD/target/pd" PINCH_DISK_HOME="$PWD/target/sb" target/debug/pinchd --headless
```

### Brand assets

```sh
uv run scripts/generate-brand.py
```

The generator pins Pillow and produces SVG, PNG, and ICNS assets from shared
geometry. Bundling uses the checked-in ICNS, so ordinary builds do not need image
tooling. Keep the daemon and wordmark consistent across app surfaces. Product
copy can be dry; action labels and errors must remain literal.

## Checks

```sh
python3 scripts/check_architecture.py
python3 scripts/check_changesets.py
cargo check -p pinch-engine -p pinch-cli --no-default-features --locked
cargo fmt --all -- --check
cargo clippy --workspace --locked
cargo test --workspace --locked
cargo build --workspace --locked
python3 -m unittest discover -s scripts/tests -v
pnpm check:version
bash -n scripts/bundle.sh scripts/install.sh scripts/release.sh
```

CI caches Cargo dependencies and their build outputs between runs. Its debug
builds keep file and line information for backtraces without full debugger
metadata; local development and release profiles keep their existing settings.

Add a Changeset only for changes users receive in a release:

```sh
pnpm changeset
```

Select `pinch` and an appropriate bump; use patch for fixes. Tooling, CI, tests,
docs, and refactors that preserve app behavior get none; a refactor of app
sources on a pull request takes the `skip changeset` label. Pushing a changeset
to `main` releases it; see [the release workflow](.changeset/README.md), which
lists what counts as shipping.

## Release packaging

`scripts/release.sh` packages `dist/Pinch.app` into an architecture-specific ZIP,
its SHA-256 checksum, and an installer. Set `PINCH_REPOSITORY=owner/repo` to embed
the download location. By default it packages an ad hoc signed build.

For Developer ID signing and notarization, set `SIGNING_IDENTITY` and
`NOTARY_PROFILE` (a `notarytool` keychain profile). The script signs the binaries
and bundle, notarizes, staples the ticket, and packages the result.

Pushes to `main` with changesets publish Apple Silicon releases. Signing uses these
optional repository secrets:

- `MACOS_CERTIFICATE_BASE64`: base64-encoded Developer ID Application `.p12`.
- `MACOS_CERTIFICATE_PASSWORD`: its password.
- `MACOS_SIGNING_IDENTITY`: full Developer ID Application signing identity.
- `APPLE_ID`, `APPLE_APP_PASSWORD`, `APPLE_TEAM_ID`: notarization credentials.

Changesets synchronizes the product version across package.json, Rust crates,
and app bundles. The [release workflow](.changeset/README.md) runs
`pnpm run version` and `pnpm check:version` on `main`; do not version locally.

### In-app update packaging

`scripts/fetch-sparkle.sh` downloads the pinned Sparkle distribution and verifies
its SHA-256. Bundling embeds the framework, its license, and a small Objective-C
bridge. Rust loads the bridge only from the app bundle; ordinary Cargo builds do
not need Sparkle. Native updater calls stay on the AppKit thread. The desktop
shell supplies an update service to the RPC runtime; headless engines use its
unavailable default. Variants omit updates unless explicitly built with
`PINCH_UPDATE_FEED_URL` for isolated testing.
Never point a variant at the stable feed, which contains the default app identity.

The public update key is `native/updater/public-key.txt`. Its private key is stored
in the local Keychain under account `sh.pinch.Pinch`, and in the repository secret
`SPARKLE_PRIVATE_KEY`. Keep a secure backup; do not regenerate it on each release.
To provision another machine, use Sparkle's `generate_keys` import/export commands.
No private key belongs in the repository. Replacing the public key requires a
planned key migration so existing installations can still verify updates.

Release packaging signs the ZIP and checks the signature against the embedded
public key. It generates `appcast.xml` with that version's Changesets release
notes and an immutable, version-specific download URL. The workflow uploads the
feed to the release it publishes. The app reads `/releases/latest/download/appcast.xml`,
so drafts and prereleases are not offered, and publishing a stable release makes
its feed available without a separate deployment. Until the first release with
an appcast is published, manual checks report a feed-download error.

Developer ID signing additionally signs Sparkle's nested helpers before signing
and notarizing the containing app. Apple signing credentials are separate from
the Sparkle key and still need to be configured for notarized public releases.

For an isolated updater exercise, build a named variant with an explicit local
feed URL, then package a higher-version copy with the same variant identity and
public key. Sign its ZIP with the Keychain key and serve the test feed through a
Pinch-managed local server. Use the installed variant's update button and confirm
that the app version changes, the old UI exits, and a managed server retains its
PID and responds after relaunch. Source preview verification cannot cover this.
