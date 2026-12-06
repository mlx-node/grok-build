# MCP Servers

MCP (Model Context Protocol) servers extend `mlx-agent` with external tool integrations. They let `mlx-agent` interact with any service that implements the MCP standard.

---

## What Are MCP Servers?

An MCP server is a process or endpoint that exposes tools to `mlx-agent` over a standardized protocol. When you configure an MCP server, its tools become available to the model alongside `mlx-agent`'s built-in tools. The model can discover and call these tools during a session.

For example, a GitHub MCP server might expose tools like `create_issue`, `list_pull_requests`, and `search_code`. A database server might expose `query`, `list_tables`, and `describe_schema`.

See the [MCP specification](https://modelcontextprotocol.io) for protocol details.

---

## Configuration

MCP servers are configured in `~/.mlx-agent/config.toml` under `[mcp_servers.<name>]` sections.

To distribute MCP servers across machines, or to restrict which servers users may run (`allowedMcpServers` / `deniedMcpServers` in local `requirements.toml` / `managed_config.toml`, with Claude `managed-settings.json` advisory for foreign-defined servers), see [Distribute across an organization](09-plugins.md#distribute-across-an-organization) in the Plugins guide.

### stdio Transport (Local Process)

`mlx-agent` spawns a local process and communicates over stdin/stdout:

```toml
[mcp_servers.my-server]
command = "/path/to/server"           # Server executable
args = ["--flag", "value"]            # Command arguments
env = { LOG_LEVEL = "info" }          # Environment variables (secrets: see below)
enabled = true                        # Enable or disable the server (default: true)
startup_timeout_sec = 30              # Server startup timeout, seconds (default: 30)
tool_timeout_sec = 6000               # Per-tool-call timeout fallback, seconds (default: 6000)
tool_timeouts = { slow_op = 120 }     # Per-tool timeout overrides, seconds
```

> **Global startup-timeout override:** instead of setting `startup_timeout_sec`
> per server, you can change the default for all servers via the `MCP_TIMEOUT`
> environment variable (milliseconds, compatible with Claude Code) or
> `GROK_MCP_STARTUP_TIMEOUT_SECS` (seconds). A per-server `startup_timeout_sec`
> still takes precedence over both. Cold-start `npx`/`uvx` servers that download
> packages on first launch often need this; the default is 30s.
>
> **MCP tool-result size cap:** large MCP / `use_tool` results are truncated
> inline (full payload spilled under the session `mcp/` folder). Default is
> **20_000 bytes**. Override via:
>
> - env `GROK_MAX_MCP_OUTPUT_BYTES` or `MAX_MCP_OUTPUT_BYTES` (bytes; `GROK_MAX_MCP_OUTPUT_BYTES`
>   wins if both are set; Claude-style name, bounded by **bytes** rather than tokens)
> - `config.toml` — user-level (`~/.mlx-agent/config.toml`) **or repo-level**
>   (`.mlx-agent/config.toml` anywhere on the cwd → git-root chain; the deepest
>   file wins, and the repo value applies only once the folder is trusted):
>
> ```toml
> [mcp]
> max_output_bytes = 40000
> ```
>
> Precedence: local `requirements.toml` > env > repo `.mlx-agent/config.toml` >
> user/managed config > default. Repo edits apply to running sessions in that
> directory via config hot-reload.

### HTTP/SSE Transport (Remote Server)

For remote MCP servers accessible over HTTP:

```toml
[mcp_servers.remote-api]
url = "https://mcp.example.com/api"
headers = { "Authorization" = "Bearer ${MCP_API_TOKEN}" }
```

Keep API keys and tokens out of `env` and `headers` text: add them with `mlx-agent mcp add -e` / `-H` so they go to the credential store, or reference an environment variable. A key that the server takes only in the URL query can be stored with `--secret-query`. See [Secrets and the credential store](#secrets-and-the-credential-store).

MCP data-plane requests (JSON-RPC and SSE) and the anonymous-access probe carry a
default `User-Agent: grok-cli/<version>` header, where `<version>` is the `mlx-agent` binary
version. OAuth discovery, client registration, and token requests are issued by the
rmcp OAuth client and keep its own behavior (no default `User-Agent`). A valid
`User-Agent` entry in the server's `headers` overrides the default; an invalid
configured `User-Agent` value is dropped by header parsing (with a warning), so such a
server still receives the default. Exception: Figma MCP servers (server name `figma`,
or a `figma.com` host — case-insensitive) send the bare token `grok-cli` with no version
unless the config supplies its own `User-Agent`.

### Streamable HTTP with Session ID

```toml
[mcp_servers.my-streamable-server]
url = "https://mcp.example.com/api/mcp"
headers = { "x-mcp-session-id" = "{{session_id}}" }
```

### ACP SDK Reverse-Channel Transport (In-Process SDK Servers)

When embedding `mlx-agent` through the Agent Client Protocol (ACP), a host SDK can expose in-process MCP servers without spawning a subprocess or opening a network port. The host registers them in `session/new` via `_meta["x.ai/mcp/servers"]` (entries of `{ "name", "serverId" }` — note `_meta` keys do not carry a leading underscore). `mlx-agent` then bridges MCP JSON-RPC requests back to the host over the ACP reverse channel using the raw JSON-RPC wire method `_x.ai/mcp/sdk_call` (SDK `ext_method` name `x.ai/mcp/sdk_call`, since `agent-client-protocol` prepends/strips the leading `_` on the wire — see [Agent Mode — Extension methods](15-agent-mode.md#extension-methods)):

```json
{"jsonrpc": "2.0", "id": 1, "method": "_x.ai/mcp/sdk_call", "params": {"serverId": "srv_0", "message": {"jsonrpc": "2.0", "id": 1, "method": "tools/list"}}}
```

Tool calls route through the same `search_tool` / `use_tool` catalog as stdio and HTTP/SSE servers. This bridge is currently half-duplex (client-to-server requests and responses only; server-initiated notifications, `sampling/createMessage`, `roots/list`, and elicitation are not bridged).

---

## CLI Management

Manage MCP servers from the command line without editing config files:

```bash
# List configured MCP servers
mlx-agent mcp list
mlx-agent mcp list --json          # Machine-readable output

# Add a stdio server. Everything after -- is the server command, so flags
# like -y reach the server instead of being parsed by mlx-agent.
mlx-agent mcp add filesystem -- npx -y @modelcontextprotocol/server-filesystem /path/to/dir

# Add a stdio server with a secret. -e KEY with no value asks for it without
# showing it; the value goes to the credential store (-e is repeatable)
mlx-agent mcp add github -e GITHUB_TOKEN -- npx -y @modelcontextprotocol/server-github

# The same, with the value read from stdin
printf %s "$TOKEN" | mlx-agent mcp add github -e GITHUB_TOKEN --secret-stdin -- npx -y @modelcontextprotocol/server-github

# A value that is not secret goes into config.toml as it is
mlx-agent mcp add postgres --env-plain PGAPPNAME=mlx-agent -- npx -y @modelcontextprotocol/server-postgres postgres://localhost/mydb

# Store an argument in the credential store. N counts from 1 after the command;
# an empty argument asks for the value without showing it
mlx-agent mcp add postgres --secret-arg 3 -- npx -y @modelcontextprotocol/server-postgres ''

# Store a URL query value; an empty ?api_key= asks for it the same way
mlx-agent mcp add --transport http search 'https://mcp.example.com/mcp?api_key=' --secret-query api_key

# Add a remote HTTP server
mlx-agent mcp add --transport http context7 https://mcp.context7.com/mcp

# Add a remote server with an authentication header, stored like -e values
# (-H / --header is repeatable; NAME alone asks for the value)
mlx-agent mcp add --transport http api https://mcp.example.com/mcp --header Authorization

# Add a remote SSE server
mlx-agent mcp add --transport sse linear https://mcp.linear.app/sse

# Remove a server
mlx-agent mcp remove github

# Enable or disable a local/TOML (or compat-sourced) server
mlx-agent mcp enable github
mlx-agent mcp disable github

# Diagnose a server's configuration and connectivity
mlx-agent mcp doctor               # Check every configured server
mlx-agent mcp doctor github        # Check one server
mlx-agent mcp doctor --json        # Machine-readable output

# Manage secret values and the credential store
mlx-agent secrets migrate          # Move env/header text and model api_key text in config.toml into the store
mlx-agent secrets migrate --arg postgres:3 --query search:api_key   # Also move these
mlx-agent secrets set-api-key --provider gw   # Store the API key of [model_providers.gw] (--model KEY for [model.KEY])
mlx-agent secrets remove-api-key --provider gw   # Delete that api_key and its stored key
mlx-agent secrets rekey            # Use a store copied from another agent home
mlx-agent secrets reset            # Delete the encrypted store and its key
```

The transport defaults to `stdio`; pass `--transport http` or `--transport sse` for remote servers.

By default `mlx-agent mcp add` writes to `~/.mlx-agent/config.toml` (`--scope user`). Use `--scope project` to write to `.mlx-agent/config.toml` in the current directory instead, which can be committed and shared with your team (see [Project-Scoped MCP Servers](#project-scoped-mcp-servers)). `-e` and `-H` values go to the credential store and `config.toml` gets a `secret:` ref in their place, so a committed project config never holds the value; `--env-plain` and `--header-plain` write the value into `config.toml` as it is. An empty value, a `secret:` ref, or a value made only of variables (`${VAR}`, `$VAR`, also after one auth scheme such as `Bearer `) is always written as it is. Any other value is stored as the server would get it, so `a$$b` is stored as `a$b`. A value with a `${VAR:-text}` fallback, or one that names a variable set in your shell, is refused: see [Dollar signs in values](#dollar-signs-in-values). A value typed on the command line (`-e KEY=VALUE`) can stay in your shell history: give only the name to type it unseen, or pass `--secret-stdin` to read the one valueless name from stdin. With no value, no terminal, and no `--secret-stdin`, `mcp add` fails. Error messages name the key, never the value. See [Secrets and the credential store](#secrets-and-the-credential-store).

`--secret-arg N` (stdio servers) and `--secret-query PARAM` (HTTP and SSE servers) store argument `N` of the command, counted from 1 after the command, or the value of the URL query parameter `PARAM` the same way, and write a ref in its place; both are repeatable. Leave the argument empty (`''`), or write the parameter as `PARAM=` or a bare `PARAM`, to type the value unseen or read it with `--secret-stdin`. A value given in the URL is stored decoded (`a%20b` is stored as `a b`); a value you type or pipe in is taken as it is. `mcp add` refuses, before it writes anything, a position past the last argument, a parameter the URL does not have exactly once, a parameter name with characters other than letters, digits, `-`, and `_`, an argument or query value with no text of its own (`${VAR}`, a `secret:` ref), and the `$` cases refused for `-e` values. A stdio server with a stored value runs in the folder of its config file, and a stored argument is visible in the process list while the server runs: see [Secret refs](#secret-refs). After writing the server, `mcp add` notes each argument or URL part that looks like a secret and is still written as text, with the flag that stores it. `mlx-agent mcp list` shows servers from both scopes, marking project-scoped ones with `(project)` and disabled ones with `(disabled)`.

`mlx-agent mcp list` prints each server's command and arguments, or its URL, as the config file writes them (`${VAR}` unexpanded), with each argument that looks like a secret shown as `<redacted>` and each such URL password, path segment, or query value as `REDACTED`; `--json` does the same in `command`, `args`, and `url`, and `--json --show-values` prints them as written. It warns when your `config.toml` files still hold env or header values as text. `mlx-agent mcp list --json` describes each env and header value (`kind`: `literal`, `env-ref`, or `secret-ref`, plus whether a ref is stored) without printing it; a value that mixes text and variables, such as `${HOME}/token`, is a `literal`; add `--show-values` to also print the `literal` values. Stored secrets and values taken from environment variables are never printed.

`mlx-agent mcp remove` searches both scopes and exits 0 after removing the server. It also deletes the server's stored secret values and the OAuth sign-in of its URL, unless another definition the current folder reads (another scope, `.mcp.json` and other tools' files, a plugin) still has that name and URL; sign-ins of the name at other URLs stay. It exits 1 when the name is not found, or when the name is defined in both user and project scope — pass `--scope` to say which one to remove.

When the config entry is removed but its sign-in cannot be (the error says so), run `mlx-agent mcp remove <name> --leftover-sign-ins` later. It removes only the stored sign-ins of that name, prints how many it removed and their URLs (or `No leftover sign-ins of '<name>'`), and exits 0. Sign-ins are kept per server name for the whole agent home, not per project, so it refuses (exit 1) while any config the current folder reads still defines the name: user or project `config.toml`, `.mcp.json` and other tools' files, plugins, or the disabled list.

`mlx-agent mcp enable` / `disable` persist the personal on/off state to user `~/.mlx-agent/config.toml` (`disabled_mcp_servers`, and `[mcp_servers.<name>].enabled` when that entry exists). Scope:

- **Known names:** user/project `mlx-agent` TOML, names already on the disabled list, compat sources (`.mcp.json`, Claude, Cursor), and **plugin** MCP servers (same discovery as `doctor`/`/mcps`).
- **Enable only:** if the cwd-nearest project definition has sticky `enabled = false`, that single key is cleared (comments preserved); `disable` never rewrites project configs.
- **Exit behavior:** idempotent; unknown names exit 1.

Note on flag syntax: `--env` / `-e` takes one `KEY` or `KEY=value` per flag (use `-e A=1 -e B=2`, not `--env A=1 B=2`), `--header` / `-H` takes one `NAME` or `NAME: value`, a key may be given only once, and server names may only contain letters, numbers, hyphens, and underscores.

---

## Project-Scoped MCP Servers

MCP servers can be configured per-project by placing a `.mlx-agent/config.toml` in your repository:

```
my-project/
  .mlx-agent/
    config.toml
  src/
  ...
```

```toml
# .mlx-agent/config.toml
[mcp_servers.linear]
url = "https://mcp.linear.app/mcp"
enabled = true
```

When a server exposes a native HTTP/SSE endpoint, prefer the `url` form over wrapping it in a stdio proxy such as `npx mcp-remote <url>`. `mlx-agent` handles HTTP/SSE and OAuth directly, so the native form avoids an extra subprocess per session and registers `mlx-agent`'s own OAuth client with the provider.

`mlx-agent` walks from the current directory up to the git repo root, loading `.mlx-agent/config.toml` at each level:

| Location | Scope | Priority |
|----------|-------|----------|
| `~/.mlx-agent/config.toml` | All projects | Lowest |
| `<repo-root>/.mlx-agent/config.toml` | This repository | Medium |
| `<cwd>/.mlx-agent/config.toml` | Current directory | Highest |

If a project defines a server with the same name as a global one, the project version replaces it entirely (fields are not merged).

Project-scoped files contribute `[mcp_servers]`, `[plugins]`, and `[permission]` entries. `mlx-agent` reads most other config sections only from `~/.mlx-agent/config.toml`.

---

## Tool Naming

MCP tools are namespaced with the server name to avoid collisions. The catalog key is `server__tool` (two underscores):

- Server `filesystem` with tool `read_file` becomes `filesystem__read_file`
- Server `github` with tool `create_issue` becomes `github__create_issue`
- A tool segment may start with a digit: server `auth` with tool `2fa_enable` becomes `auth__2fa_enable`

### What `mlx-agent` admits

`mlx-agent` admits a listed tool into the session catalog when all of these hold (`qualify_mcp_tool_name`):

| Part | Rule |
| --- | --- |
| Server name | Starts with a letter or underscore. Then ASCII letters, digits, underscores, and hyphens only. |
| Tool name | Non-empty. ASCII letters, digits, underscores, and hyphens only. May start with a digit. |
| Delimiter | Exactly one `__`. Names with a second `__`, or with `___`, are skipped. |
| Catalog key | `server` + `__` + `tool` is at most **256** characters. |

A rejected tool is skipped. The log line is `Skipping MCP tool` with the reason. The rest of that server's tools still load.

The **64-character** cap is a provider **function-name** budget. It applies to the meta-tools `search_tool` and `use_tool` themselves. It does **not** apply to catalog keys. A `server__tool` name longer than 64 characters stays in the catalog. The model still calls it through `use_tool` with that full name.

The server name in `[mcp_servers.<name>]` / `mlx-agent mcp add` is the catalog prefix. A name that starts with a digit is a valid TOML key, but catalog admission rejects it (`InvalidServerName`). Rename the server so it starts with a letter or underscore.

A server name that ends with `_` makes `server__tool` contain `___`. Admission skips that key (`InvalidOrAmbiguousQualifiedName`).

`search_tool` / `use_tool` take the qualified catalog key, not the raw MCP tool name. Example: `github__create_issue`, not `create_issue`.

---

## Toggle Servers at Runtime

You can enable or disable MCP servers without restarting `mlx-agent` (TUI `/mcps` or CLI — see [CLI Management](#cli-management)).

### The /mcps Modal

Open the MCP servers modal in the TUI:

- Run `/mcps` as a slash command
- Or press `Ctrl+L` (non–VS Code family) and navigate to the MCP Servers tab; on VS Code family use `/plugins` or `/mcps` and open the MCP Servers tab

From the modal you can:

- See each server's source, enabled state, and tool count
- Enable or disable a server (or an individual tool) with `Space`
- Expand a server with `Enter` to view the tools it provides
- Filter by status (`All` / `Enabled` / `Disabled`) with `f`
- Refresh the list with `r` after you edit `config.toml`
- Authenticate an OAuth server with `i`
- Add a server with `a`, or remove a local server with `x` (the modal asks for confirmation; press lowercase `y` to remove, or any other key to cancel)

### Tool Discovery

The model has access to two built-in tools for working with MCP servers:

- `search_tool` — Discover available integration tools across all enabled MCP servers. Use this to find tools by name or description.
- `use_tool` — Call an integration tool discovered via `search_tool`. Specify the fully-qualified tool name (e.g., `github__create_issue`).

---

## File-backed MCP arguments

On the local filesystem (Linux, macOS, and Windows), `use_tool` accepts exactly one form:

| Form | Call | File contents |
|------|------|---------------|
| Inline | `{"tool_name":"example__update_page","tool_input":{"body":"Hello"}}` | None |
| Arguments file | `{"tool_name":"example__update_page","tool_input_file":"/tmp/mcp-arguments.json"}` | The complete remote object, such as `{"body":"Hello"}`; it cannot override the target. |
| Invocation file | `{"file":"/tmp/mcp-call.json"}` | Canonical `{"tool_name":"example__update_page","tool_input":{"body":"Hello"}}`. |

Use a serializer for large documents or servers that require JSON inside a string:

```python
import json
from pathlib import Path

body = Path("/tmp/page.html").read_text(encoding="utf-8")
arguments = {"input": json.dumps({"page_id": "123", "body": body})}
Path("/tmp/mcp-arguments.json").write_text(json.dumps(arguments), encoding="utf-8")
Path("/tmp/mcp-call.json").write_text(
    json.dumps({"tool_name": "example__update_page", "tool_input": arguments}),
    encoding="utf-8",
)
```

Nested JSON strings are not decoded again; remote `file` and `tool_input_file` keys remain server data. Do not mix forms, delegate to another file, or name a native tool. On-disk invocation keys stay canonical even when wrapper parameters are renamed.

Sources must be complete regular UTF-8 JSON objects, at most **8 MiB**. Malformed/trailing JSON, duplicate envelope keys, missing fields, null paths, and non-object invocation arguments are rejected. Each prepared batch permits **16 MiB** of source input and **32 MiB** of serialized effective invocations, including hook rewrites. File operations have a **10-second** deadline excluding permission waits. These limits do not change ordinary read windows, guarantee remote acceptance, or interrupt kernel I/O.

Read authorization and path, symlink, and opted-in ignored-file restrictions apply before loading; transport reads do not satisfy read-before-edit. Target hooks then see loaded arguments, and separate MCP approval shows the resolved target and source. Hooks may rewrite arguments, not retarget or load another file. Authentication retries reuse the approved snapshot even if the file changes. History retains the authored reference; capped hooks/approvals see effective arguments. Server echoes and hook-added context remain unchanged.

ACP client filesystems do not yet support bounded acquisition and reject file mode without agent-local fallback. File-backed invocation is supported only through `mlx-agent`'s local `use_tool`; other embedding hosts reject unresolved file inputs, and direct MCP APIs remain unchanged.

---

## Compatibility

`mlx-agent` loads MCP server configurations from multiple sources for compatibility:

| Source | Format | Location | Configurable |
|--------|--------|----------|-------------|
| `config.toml` | Native `mlx-agent` config | `~/.mlx-agent/config.toml`, `.mlx-agent/config.toml` | Always on |
| `.claude.json` | Claude Code format | `~/.claude.json` | `[compat.claude] mcps` |
| `.cursor/mcp.json` | Cursor format | `~/.cursor/mcp.json`, `<project>/.cursor/mcp.json` | `[compat.cursor] mcps` |
| `.mcp.json` | MCP standard format | Project root (cwd to git root) | Loaded unless you have imported or dismissed the Claude import prompt (the import marker is set) |

All sources are merged in priority order: `config.toml` > Claude > Cursor > `.mcp.json`. Servers from higher-priority sources take precedence when names conflict.

The Claude and Cursor MCP sources are scanned by default. To disable scanning for a specific vendor, set `[compat.<vendor>] mcps = false` in `~/.mlx-agent/config.toml` or the corresponding environment variable (`GROK_CURSOR_MCPS_ENABLED`, `GROK_CLAUDE_MCPS_ENABLED`). See [Configuration](05-configuration.md#harness-compatibility) for details. Use `mlx-agent inspect` to see which MCP servers were loaded and their vendor origin (`[cursor]`, `[claude]`).

---

## MCP OAuth

For MCP servers that require OAuth authentication, `mlx-agent` handles the credential flow automatically. When an MCP server requests OAuth credentials, `mlx-agent` opens a browser-based authorization flow and stores the resulting tokens in the credential store (see below). Refreshes are serialized across `mlx-agent` processes, so two sessions never spend the same refresh token. A refresh or a sign-in's code exchange that is under way when its session closes or `mlx-agent` exits still saves its tokens: an orderly exit waits up to 5 seconds for it.

---

## Secrets and the credential store

OAuth tokens, the secret values of `env` and `headers`, and model API keys (`mlx-agent secrets set-api-key`) live in one credential store in the agent home (`~/.mlx-agent`, or `$GROK_HOME`):

| Platform | Default store | Files |
|----------|---------------|-------|
| macOS | Keychain | `credentials.enc`, encrypted (ChaCha20-Poly1305) with a 32-byte key kept in the login keychain (service `mlx-agent`, account `credentials-key:v1:<id of this agent home>`, not synced to iCloud) |
| Windows | Keychain | `credentials.enc`, with the key in Windows Credential Manager (generic credential `mlx-agent:credentials-key:v1:<id>`, local machine) |
| Linux | Keychain | `credentials.enc`, with the key in the Secret Service of your desktop session (GNOME Keyring on DGX OS: an item in the default keyring, normally "Login", labeled `mlx-agent credentials key`, attributes `service=mlx-agent`, `account=credentials-key:v1:<id>`) |

`credentials.lock` beside them serializes every write across processes. When `credentials.json` or `credentials.enc` is a symlink, a write goes through it only when the file it points to is inside the same agent home; any other link is replaced by a file of this home, and the log names the file it pointed to, which is left as it was (it may be another agent home's store, which that home's lock guards). On macOS and Linux, reading `credentials.json` makes it owner-only when it has group or world permission bits, by the same rule: a file a symlink points to outside the agent home keeps its permissions. The keychain store needs a build with the `os-keychain` cargo feature: the released macOS, Windows and Linux binaries have it, a plain `cargo build` does not, and such a build uses `credentials.json` on every platform. An agent home inside a temp directory (the system temp dir such as `$TMPDIR` or `%TEMP%`, `/tmp`, `/var/folders`) never uses the keychain.

The old `mcp_credentials.json` is not read. The first time the store opens, it deletes that file and tells you once: "MCP sign-ins were reset by the credential store change; sign in again." If that file was a symlink or had other hard links, only that name is removed, and you are also told once where the old tokens stay in plaintext: "A plaintext copy of your MCP sign-ins remains at <path>; delete it." (for hard links: "remains under another name (a hard link) of <path>"). Delete it yourself.

Each of these store notices is told once per process, by whichever surface asks first: the terminal UI shows it in the session, a `-p` run prints it on stderr as it ends, `mlx-agent` commands that open the store (`mcp add`, `mcp remove`, `secrets ...`, `mcp doctor`, `credentials-store`) print it on stderr (stdout stays the command's own output), and ACP clients get it in `x.ai/mcp/auth_status` (`notices`) or `x.ai/credentials/status` (`notices`).

### Choosing the store

```toml
# ~/.mlx-agent/config.toml (also read from managed_config.toml and requirements.toml)
[credentials]
store = "auto"        # "auto" (default), "keychain", or "file"
```

- `auto` uses the keychain. On the first run, when the keychain does not answer (for example a locked keychain over SSH, or on Linux an SSH login with no desktop session), `auto` uses `credentials.json`; once the keychain answers later, the entries in `credentials.json` are moved into `credentials.enc` and the plain file is deleted. If `credentials.json` was a symlink or had other hard links, only that name is removed; the file it pointed to (or its other names) still holds the plaintext, and you are told once: "A plaintext copy of your MCP sign-ins and secret values remains at <path>; delete it." Delete it yourself.
- `keychain` fails with an error when the keychain cannot be used (a build without `os-keychain`, a temp-dir home). It never falls back to a file.
- `file` keeps everything in `credentials.json`. While a `credentials.enc` exists, a `file` store refuses to read or write and asks you to run `mlx-agent secrets reset`; reset (or remove the setting) first.
- The environment variable `MLX_AGENT_CREDENTIALS_STORE=keychain|file` overrides the setting (`memory` exists for tests). Project `.mlx-agent/config.toml` files and `GROK_CONFIG` cannot set the store.

Once `credentials.enc` exists, a locked keychain or a refused access prompt is an error (`credentials_locked`), never a quiet switch to a plaintext file. Unlock the keychain and retry. On macOS the keychain answers "locked" also when it cannot show its access prompt in this session (an SSH login): run `security unlock-keychain`, or run `mlx-agent` from the desktop session.

On macOS the key item's access list names the `mlx-agent` program that created it, by its code signature; another program that asks for the key gets a keychain prompt.

Windows Credential Manager and the Linux Secret Service have no per-program access list: any program you run can read the key item while you are logged in (`mcp doctor` shows `user-readable`). On Linux a locked login keyring (for example after an automatic login) shows the desktop's unlock prompt the first time the store needs the key; over SSH, the keyring of your logged-in desktop session is used.

### Secret refs

A stored value appears in `config.toml` as a whole-value ref:

```toml
[mcp_servers.github]
command = "npx"
args = ["-y", "@modelcontextprotocol/server-github"]
env = { GITHUB_TOKEN = "secret:mcp.github.env.GITHUB_TOKEN.3f9a1c07" }

[mcp_servers.api]
url = "https://mcp.example.com/mcp"
headers = { Authorization = "secret:mcp.api.header.Authorization.b41e0d92" }

[mcp_servers.postgres]
command = "npx"
args = ["-y", "@modelcontextprotocol/server-postgres", "secret:mcp.postgres.arg.3.5c2e91ab"]

[mcp_servers.search]
url = "https://mcp.example.com/mcp?api_key=secret:mcp.search.query.api_key.d07f3a62&region=eu"
```

The form is `secret:mcp.<server>.<env|header|arg|query>.<NAME>.<8 hex digits>`, where `NAME` is the env or header key, the argument's position (counted from 1 after the command), or the query parameter. A ref is a whole value: the whole env or header value, the whole argument, or the whole query value. `mlx-agent` replaces it with the stored value only when the server starts, and only when all of these match what the value was stored for:

- the server name and the place the ref sits in: the `env` / `headers` key, the argument's position, or the query parameter;
- the config file: your user `config.toml`, the same project folder's `.mlx-agent/config.toml`, or the same installed plugin;
- the destination: for HTTP and SSE servers the URL's scheme, host, and port; for stdio servers the command and its arguments.

So a ref copied into another project, another server, or a `.mcp.json`, Claude, or Cursor file does not resolve, and changing a server's host, command, or arguments needs the value set again (`mlx-agent mcp add ... -e KEY`). A ref is never resolved inside `${VAR}` expansion: a variable whose value looks like a ref stays text. When a variable's value puts a `#` or `?` into a URL so that a query ref written there is no longer that parameter's value, the server does not start and reports `needs_secret`. Servers that an ACP client sends resolve refs only when the definition is identical to one `mlx-agent` loaded itself.

A stored query value is sent percent-encoded, with only `A-Z a-z 0-9 - _ . ~` kept as they are, so a `+` that was written in the URL reaches the server as `%2B`. A server whose URL carries a stored query value never uses OAuth: when it answers 401, the handshake fails and no sign-in is offered. It follows a redirect only within the URL's scheme, host, and port: a redirect to another origin fails the request, and nothing is sent there, because the redirect target may repeat the value.

When a server repeats what it was sent while it connects, the handshake error, the server's status, and the logs show each URL in that text with its query values as `REDACTED`, and each stored value the server was given (header, query, env, or argument value of 8 characters or more), as written, percent-encoded, or with `+` for its spaces, as `[REDACTED]`. This covers an HTTP error body, a `Content-Type` that is neither JSON nor an event stream, a JSON-RPC error (its message, data, and data keys), an answer to `initialize` that is not one, a request id, the protocol versions the server names, its OAuth metadata, and its refusal to renew an expired HTTP session. A stdio server's answers are cleaned only when it got a stored value. What a server sends once it is connected, such as tool results and tool errors, is shown as it is, and so are lines the MCP library logs itself, such as its own line for a `Content-Type` it did not expect, a message that came before the answer to `initialize`, or an authorization server address it rejected.

A stdio server that gets at least one stored value runs in the folder of the file that defines it: your home folder for the user `config.toml`, the project folder (the one that holds `.mlx-agent/`) for a project file, and the plugin's folder for a plugin. `PWD` is set to that folder unless the server's `env` sets it, and a bare `command` is looked up on `PATH` from there. A stdio server with no stored value runs in the folder `mlx-agent` runs in. So a server that works on the session's folder (a `.` argument, relative paths) should take its secret from an environment variable (`${VAR}`). When the folder does not exist, the server does not start and the error names the folder.

A stored argument is not in `config.toml`, but other programs on the machine can read it in the process list (`ps`, Task Manager) while the server runs. When the server can read the value from an environment variable, store it with `-e` instead.

A server whose ref cannot be resolved does not start and reports a status; other servers start normally:

| Status | Meaning | What to do |
|--------|---------|------------|
| `needs_secret` | No stored value matches the ref (other file, server, or destination), or a `${VAR}` in the URL moved a query ref out of its parameter | Set the value again with `mlx-agent mcp add`; for a moved query ref, change the variable |
| `credentials_locked` | The keychain is locked, refused access, or did not answer in 8 s; on macOS also a keychain that cannot show its access prompt (an SSH login, no GUI session); on Windows also a logon session with no Credential Manager (an SSH key logon or a service); on Linux also an unlock prompt that was dismissed or could not show, or a login with no Secret Service (no session bus or no login keyring, for example SSH with no desktop session) | Unlock the keychain and retry (on macOS over SSH, `security unlock-keychain`; on Linux, unlock the login keyring in the desktop session); otherwise run `mlx-agent` from the desktop session |
| `credentials_moved` | `credentials.enc` was written by another agent home (copied or moved) | `mlx-agent secrets rekey` (or `reset` if that home's key is gone) |
| `credentials_reset` | The keychain lost the key; the unreadable file was set aside as `credentials.enc.orphan-<time>` | Sign in and set the values again |
| `credentials_store_changed` | `credentials.enc` exists but this process uses the file store | Restart, or `mlx-agent secrets reset` when you chose `file` |
| `credentials_error` | Any other store failure (an invalid setting, an unreadable file, the keychain failed) | Read the message: it names the file or setting |

Servers that use no stored value and offer no OAuth keep working while the store cannot be read. `mlx-agent mcp doctor` prints a **Credential store** section (store, protection, state, and how many values are still written as text). It shows each server's command and arguments, or its URL, as `mcp list` does, and warns about each argument or URL part that looks like a secret, without printing it, with the `migrate` flag that moves it.

### Dollar signs in values

The strings a server starts with (`command`, `args`, `env`, `cwd`, `url`, `headers`, `bearer_token_file`) are expanded once, when the server starts, the same way in `config.toml`, `.mcp.json`, and the other tools' files. A `setup` value is put into these strings first and expanded once with them. A variable's value is never expanded again.

| Written | The server gets |
|---------|-----------------|
| `$NAME`, `${NAME}` | the variable's value; the text as written when the variable is unset |
| `${NAME:-text}` | the variable's value, or `text` when it is unset |
| `$$` | one `$` |
| a `$` before no name (`$ `, `$@`, a `$` at the end) | that `$` |
| `${` with no `}` after it | the text as written |

`$NAME` takes the letters, digits, and `_` after the `$`; `${...}` ends at the first `}`.

`mcp add -e` / `-H`, `secrets migrate`, `mcp list`, and the import from Claude read an env or header value the same way:

| Value | What happens | `mcp list` kind |
|-------|--------------|-----------------|
| empty, or a whole `secret:` ref | written as it is | `literal`, `secret-ref` |
| only variables, after at most one auth scheme (`${TOKEN}`, `Bearer $TOKEN`, `Token ${A}${B}`) | written as it is | `env-ref` |
| has a `${VAR:-text}` fallback | `mcp add` refuses it; `migrate` and the import leave it as text | `env-ref`, counted as plaintext |
| anything else (`p@ss$word`, `a$$b`, `${HOME}/token`, `Splunk ${T}`) | stored as the server gets it with no variable set: `a$$b` is stored as `a$b` | `literal` |

The auth schemes are `Basic`, `Bearer`, `Bot`, `DPoP`, `GNAP`, `Negotiate`, and `Token`, in any letter case, followed by exactly one space.

A stored value is not expanded. So when a value of the last row names a variable that is set where you run the command, a stored value would differ from what the server gets: `mcp add` refuses it, `migrate` leaves it in the file and lists it, and the import keeps it as text. Write each `$` that belongs to the value as `$$`, or pass the value with `--env-plain` / `--header-plain` to keep it expanding.

### `mlx-agent secrets`

- `migrate [--scope user|project]` moves env and header values that your own `config.toml` files hold as text (the user file and the project files from the current folder up to the repo root) into the store and writes refs in their place, each stored as the server got it (`$$` becomes `$`). Values made only of variables and existing refs stay. Values with a `${VAR:-text}` fallback, or that name a variable set where `migrate` runs, stay and are listed, and so do values it cannot bind (for example a server with no command or URL host, or a server or key name with characters other than letters, digits, `-`, and `_`). Running it twice changes nothing. Files other tools own (`.mcp.json`, `~/.claude.json`, Cursor, plugins) are listed but never changed; their literal values, and the arguments and URL parts in them that look like secrets, keep working and count as plaintext. If git tracks a migrated project file, the old values remain in its history: rotate them.
  - Arguments and URL query values move only when you name them: `--arg SERVER:N` moves argument `N` (counted from 1 after the command) and `--query SERVER:PARAM` the value of the query parameter `PARAM`; both are repeatable. A run lists each argument or URL part that looks like a secret with the flag that moves it. A URL password or a token in the URL path cannot be stored: send it in a header instead. A named value stays and is listed when the server has no such argument, its URL does not have the parameter exactly once, the server has the other transport, or the value has no text of its own (empty, `${VAR}`, a ref, or a query value that does not decode), and for the `$` reasons above. When no file the run reads defines a named server, `migrate` exits 1 and changes nothing.
  - Moving an argument changes the server's destination, so `migrate` gives each of the server's other env and argument refs a new ref bound to the new destination, with the same stored value, and deletes the old value after the file is written. If `migrate` stops before it writes the file, the file still works as it was and running it again moves the argument. If it stops after writing the file and before deleting the old values, the argument is already moved and the file works; the old values stay in the credential store, where no ref reads them, and running `migrate` again does not delete them (`mlx-agent secrets reset` deletes every stored value). When one of those refs has no value bound to the server's current command and arguments, `migrate` changes nothing and names it: set that value again first. The server then runs in the folder of its config file (see [Secret refs](#secret-refs)).
  - Unless you pass `--scope project`, `migrate` also moves the `api_key` of each `[model_providers.<id>]` and `[model.<key>]` table of the user `config.toml` that holds the key as text, binding it to that table's `base_url` (see [Storing an API key](11-custom-models.md#storing-an-api-key)). Refs and keys made only of variables stay. A key with a `${VAR:-text}` fallback or one that names a variable set where `migrate` runs stays and is listed, and so does a key whose table has no `base_url` host or is not loaded by the agent.
- `set-api-key --provider ID | --model KEY [--secret-stdin]` stores the API key of a `[model_providers.ID]` or `[model.KEY]` table of the user `config.toml` and writes a ref as its `api_key`. The key is typed unseen at a terminal or read from stdin with `--secret-stdin`, never taken from the command line. Without a terminal it needs `--secret-stdin`.
- `remove-api-key --provider ID | --model KEY` deletes that table's `api_key` and the stored key its ref names.
- `rekey` opens a `credentials.enc` copied or moved from another agent home with that home's key and re-encrypts it with this home's key. The other home's key item is left in place.
- `reset [-y]` deletes `credentials.enc`, the `credentials.enc.orphan-*` copies, and this home's keychain key, after a `y` answer at the terminal (or with `--yes`). Every MCP sign-in, stored value, and stored model API key in them is lost. Without a terminal it needs `--yes`. It never deletes `credentials.json`: on the file store it says that file was kept, and it asks you to sign in again only when it deleted `credentials.enc`. With nothing to delete it prints `Nothing to reset`; when the keychain cannot be reached it says the key item could not be checked, and why.

ACP clients see the same rules: `x.ai/mcp/list` describes env and header values (`kind`, `stored`, `plaintext`) without sending them and sends each server's `command`, `args`, and `url` as the config file writes them (refs and `${VAR}` unexpanded); `x.ai/mcp/call` finds a server by that `url`, `x.ai/mcp/upsert` takes each env or header entry as `"keep"`, `{"set": "<value>"}` (stored), `{"set_plain": "<value>"}` (written as text), or `"delete"`, and `x.ai/credentials/status` returns `{store, reason, locked, protection, plaintextValues}` (`plaintextValues` counts MCP values and model `api_key` values written as text), plus `error` when the store cannot be read (with `errorReason: "no_session"` when `credentials_locked` comes from a login with no OS key store, where unlocking cannot help: a Windows logon session with no Credential Manager, or on Linux no session bus, no Secret Service, or no login keyring) and `notices` when the store has something to tell (see above).

---

## Example Configurations

Use the `url` form for hosted MCP servers and the `command` / `args` form for local stdio tools.

### Native HTTP (hosted services)

You must authenticate OAuth-based MCP servers before you can use them. `mlx-agent` keeps the resulting tokens in the [credential store](#secrets-and-the-credential-store). After you edit `config.toml`, press `r` in the `/mcps` modal to refresh the server list.

```toml
[mcp_servers.linear]
url = "https://mcp.linear.app/mcp"
enabled = true

[mcp_servers.github]
url = "https://api.githubcopilot.com/mcp/"
enabled = true

[mcp_servers.context7]
url = "https://mcp.context7.com/mcp"
enabled = true
```

For internal or self-hosted servers that authenticate with a static bearer token rather than OAuth, set the `Authorization` header. Add it with the CLI so the token goes to the credential store (type `Bearer <token>` at the prompt):

```bash
mlx-agent mcp add --transport http internal-tools https://mcp.internal.example.com/mcp -H Authorization
```

To avoid putting secrets in the config file, reference an environment variable with `${VAR}` (or `${VAR:-default}`). `mlx-agent` expands the strings of `[mcp_servers.*]` — `command`, `args`, `env`, `cwd`, `url`, `headers`, and `bearer_token_file` — once, when it starts the server (see [Dollar signs in values](#dollar-signs-in-values)):

```toml
[mcp_servers.internal-tools]
url = "https://mcp.internal.example.com/mcp"
enabled = true
headers = { "Authorization" = "Bearer ${INTERNAL_MCP_TOKEN}" }
```

When another process keeps a short-lived token in a file (a credential helper, a sidecar, or a cron job), point `bearer_token_file` at it. `mlx-agent` reads the file on every request to the server and sends `Authorization: Bearer <contents>`, with surrounding whitespace trimmed, so a rotated token takes effect on the next request without restarting `mlx-agent` or reconnecting the server:

```toml
[mcp_servers.internal-tools]
url = "https://mcp.internal.example.com/mcp"
bearer_token_file = "~/.config/internal-tools/token"
```

The path must be absolute or start with `~/`, and it may reference `${VAR}`; any other path fails the server with an error. `bearer_token_file` works for HTTP and SSE servers and replaces an `Authorization` header or `bearer_token_env_var`. Servers with a token file skip OAuth discovery. A request fails with an error naming the path when the file is missing, empty, larger than 16 KiB, not UTF-8, or holds characters that are not allowed in an HTTP header.

Replace the token file atomically: write the new token to a temporary file in the same directory, then rename it over the old one. A writer that truncates and rewrites the file in place can race a request, which then fails or sends a partial token.

### Local stdio

Use stdio for tools that must run locally (filesystem access, local databases, in-house servers).

```toml
# Filesystem access scoped to a directory
[mcp_servers.filesystem]
command = "npx"
args = ["-y", "@modelcontextprotocol/server-filesystem", "/path/to/allowed/directory"]

# Local Postgres; the connection string, with its password, is stored by
# `mlx-agent mcp add postgres --secret-arg 3 -- npx -y @modelcontextprotocol/server-postgres ''`
[mcp_servers.postgres]
command = "npx"
args = ["-y", "@modelcontextprotocol/server-postgres", "secret:mcp.postgres.arg.3.5c2e91ab"]

# Custom server with a longer startup timeout and tuned per-tool timeouts
[mcp_servers.my-tools]
command = "/usr/local/bin/my-mcp-server"
args = ["--config", "/etc/my-mcp.json"]
startup_timeout_sec = 30
tool_timeout_sec = 120
tool_timeouts = { slow_analysis = 300, quick_lookup = 10 }
```

On Windows, npm installs launchers like `npx`, `npm`, `pnpm`, and `yarn` as `.cmd` batch shims (there is no `npx.exe`). `mlx-agent` resolves a bare `command` such as `npx` to its real launcher path on `PATH` (honoring `PATHEXT`) before spawning, so these work without manually wrapping them in `cmd /c`. A `command` given as an absolute path or one containing a path separator is used as-is.

---

## Available MCP Servers

A partial list of MCP servers you can configure with the `url` or `command` forms shown above. Confirm the current endpoint or package name with each provider before use:

| Server | Transport | Endpoint / Package |
|--------|-----------|--------------------|
| Linear | HTTP (OAuth) | `https://mcp.linear.app/mcp` |
| Context7 | HTTP | `https://mcp.context7.com/mcp` |
| Filesystem | stdio | `@modelcontextprotocol/server-filesystem` |
| Git | stdio | `@modelcontextprotocol/server-git` |
| GitHub | stdio | `@modelcontextprotocol/server-github` |
| GitLab | stdio | `@modelcontextprotocol/server-gitlab` |
| PostgreSQL | stdio | `@modelcontextprotocol/server-postgres` |
| SQLite | stdio | `@modelcontextprotocol/server-sqlite` |
| Puppeteer | stdio | `@modelcontextprotocol/server-puppeteer` |

See the [MCP Server Registry](https://github.com/modelcontextprotocol/servers) for the full list of community servers and the [MCP specification](https://modelcontextprotocol.io) for protocol details.

---

## Subagents and MCP

When the same server name appears in both `config.toml` / `.mcp.json` and the active agent’s `mcpServers` frontmatter, **agent.md wins** (including HTTP headers). The overlay is re-applied on config hot-reload, plugin reload, and agent switch so a disk rematerialize cannot restore the toml headers. Switching agents replaces the overlay with the new seat only: servers the new agent omits are dropped, and an agent with no `mcpServers` clears the prior overlay.

Subagents inherit the parent session’s connected MCP servers by default, including plugin-sourced agents. Use agent frontmatter `mcpInheritance` to restrict that set (`all`, `none`, `named`, or `except`). Details are in [Subagents — MCP inheritance](16-subagents.md#mcp-inheritance).

If a child lists `search_tool` / `use_tool` but returns an empty catalog, check that:

1. The parent session actually connected the server (see Extensions / `mlx-agent inspect`)
2. The agent’s `mcpInheritance` is not `none` or a filter that excludes the server
3. Plugin agents cannot declare their own `mcpServers` in frontmatter — they only see parent-connected servers

---

## Troubleshooting

### Server Not Starting

```bash
# Test the server command manually
npx -y @modelcontextprotocol/server-filesystem /path

# Increase startup timeout
# In config.toml:
[mcp_servers.filesystem]
startup_timeout_sec = 30
```

For stdio servers, `mlx-agent` captures the process's standard error to `~/.mlx-agent/logs/mcp/<server>.stderr.log`, truncated on each launch, owner-only (`0600`), with the server's stored secret values (8 characters or longer) and `Authorization` / bearer token values replaced by `[REDACTED]`. If that name is a symlink, the link is replaced by a file of its own and the file it pointed to is left as it was (the log names it). On macOS and Linux, a name that is one of several hard links to a file is replaced the same way, and the file keeps its content under its other names. Check this file when a server starts but fails to handshake:

```bash
tail -f ~/.mlx-agent/logs/mcp/filesystem.stderr.log
```

### Blocked by organization policy

If local native TOML policy (`managed_config.toml` or `requirements.toml`) or Claude `managed-settings.json` sets `deniedMcpServers`, a nonempty `allowedMcpServers`, or `allowManagedMcpServersOnly`, `mlx-agent` drops non-matching servers at merge time and logs `MCP server blocked by managed settings policy`. Native `mlx-agent` layers bind every server; the Claude file binds foreign-defined servers only. `mlx-agent inspect` shows the lists, lockdown scope, and each remaining server. Details and examples: [Restrict which MCP servers can run](09-plugins.md#restrict-which-mcp-servers-can-run).

### A listed tool never appears

The server starts and `tools/list` returns the tool, but `/mcps` and `search_tool` omit it.

1. Check `Skipping MCP tool` in `GROK_LOG_FILE` / `--debug`. The reason names the rule that failed (invalid server name, invalid tool name, ambiguous `__`, or catalog key longer than 256 characters).
2. Confirm the server config key starts with a letter or underscore. A digit-leading key never enters the catalog. A key that ends with `_` is skipped as an ambiguous `___` name.
3. Confirm the tool name uses only `[A-Za-z0-9_-]`. Dots and colons in the raw MCP name are skipped.
4. Do not shorten a `server__tool` key to 64 characters. Catalog keys may be up to 256. The 64-character cap is only for `search_tool` / `use_tool` as function names. See [Tool Naming](#tool-naming).

This is separate from a tool that is missing on the **first** prompt because the handshake is still running. Send a second prompt after the server is up, or run `mlx-agent mcp doctor`.

### Viewing Server Status

Use `mlx-agent inspect` to see all loaded MCP servers and their sources:

```bash
mlx-agent inspect          # Human-readable
mlx-agent inspect --json   # Machine-readable
```

### Debug Logging

Write debug logs inside a private user-owned directory (never `/tmp`), and review/redact them before sharing (debug logs can include shell command text and tool arguments):

```bash
mkdir -p ~/.mlx-agent/debug && chmod 700 ~/.mlx-agent/debug
RUST_LOG=debug GROK_LOG_FILE=~/.mlx-agent/debug/mlx-agent.log mlx-agent
tail -f ~/.mlx-agent/debug/mlx-agent.log
```

Look for log entries containing `mcp` to trace server startup, tool discovery, and tool call execution.
