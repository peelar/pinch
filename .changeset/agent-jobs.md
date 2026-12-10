---
"pinch": minor
---

Agents can now see each other's long-running jobs, such as test suites and builds. Start one with `pinch ensure --job`. `pinch load` shows machine CPU, RAM and memory pressure, every running job from any agent or worktree with its usage and estimated time left, the biggest processes Pinch did not start, and what the project's jobs cost in their last successful run. Agents hold a job back for other agents' jobs only when you turn on **Let agents wait for each other's jobs** in Configuration, which now groups its settings into sections. `pinch wait` on a job blocks until it finishes and exits with its result. `pinch ps` now shows machine load and process IDs, and the popover labels running jobs. Run `pinch setup` to update installed agent skills.
