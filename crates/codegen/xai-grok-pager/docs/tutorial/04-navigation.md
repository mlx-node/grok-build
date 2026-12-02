# Finding Your Way Around

The fullscreen TUI has three parts: the **scrollback** (the conversation),
the **prompt** below it, and the **shortcuts bar** at the bottom. Panes for
todos and background tasks slide in when you need them.

## Focus & scrolling

- **`Tab`** — switch focus between the prompt and the scrollback.
- **`↑`/`↓`** — select the previous/next entry in focused scrollback.
- **`Shift+←`/`Shift+→`** — jump between turns (your prompts).
- **`PageUp`/`PageDown`** — scroll by page directly from the prompt.
- **`←`/`→`** — collapse/expand long tool output; **`Enter`** opens the
  selected entry in a fullscreen viewer.

## Panes & screen modes

- **`Ctrl+T`** — toggle the **todos pane** (`mlx-agent`'s live task list).
- **`Ctrl+G`** — toggle the **tasks pane** (background commands, subagents,
  and watchers).
- **`/minimal`** (or launch with `--minimal`) — switch to scrollback-native
  mode that writes straight to your terminal buffer; **`/fullscreen`**
  switches back.
- **`/vim-mode`** — switch the scrollback to `j`/`k`, `g`/`G`, and friends.

*Go deeper: `/docs Keyboard Shortcuts`*
