# Where to Go Next

You know enough to be productive. When you want more:

## Built-in help

- **`/help`** or **`Ctrl+P`** — every command, shortcut, and skill, searchable.
- **`/docs`** — the full How-to Guides inside the TUI (`/docs web` opens the
  online `mlx-node` docs). Covers custom models, MCP servers, hooks,
  subagents, headless scripting, permissions, and troubleshooting.
- **Ask `mlx-agent` itself** — it can read its extracted user guide in
  `~/.mlx-agent/docs/user-guide/` and help configure itself.

## Good habits

- Sessions save automatically. Resume the latest with `mlx agent -c` (or
  `mlx-agent -c`), or pick one with `/resume` (`Ctrl+R`).
- Prefer native terminal scrollback? Launch with **`--minimal`** or run
  `/minimal` inside a session.
- Long session filling up? **`/compact`** frees context; **`/context`**
  shows token usage; **`/recap`** summarizes where things stand.
- Automate in scripts or CI: `mlx agent -p "summarize TODOs" --output-format json`
  (or `mlx-agent -p ...`) runs headless.
- Update the managed binary with **`mlx agent update`** (or Portato's built-in
  updater), and run **`/doctor`** if terminal keys or colors look off.

## Reopen this tutorial

Type **`/tutorial`** anytime.

Now go build something.
