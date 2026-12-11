---
"pinch": minor
---

When your Mac struggles, Pinch shows what is causing it. While macOS reports memory pressure, or the CPU stays maxed out for about ten seconds, the menu bar icon turns orange (red when memory is critical) and the popover opens with the workloads and apps using the most, each with a Stop or Quit button. A workload is a command and everything it started; Pinch now finds every one on your Mac by watching processes, whether or not it was started through Pinch, and names the agent or app that started it and its project. Stop ends a workload, forcing it after five seconds if it doesn't quit. The usage view lists workloads beside apps. `pinch load` shows whether the Mac is strained, the heaviest workloads from anyone, and what you stopped and why, so agents don't rerun it unchanged.
