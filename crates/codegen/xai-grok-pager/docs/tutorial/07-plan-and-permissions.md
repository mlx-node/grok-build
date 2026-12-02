# Plan Mode & Permissions

`mlx-agent` asks before doing anything risky — and can plan before writing
code.

## Permissions

When `mlx-agent` wants to edit a file, call an MCP tool, or run a write or
network shell command, it pauses and asks: allow once, always allow that
pattern (remembered per project in `~/.mlx-agent/sessions/<scope>/permission.toml`,
or `permission_<client>.toml` per client — not `config.toml`; see
`/docs Permissions and Safety` / `22-permissions-and-safety.md`), or deny.

Read-only tools (`read_file`, `grep`, `list_dir`) and safe read-only shell
commands (`ls`, `git status`, `rg`, …) never prompt. Chained commands are
checked piece by piece — `ls && rm -rf tmp` still prompts for `rm`.

Trust the session? **`/always-approve`** (or **`Ctrl+O`**) skips prompts.

## Plan mode

For larger or ambiguous changes, enter **plan mode**: `mlx-agent` explores
the codebase read-only and presents a plan for approval *before* editing.

- **`Shift+Tab`** (prompt focused) cycles modes: Normal → Plan → Auto →
  Always-approve (Auto appears when `[auto_mode] enabled = true`).
- **`/plan`** enters plan mode; `/plan <task>` plans that task directly.

In the plan viewer: `a` approves, `c` adds a line comment, `s` requests
changes — iterate until the plan is right, then implement.

## Background long commands

A build or test run hogging the turn? **`Ctrl+B`** moves it to the
background so you can keep working (`Ctrl+G` opens the tasks pane).

*Go deeper: `/docs Plan Mode` or `/docs Permissions and Safety`*
