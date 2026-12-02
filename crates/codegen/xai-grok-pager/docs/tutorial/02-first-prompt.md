# Your First Prompt

`mlx-agent` is a local-first terminal coding agent (part of `mlx-node` and
Portato) that reads your code, runs commands, and edits files right in your
terminal — backed by local MLX models or your own API endpoints.

Type what you want and press `Enter`. Responses, shell commands, diffs, and
inline Unicode Mermaid diagrams stream into the **scrollback** above.

## Keep typing while the agent works

While a turn is running, `Enter` **queues** your next message instead of
interrupting. Change your mind? Press `Enter` on an empty prompt to stop the
current turn and send the queued message right away.

## You are always in control

- **`Ctrl+C`** — cancel a running turn (with a draft, the first press only
  clears it). `Esc` does not cancel; it reminds you to use `Ctrl+C`.
- **`Esc Esc`** while idle — clear the prompt; with an empty prompt, open
  the rewind picker instead. Cleared something by accident? `Ctrl+Z` undoes.
- **`Ctrl+Q`** — quit (`Ctrl+D` in VS Code-family terminals), press twice.

The **shortcuts bar** at the bottom always shows the keys relevant to what
you're doing right now — when in doubt, look down.

*Go deeper: `/docs Getting Started`*
