# MLX Agent

An interactive coding agent and Agent Client Protocol (ACP) runtime built for local MLX models (`mlx-node`), Portato, and custom model endpoints.

## Quick Start

```bash
# Interactive TUI
mlx agent

# Headless / scripting
mlx agent -p "Explain this codebase"

# Agent mode (ACP stdio transport for IDEs and apps)
mlx-agent agent stdio
# Or via the mlx launcher:
mlx agent agent stdio
```

## Configuration & Data Directory

MLX Agent stores configuration, sessions, skills, hooks, plugins, and documentation in `~/.mlx-agent/`. To override the directory:

- When launching via `mlx agent` / `mlx agent agent stdio`, set `MLX_AGENT_HOME` (the `mlx` launcher resolves the agent home from `MLX_AGENT_HOME` and overwrites the child process's `GROK_HOME`).
- When running the `mlx-agent` / `mlx-agent agent stdio` binary directly, set `GROK_HOME`.

Key paths under the agent home:

- `~/.mlx-agent/config.toml` — models, permissions, `[mcp_servers.<name>]` MCP servers, and runtime settings
- `~/.mlx-agent/pager.toml` — TUI appearance, themes, and status line
- `~/.mlx-agent/skills/` — user-scoped `SKILL.md` packages
- `~/.mlx-agent/agents/` — custom agent profiles
- `~/.mlx-agent/docs/user-guide/` — full local user guide (see `07-mcp-servers.md` for `[mcp_servers.<name>]` and supported project/compatibility MCP JSON locations)

Project-local overrides live in `.mlx-agent/` inside a repository and are meant to stay untracked unless you explicitly commit them.

## User Guide

Detailed Markdown documentation is extracted to `~/.mlx-agent/docs/user-guide/`, covering:

- Getting started (`01-getting-started.md`) and custom/local models (`11-custom-models.md`)
- Keyboard shortcuts (`03-keyboard-shortcuts.md`) and slash commands (`04-slash-commands.md`)
- Configuration (`05-configuration.md`, `26-config-reference.md`) and theming (`06-theming.md`)
- MCP servers (`07-mcp-servers.md`), skills (`08-skills.md`), plugins (`09-plugins.md`), and hooks (`10-hooks.md`)
- Project rules (`12-project-rules.md`), headless mode (`14-headless-mode.md`), and ACP agent mode (`15-agent-mode.md`)
- Subagents (`16-subagents.md`), sessions (`17-sessions.md`), plan mode (`19-plan-mode.md`), background tasks (`20-background-tasks.md`), and permissions (`22-permissions-and-safety.md`)
