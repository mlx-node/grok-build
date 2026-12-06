# Configuration

`mlx-agent` reads settings from local config files, environment variables, and CLI flags. This page covers the common options. The full field list for `config.toml`, `managed_config.toml`, and `requirements.toml` is in [26-config-reference.md](26-config-reference.md) (extracted to `~/.mlx-agent/docs/user-guide/` on launch).

---

## Precedence and Local Config Layers

Settings resolve highest-priority first:

1. **CLI flags** (e.g. `--yolo`, `--model`, `--minimal`, `--no-leader`)
2. **Environment variables** (e.g. `XAI_API_KEY`, `GROK_DEFAULT_MODEL`, `GROK_WORKFLOWS` — note: `[endpoints]` TOML keys in config files override the `GROK_MODELS_BASE_URL` / `GROK_MODELS_LIST_URL` / `GROK_XAI_API_BASE_URL` environment defaults)
3. **Local `requirements.toml` layers** — `/etc/grok/requirements.toml` (Unix, highest) over `$GROK_HOME/requirements.toml`; admin-enforced local policy files that clamp every config layer below, including overlays
4. **`GROK_CONFIG` / `GROK_CONFIG_PATH` overlay** (deep-merged above `config.toml` and `managed_config.toml`, below `requirements.toml`)
5. **User `config.toml`** (`~/.mlx-agent/config.toml`, or `$GROK_HOME/config.toml`)
6. **Local `managed_config.toml` layers** — `$GROK_HOME/managed_config.toml` over `/etc/grok/managed_config.toml` (Unix); local administrator defaults below user `config.toml`
7. **Built-in defaults**

Every config layer above is a **local file on disk** — `mlx-agent` performs no remote config sync.

Within the config-file tier, the layers merge lowest-to-highest:

```
/etc/grok/managed_config.toml        (Unix system defaults)
  → $GROK_HOME/managed_config.toml   (user-dir managed defaults)
  → $GROK_HOME/config.toml           (user config — default: $HOME/.mlx-agent/config.toml)
  → GROK_CONFIG / GROK_CONFIG_PATH   (inline/file allowlisted overlay)
  → $GROK_HOME/requirements.toml     (user-dir local policy)
  → /etc/grok/requirements.toml      (Unix system local policy)
```

In addition, project-scoped `.mlx-agent/config.toml` files contribute `[mcp_servers]`, `[plugins]`, `[permission]`, and `[mcp] max_output_bytes` (see [Project-scoped configuration](#project-scoped-configuration)).

When launching through `@mlx-node/cli` (`mlx agent`), override the agent home directory with `MLX_AGENT_HOME` (the launcher maps it to `GROK_HOME` for the binary). When invoking `mlx-agent` directly, set `GROK_HOME`.

`GROK_CONFIG` / `GROK_CONFIG_PATH` (tier 4) are config **overlays**: a merged config layer, not direct-setting environment variables like `XAI_API_KEY` (tier 2). They set config keys subject to the allowlist below.

### Injecting config with `GROK_CONFIG`

A harness or ACP client that launches `mlx-agent agent stdio` can inject settings without writing a `config.toml` or relocating `$GROK_HOME`:

- **`GROK_CONFIG`**: an inline JSON object overlay.
- **`GROK_CONFIG_PATH`**: an *additional* file overlay (not a replacement for `config.toml`), a JSON or TOML file read by its extension (`.json` → JSON, else TOML). `GROK_CONFIG` wins if both are set. An empty `GROK_CONFIG` is treated as unset, and a malformed one logs a warning and falls through to `GROK_CONFIG_PATH`.

The overlay is **deep-merged** on top of your `config.toml` (it overrides only the keys it sets), placed above the user/managed layers but **below** `requirements.toml` so local policy pins still win. A malformed blob is ignored with a warning. This mirrors `CODEX_CONFIG` from the `codex-acp` adapter; `mlx-agent` is ACP-native, so the overlay lives in the agent itself.

The overlay is confined, fail-closed, to an **allowlist** of soft settings (`models`, `features`, a narrowed `toolset`, and `shell_environment_policy` filter fields, which select among env names the launcher already controls and cannot inject values into tool subprocesses); every other table is dropped at the choke point, so the overlay cannot spawn commands, configure `[auth_provider.*]`, redirect network traffic, elevate trust, or add a discovery source. Use `GROK_DEFAULT_SELECTED_PERMISSION` for headless permission control. For example, to set the default reasoning effort:

```bash
GROK_CONFIG='{"models": {"default_reasoning_effort": "high"}}' mlx-agent agent stdio
```

---

## config.toml (main configuration)

Location: `~/.mlx-agent/config.toml` (or `$GROK_HOME/config.toml`). If the file is missing, `mlx-agent` uses its built-in defaults, so you only need to set the values you want to override.

An error or warning about a config file names the key and what was expected, or the line and column of a syntax error. It never prints the line itself or a string value of eight characters or more, so a secret in the file does not reach the screen or a log: `` `ui.yolo`: invalid type: a string, expected a boolean ``, or ``TOML parse error at line 2, column 36: invalid basic string, expected `"` ``.

### General settings

```toml
[cli]
use_leader = false                     # connect to a shared leader process (default: false; override with --leader / --no-leader)

[dashboard]
enabled = true                         # enable the Agent Dashboard (default: true; or GROK_AGENT_DASHBOARD=0)

[agent]
# name = "my-custom-agent"             # default agent on interactive launch (no --plan / --agent-profile)
# definition = "/path/to/agent.md"     # path wins over name if both are set

[models]
# default = "Qwen3.8-27B-UD-Q4_K_XL"   # model used for new sessions (or GROK_DEFAULT_MODEL / -m)
# Optional picker allowlist (globs on catalog key or model id). Empty = unrestricted.
# A local requirements.toml pin replaces this list (model id only) and cannot be widened from here.
# allowed_models = ["Qwen3.8-*", "mlx-local"]

# Defaults applied to every model; a per-model [model.<id>] value always wins.
# See "Custom Models" for per-model overrides and full details.
extra_headers = { "X-Request-Tags" = "team=example" }
temperature = 0.7
top_p = 0.95
max_completion_tokens = 8192
max_retries = 8
inference_idle_timeout_secs = 600
subagent_rate_limit_max_attempts = 8
stream_tool_calls = true

[ui]
simple_mode = true                     # readline-style prompt editing (default); false = vim editing in the prompt
vim_mode = false                       # vim-style scrollback navigation keys (default: false)
screen_mode = "fullscreen"             # default render mode: "fullscreen" | "minimal"
                                       # (unset → fullscreen); set via /settings → Default screen mode
render_mermaid = "auto"                # Mermaid diagrams: "auto" | "on" (inline art + clickable [Copy Source])
                                       # or "off" (inline art alone)
max_thoughts_width = 120               # max column width for reasoning display
default_selected_permission = "always_allow_all_sessions" # preselected row on the FIRST approval prompt
remember_tool_approvals = true         # show per-command "Always allow" options on permission prompts;
                                       # grants are remembered per project (default: true); see 22-permissions-and-safety.md
show_thinking_blocks = true            # show agent thinking blocks in the TUI (default: true)
group_tool_verbs = true                # fold runs of read/search/list tool calls and subagent rows
                                       # — and finished thoughts among them — into one row (default: true)
collapsed_edit_blocks = false          # show edits as one-line +N/-M diffstat summaries and merge
                                       # back-to-back same-file edits into one row, expand for the
                                       # diffs (default: false)
page_flip_on_send = true               # pin a just-sent prompt at the top of the viewport so the
                                       # response starts on a fresh page (default: true); set false
                                       # so sending never moves the scroll position
follow_up_behavior = "queue"           # mid-turn follow-ups: "queue" (wait for turn end; default) or
                                       # "steer" (plain Enter still queues visibly, then injects at the
                                       # next tool/model safe gap). See Keyboard Shortcuts → During an active turn.

[features]
two_pass_compaction = false            # prefire two-pass compaction (default: false)

[session]
auto_compact_threshold_percent = 85    # auto-compact at this % of context window (default: 85)
load_envrc = true                      # load .envrc environment variables

[tools]
respect_gitignore = false              # default: false; set true to make every tool skip gitignored files
```

### Default agent

Interactive `mlx-agent` uses `[agent]` in `config.toml` when you do not pass `--plan` or `--agent-profile`:

```toml
[agent]
name = "my-custom-agent"
# definition = "/path/to/agent.md"   # path wins over name
```

`definition` is a markdown file with YAML frontmatter. `name` is a built-in or discovered agent (`~/.mlx-agent/agents/`, `.mlx-agent/agents/`). If the named agent is missing, `mlx-agent` uses `GROK_AGENT`, then the built-in default. `--agent-profile` and `--plan` still override that session. Field list: [26-config-reference.md](26-config-reference.md).

#### Input mode

`[ui] simple_mode` controls how you edit text in the **prompt** — the input editor. It has nothing to do with how you move around the scrollback; that's [`vim_mode`](#vim-mode).

| Value | Behavior |
|-------|----------|
| `true` (default) | **Readline editing.** Plain readline-style text entry. |
| `false` | **Vim editing (experimental).** Vim-style modal editing (normal and insert modes). When the prompt is empty it starts in normal mode with focus on the scrollback. |

To switch the prompt to vim-style editing:

```toml
[ui]
simple_mode = false
```

You can also flip it from the settings pane (`/settings` → **Disable vim input mode**); `mlx-agent` writes your choice to `[ui] simple_mode`. `simple_mode` and `vim_mode` are independent — one governs the prompt editor, the other governs scrollback navigation. See [Keyboard Shortcuts](03-keyboard-shortcuts.md) for the full binding reference.

#### Default selected permission

When the agent asks to run a command (or take some other tool action), the approval menu highlights one row by default. `[ui] default_selected_permission` sets which row that is on the **first** prompt of a session.

| Value | Preselected row |
|-------|-----------------|
| `always_allow_all_sessions` (default) | The "Always allow on all sessions" row. |
| `allow_command_always` | The "Always allow this command" row. |
| `allow_once` | The "Yes" / allow-once row. |
| `reject` | The reject row. |

```toml
[ui]
default_selected_permission = "allow_once"
```

After you answer the first prompt the cursor turns **sticky**: each later prompt preselects whatever you last confirmed (pick "No" once and subsequent prompts start on their reject row), carrying across edit / bash / MCP prompts until you restart. So this setting only picks the starting point.

Values match case-insensitively; an unset or unrecognized value falls back to `always_allow_all_sessions`. The `allow_command_always` row is always scoped to the specific action being approved (command / tool / domain / edit-session), never a global allow-everything — that's what `always_allow_all_sessions` is for. Note the per-command "Always allow" rows appear while `[ui] remember_tool_approvals` is enabled (the default; set it to `false` to hide them). See [22-permissions-and-safety.md](22-permissions-and-safety.md).

You can also override this with `GROK_DEFAULT_SELECTED_PERMISSION`, which is handy for headless or agent test runs that shouldn't mutate `config.toml`. Precedence: env var → `config.toml` → `always_allow_all_sessions`.

#### Vim mode

`[ui] vim_mode` controls whether vim-style bindings are active in the **scrollback** pane. It does not affect the prompt.

| Value | Behavior |
|-------|----------|
| `false` (default) | Bare-letter and `Shift+letter` keys (`j`/`k`, `h`/`l`, `g`/`G`, `y`/`Y`, `o`/`O`, `r`, `x`, `e`/`E`, `H`/`L`, plus `i`) are suppressed in the scrollback: pressing one focuses the prompt and types the character. Arrows, `Tab`, `Space`, `PageUp`/`PageDown`, and every `Ctrl+letter` shortcut still navigate. `Esc` is **not** a scrollback key — it never cancels a running turn (`Ctrl+C` does), and while idle follows the clear / rewind policy (see [Keyboard Shortcuts](03-keyboard-shortcuts.md#escape)). |
| `true` | All vim-style scrollback bindings are active, exactly as listed in [Keyboard Shortcuts](03-keyboard-shortcuts.md). Esc behavior is the same in both settings. |

Toggle it at runtime with `/vim-mode`, or from `/settings` → **Vim scrollback navigation**. `mlx-agent` writes the change to `[ui] vim_mode` immediately and applies it to every future pager session, including new agents and subagents in the same process. There's no per-session override — `config.toml` is the source of truth on next launch. `vim_mode` is independent of `simple_mode`.

#### Screen mode

`[ui] screen_mode` is the **default render mode** for plain launches. Set it from `/settings` → **Default screen mode** (restart required) or edit `config.toml` by hand — both write the file. CLI flags (`--minimal` / `--fullscreen`) and slash commands (`/minimal` / `/fullscreen`) are session-scoped and do **not** write this key; after a slash switch, the reverse command returns you for that session only.

| Value | Behavior |
|-------|----------|
| unset | Settings shows **Fullscreen**. There's no sticky preference at startup: legacy `pager.toml` `[terminal] minimal` can still force minimal, and terminals that leak mouse reports (JediTerm/Windows) may auto-open minimal until you set an explicit value. Otherwise the alt-screen policy picks fullscreen vs inline. |
| `"fullscreen"` | Sticky non-minimal. Fullscreen-vs-inline still follows the alt-screen policy (`--no-alt-screen`, `[terminal] alt_screen`, terminal auto-detection). |
| `"minimal"` | Sticky minimal (scrollback-native) mode. |

A CLI flag always wins over the config value for that invocation.

#### Mermaid diagrams

Fenced ` ```mermaid ` blocks render inline as Unicode box-drawing diagrams in every terminal. `[ui] render_mermaid` controls the clickable affordance row shown underneath each diagram:

| Value | Behavior |
|-------|----------|
| `"auto"` (default) | Show the inline Unicode diagram with the clickable `◇ mermaid   [Copy Source]` row underneath. |
| `"on"` | Identical to `"auto"`. |
| `"off"` | Show the inline Unicode diagram alone, without the `[Copy Source]` row. |

#### Snap prompt to top on send

By default, sending a prompt scrolls it to the top of the viewport so the response starts on a fresh page. Set `[ui] page_flip_on_send = false` (or toggle **Snap prompt to top on send** in `/settings` → Appearance) to leave the scroll position alone when you send. It takes effect on the next send — no restart.

#### Scrolling

Four `[ui]` settings tune mouse-wheel and trackpad scrolling. All apply immediately and are editable from the settings pane (`/settings` → **Scroll speed** / **Scroll input** / **Scroll lines** / **Invert scroll**).

| Key | Values (default) | Behavior |
|-----|------------------|----------|
| `scroll_speed` | `1`–`100` (`50`) | Speed multiplier for wheel and trackpad. `50` = 1.0x, `1` = 0.1x, `100` = 6.0x. |
| `scroll_mode` | `auto` \| `wheel` \| `trackpad` (`auto`) | Wheel-vs-trackpad detection is heuristic (terminal scroll events carry no magnitude); force one when auto-detection misreads your device — e.g. a wheel notch that jumps too far, or a trackpad that feels stepped. |
| `scroll_lines` | `1`–`10` (unset) | Lines per scroll tick, applied to **both** wheel and trackpad. While unset, each terminal's own profile applies (e.g. a conservative 1 line/event under tmux). Committing any value — even `3`, the number the settings pane shows — switches permanently to that explicit override. |
| `invert_scroll` | `false` \| `true` (`false`) | Reverse vertical scroll direction ("natural" scrolling). |

```toml
[ui]
scroll_speed = 50
scroll_mode = "auto"     # auto | wheel | trackpad
invert_scroll = false
# scroll_lines is unset by default: the per-terminal profile stays in charge.
# scroll_lines = 3
```

Each setting also has an environment-variable override, applied on first load only (handy for headless / test runs): `GROK_SCROLL_SPEED`, `GROK_SCROLL_MODE`, `GROK_INVERT_SCROLL` (`1`/`true`/`0`/`false`), and `GROK_SCROLL_LINES`. Precedence: env var → `config.toml` → default. Unrecognized values fall back to the default, and out-of-range numbers clamp.

### Tool configuration

```toml
[toolset.bash]
timeout_secs = 120.0                   # foreground command timeout in seconds (default: 120)
output_byte_limit = 20000              # max captured output in bytes (default: 20000)

[toolset.ask_user_question]
timeout_enabled = true                 # false = wait forever for answers (default: true)
timeout_secs = 1800                    # seconds to wait when enabled (default: 1800 / 30 min)
```

`[toolset.ask_user_question]` is honored across **`requirements.toml`**, **`managed_config.toml`**, and your user **`config.toml`**. Precedence: requirements → env (`GROK_ASK_USER_QUESTION_TIMEOUT_ENABLED` / `GROK_ASK_USER_QUESTION_TIMEOUT_SECS`) → user config → managed → defaults. Set `timeout_enabled = false` in your user config to disable the automatic questionnaire timeout for yourself; `timeout_secs` must be a positive integer. You can also toggle `timeout_enabled` from `/settings` → **Ask-Question timeout** (under Agent & Approval); changes apply to newly started sessions.

### Endpoints, credential helpers, and custom models

By default, `mlx-agent` targets `http://127.0.0.1:8080/v1`, auto-discovers models via `/v1/models`, and requires no API key for local or non-xAI endpoints (`mlx agent` spawns `mlx serve --port 0` and passes `GROK_MODELS_BASE_URL`, `GROK_XAI_API_BASE_URL`, `GROK_CLI_CHAT_PROXY_BASE_URL`, and `XAI_API_KEY` automatically).

Add custom endpoints, shared provider templates, or credential helpers in `~/.mlx-agent/config.toml`:

```toml
# Named credential helper (loaded only from trusted local config layers)
[auth_provider.corp-sso]
command = "/usr/local/bin/corp-llm-token"
args = ["--audience", "llm-gateway"]   # optional; when set, execs directly without a shell
token_ttl_secs = 3600                  # fallback lifetime when output has no expires_in
timeout_secs = 30                      # clamped to 1..=600 (default: 30)
cwd = "~/.config/corp-llm"             # optional (~ expands to home)

# Shared provider template inherited by models with model_provider = "corp-gateway"
[model_providers.corp-gateway]
base_url = "https://llm.corp.example.com/v1"
api_backend = "chat_completions"       # "chat_completions" | "responses" | "messages"
auth_provider = "corp-sso"
env_http_headers = { "X-Team" = "CORP_TEAM_ID" }

# Individual model entry
[model.my-model]
model = "model-id"                     # model identifier sent to API
base_url = "https://api.example.com/v1" # OpenAI/Anthropic-compatible endpoint
name = "Display Name"                  # shown in model picker
description = "Model description"      # optional
# model_provider = "corp-gateway"      # optional template reference
api_backend = "chat_completions"       # "chat_completions" | "responses" | "messages"
auth_scheme = "bearer"                 # "bearer" (default) | "x_api_key"
api_key = "secret:model.my-model.api_key.3f9a1c07" # stored key, written by `mlx-agent secrets set-api-key --model my-model`
env_key = "OPENAI_API_KEY"             # env var(s) holding the API key; string or array (first set, non-empty wins)
# auth_provider = "corp-sso"           # named [auth_provider.<name>] helper
# mtls_cert_dir = "/etc/certs/client"  # directory with client.crt+client.key or tls.crt+tls.key (HTTPS base_url only)
temperature = 0.7                      # sampling temperature (0.0-2.0)
top_p = 0.95                           # nucleus sampling parameter
max_completion_tokens = 8192           # max tokens per response
context_window = 128000                # context window size (for auto-compact)
query_params = { api-version = "2026-07-22" } # query params appended to every request URL
env_http_headers = { "X-Tenant" = "TENANT_TOKEN" } # request headers from env vars, resolved at client build
```

Credential resolution: `api_key` > `env_key` > `auth_provider` > `XAI_API_KEY` > placeholder bearer (`mlx-local`) on non-xAI endpoints. `mlx-agent secrets set-api-key --provider <id>` / `--model <key>` keeps the key in the credential store and writes a ref as `api_key` (see [Storing an API key](11-custom-models.md#storing-an-api-key)). See [Authentication](02-authentication.md) for `[auth_provider.<name>]` and `mtls_cert_dir` details, [Custom Models](11-custom-models.md) for provider templates and `query_params`/`env_http_headers`, and [Configuration Reference](26-config-reference.md) for `[shell_environment_policy]`, which restricts the environment variables tool subprocesses inherit.

### MCP servers

Configure external tool integrations over the Model Context Protocol.

```toml
[mcp_servers.github]
command = "npx"
args = ["-y", "@modelcontextprotocol/server-github"]
env = { GITHUB_PERSONAL_ACCESS_TOKEN = "secret:mcp.github.env.GITHUB_PERSONAL_ACCESS_TOKEN.3f9a1c07" } # written by `mlx-agent mcp add -e`
enabled = true                        # enable/disable (default: true)
startup_timeout_sec = 30              # init timeout in seconds (default: 30)
tool_timeout_sec = 6000               # tool call timeout in seconds (default: 6000)
tool_timeouts = { create_issue = 120 } # per-tool timeout overrides

[mcp_servers.postgres]
command = "npx"
args = ["-y", "@modelcontextprotocol/server-postgres", "secret:mcp.postgres.arg.3.5c2e91ab"] # written by `mlx-agent mcp add --secret-arg 3`

[mcp_servers.my-streamable-server]
url = "https://mcp.example.com/api/mcp" # HTTP/SSE transport
headers = { "x-mcp-session-id" = "{{session_id}}" }
```

`mlx-agent mcp add -e KEY` / `-H NAME` / `--secret-arg N` / `--secret-query PARAM` put the value in the credential store and write a `secret:` ref like the ones above; `mlx-agent secrets migrate` moves values already written as text (arguments and query values only when named with `--arg` / `--query`), and the model `api_key` values written as text in the user `config.toml`. See [Secrets and the credential store](07-mcp-servers.md#secrets-and-the-credential-store).

Remote (HTTP/SSE) servers receive a default `User-Agent: grok-cli/<version>` header; a valid `User-Agent` entry in `headers` overrides it (Figma servers receive bare `grok-cli`). See [MCP servers](07-mcp-servers.md) for details.

MCP servers can also be set per-project in `.mlx-agent/config.toml`. Project-scoped config contributes `[mcp_servers]`, `[plugins]`, `[permission]` rules, and `[mcp] max_output_bytes`; every other section loads only from `~/.mlx-agent/config.toml`.

Priority for `[mcp_servers]` and `[plugins]`: `.mlx-agent/config.toml` (current dir) > `<repo-root>/.mlx-agent/config.toml` > `~/.mlx-agent/config.toml`. `[permission]` rules aren't overridden by priority — they merge across all files with `deny` > `ask` > `allow` (see [22-permissions-and-safety.md](22-permissions-and-safety.md)).

### Credential store

```toml
[credentials]
store = "auto"   # "auto" (default), "keychain", or "file"
```

Where MCP OAuth tokens and stored env/header values live. `auto` uses `credentials.enc` with its key in the macOS keychain, Windows Credential Manager, or the Linux Secret Service (GNOME Keyring), and `credentials.json` (`0600`) when the keychain does not answer on a first run. `keychain` fails instead of falling back to a file; `file` always uses `credentials.json`. Read from the user `config.toml`, `managed_config.toml`, and `requirements.toml`, never from project files or `GROK_CONFIG`. `MLX_AGENT_CREDENTIALS_STORE` overrides it. Details: [Secrets and the credential store](07-mcp-servers.md#secrets-and-the-credential-store).

### Subagents

```toml
[subagents]
enabled = true
sampling_limit = 12                   # concurrent in-flight subagent sampling calls per process; defaults to max_concurrent (32) when unset (GROK_SUBAGENT_SAMPLING_LIMIT)

[subagents.toggle]
explore = true                        # enable/disable specific types
plan = false

[subagents.models]
explore = "Qwen3.8-27B-UD-Q4_K_XL"    # route to different models
```

To pin the model a subagent uses, set its entry under `[subagents.models]`.

### Goal mode and background workflows

`/goal` has two drivers, chosen by the background-workflows setting. With workflows enabled, the host-owned workflow engine evaluates rounds and drives completion verification; with them disabled, `/goal` falls back to the legacy model-facing `update_goal` tool. Whether `/goal` is available at all is a separate switch (the goal feature setting).

Background workflows — the `workflow` tool, named `.mlx-agent/workflows/*.rhai` scripts, `/deep-research`, and `/workflow` launches — are **on by default**. Disable with config or `GROK_WORKFLOWS=0`:

```toml
[workflows]
enabled = false                       # disable background workflows (or GROK_WORKFLOWS=0)
```

Project workflows are discovered from `<repo-root>/.mlx-agent/workflows/`; user workflows from `~/.mlx-agent/workflows/`. Discovery and invocation key off the script's `meta.name`, so keep each filename aligned with its `meta.name`. Built-ins win over project names, and project names win over user names, so keep names unique across scopes.

Each launch gets a session-unique display handle such as `deep-research-2`. That handle is what you see in the `/workflow runs` dashboard and pass to `/workflow pause`, `resume`, or `stop` — the internal run IDs never surface in commands. A numbered handle isn't a reusable definition name, so the dashboard disables **save** until you pick a new unique `meta.name` and save the edited script yourself. See [Slash Commands](04-slash-commands.md) for examples.

### Skills

```toml
[skills]
paths = ["~/my-team-skills"]          # additional directories to scan
ignore = ["~/my-team-skills/wip"]     # paths to exclude
disabled = ["wip-skill"]              # skill names to keep listed but inactive
```

### Harness compatibility

Control vendor compatibility for Cursor, Claude, and Codex. Every cell defaults to `true`. `mlx-agent` bundles `resume-claude`, `resume-codex`, and `resume-cursor` by default in `~/.mlx-agent/bundled/skills/` (overridable via `~/.mlx-agent/skills/`). Claude Code and Codex auto-scan when `[compat.<vendor>] sessions = true` and the matching skill is enabled; opt out via `[compat.<vendor>] sessions = false` or `[skills] disabled = ["resume-claude", "resume-codex"]` (either skips foreign-session filesystem I/O for that vendor). Cursor supports manual `/resume-cursor <id-or-path>` today (`[compat.cursor] sessions` is reserved for future session scanning).

```toml
[compat.cursor]
skills = true     # scan ~/.cursor/skills/ and <cwd>/.cursor/skills/
rules = true      # scan ~/.cursor/rules/ and <dir>/.cursor/rules/
agents = true     # scan ~/.cursor/ for named instruction files
mcps = true       # scan ~/.cursor/mcp.json and <cwd>/.cursor/mcp.json
hooks = true      # scan ~/.cursor/hooks.json and <cwd>/.cursor/hooks.json
sessions = true   # reserved for future Cursor session scanning (use /resume-cursor <id-or-path> manually)

[compat.claude]
skills = true     # scan ~/.claude/skills/ and <cwd>/.claude/skills/
rules = true      # scan ~/.claude/rules/ and <dir>/.claude/rules/
agents = true     # scan ~/.claude/ and <dir>/.claude/CLAUDE*.md
mcps = true       # scan ~/.claude.json for MCP servers
hooks = true      # scan ~/.claude/settings.json for hooks
sessions = true   # auto-scan recent Claude Code sessions (opt out here or via [skills] disabled = ["resume-claude"])
plugins = true    # Claude plugins and <dir>/.claude/agents/, ~/.claude/agents/

[compat.codex]
sessions = true   # auto-scan recent Codex sessions (opt out here or via [skills] disabled = ["resume-codex"])
```

Codex's `skills`, `rules`, `agents`, `mcps`, and `hooks` cells are reserved and currently inert — they do not enable `.codex` discovery.

For Claude and Cursor, `rules` and `agents` are independent: turning off named instruction files doesn't disable the home or project rules directory, and turning off rules doesn't disable named files. Claude's `agents` cell gates home-level `~/.claude/` named files and project `<dir>/.claude/CLAUDE*.md`; generic top-level `Claude.md`, `CLAUDE.md`, and `CLAUDE.local.md` stay recognized. Project rule paths are scanned at every directory from the repo root down to the current one.

Claude's `plugins` cell gates every Claude plugin source: project `.claude/plugins/`, `~/.claude/plugins/`, `~/.claude/plugins/installed_plugins.json`, the marketplaces in `.claude/settings.json` and `known_marketplaces.json`, and the `enabledPlugins` list in `~/.claude/settings.json`. It also gates subagent definitions in `.claude/agents/` and `~/.claude/agents/`. Plugins from `--plugin-dir`, `_meta.pluginDirs`, `.mlx-agent/plugins/`, `~/.mlx-agent/plugins/`, `mlx-agent` installs, and `[plugins].paths` still load.

`mlx-agent inspect` reports cells that still need session-start resolution as `?` until a value is available; cells with an explicit env or TOML value use that value. Affected discovery entries report `compatibilityStatus: "unresolved"` in JSON and `[compat unresolved]` in human output.

### Plugins

```toml
[plugins]
paths = ["~/my-plugins/custom-tools"]
disabled = ["user/a1b2c3d4/noisy-plugin"]
```

### Hints

`[hints]` holds small persisted UI preferences: remembered answers and modal layout. `mlx-agent` writes these for you as you use the TUI, but you can edit or delete them by hand; removing a key restores the default.

`[hints]` is read from the **effective config merge**, with the usual local precedence: system `managed_config.toml` → user `managed_config.toml` → user `config.toml` → user `requirements.toml` → system `requirements.toml`, higher layers winning. The TUI only ever **writes** these to your user `~/.mlx-agent/config.toml`.

```toml
[hints]
new_session_worktree_mode = "never"    # /new worktree prompt: "ask" | "always" | "never"
fork_worktree_mode = "ask"             # /fork worktree prompt: "ask" | "always" | "never"
```

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `new_session_worktree_mode` | string | `"never"` | Worktree prompt for `/new`: `ask` shows the popup, `always` creates a worktree, `never` skips it. |
| `fork_worktree_mode` | string | `"ask"` | Worktree prompt for `/fork`: `ask`, `always`, or `never`. |

### Notifications

Fire terminal notifications when the agent finishes a turn or needs approval. They use terminal-native protocols (OSC 9, OSC 99, OSC 777, or BEL) and are focus-gated by default, so they only fire when you're not looking at the terminal.

```toml
[ui.notifications]
method = "auto"           # auto|osc9|osc99|osc777|bel|none
condition = "unfocused"   # unfocused|always|never
idle_threshold_secs = 3   # seconds unfocused before a notification fires
events = ["turn_complete", "approval_required"]
sleep_prevention = true   # prevent display sleep during agent turns
progress_bar = true       # show tab progress bar (OSC 9;4)

[ui.notifications.title]
enabled = true
items = ["action-required", "spinner", "activity", "session-name", "grok"]
```

| Option | Type | Default | Description |
|--------|------|---------|-------------|
| `method` | string | `"auto"` | Notification protocol. `auto` picks the best for your terminal. |
| `condition` | string | `"unfocused"` | When to notify: `unfocused` (only when the terminal lost focus), `always`, or `never`. |
| `idle_threshold_secs` | integer | `3` | Minimum seconds unfocused before a notification fires. |
| `events` | array | `["turn_complete", "approval_required"]` | Events that trigger notifications. Options: `turn_complete`, `approval_required`, `session_ready`, `task_complete`, `agent_error`. |
| `sleep_prevention` | bool | `true` | Keep the display awake while the agent works (macOS/Linux). |
| `progress_bar` | bool | `true` | Show a progress indicator in the terminal tab (OSC 9;4). |
| `title.enabled` | bool | `true` | Set the terminal title to reflect agent state. |
| `title.items` | array | (see above) | Items shown in the title bar. Options: `action-required`, `spinner`, `activity`, `session-name`, `cwd`, `model`, `turn-timer`, `grok`. |

#### Terminal support matrix

| Terminal | Auto Protocol | Focus Tracking | Progress Bar |
|----------|---------------|----------------|--------------|
| iTerm2 | OSC 9 | Yes | Yes |
| Kitty | OSC 99 | Yes | No |
| Ghostty | OSC 777 | Yes | Yes |
| WezTerm | OSC 9 | Yes | Yes |
| Warp | OSC 9 | Yes | No |
| Alacritty | BEL | Yes | No |
| VS Code | BEL | Yes | No |
| Apple Terminal | BEL | No | No |
| VTE (GNOME Terminal) | OSC 777 | Yes | No |
| Unknown | BEL | No | No |

With `method = "auto"`, `mlx-agent` detects the terminal brand and picks the best protocol. Set `method` explicitly to override that.

#### Notification hooks (inactive)

> **Note:** `[[ui.notifications.hooks]]` is parsed for config compatibility only — the TUI notification service currently emits terminal notifications only and does not execute configured notification hook commands (and a malformed `[[ui.notifications.hooks]]` entry causes the `[ui.notifications]` block to fall back to defaults). To run shell commands on agent events (such as `Notification` or `Stop`), use [lifecycle hooks](10-hooks.md) instead.

#### Troubleshooting

Run `/doctor` in the affected session. It shows the detected notification and focus issues, the relevant configuration file, and the steps to resolve them. An explicit `method = "bel"` is treated as intentional. `method = "none"` turns off notification and focus findings.

**Sleep prevention not taking effect:** on macOS, sleep prevention uses `IOPMAssertionCreateWithName` via CoreFoundation; on Linux, `systemd-inhibit` (which must be on `$PATH`). Make sure the relevant tool is available. Prevention is only active during agent turns and releases automatically when the turn ends.

### Status line

An optional row at the bottom of the full-screen pager, disabled by default. Opt in with `[ui.status_line]`:

```toml
[ui.status_line]
type = "builtin"                # builtin | command | disabled
items = ["cwd", "model", "context"]
```

The other keys are `items` (which built-in segments to show, in order), `command`, `padding`, and `refresh_interval` (in seconds; re-runs a `command` row on a timer, so an incident page or a CI status reaches an idle session). The [Status Line guide](25-status-line.md) documents all of them, along with the JSON contract a `command` script reads on stdin and an example script.

Minimal mode has no status-line row; it uses the terminal tab title instead (see [Notifications](#notifications) `title.items`).

### Keyboard shortcuts

Keyboard shortcuts are **not** configurable — all bindings are built in. See [Keyboard Shortcuts](03-keyboard-shortcuts.md) for the complete reference.

### Local Debug & Performance Logging

All diagnostics and performance traces in `mlx-agent` stay **strictly local on disk** — nothing is uploaded to external telemetry backends.

| Mechanism | Output Path | What It Captures |
|-----------|-------------|------------------|
| `--debug` or `GROK_DEBUG_LOG=1` | `~/.mlx-agent/debug/<session_id>.txt` (plus `<role>-<pid>.txt` fallback and `latest.txt` symlink on Unix; files older than 7 days are pruned) | Per-session debug firehose across internal crates (ignores a narrow `RUST_LOG`). Set `GROK_DEBUG_LOG=/path/to/file.log` to write a single flat file instead. |
| `--debug-file <FILE>` or `GROK_LOG_FILE=<path>` | `<path>` (used verbatim) | Single-file debug log respecting `RUST_LOG` (defaults to `DEBUG`). Takes precedence over `GROK_DEBUG_LOG`. |
| Always-on unified log | `~/.mlx-agent/logs/unified.jsonl` | Structured internal operational and startup timing events. |
| `GROK_HOOKS_LOG=1` (or `<path>`) | `~/.mlx-agent/logs/hooks.log` (or `<path>`) | Dedicated debug log for hook and plugin discovery, dispatch, and execution. |
| `--log-sampling` or `GROK_LOG_SAMPLING=1` | `~/.mlx-agent/logs/sampling.jsonl` | JSONL log of model sampling events. |
| `GROK_INSTRUMENTATION=log` \| `chrome` | `~/.mlx-agent/logs/instrumentation.log` or `~/.mlx-agent/logs/instrumentation.trace.json` (override with `GROK_INSTRUMENTATION_LOG`) | Structured timing instrumentation (`log`) or a `tracing-chrome` Chrome trace (`chrome`) viewable in `chrome://tracing` or Perfetto. |
| `GROK_SPAN_PROFILE_OUT=<file\|dir>` | `<file>` or `<dir>/<label>-<pid>-<started_at>.folded` | Folded wall-time span stacks written on process exit (compatible with flamegraph tools). Pass a directory for multi-process runs. |
| `mlx-agent trace --local <session_id>` | Local `.tar.gz` archive | Archives raw session files byte-for-byte (prompts, history, tool output — unredacted, `0600` on Unix) for offline local inspection (`--local` is required; remote trace upload is disabled). Keep full bundles local and redact before sharing. |

Examples (create and lock down a private user-owned directory with `umask 077` before capturing debug logs or profiles, and review/redact debug logs before sharing since they can include shell command text):

```bash
# Create a private debug/profile directory first
mkdir -p ~/.mlx-agent/debug/profiles && chmod 700 ~/.mlx-agent/debug ~/.mlx-agent/debug/profiles

# Per-session debug logs in ~/.mlx-agent/debug/
(umask 077 && mlx agent --debug)

# Tail the latest session debug log
tail -f ~/.mlx-agent/debug/latest.txt

# Single-file log with RUST_LOG filtering
(umask 077 && GROK_LOG_FILE=~/.mlx-agent/debug/mlx-agent.log RUST_LOG=debug mlx-agent)

# Capture a Chrome trace and folded wall-time profile inside the private directory
(umask 077 && GROK_INSTRUMENTATION=chrome GROK_INSTRUMENTATION_LOG=~/.mlx-agent/debug/profiles/trace.json GROK_SPAN_PROFILE_OUT=~/.mlx-agent/debug/profiles mlx-agent)

# Export a local session trace archive
mlx-agent trace --local <session-id>
```

### Example: Team / Custom Proxy Configuration

A complete local config for pointing `mlx-agent` at a shared internal proxy with a credential helper:

```toml
[cli]
use_leader = false

[auth_provider.corp-sso]
command = "/usr/local/bin/corp-llm-token"
args = ["--audience", "llm-gateway"]
token_ttl_secs = 3600
timeout_secs = 30

[model_providers.corp-proxy]
base_url = "https://llm-proxy.acme.com/v1"
api_backend = "chat_completions"
auth_provider = "corp-sso"

[models]
default = "company-coder"

[model.company-coder]
model = "coder-32b"
model_provider = "corp-proxy"
name = "Company Coder 32B"
context_window = 131072
```

---

## pager.toml (appearance configuration)

Location: `~/.mlx-agent/pager.toml`. This controls the TUI's look and feel. Changes apply on restart.

### Terminal

```toml
[terminal]
alt_screen = "auto"                   # fullscreen mode: "auto", "always", "never"
```

- `auto` (default): use the alternate screen when the terminal supports it.
- `always`: always use the alternate screen.
- `never`: run inline in the terminal's main scrollback buffer.

### Animation

```toml
[animation]
fps = 30                              # animation frame rate (ticks per second)
wave_rows = 32                        # rows per wave cycle for accent animation
```

### Prompt

```toml
[prompt]
collapse_unfocused = true             # collapse prompt when scrollback is focused
mouse_hover = true                    # show hover highlight on the prompt widget
show_prefix = true                    # show the prompt prefix character
```

Compact mode isn't persisted here — control it at runtime with `[ui] compact_mode` or the `/compact-mode` command.

### Scrollback

```toml
[scrollback.layout]
outer_vpad = 1                        # vertical padding
outer_hpad_left = 2                   # left horizontal padding
outer_hpad_right = 2                  # right horizontal padding
block_pad_left = 2                    # padding inside block, left of content
block_pad_right = 2                   # padding inside block, right of content

[scrollback.scrollbar]
enabled = true                        # show scrollbar
gap_left = 0                          # gap between content and scrollbar
gap_right = 0                         # gap between scrollbar and screen edge

[scrollback.scroll]
margin = 0                            # minimum context lines above/below selection
min_page_fraction = 0                 # minimum scroll as % of viewport (0-100)
follow_indicator = "center"           # ▼/▲ scroll indicators: "center" or "none"
follow_auto_select = true             # auto-select latest entry in follow mode
follow_by_overscroll = true           # scrolling past bottom engages follow mode
anchor_on_fold = true                 # keep block position when folding
respect_manual_folds = true           # opt-in (default: false): keep manually folded blocks as-is during streaming/finish; expanding while following stops auto-scroll

[scrollback.display]
sticky_headers = true                 # pin user prompts as sticky headers
tab_width = 4                         # spaces per tab character
expandable_indicator = true           # show expand indicator on foldable entries
expandable_indicator_running = true   # show indicator on running entries
expandable_indicator_char = "›"       # character for the expand indicator (default: "›")
selection_buttons = false             # show copy/view buttons on selection
line_under_last_entry = false         # horizontal line below last entry
group_selection_split = true          # split selection box for expanded blocks
highlight_overlays_border = false     # highlight extends over selection box border
dim_accent = 0.5                      # dimming factor for collapsed accents (0.0-1.0)
```

`respect_manual_folds` is off by default. Turn it on and a block you fold by hand is pinned: streaming updates and finish events (a thinking block ending, say) leave its fold state alone, and expanding a block while follow-mode is tailing new content stops the auto-scroll so the view stays put. Follow resumes via `Shift+G`, `j` at the last entry, scrolling past the bottom, or sending a new prompt. `Shift+E` clears all pins; `Ctrl+E` clears pins on thinking blocks.

### Block configuration

```toml
[scrollback.blocks.edit]
indent = true                         # indent diff content
vpad = false                          # vertical padding
# expanded_by_default = true          # Unset follows Collapsed edit blocks. When that setting is on,
                                      # edits start collapsed even if this line is true.
dual_line_numbers = false             # two-column line numbers (old + new)
# line_summary = false                # show +N/-M in the collapsed header; unset follows the same flag
hunk_separator = "…"                  # separator between diff hunks (default: "…")

[scrollback.blocks.prompt]
vpad = true                           # vertical padding
show_prefix = true                    # show prompt prefix character
min_lines = 2                         # minimum content lines in sticky mode

[scrollback.blocks.thinking]
animate = true                        # animated accent while thinking
truncated_lines = 3                   # lines in truncated mode
```

### Plugins

```toml
disable_plugins = false               # hide hooks/plugins UI entirely
```

---

## Environment variables

The runtime binary preserves `GROK_*` and `XAI_API_KEY` environment variable names. When launching via `@mlx-node/cli` (`mlx agent`), the `MLX_*` launcher variables below also apply.

### Endpoints & credentials

| Variable | Description |
|----------|-------------|
| `XAI_API_KEY` | Fallback API key (also passed automatically by `mlx agent` for its loopback server; legacy `GROK_CODE_XAI_API_KEY` is accepted as fallback) |
| `GROK_XAI_API_BASE_URL` | Base URL for default API-key inference and built-in model fallback (default: `http://127.0.0.1:8080/v1`) |
| `GROK_MODELS_BASE_URL` | Base URL for `/models` discovery and custom-endpoint inference |
| `GROK_MODELS_LIST_URL` | Full URL overriding `{base}/models` for catalog discovery only (does not change the inference base URL) |
| `GROK_CLI_CHAT_PROXY_BASE_URL` | Override default proxy base URL (default: `http://127.0.0.1:8080/v1`) |
| `GROK_DEFAULT_MODEL` | Override default model for new sessions |
| `MLX_AGENT_CREDENTIALS_STORE` | `keychain` or `file`: where MCP OAuth tokens and secret values are kept; overrides `[credentials] store` |

### `mlx agent` launcher (`@mlx-node/cli`)

| Variable | Description |
|----------|-------------|
| `MLX_MODELS_DIR` | Override the local models directory (default: `~/.mlx-node/models`) |
| `MLX_AGENT_HOME` | Override the agent config home passed to `mlx-agent` as `GROK_HOME` (default: `$HOME/.mlx-agent`) |
| `MLX_AGENT_BIN` | Path to a locally built `mlx-agent` binary (shadows the managed download in `~/.mlx-node/bin`) |
| `MLX_AGENT_TAG` | Pin the release tag downloaded by `mlx agent update` |

### Paths & config overlays

| Variable | Description |
|----------|-------------|
| `GROK_HOME` | Override config directory for direct `mlx-agent` invocations (default: `$HOME/.mlx-agent`) |
| `GROK_CONFIG` | Inline JSON config overlay (deep-merged above `config.toml`, below `requirements.toml`) |
| `GROK_CONFIG_PATH` | Path to an additional JSON/TOML config overlay file |
| `GROK_RESPECT_GITIGNORE` | Force gitignore filtering on (`1`) or off (`0`); overrides `[tools] respect_gitignore` |

### Features & UI

| Variable | Description |
|----------|-------------|
| `GROK_THEME` | Force color theme name (or `auto` / `system`); `LC_GROK_THEME` is also accepted |
| `GROK_AGENT_DASHBOARD` | Enable (`1`) or disable (`0`) the Agent Dashboard |
| `GROK_SUBAGENTS` | Enable (`1`) or disable (`0`) subagents |
| `GROK_WORKFLOWS` | Enable (`1`) or disable (`0`) background workflows and select the `/goal` driver (default on: host-owned workflow driver; off: legacy `update_goal`) |
| `GROK_AGENT` | Custom agent definition path or name |
| `GROK_DEFAULT_SELECTED_PERMISSION` | Override `[ui] default_selected_permission` |
| `GROK_EXIT_TIMEOUT_SECS` | Seconds after a quit is requested before the process is force-exited if teardown hangs (default: 25, `0` disables; a hard exit follows 5s later) |

### Local debug & performance logging

| Variable | Description |
|----------|-------------|
| `GROK_DEBUG_LOG` | Set to `1` for per-session debug logs in `~/.mlx-agent/debug/`, or to a file path for a single flat file |
| `GROK_LOG_FILE` | Write logs to this file path (used verbatim; respects `RUST_LOG` and overrides `GROK_DEBUG_LOG`) |
| `RUST_LOG` | Log level filter (e.g. `debug`); controls `GROK_LOG_FILE` and headless stderr output. TRACE output of the ACP SDK (`agent_client_protocol`) is never logged: it holds the messages a client sends, MCP env and header values included |
| `GROK_HOOKS_LOG` | Set to `1` (`~/.mlx-agent/logs/hooks.log`) or a custom file path to log hooks and plugins |
| `GROK_LOG_SAMPLING` | Set to `1` (or pass `--log-sampling`) to write JSONL sampling events to `~/.mlx-agent/logs/sampling.jsonl` |
| `GROK_INSTRUMENTATION` | `log` (`~/.mlx-agent/logs/instrumentation.log`) or `chrome` (`~/.mlx-agent/logs/instrumentation.trace.json`) |
| `GROK_INSTRUMENTATION_LOG` | Override output path for `GROK_INSTRUMENTATION` |
| `GROK_SPAN_PROFILE_OUT` | File or directory path for folded wall-time span stack profiles written on exit |

---

## File locations

| Path | Description |
|------|-------------|
| `~/.mlx-agent/config.toml` | Main user configuration file |
| `~/.mlx-agent/pager.toml` | TUI appearance configuration |
| `~/.mlx-agent/managed_config.toml` | Optional local managed defaults (user home) |
| `~/.mlx-agent/requirements.toml` | Optional local policy constraints (user home) |
| `/etc/grok/managed_config.toml` | Optional system-wide local defaults (Unix) |
| `/etc/grok/requirements.toml` | Optional system-wide local policy constraints (Unix) |
| `~/.mlx-agent/credentials.enc` | MCP OAuth tokens and secret env/header values, encrypted with a key in the macOS keychain, Windows Credential Manager, or the Linux Secret Service |
| `~/.mlx-agent/credentials.json` | The same, as plaintext (`0600`), with `[credentials] store = "file"`, in a build without `os-keychain`, or when the keychain did not answer on the first run |
| `~/.mlx-agent/credentials.lock` | Lock that serializes credential store writes across processes |
| `~/.mlx-agent/sessions/` | Persisted sessions (organized by working directory) |
| `~/.mlx-agent/skills/` | User-scoped skill definitions |
| `~/.mlx-agent/plugins/` | User-scoped plugins |
| `~/.mlx-agent/agents/` | User-scoped agent definitions |
| `~/.mlx-agent/workflows/` | User-scoped Rhai workflows |
| `~/.mlx-agent/logs/` | Internal logs (`unified.jsonl`, `sampling.jsonl`, `hooks.log`, `instrumentation.trace.json`, MCP server logs) |
| `~/.mlx-agent/debug/` | Per-session debug firehose logs (`--debug` / `GROK_DEBUG_LOG=1`) |
| `.mlx-agent/config.toml` | Project-scoped MCP servers, plugins, permission rules, and `[mcp] max_output_bytes` |
| `.mlx-agent/skills/` | Project-scoped skill definitions |
| `.mlx-agent/plugins/` | Project-scoped plugins |
| `.mlx-agent/agents/` | Project-scoped agent definitions |
| `.mlx-agent/hooks/` | Project-scoped hooks |
| `.mlx-agent/workflows/` | Project-scoped Rhai workflows |

### How `mlx-agent` saves `config.toml`

Writes to **`~/.mlx-agent/config.toml`** (`/settings`, `/vim-mode`, and other user-config saves) follow a leaf symlink. The atomic rename writes the referent (a file in your dotfiles repo). The link stays a link. If the link is dangling, the write creates the referent as a regular file.

Writes to a **project** `.mlx-agent/config.toml` (MCP / plugin / permission edits) **replace** a leaf symlink with a regular file. That keeps a later save from following the link out of the repository.

Every save writes `config.toml` with owner-only permissions (`0600` on Unix) while holding the config write lock, since the file may still hold MCP values as text.

A user `config.toml` that cannot be parsed is not overwritten. Fix the syntax (or restore a backup) and save again.

---

## Project-scoped configuration

Some settings can be set per-project by placing files in `.mlx-agent/` inside your repository:

| File | What it configures |
|------|--------------------|
| `.mlx-agent/config.toml` | MCP servers, plugins, permission rules, and the `[mcp] max_output_bytes` tool-result cap (other sections load only from `~/.mlx-agent/config.toml`) |
| `.mlx-agent/skills/` | Project-specific skills |
| `.mlx-agent/hooks/` | Project-specific lifecycle hooks |
| `.mlx-agent/agents/` | Project-specific agent definitions |
| `.mlx-agent/workflows/` | Project-specific Rhai workflows |
| `AGENTS.md` | Project instructions (system prompt) |

Project-scoped MCP servers override global ones with the same name (full replacement, not a merge).
