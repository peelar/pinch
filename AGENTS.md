# pinch

Read [DEVELOPMENT.md](DEVELOPMENT.md) for setup, runtime behavior, and release
workflows. Keep it current when those change.

- Rust workspace, edition 2024. Crates live in `crates/`; shared deps go in
  `[workspace.dependencies]`.
- The UI is built with Rune (github.com/anomalyco/rune, MIT), pinned to a `dev`
  rev. Bump `rune` and every `[patch.crates-io]` entry in the root `Cargo.toml`
  together, at one rev. Start from Rune's examples and `crates/rune/README.md`
  before writing UI from scratch, and check UI changes headlessly
  (`pinch-ui --dev --snap out.png`, see DEVELOPMENT.md).
- The owner is new to Rust: briefly explain non-obvious Rust choices
  (ownership, lifetimes, async, unsafe/objc2) in PR descriptions or chat,
  not in code comments.
- Agent instructions live in `crates/cli/src/guide.md` (`pinch guide`). Keep
  `skill/SKILL.md` a short pointer: installed skills change only when users
  rerun setup.
- Before finishing a change: `cargo fmt`, `cargo clippy --workspace`,
  `cargo test --workspace`, plus the boundary checks below.

## Local development preview

- For Rust UI and engine iteration, use `pnpm dev` (or `python3 scripts/dev.py`)
  instead of manually rebuilding and relaunching the installed app after each edit.
- Reuse an existing watcher for this checkout; the script rejects duplicates.
  It watches Rust sources and Cargo configuration, rebuilds incrementally, and
  restarts only changed components. Failed builds keep the previous preview.
- The preview uses a standalone UI that stays open on blur, a headless engine,
  and separate state in `target/pinch-dev/state`. To inspect or populate it, use
  `PINCH_HOME="$PWD/target/pinch-dev/state" target/pinch-dev/pinch ...`.
  The installed app and its state are separate from this preview.
- Verify changes against the refreshed preview as you iterate.
- Stop a watcher you started when verification is complete unless the user wants
  it left running. Ctrl-C cleans up the preview UI and engine; managed processes
  survive, so stop any test processes you started through the development CLI.

## Verifying the installed app

Before delivering a feature, run `PROFILE=debug scripts/bundle.sh` and
`scripts/install.sh --app "$PWD/dist/Pinch.app" --no-modify-path`. Relaunch
`~/Applications/Pinch.app` and verify the feature there. The preview alone is
insufficient: it does not cover the menu bar, notifications, signing, or
packaging. Preserve app state and running managed servers.

## Changesets

Changesets are release notes, and every one becomes a release when it reaches
`main`. Add one only when users receive the change: app sources in `crates/`
(not tests), `native/`, `assets/brand/`, `skill/`, Cargo files, or the
installer scripts. Never add one for tooling, CI, tests, docs, or refactors
that keep app behavior the same.

- Run `pnpm changeset`, bump `pinch` (patch for fixes), and commit the file in
  the same commit as the change it describes. The release refuses a changeset
  whose commit ships nothing.
- Write it for users, who read it in **What's new**: a title of at most 60
  characters, then optionally one paragraph of at most 280.
- Before pushing to `main`, run
  `python3 scripts/check_changesets.py --since origin/main`.
- See [.changeset/README.md](.changeset/README.md).

## Engine and desktop boundaries

Follow the ownership rules in [DEVELOPMENT.md](DEVELOPMENT.md#engine-and-desktop-boundaries).
Keep desktop/native imports in `crates/engine/src/desktop/`; the engine library
and RPC server must not depend on the desktop shell. Socket inspection commands
and parsing belong in `crates/engine/src/discovery/`. Decision callbacks run
under the registry lock: enqueue work, never block or call back into the engine.
Synchronize restored decisions before starting the sampler.

Run `python3 scripts/check_architecture.py` and
`cargo check -p pinch-engine -p pinch-cli --no-default-features --locked` with the
normal checks. Never bypass these checks with allowlists or feature flags.
If ownership changes intentionally, update the checks and these rules together
and explain the change. This separation does not imply Linux support.
