# Telling agents to use pinch

Paste this into a project's `AGENTS.md` / `CLAUDE.md` (or your global one):

```markdown
## Dev servers and long-running commands

Before you start a dev server or a command that takes more than about a minute
(test suites, builds, type checks), run `pinch guide` and follow it.
```

`pinch guide` prints the full instructions for the installed version, so this
snippet and the installed skill stay current when Pinch updates.

## Make it stick (optional)

Instructions get ignored sometimes. A Claude Code `PreToolUse` hook can block
bare dev-server commands and point the agent at `pinch ensure`:

```jsonc
// .claude/settings.json
{
  "hooks": {
    "PreToolUse": [
      {
        "matcher": "Bash",
        "hooks": [{ "type": "command", "command": "~/.pinch/hooks/block-bare-dev.sh" }]
      }
    ]
  }
}
```

The hook script reads the tool call on stdin and, when `tool_input.command`
matches `(pnpm|npm run|yarn|bun run) dev` or `next dev` and doesn't start with
`pinch`, exits with code 2 and a message like
"Use `pinch ensure --harness codex --name web -- pnpm dev` instead." (Not written yet.)
