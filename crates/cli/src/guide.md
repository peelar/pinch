# How to use pinch

This guide ships with the installed `pinch`, so it matches its version.

Never start a dev server directly (`pnpm dev`, `npm run dev`, `next dev`, ...).
Start it through `pinch` so it is registered and nobody starts a duplicate.

- Start or reuse: `pinch ensure --harness <yours> --name web --wait -- pnpm dev`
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
   RAM and memory pressure, and whether the Mac is strained; every running job
   from any agent or worktree with its usage and estimated time left; the
   heaviest workloads on the machine (a command and everything it started),
   whoever started them; the biggest apps;
   what this project's jobs cost in their last successful run; and whether the
   user lets agents wait for each other.
2. Only the user decides whether you may hold a job back. If `pinch load`
   says waiting is off (`"agents_wait_for_jobs": false`), start your job right
   away; never delay or skip it on your own because of machine load. If
   waiting is allowed, judge from those numbers whether your job fits beside
   what is running, for example its last peak memory against available RAM
   and memory pressure. If it does not, `pinch wait <id>` on the job in your
   way, then check again.
3. Start: `pinch ensure --job --harness <yours> --name e2e --wait -- pnpm test:e2e`.
   In the same checkout, an identical job that is already running is joined
   instead of started twice. Its result may predate your latest edits.

`pinch wait <id>` on a job blocks until it finishes. It exits 0 when the job
exits 0, 1 when it fails or ends without an exit code, and 124 when
`--timeout-secs` runs out. Jobs keep running if your command times out, so
waiting again is safe. Use the ID from `pinch load` or `pinch ps` for another
agent's job, since names repeat across worktrees. Read results with
`pinch logs <id> --tail 200`.

## When the user stops your work

Pinch shows the user every heavy workload on the machine, including commands
you ran directly, and lets them stop it. A stopped workload ends as if killed
(SIGTERM, then SIGKILL after five seconds). If a command of yours ended that
way, check `pinch load`: under "STOPPED BY THE USER" it lists what the user
stopped, when, and whether the Mac was strained. The user stopped it on
purpose. Don't rerun it unchanged: run a smaller part of it (fewer test
workers, one package), or ask the user.

## Disk

`pinch disk` lists what agents left on disk: worktrees, chat scratch folders,
session temporary folders, and stopped containers whose folder is gone. Each
entry says whether Pinch can safely delete it and why. Deleting anything is the
user's decision: run `pinch disk delete` only when the user asks you to.
