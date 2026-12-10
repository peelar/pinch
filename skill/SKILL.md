---
name: pinch
description: Start, find, read logs from and stop dev servers (pnpm dev, next dev, vite, etc.) and heavy jobs (end-to-end test suites, full test runs, large builds) through the `pinch` CLI instead of running them directly. Use whenever you need a dev server, a port, server logs, or are about to run a resource-heavy job, so you never start duplicates, overload the machine while other agents run jobs, or leave forgotten servers running.
---

# pinch: dev servers and heavy jobs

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

## Heavy jobs

Other agents may be running heavy jobs on this machine. Run end-to-end suites,
full test runs and large builds as pinch jobs so everyone can see them.

1. Check first: `pinch load` (or `--json`). It shows machine CPU, RAM and
   memory pressure, every running job from any agent or worktree with its
   usage and estimated time left, what this project's jobs peaked at in their
   last successful run, and whether the user lets agents wait for each other.
2. Only the user decides whether you may hold a job back. If `pinch load`
   says waiting is off (`"agents_wait_for_jobs": false`), start your job right
   away; never delay or skip it on your own because of machine load. If
   waiting is allowed and memory pressure is not normal, or available RAM is
   below the job's last peak memory, wait for the running job that uses the
   most: `pinch wait <id>`. Then check again.
3. Start: `pinch ensure --job --harness claude-code --name e2e --wait -- pnpm test:e2e`.
   In the same checkout, an identical job that is already running is joined
   instead of started twice. Its result may predate your latest edits.

`pinch wait <id>` on a job blocks until it finishes. It exits 0 when the job
exits 0, 1 when it fails or ends without an exit code, and 124 when
`--timeout-secs` runs out. Jobs keep running if your command times out, so
waiting again is safe. Use the ID from `pinch load` or `pinch ps` for another
agent's job, since names repeat across worktrees. Read results with
`pinch logs <id> --tail 200`.
