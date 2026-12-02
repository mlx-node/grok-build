# Attach Files, Images & Paste

The more precisely you point `mlx-agent` at the right context, the faster
and sharper the result. Three ways to feed context into the prompt:

## Mention files with `@`

Type `@` for a fuzzy file picker — line ranges work too:

```
@src/main.rs          attach a file
@src/main.rs:10-50    attach specific lines
@!.env                reach hidden files with @!
```

## Paste images

Paste a screenshot straight into the prompt: `Cmd+V` on macOS, `Ctrl+V` on
Linux, `Alt+V` on Windows. Great for UI bugs, designs, and error dialogs
when using a vision-capable model.

## Run shell commands yourself

Type `!` on an empty prompt to enter Bash mode and run a shell command
directly — the output lands in the scrollback where `mlx-agent` can see it
too. Press `Esc` on an empty `!` prompt to return to normal input.

*Go deeper: `/docs Getting Started`*
