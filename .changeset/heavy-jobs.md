---
"pinch": minor
---

Agents can now take turns on heavy jobs such as end-to-end test suites. Start one with `pinch ensure --job`, and `pinch load` shows machine CPU, RAM and memory pressure, every running job from any agent or worktree with its usage and estimated time left, and what the project's jobs peaked at in their last successful run. Agents hold a job back for other agents' jobs only when you turn on **Wait for each other's heavy jobs** in Configuration, which now groups its settings into sections. `pinch wait` on a job blocks until it finishes and exits with its result. `pinch ps` now shows machine load and process IDs, and the popover labels running jobs. Run `pinch setup` to update installed agent skills.
