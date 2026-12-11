<img src="assets/brand/app-icon.png" alt="Pinch daemon" width="96" height="96">

# pinch

<img width="391" height="633" alt="CleanShot 2026-10-16 at 12 36 27@2x" src="https://github.com/user-attachments/assets/b895eba0-da5d-45d2-861e-3cf9d5680411" />

**Your agents start things. Pinch keeps count.**

A tiny daemon with an unreasonable commitment to your RAM. Pinch keeps your
agents' dev servers accounted for: who started them, where they're listening,
and what they're eating. When something looks forgotten, it asks whether you
still need it.

- **One server is enough.** Agents reuse existing servers instead of starting duplicates.
- **Take turns on long-running jobs.** Agents see each other's test runs and
  builds, what they cost, and how busy the machine is. You decide whether they
  may wait for each other.
- **Know what's running.** Ports, logs, CPU, memory, and agent attribution in
  your menu bar.
- **See what's slowing your Mac.** When memory or CPU runs out, the menu bar
  icon changes color and the popover lists the workloads (a command and
  everything it started) and apps causing it, with a Stop button, whether or
  not they were started through Pinch.
- **Clean up on your terms.** Stop unused processes or keep them running. Your servers survive
  Pinch updates and restarts.

## Get Pinch

macOS 13+ · Apple Silicon

```sh
curl -fsSL https://github.com/peelar/pinch/releases/latest/download/install.sh | bash
```

Open **Pinch** from `~/Applications` and click **Install skill** to connect
your detected Claude Code and Codex installations. Your agents handle the CLI;
you keep an eye on things from the menu bar.

Builds are currently ad hoc signed. If macOS blocks the app, see
[installation help](DEVELOPMENT.md#install-and-update).

Pinch checks for updates and shows an update button in the menu bar popover.
You choose when to install and relaunch; managed servers keep running.

[Agent instructions](docs/agent-instructions.md) ·
[Development](DEVELOPMENT.md) ·
[Releases](https://github.com/peelar/pinch/releases) ·
[Contributing](CONTRIBUTING.md) ·
[MIT license](LICENSE)
