# Coming from Claude, Cursor, or Codex?

Your settings, rules, and skills carry over. `mlx-agent` reads the same
project conventions other coding agents use, and imports the rest.

## Picked up automatically

- **Rules & instructions** — `AGENTS.md`, `CLAUDE.md` (including nested
  files), and `*.md` rules under `.claude/rules/` and `.cursor/rules/`.
- **Skills & custom commands** — `~/.claude/skills/`, `~/.claude/commands/`,
  `~/.cursor/skills/`, and their project-level twins. Flat command `.md`
  files become slash commands here too.
- **MCP servers** — from `~/.claude.json`, `.cursor/mcp.json`, and project
  `.mcp.json`.
- **Hooks** — from `.claude/settings.json`, including tool aliases like
  `Bash`, `Edit`, and `Read`, so most hooks run unchanged.

## One-step import

**`/import-claude`** scans your `~/.claude` settings — permissions, env
vars, MCP servers, hooks — and shows a checkbox preview; confirming writes
the selected items into `~/.mlx-agent/config.toml`. Re-run it anytime.

## Resume foreign sessions

`resume-claude`, `resume-codex`, and `resume-cursor` ship bundled in
`~/.mlx-agent/bundled/skills/` by default. When `[compat.<vendor>] sessions = true`
(default), `/resume` auto-scans recent Claude Code and Codex sessions and
the welcome screen offers **`Ctrl+U`** for one from the last 10 minutes
(opt out via `[compat.<vendor>] sessions = false` or `[skills] disabled = [...]`).
Resume Cursor sessions manually with **`/resume-cursor <id-or-path>`**.

## Check what was discovered

Run **`mlx-agent inspect`** (or `mlx agent inspect`) in a repo to see every
rules file, skill, and MCP server picked up, tagged by source. Toggle each
source under `[compat.claude]`, `[compat.codex]`, or `[compat.cursor]`.

*Go deeper: `/docs Project Rules (AGENTS.md)`, `/docs Skills`, or `/docs MCP Servers`*
