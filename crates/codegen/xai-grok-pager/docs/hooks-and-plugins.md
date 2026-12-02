# Hooks & Plugins Guide

`mlx-agent` supports **hooks** (event-driven shell commands and HTTP callbacks) and **plugins** (bundles of skills, commands, agents, hooks, and MCP servers), along with skills, saved workflows, and MCP servers. All six are managed through a unified Extensions modal.

## Opening the Modal

| Method | Opens on tab |
|--------|--------------|
| `Ctrl+L` | Plugins (any pane; **non–VS Code family** — on VS Code / Cursor / Windsurf / Zed use `/plugins`) |
| `/hooks` | Hooks |
| `/plugins` (alias `/plugin`) | Plugins (any terminal) |
| `/marketplace` | Marketplace |
| `/skills` | Skills |
| `/workflows` | Workflows |
| `/mcps` | MCP Servers |

## Tabs

The modal has six tabs: **Hooks**, **Plugins**, **Marketplace**, **Skills**, **Workflows**, and **MCP Servers**. Switch between them with `Tab` (forward) or `Shift+Tab` (backward), or move focus to the tab bar and use `←`/`→` or `h`/`l`.

---

## Hooks Tab

Hooks are shell commands (or HTTP calls) that run automatically on events like `session_start`, `pre_tool_use`, `post_tool_use`, `stop`, and `notification`. See [Creating Custom Hooks](custom-hooks.md) for how to write your own.

Hooks are grouped by source:
- **Project hooks** — from `.mlx-agent/hooks/` in your repo
- **Global hooks** — from `~/.mlx-agent/hooks/`
- **Claude compatibility hooks** — from `~/.claude/settings.json` and project `.claude/settings.json`
- **Plugin hooks** — bundled with installed plugins
- **Config hooks** — from `config.toml`, `managed_config.toml`, and `requirements.toml`
- **Custom hooks** — added manually via a path

Each hook shows:
- **Event** it triggers on (e.g., `session_start`, `post_tool_use`)
- **Command** or **URL** that runs
- **Timeout** duration
- **Status** — enabled, `[disabled]`, or `[policy]` (enforced system hooks)

### Shortcuts (Hooks tab)

| Key | Action |
|-----|--------|
| `r` | Reload all hooks from disk |
| `a` | Add a custom hook by path |
| `Space` | Enable / disable selected hook |
| `x` | Remove selected hook source |
| `f` | Cycle status filter (`All` / `Enabled` / `Disabled`) |
| `Enter` | Expand / collapse group or hook details |
| `/` | Search hooks |

---

## Plugins Tab

Plugins are directories containing any combination of skills, slash commands, agents, hooks, and MCP server configs.

Each plugin shows (when expanded with `Enter`):
- **Name** and **version**
- **Scope** — `user`, `project`, `cli`, `custom path`, or marketplace source name
- **Skills** — names or count
- **Agents** — names or count
- **Hooks** — count
- **MCP servers** — count (or `blocked` if not trusted)
- **Description** and path
- **Conflicts** — warning if any

Plugin hooks automatically receive `GROK_PLUGIN_ROOT` and `GROK_PLUGIN_DATA` environment variables (see the [Plugins guide](user-guide/09-plugins.md#environment-variables-in-plugin-hooks)).

### Shortcuts (Plugins tab)

| Key | Action |
|-----|--------|
| `r` | Reload all plugins |
| `u` | Update selected plugin |
| `a` | Add / install a plugin from `owner/repo`, a git URL, or a local path |
| `Space` | Enable / disable selected plugin |
| `x` | Uninstall selected plugin |
| `f` | Cycle status filter (`All` / `Enabled` / `Disabled`) |
| `Enter` | Expand / collapse group or plugin details |
| `/` | Search plugins by name |

---

## Marketplace Tab

Browse and install plugins from configured marketplace sources.

Sources are loaded from:
1. **config.toml** — `[[marketplace.sources]]` entries in `~/.mlx-agent/config.toml`
2. **settings.json** — `extraKnownMarketplaces` from `~/.mlx-agent/settings.json` or `~/.claude/settings.json`

Each source shows its plugins with:
- **Name** and **version**
- **Description**
- **Install status** — `[installed]`, `[installed • update: v1 → v2]`, or not installed

### Shortcuts (Marketplace tab)

| Key | Action |
|-----|--------|
| `i` | Install selected plugin |
| `d` | Uninstall selected plugin |
| `u` | Update selected plugin |
| `a` | Add a marketplace source |
| `x` | Remove selected source and its plugins |
| `r` | Refresh marketplace sources (re-clone/pull git repos) |
| `Enter` | Expand / collapse source or plugin details |
| `/` | Search plugins by name |

### Adding Marketplace Sources

Press `a` on the Marketplace tab (or run `mlx-agent plugin marketplace add <source>`)
with a git URL, a GitHub shorthand (`owner/repo`), or a local directory path
(`/absolute`, `~/dir`, or `./relative`). Local paths are stored as `path`
sources — handy for developing a marketplace from an existing checkout.

Sources land in `~/.mlx-agent/config.toml`:

```toml
[[marketplace.sources]]
name = "My Team Plugins"
git = "https://github.com/my-org/plugins.git"

[[marketplace.sources]]
name = "Local Dev"
path = "~/dev/my-plugins"
```

Or in `~/.mlx-agent/settings.json` / `~/.claude/settings.json`:

```json
{
  "extraKnownMarketplaces": {
    "my-marketplace": {
      "source": { "source": "git", "url": "git@github.com:my-org/plugins.git" },
      "autoUpdate": true
    }
  }
}
```

---

## Skills Tab

Browse and toggle discovered skills grouped by source (`Project`, `User`, `Plugin`, `Bundled`, and `Config`).

### Shortcuts (Skills tab)

| Key | Action |
|-----|--------|
| `Space` | Enable / disable selected skill |
| `f` | Cycle status filter (`All` / `Enabled` / `Disabled`) |
| `r` | Reload skills |
| `Enter` | Expand / collapse group or skill details |
| `/` | Search skills by name |

---

## Workflows Tab

Browse saved workflows discovered from built-ins, project `.mlx-agent/workflows/`, and user `~/.mlx-agent/workflows/`. Rows are browse-only — run a workflow with `/workflow <name>` or its own slash command.

### Shortcuts (Workflows tab)

| Key | Action |
|-----|--------|
| `r` | Reload workflows |
| `Enter` | Expand / collapse workflow path and when-to-use notes |
| `/` | Search workflows by name |

---

## MCP Servers Tab

Inspect, authenticate, and toggle configured MCP servers (user/project TOML, compatibility sources, and plugin `.mcp.json` servers).

### Shortcuts (MCP Servers tab)

| Key | Action |
|-----|--------|
| `r` | Refresh MCP server list |
| `a` | Add an MCP server (URL or command) |
| `i` | Authenticate an OAuth server |
| `Space` | Enable / disable selected server (or tool when expanded) |
| `x` | Remove selected local server |
| `f` | Cycle status filter (`All` / `Enabled` / `Disabled`) |
| `Enter` | Expand / collapse server tools (or trigger auth if required) |
| `/` | Search servers by name |

---

## General Keyboard Shortcuts

These work across all tabs:

| Key | Action |
|-----|--------|
| `Tab` | Next tab |
| `Shift+Tab` | Previous tab |
| `j` / `↓` | Move selection down |
| `k` / `↑` | Move selection up |
| `Enter` | Toggle expand / collapse for selected group or item details |
| `h` / `←` | Collapse group or item details (or switch to previous tab when the tab bar is focused) |
| `l` / `→` | Expand group or item details (or switch to next tab when the tab bar is focused) |
| `/` | Start search in the current tab |
| `Esc` | Exit search, clear search query, or close modal |

## Confirmation & Errors

Destructive actions (such as uninstalling a plugin, removing a marketplace source, removing a hook source, or removing an MCP server) ask for confirmation:
- Press lowercase `y` to confirm
- Press `Esc` or any other key to cancel

Errors are shown as a message overlay — press any key to dismiss.

While an action is in progress, the modal blocks action keys until the operation completes (`Esc` closes the modal without waiting).

## See Also

- [Creating Custom Hooks](custom-hooks.md) — step-by-step guide to writing your own hooks, matchers, and example scripts
- [Hooks user guide](user-guide/10-hooks.md) — events, matchers, trust model, and ready-to-use examples
- [Plugins user guide](user-guide/09-plugins.md) — install, trust, and marketplace
- [Skills user guide](user-guide/08-skills.md) — creating and managing reusable prompt packages
- [MCP Servers user guide](user-guide/07-mcp-servers.md) — configuring external tool integrations
