# Agent rules

- Read and follow [CLAUDE.md](CLAUDE.md) before working here.
- Before delivering a feature, run `PROFILE=debug scripts/bundle.sh` and
  `scripts/install.sh --app "$PWD/dist/Pinch.app" --no-modify-path`. Relaunch
  `~/Applications/Pinch.app` and verify the feature there. A development preview
  alone is insufficient. Preserve app state and running managed servers.
- Changesets are release notes, and every one becomes a release when it reaches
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
- Follow [engine ownership rules](DEVELOPMENT.md#engine-and-desktop-boundaries).
  Keep desktop/native imports in `crates/engine/src/desktop/`. The engine library
  and RPC server must not depend on the desktop shell.
- Keep socket inspection commands and parsing in `crates/engine/src/discovery/`.
- Decision callbacks hold the registry lock. Enqueue work; never block or call
  back into the engine.
- Synchronize restored decisions before starting the sampler.
- Run `python3 scripts/check_architecture.py` and
  `cargo check -p pinch-engine -p pinch-cli --no-default-features --locked`
  alongside normal checks. Never bypass them with allowlists or feature flags.
