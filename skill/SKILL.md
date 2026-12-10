---
name: pinch
description: Start, find, read logs from and stop dev servers (pnpm dev, next dev, vite, etc.) and long-running jobs (test suites, builds, type checks) through the `pinch` CLI instead of running them directly. Use whenever you need a dev server, a port, server logs, or are about to run a command that takes more than about a minute, so other agents can see it, you never start duplicates, and you never leave forgotten servers running.
---

# pinch: dev servers and jobs

Never start a dev server directly (`pnpm dev`, `npm run dev`, `next dev`, ...).
Start it through `pinch` so it is registered and nobody starts a duplicate.

- Start or reuse: `pinch ensure --harness codex --name web --wait -- pnpm dev`
  Set `--harness` to your actual harness (`claude-code`, `codex`, `cursor`,
  `gemini-cli`, `copilot`, `opencode`, `zeron`); manual starts use `terminal`.
  Include `--thread-id` / `--agent-id` when known; do not invent IDs. Environment alternatives are
  `PINCH_HARNESS`, `PINCH_THREAD_ID`, `PINCH_AGENT_ID`; Codex also reads
  `CODEX_THREAD_ID`. Repository/worktree and branch are captured automatically.
  Idempotent. If `web` already runs in this repo you get the existing one back.
  `--wait` blocks until it is listening and prints the port.
- See everything: `pinch ps` (add `--json` for machine-readable output).
  Check it before starting anything on a port.
- Read output: `pinch logs web --tail 100` (also `--follow`, `--grep error`).
  Works for servers other agents started too.
- Restart or stop: `pinch restart web`, `pinch stop web`. Stop the servers you
  started when you are done with them.
- Port already taken? Run `pinch ps`. It also lists servers started outside
  pinch ("foreign"). Do not kill processes you did not start without asking.
- If the user is asked whether to kill a stale server, `pinch inbox` shows the
  pending decisions. Leave them to the user.

## Jobs

Run commands that take more than about a minute (test suites, builds, type
checks) as pinch jobs so other agents on this machine can see them. Run quick
commands directly: a job's output goes to its log, not your terminal.

1. Check first: `pinch load` (or `--json`). It shows machine CPU, available
   RAM and memory pressure; every running job from any agent or worktree with
   its usage and estimated time left; the biggest processes pinch did not
   start; what this project's jobs cost in their last successful run; and
   whether the user lets agents wait for each other.
2. Only the user decides whether you may hold a job back. If `pinch load`
   says waiting is off (`"agents_wait_for_jobs": false`), start your job right
   away; never delay or skip it on your own because of machine load. If
   waiting is allowed, judge from those numbers whether your job fits beside
   what is running, for example its last peak memory against available RAM
   and memory pressure. If it does not, `pinch wait <id>` on the job in your
   way, then check again.
3. Start: `pinch ensure --job --harness claude-code --name e2e --wait -- pnpm test:e2e`.
   In the same checkout, an identical job that is already running is joined
   instead of started twice. Its result may predate your latest edits.

`pinch wait <id>` on a job blocks until it finishes. It exits 0 when the job
exits 0, 1 when it fails or ends without an exit code, and 124 when
`--timeout-secs` runs out. Jobs keep running if your command times out, so
waiting again is safe. Use the ID from `pinch load` or `pinch ps` for another
agent's job, since names repeat across worktrees. Read results with
`pinch logs <id> --tail 200`.
