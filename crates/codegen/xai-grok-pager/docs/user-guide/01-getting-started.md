# Getting Started

`mlx-agent` is the terminal coding agent built for **`mlx-node`** and **Portato**. It runs as a TUI (Terminal User Interface) that understands your codebase, executes shell commands, edits files, spawns subagents and workflows, and manages tasks — powered by local Apple Silicon MLX models or any OpenAI/Anthropic-compatible endpoint.

You can use it interactively as a full-screen (or scrollback-native minimal) TUI, run it headlessly for scripting and CI/CD, or integrate it into editors via the Agent Client Protocol (ACP).

---

## Installation

### Via `@mlx-node/cli` (Recommended)

Install `@mlx-node/cli` globally (requires Node.js 22.19 or later):

```bash
npm install --global @mlx-node/cli
```

Running `mlx agent` downloads and manages the `mlx-agent` binary in `~/.mlx-node/bin` and pairs it with a local `mlx serve` inference host automatically.

Verify the installation:

```bash
mlx agent --version
```

Update the managed `mlx-agent` binary at any time:

```bash
mlx agent update          # download and install the latest release
mlx agent update --check  # check whether a newer release is available
```

### Via Portato (Desktop App)

**Portato** is the desktop menu bar application for `mlx-node` (macOS Apple Silicon, plus Windows ARM64 and Linux arm64 preview builds). Download it from [GitHub Releases](https://github.com/mlx-node/mlx-node/releases/latest).

Portato bundles `mlx-agent` for its Work and Chat modes and handles updates automatically. Sessions created in Portato Work mode share `~/.mlx-agent/` with `mlx agent` in your terminal.

### Standalone Binary / Building from Source

You can also run the `mlx-agent` binary directly (for example, built from source from the `mlx-node/grok-build` repository) against an already-running local server or cloud endpoint:

```bash
mlx-agent --version
```

To test a locally built binary through the `mlx agent` launcher, point `MLX_AGENT_BIN` at it:

```bash
MLX_AGENT_BIN=/path/to/mlx-agent mlx agent
```

---

## First Launch

### Local MLX Models (Recommended)

Start `mlx-agent` with `mlx-node`:

```bash
mlx agent
```

On launch, `mlx agent`:

1. Scans `~/.mlx-node/models` (override with `--models-dir <dir>` or `MLX_MODELS_DIR`).
2. If no local model is installed yet, runs an interactive first-run model download wizard so you can pick and download a model right away.
3. Spawns a local `mlx serve --port 0` process on `127.0.0.1`, discovers available models via `/v1/models`, and connects `mlx-agent` to it over loopback. Both processes exit cleanly when you quit.

### Standalone Against a Running Server or Cloud Endpoint

If you invoke `mlx-agent` directly, it defaults to `http://127.0.0.1:8080/v1`, auto-discovers models from `/v1/models`, and requires **no API key** for local or non-xAI endpoints:

```bash
mlx-agent
```

To connect to a bring-your-own-key (BYOK) cloud endpoint or custom proxy instead:

- **Per-model cloud BYOK (recommended alongside local MLX):** configure `[model.<id>]` (or `[model_providers.<id>]` / `[auth_provider.<name>]`) in `~/.mlx-agent/config.toml` with a dedicated per-model `env_key` (for example `OPENAI_API_KEY` or `ANTHROPIC_API_KEY`) or a key stored with `mlx-agent secrets set-api-key`, and an explicit trusted `https://` `base_url`. That scopes the credential to that model entry rather than startup localhost discovery or other models.
- **Shared catalog/discovery credential (`XAI_API_KEY`):** before exporting `XAI_API_KEY` (or legacy `GROK_CODE_XAI_API_KEY`), verify `[endpoints]` in `config.toml` (which takes precedence over `GROK_*` env vars) and set trusted `https://` values for **both** `[endpoints].xai_api_base_url` / `GROK_XAI_API_BASE_URL` and `[endpoints].models_base_url` / `GROK_MODELS_BASE_URL`, with `[endpoints].models_list_url` / `GROK_MODELS_LIST_URL` unset or also set to a trusted `https://` URL. Never export a cloud token in `XAI_API_KEY` while any active discovery or inference endpoint points to `http://127.0.0.1:8080/v1` (including setting `GROK_MODELS_LIST_URL` alone or leaving stale local `[endpoints]` entries in `config.toml`). Note that in MLX builds, startup `/v1/models` catalog discovery blocks `api.x.ai` directly — use per-model BYOK or a supported non-xAI gateway (`https://gateway.example.com/v1`). For mixed local + cloud setups, use dedicated per-model `env_key` credentials instead.

See [Authentication](02-authentication.md) and [Custom Models](11-custom-models.md) for details.

---

## Basic Interaction

Once started, `mlx-agent` presents a full-screen TUI with two main areas:

- **Scrollback** -- the conversation history showing your prompts, agent responses, thinking blocks, tool calls, inline diffs, and Mermaid diagrams.
- **Prompt** -- the input area at the bottom where you type messages.

Type a message and press `Enter` to send it. `mlx-agent` reads files, runs commands, and edits code as needed. Each tool run streams into the scrollback in real time.

Press `Tab` to move focus between the prompt and the scrollback. While a turn is running, `Ctrl+C` cancels it once the composer is empty — with a draft, the first press only clears it. `Esc` never cancels a turn; mid-turn it shows a reminder to use `Ctrl+C`. Idle, press `Esc` twice within 800ms to clear a non-empty prompt, or (with an empty prompt and conversation messages) to open rewind — see [Keyboard Shortcuts](03-keyboard-shortcuts.md#escape). With the scrollback focused, use the arrow keys to select entries and collapse or expand them. To navigate with `j`/`k` and fold with `h`/`l` instead, enable Vim mode (`/vim-mode`).

### Inline Mermaid Diagrams

Fenced ` ```mermaid ` code blocks in agent responses render directly in the scrollback as inline Unicode box-drawing diagrams, with a clickable `◇ mermaid   [Copy Source]` affordance row underneath so you can copy the raw Mermaid source in one click. You can configure this row with `[ui] render_mermaid` in `~/.mlx-agent/config.toml` (see [Configuration](05-configuration.md#mermaid-diagrams)).

### File References

Use `@` in your prompt to attach files:

```
@src/main.rs              # Attach a file
@src/main.rs:10-50        # Attach lines 10-50
@src/                     # Browse a directory
```

The `@` operator opens a fuzzy file picker. By default it respects `.gitignore` and hides dotfiles. Prefix with `!` to search hidden files:

```
@!.github                 # Search hidden files
@!.env                    # Attach a .env file
```

### Permissions

By default, `mlx-agent` asks for permission before executing shell commands or editing files. You can approve individually or change permission mode:

- Press `Ctrl+O` to toggle always-approve mode
- Press `Shift+Tab` in the prompt to cycle modes (Normal → Plan → Auto-review → Always-approve)
- Use the `--yolo` (or `--always-approve`) flag at launch: `mlx agent --yolo`
- Type `/always-approve` in the prompt to toggle the mode

---

## Key Concepts

### Sessions

Every conversation is a **session**. Sessions are automatically saved to `~/.mlx-agent/sessions/` (override the home directory with `GROK_HOME`, or `MLX_AGENT_HOME` when launching via `mlx agent`). Project-level files live in `.mlx-agent/`. Each session tracks the full conversation history, tool calls, file edits, and task state.

- Start a new session: `Ctrl+N` or `/new`
- Resume a previous session: `/resume` (or `Ctrl+R`) in the TUI, or `--resume <ID>` from the CLI
- Continue the most recent session for the current directory: `mlx agent -c`
- Open the multi-session [Agent Dashboard](23-dashboard.md): `/dashboard` or `Ctrl+\` (peek, reply, dispatch, pin, rename, stop, or attach across active sessions)

#### Resuming Sessions from Claude Code, Codex, or Cursor

`mlx-agent` bundles `resume-claude`, `resume-codex`, and `resume-cursor` by default in `~/.mlx-agent/bundled/skills/` (overridable via `~/.mlx-agent/skills/`). When `[compat.<vendor>] sessions = true` (the default) and the matching skill is enabled, `/resume` automatically scans and lists recent **Claude Code** and **Codex** sessions for your working directory alongside native sessions, and the welcome screen shows a `Ctrl+U` hint to resume a recent one directly (opt out via `[compat.<vendor>] sessions = false` or `[skills] disabled = [...]`). For **Cursor**, invoke `/resume-cursor <id-or-path>` manually.

### Scrollback

The scrollback is the main display area. It shows:

- **User prompts** -- your messages, rendered as sticky headers
- **Agent messages** -- responses with full markdown rendering, syntax highlighting, and inline Unicode Mermaid diagrams (with clickable `[Copy Source]`)
- **Thinking blocks** -- the model's reasoning process (collapsible)
- **Tool calls** -- file edits (with inline diffs), command executions, search results, and more
- **Task lists** -- TODO items tracking progress

Collapse or expand the selected entry with the `Left`/`Right` arrow keys (or `h`/`l` and `e` in Vim mode). In Vim mode, press `y` to copy its content and `Y` to copy its metadata (for example, the command that ran). Press `Enter` to open it in the fullscreen viewer (in any mode).

### Tools

`mlx-agent` ships with built-in tools for:

| Tool | Description |
|------|-------------|
| `read_file` / `search_replace` / `write` | Read files, apply line-precise replacements, and write new files |
| `grep` | Regex search across your codebase (powered by ripgrep) |
| `list_dir` | List directory contents |
| `run_terminal_command` | Execute shell commands (foreground or background) |
| `todo_write` | Create and manage task lists |
| `ask_user_question` | Ask structured multiple-choice or free-text questions |
| `spawn_subagent` | Spawn parallel subagent sessions |
| `monitor` | Watch background commands or streams and emit updates |
| `scheduler_*` | Create, list, and delete recurring scheduled tasks (powers `/loop`) |
| `workflow` | Launch and manage background Rhai workflows |
| MCP `search_tool` / `use_tool` | Discover and invoke tools from connected MCP servers |

Tools can be extended with [MCP servers](05-configuration.md#mcp-servers) for integrations like GitHub, databases, and internal APIs.

### Slash Commands

Type `/` in the prompt to access commands. These provide quick actions without writing a full prompt:

```
/model Qwen3.8-27B-UD-Q4_K_XL     # Switch model
/compact                          # Compress conversation history
/always-approve                   # Toggle always-approve mode
/dashboard                        # Open the Agent Dashboard
/new                              # Start a new session
```

See [Slash Commands](04-slash-commands.md) for the complete reference.

---

## Common Launch Options

All agent flags work with both `mlx agent ...` and direct `mlx-agent ...` invocations:

```bash
# Launch the interactive TUI and submit an initial prompt as the first turn
mlx agent "fix the failing auth test and run it"

# Initial prompt in a new git worktree. Use --worktree=<name> (with `=`) so the
# prompt isn't swallowed as the worktree name — `mlx agent -w "refactor module X"`
# would treat "refactor module X" as the worktree label, not the prompt.
mlx agent --worktree=feat "refactor module X"

# Base the worktree on a specific branch (e.g. main) instead of the current HEAD
mlx agent -w --ref main "implement feature from main"

# Resume a session and check out its recorded Git HEAD commit into a new worktree
# (HEAD only; safest way to use --restore-code without modifying your current checkout)
mlx agent --resume <session-id> --worktree --restore-code

# Start in a specific project directory
mlx agent --cwd ~/projects/my-app

# Add project-specific rules
mlx agent --rules "Always use TypeScript. Prefer functional components."

# Auto-approve all tool executions
mlx agent --yolo

# Use a specific model
mlx agent -m Qwen3.8-27B-UD-Q4_K_XL

# Resume a previous session by ID or title
mlx agent --resume <session-id>

# Continue the most recent session
mlx agent -c

# Scrollback-native minimal render mode (session-scoped; does not edit config.toml)
mlx agent --minimal

# Standard fullscreen TUI for this session (overrides [ui] screen_mode = "minimal")
mlx agent --fullscreen

# Run standalone even when [cli] use_leader = true is set in config.toml
mlx agent --no-leader

# Open directly to the Agent Dashboard
mlx agent dashboard

# Headless mode (for scripts)
mlx agent -p "Explain this codebase"
```

`--minimal` and `--fullscreen` are **session-scoped** CLI flags — they only apply to the current invocation and do not write to `config.toml`. To change the default render mode for plain launches, set `[ui] screen_mode` in `~/.mlx-agent/config.toml` or choose `/settings` → **Default screen mode**.

---

## Headless Mode

Run `mlx-agent` non-interactively for scripting, CI/CD, and automation:

```bash
mlx agent -p "Your prompt here"
```

Output formats:

| Format | Flag | Description |
|--------|------|-------------|
| `plain` | (default) | Human-readable text |
| `json` | `--output-format json` | Single JSON object with `text`, `stopReason`, `sessionId`, and `requestId` |
| `streaming-json` | `--output-format streaming-json` | NDJSON event stream for real-time processing |

Example CI/CD usage:

```bash
mlx agent -p "Review changes for bugs" --output-format json --yolo | jq -r '.text'
```

---

## Project Rules (AGENTS.md)

Add per-project instructions by creating an `AGENTS.md` file in your repository. `mlx-agent` reads these files and injects their contents as a project-instructions message at the start of the conversation:

```
~/.mlx-agent/AGENTS.md      # Global rules (apply to all projects)
<repo-root>/AGENTS.md       # Repository-level rules
<cwd>/AGENTS.md             # Directory-level rules (highest priority)
```

Deeper files take precedence. `mlx-agent` also reads `CLAUDE.md` files for compatibility.

---

## Where to Go Next

| Document | What You Will Learn |
|----------|-------------------|
| [Authentication](02-authentication.md) | Local MLX defaults, API keys, per-model BYOK, credential helpers, mTLS, and MCP auth |
| [Keyboard Shortcuts](03-keyboard-shortcuts.md) | Complete reference for all key bindings |
| [Slash Commands](04-slash-commands.md) | All available `/` commands |
| [Configuration](05-configuration.md) | `config.toml`, `pager.toml`, environment variables, and local debug logging |
