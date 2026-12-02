# Make It Yours

## The easiest way: just ask

`mlx-agent` knows its own capabilities and can edit its own config. Try:

- *"add the Postgres MCP server for our local db"*
- *"switch to a light theme"*
- *"write an AGENTS.md for this repo"*

If you'd rather configure things manually, everything has a command too.

## Teach your project: AGENTS.md

Drop an `AGENTS.md` in your repo root with build commands, conventions, and
gotchas. `mlx-agent` loads it automatically on every session — the single
highest-leverage customization:

```markdown
# My Project
- Run tests with `pnpm test`
- Never edit files under generated/
```

## Themes, models, and extensions

- **`/theme`** — pick a theme (or `auto` to follow your OS); **`/settings`**
  (`F2`) edits `~/.mlx-agent/config.toml`; **`/vim-mode`** enables vim keys.
- **`/model`** — switch between local MLX checkpoints from `/v1/models` and
  custom BYOK endpoints configured in `~/.mlx-agent/config.toml`.
- **Skills** (`/skills`), **MCP servers** (`/mcps`), **hooks** (`/hooks`),
  **plugins** (`/plugins`), and **Rhai workflows** (`/workflows`).

Start with `AGENTS.md` and a theme; layer on MCP servers and hooks as needed.

*Go deeper: `/docs Project Rules (AGENTS.md)`, `/docs Skills`, or `/docs MCP Servers`*
