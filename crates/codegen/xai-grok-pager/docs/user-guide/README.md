# mlx-agent User Guide

Learn how to install, configure, and extend `mlx-agent`, the terminal coding agent built for `mlx-node` and Portato.

---

## Tier 1: Essential User Docs

Start here. These guides cover what you need on your first day.

| # | Document | Description |
|---|----------|-------------|
| 1 | [Getting Started](01-getting-started.md) | Installation via `mlx-node` / Portato, first launch, local MLX models, and basic interaction |
| 2 | [Authentication](02-authentication.md) | Local MLX endpoints, BYOK API keys, `[auth_provider.*]` credential helpers, and MCP OAuth |
| 3 | [Keyboard Shortcuts](03-keyboard-shortcuts.md) | Reference for every key binding and mouse action in the TUI |
| 4 | [Slash Commands](04-slash-commands.md) | Every `/` command, including sessions, modes, goals, research, and workflows |
| 5 | [Configuration](05-configuration.md) | `config.toml`, `pager.toml`, environment variables, local debug logs, and file locations |

---

## Tier 2: Core Feature Docs

Customize and extend `mlx-agent`.

| # | Document | Description |
|---|----------|-------------|
| 6 | [Theming and Appearance](06-theming.md) | Themes, the `/theme` command, `pager.toml`, inline Unicode Mermaid diagrams, and color support |
| 7 | [MCP Servers](07-mcp-servers.md) | External tool integrations through the Model Context Protocol |
| 8 | [Skills](08-skills.md) | Reusable prompt packages in the `SKILL.md` format |
| 9 | [Plugins](09-plugins.md) | Bundle and share skills, commands, agents, hooks, and MCP servers; install from and govern marketplaces |
| 10 | [Hooks](10-hooks.md) | Lifecycle scripts and HTTP callbacks for pre- and post-tool-use events |
| 11 | [Custom Models](11-custom-models.md) | Local MLX `/v1/models` discovery, BYOK, Ollama, Anthropic Messages, and OpenAI-compatible endpoints |
| 12 | [Project Rules (AGENTS.md)](12-project-rules.md) | Per-directory `AGENTS.md` instructions and their precedence |

---

## Tier 3: Advanced Usage Docs

Automate, script, and integrate `mlx-agent` with other systems.

| # | Document | Description |
|---|----------|-------------|
| 14 | [Headless Mode and Scripting](14-headless-mode.md) | `mlx-agent -p` / `mlx agent -p`, output formats, CI/CD integration, and piping |
| 15 | [Agent Mode and IDE Integration](15-agent-mode.md) | ACP `stdio` transport, local `serve` mode, leader daemon, and SDK integration |
| 16 | [Subagents and Personas](16-subagents.md) | Parallel child sessions, agent types, personas, and capability modes |
| 17 | [Session Management](17-sessions.md) | Save, load, resume (including foreign sessions), worktrees, rewind, compact, and persistence |
| 19 | [Plan Mode](19-plan-mode.md) | Structured planning, plan-file edits, and approval before coding |
| 20 | [Background Tasks and Monitoring](20-background-tasks.md) | `background: true`, `/loop`, `monitor`, and `Ctrl+B` to demote |
| 21 | [Terminal Support and Troubleshooting](21-terminal-support.md) | tmux, SSH, truecolor, clipboard, OSC 52, and local debug/profiling diagnostics |
| 22 | [Permissions and Safety](22-permissions-and-safety.md) | Modes (always-approve, auto, ask), allow/ask/deny rules, matching, hooks, and examples |
| 23 | [Agent Dashboard](23-dashboard.md) | Live multi-session overview of local sessions and forks |
| 25 | [Status Line](25-status-line.md) | The bottom status row: built-in segments, command scripts, and the stdin JSON contract |
| 26 | [Configuration Reference](26-config-reference.md) | Field list for `config.toml`, `managed_config.toml`, and `requirements.toml` |
