# Slash Commands

Type `/` on an empty prompt to open a searchable menu of commands and
user-invocable skills. Essentials for day one:

| Command | What it does |
|---------|--------------|
| `/help` | Browse every command and keyboard shortcut |
| `/model` | Switch local MLX or custom models (`/effort` sets reasoning) |
| `/resume` | Pick up a previous (or foreign) session |
| `/new` | Start a fresh session |
| `/compact` | Compress conversation history to free up context |
| `/btw` | Ask a side question *without* interrupting the current turn |
| `/recap` | Summarize the session so far |
| `/rewind` (`/undo`) | Rewind the conversation to an earlier turn |
| `/usage` | Inspect local session token and cost usage |
| `/docs` | Open the built-in How-to Guides (or `/docs web`) |

Two power moves worth remembering:

- **`/compact`** frees context; check usage anytime with **`/context`** —
  `mlx-agent` also auto-compacts as the window fills.
- **`/rewind`** (or **`/undo`**) drops later conversation turns while
  leaving your files untouched.

## The command palette

Press **`Ctrl+P`** (or `?` in scrollback) for one searchable palette of
every command, shortcut, and skill. Press **`Ctrl+.`** (or `Ctrl+X`) for
the full shortcuts cheatsheet.

*Go deeper: `/docs Slash Commands`*
