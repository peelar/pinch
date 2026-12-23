# pinch

## 0.9.2

### Patch Changes

- 071734b: Pinch starts when reopened right after quitting

  Reopening Pinch within a tenth of a second of quitting could leave it not running at all.

## 0.9.1

### Patch Changes

- bfada37: Delete worktrees from the Disk tab without the wait

  The row disappears as soon as you confirm, and you can delete the next one right away. Pinch removes the files in the background; if a worktree turns out not to be safe to delete, its row comes back with the reason.

## 0.9.0

### Minor Changes

- 182eb44: See and delete what coding agents left on disk

  The new **Disk** tab lists old agent worktrees, temporary folders, and stopped containers, and deletes the ones that are safe: branches and volumes stay, folders go to the Trash. Agents can use `pinch disk`.

## 0.8.0

### Minor Changes

- 76042ed: See what changed after each update

  After Pinch updates, the popover offers the release notes since you last looked. Configuration keeps them one click away, next to the installed version.

## 0.7.1

### Patch Changes

- 9b80e2f: Keep the popover a menu bar app everywhere: it no longer brings itself to the
  front when Pinch starts, and builds run outside Pinch.app no longer show a Dock
  icon or a Command-Tab entry.

## 0.7.0

### Minor Changes

- 0e5a554: When your Mac struggles, Pinch shows what is causing it. While macOS reports memory pressure, or the CPU stays maxed out for about ten seconds, the menu bar icon turns orange (red when memory is critical) and the popover opens with the workloads and apps using the most, each with a Stop or Quit button. A workload is a command and everything it started; Pinch now finds every one on your Mac by watching processes, whether or not it was started through Pinch, and names the agent or app that started it and its project. Stop ends a workload, forcing it after five seconds if it doesn't quit. The usage view lists workloads beside apps. `pinch load` shows whether the Mac is strained, the heaviest workloads from anyone, and what you stopped and why, so agents don't rerun it unchanged.

## 0.6.1

### Patch Changes

- 81d5ad6: Rebuild the popover with Rune. It looks the same, fits its content instead of
  estimating its height, resizes smoothly between screens, and keeps your place
  in the log view when you scroll up instead of jumping to new output.

## 0.6.0

### Minor Changes

- 8db6e0e: `pinch guide` prints the agent instructions for the installed version. The pinch skill is now a short pointer to it, so agents get updated instructions with each Pinch update instead of after rerunning `pinch setup`. Run `pinch setup` once more to install the short skill.

## 0.5.0

### Minor Changes

- b9a9ce9: Agents can now see each other's long-running jobs, such as test suites and builds. Start one with `pinch ensure --job`. `pinch load` shows machine CPU, RAM and memory pressure, every running job from any agent or worktree with its usage and estimated time left, the biggest processes Pinch did not start, and what the project's jobs cost in their last successful run. Agents hold a job back for other agents' jobs only when you turn on **Let agents wait for each other's jobs** in Configuration, which now groups its settings into sections. `pinch wait` on a job blocks until it finishes and exits with its result. `pinch ps` now shows machine load and process IDs, and the popover labels running jobs. Run `pinch setup` to update installed agent skills.

## 0.4.1

### Patch Changes

- 22b279c: Servers an installed app runs itself, such as Raycast's, now appear under that app automatically instead of asking you to recognize the app. Pinch attributes a server to an app only when the app's executable runs it directly, so servers you start from a terminal or editor stay in Servers. The Recognize app action and the Recognized apps list in Configuration are gone; any other server can still be recognized until it exits.
  Servers run by Xcode's `/usr/bin/python3` are now named after Python instead of Xcode.

## 0.4.0

### Minor Changes

- 26b6b1d: The popover is now one list in two parts: Servers, grouped by agent session with stale and outside-Pinch servers marked on their rows, and Apps, which shows heavy apps with their real icons beside your dev servers. Close apps from the list, and when an agent drives its own browser, Pinch lists that instance separately from yours and can close just that one. Recognized apps appear under Apps with the servers they run, and stopping a discovered server now confirms on its row.

## 0.3.0

### Minor Changes

- eb578c5: Click the CPU or RAM meter to see which apps are using your computer, with each app's helper processes added together, and quit an installed app from there. The RAM meter now follows macOS memory pressure instead of turning red whenever memory looks full.

### Patch Changes

- eb578c5: Open and close the popover reliably from the menu bar: it now takes keyboard focus, closes on Escape and when you click elsewhere, and no longer waits for the engine. Pinch also no longer grows by several megabytes each time the popover opens.
- 468052e: Open the popover reliably from the menu bar icon and from notification clicks.

## 0.2.4

### Patch Changes

- 8fd1e80: Return to the process list after stopping a process and distinguish neutral Stop buttons from red Remove buttons.

## 0.2.3

### Patch Changes

- 5b2d8fb: Show stale processes first in a compact, indented list with Stop all, hide exited processes, and remove the Snooze action from the app, notifications, and CLI.
- 46a5c3d: Recognize expected processes without hiding them: persistent rules for installed apps and per-process rules for everything else. A collapsed Recognized section keeps them visible, stoppable, and included in totals. Rename processes outside Pinch to Unrecognized, use icon row actions with tooltips, and list recognized apps in Configuration.

## 0.2.2

### Patch Changes

- 2b6c838: Add signed in-app updates with a single-row footer, a configuration panel for automatic update checks, release notes, and user-approved installation that preserves managed servers.
- cd18cb8: Keep Cargo.lock synchronized during version bumps and reject stale locks in version checks.

## 0.2.1

### Patch Changes

- 8c24f34: Allow removing stopped processes from their detail view and return to the list after successful removal.
- 8c24f34: Apply the daemon identity with original app and menu bar icons, high-contrast acid and neutral themes, a pixel wordmark, and concise product copy.

## 0.2.0

### Minor Changes

- 648b784: Require an explicit agent harness for new processes, persist thread and agent metadata, and group registered processes by harness, workspace, branch, and session in the app and CLI. Use compact harness icons with worktree and thread annotations in the app, with full metadata on hover.
- af73d23: Support named side-by-side app installations with isolated state, CLI commands, and macOS notification identities.

### Patch Changes

- 0f62571: Keep a visible gap between the process list and footer, including when the list scrolls.
- 2d91d9f: Show the Cloudflare icon for cloudflared processes.
- 31bfd30: Run GitHub Actions tooling on Node.js 24 and select Node.js 24 explicitly for CI version checks.
- f786b2a: Identify discovered listeners by repository and parent app, and add runtime icons for Node, Python, package managers, and Cargo.
- bc931d4: Allow stopping discovered listeners through the shared × action with explicit identity review and a live process identity check. Send SIGTERM only to the selected PID.
- beff4a5: Add a development watcher that rebuilds and restarts an isolated preview on source changes, with a UI preview mode that stays open when it loses focus.
- e06439d: Keep stop confirmation actions visible and collapse process details into an accordion.
- 1fdc8ca: Improve secondary text and label contrast on translucent backgrounds in light and dark mode.
- 3253f32: Keep the menu bar UI ready between openings, show compact system CPU and RAM meters with hover details, and label process CPU, RAM, and uptime more clearly. Allow stopped managed entries to be cleared from the list.
- af73d23: Make stale-process suggestions account for recent use, estimate RAM savings, and keep native notifications in sync with persistent decisions. Ignore cached CPU readings once a process stops accumulating CPU time, so an earlier burst cannot suppress suggestions forever.
- fd48080: Sort each process list by descending CPU usage, then RAM, with stopped entries last.
- 85a1d2f: Require a changeset with a Pinch version bump on every pull request, except the automated version PR.
- 84c0d6b: Show a compact, always-visible × button for stopped jobs in the popover process list.

  Tighten stopped job rows and use the existing status dot instead of a separate stopped label.

  Use green status dots for all running processes, including discovered listeners.

## 0.1.0

Initial release: managed dev servers, shared logs, process discovery, stale-server
decisions, a macOS menu bar app, and agent setup for Claude Code and Codex.
