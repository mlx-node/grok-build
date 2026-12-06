# Authentication

`mlx-agent` works out of the box with local MLX models without any account sign-in or API key, and supports bring-your-own-key (BYOK) cloud APIs, reusable credential helper commands, mTLS client certificates, and MCP server authentication.

---

## Local MLX & OpenAI/Anthropic-Compatible Endpoints (Default)

### Via `mlx agent`

When you run `mlx agent` through `@mlx-node/cli`, the launcher handles local server startup and loopback authentication automatically:

1. Spawns `mlx serve --port 0 --auth-token <token>` on `127.0.0.1` against `~/.mlx-node/models`.
2. Passes `GROK_MODELS_BASE_URL`, `GROK_XAI_API_BASE_URL`, `GROK_CLI_CHAT_PROXY_BASE_URL`, and `XAI_API_KEY` (set to the ephemeral loopback token) to `mlx-agent`.
3. Discovers available models from the server's `/v1/models` endpoint.

No configuration or API key is required, and the local server exits automatically when `mlx agent` closes.

### Running `mlx-agent` Standalone

When invoked directly, `mlx-agent` defaults to `http://127.0.0.1:8080/v1`, auto-discovers models via `/v1/models`, and automatically sends a placeholder bearer token (`mlx-local`) to non-xAI endpoints when no API key is configured. Any local OpenAI- or Anthropic-compatible server (`mlx serve`, Ollama, vLLM, LM Studio, or an internal LAN host) works without setting credentials.

Override the default endpoint with environment variables when pointing at another host or port:

| Variable | Description |
|----------|-------------|
| `GROK_XAI_API_BASE_URL` | Base URL for default API-key inference and built-in model fallback (default: `http://127.0.0.1:8080/v1`) |
| `GROK_MODELS_BASE_URL` | Base URL for `/models` discovery and custom-endpoint inference |
| `GROK_MODELS_LIST_URL` | Full URL overriding `{base}/models` for catalog discovery only (does not change the inference base URL) |
| `GROK_CLI_CHAT_PROXY_BASE_URL` | Override default proxy base URL (default: `http://127.0.0.1:8080/v1`) |

```bash
GROK_XAI_API_BASE_URL=http://127.0.0.1:11434/v1 \
GROK_MODELS_BASE_URL=http://127.0.0.1:11434/v1 \
mlx-agent
```

---

## API Key (`XAI_API_KEY`) & Per-Model BYOK Credentials

### Shared Catalog & Endpoint API Key (`XAI_API_KEY`)

When pointing `mlx-agent` at a remote OpenAI-compatible gateway `/v1/models` catalog that authenticates with a shared bearer token, before exporting `XAI_API_KEY` (the legacy variable `GROK_CODE_XAI_API_KEY` is also accepted when `XAI_API_KEY` is unset), set trusted `https://` values for **both** `GROK_XAI_API_BASE_URL` / `[endpoints].xai_api_base_url` and `GROK_MODELS_BASE_URL` / `[endpoints].models_base_url`, and leave `GROK_MODELS_LIST_URL` / `[endpoints].models_list_url` unset or set it to a trusted `https://` URL:

```bash
export GROK_MODELS_BASE_URL="https://gateway.example.com/v1"
export GROK_XAI_API_BASE_URL="https://gateway.example.com/v1"
unset GROK_MODELS_LIST_URL
export XAI_API_KEY="sk-..."
mlx-agent
```

In MLX builds, startup `/v1/models` catalog discovery blocks `api.x.ai` directly — to call `api.x.ai`, configure a per-model BYOK `[model.<id>]` entry below (with a dedicated `env_key`) or route through a supported gateway.

> **Security warning:** Never export a cloud API key in `XAI_API_KEY` (or `GROK_CODE_XAI_API_KEY`) while either catalog discovery or inference still defaults to `http://127.0.0.1:8080/v1`, and note that `[endpoints]` keys in `config.toml` take precedence over `GROK_*` environment variables — check or remove stale local `[endpoints]` entries (`models_base_url`, `models_list_url`, `xai_api_base_url`) and verify the effective discovery and inference URLs before exporting a shared key. In particular, **never set `GROK_MODELS_LIST_URL` (`[endpoints].models_list_url`) alone with `XAI_API_KEY`**: `GROK_MODELS_LIST_URL` only changes where `/models` is fetched, while inference for standard catalog models without per-model URLs still falls back to `models_base_url` → `cli_chat_proxy_base_url` (default `http://127.0.0.1:8080/v1`) and sends `XAI_API_KEY` over plaintext HTTP to localhost. Always configure trusted `https://` values for **both** `[endpoints].xai_api_base_url` / `GROK_XAI_API_BASE_URL` and `[endpoints].models_base_url` / `GROK_MODELS_BASE_URL` (and ensure `[endpoints].models_list_url` / `GROK_MODELS_LIST_URL` is unset or also a trusted `https://` URL). For mixed local MLX + cloud setups, leave `XAI_API_KEY` unset and configure each cloud model under `[model.<id>]` with a dedicated `env_key` and explicit `https://` `base_url` below.

### Per-Model Credentials in `config.toml`

Configure individual cloud or self-hosted endpoints in `~/.mlx-agent/config.toml` under `[model.<id>]`. Setting a dedicated `env_key` (and `auth_scheme = "x_api_key"` or `env_http_headers`) scopes those credentials to that `[model.<id>]` entry — they are not sent to localhost `/v1/models` discovery or to other models. Point `base_url` at a trusted `https://` endpoint. Model requests follow a redirect only within the scheme, host, and port of the first request; a redirect to another origin is not followed (the request fails with its 3xx), so no key or header reaches another host. To keep a key out of `config.toml` without an environment variable, store it with `mlx-agent secrets set-api-key --model <id>` (see [Storing an API key](11-custom-models.md#storing-an-api-key)):

```toml
[model.claude-sonnet]
model = "claude-sonnet-4-6"
name = "Claude Sonnet 4.6"
base_url = "https://api.anthropic.com/v1"
api_backend = "messages"
auth_scheme = "x_api_key"
env_key = "ANTHROPIC_API_KEY"
extra_headers = { "anthropic-version" = "2023-06-01" }
context_window = 200000

[model.openai-gpt]
model = "gpt-5"
name = "GPT-5"
base_url = "https://api.openai.com/v1"
api_backend = "responses"
env_key = ["OPENAI_API_KEY", "LC_OPENAI_API_KEY"]
env_http_headers = { "OpenAI-Organization" = "OPENAI_ORG_ID" }
context_window = 200000
```

Supported credential and header fields on `[model.<id>]`:

| Field | Description |
|-------|-------------|
| `api_key` | Static key for this model: a `secret:` ref written by `mlx-agent secrets set-api-key` (the key stays in the credential store), or the key as text |
| `env_key` | Environment variable name (string) or ordered fallback list (array); the first set, non-empty variable wins (useful for SSH `LC_*` forwarding) |
| `auth_scheme` | `"bearer"` (default, sends `Authorization: Bearer <key>`) or `"x_api_key"` (sends `x-api-key: <key>`) |
| `extra_headers` | Map of static headers sent verbatim with every request |
| `env_http_headers` | Map of `Header-Name = "ENV_VAR"`, resolved from the process environment when the HTTP client is built |
| `auth_provider` | Name of a `[auth_provider.<name>]` credential helper table (see below) |

### Shared Provider Templates (`[model_providers.<id>]`)

When several models share the same gateway, base URL, headers, or credential setup, define a reusable template under `[model_providers.<id>]` and reference it with `model_provider = "<id>"`:

```toml
[model_providers.corp-gateway]
base_url = "https://llm.internal.example.com/v1"
api_backend = "chat_completions"
auth_provider = "corp-sso"
env_http_headers = { "X-Team" = "CORP_TEAM_ID" }

[model.team-coder]
model = "coder-32b"
name = "Team Coder 32B"
model_provider = "corp-gateway"
context_window = 131072
```

A model inherits `base_url`, `api_backend`, `api_key`, `env_key`, `auth_provider`, `extra_headers`, `env_http_headers`, `query_params`, and `context_window` from its provider unless the model sets its own values. See [Custom Models](11-custom-models.md) for the full provider and model reference.

### Credential Resolution Order

For each model request, `mlx-agent` resolves credentials from highest to lowest priority:

1. **Per-model `api_key`** (or inherited from `[model_providers.<id>]`). A stored key ref is read from the credential store just before each request; when it cannot be read, the turn stops before anything is sent and does not fall through to the next source
2. **Per-model `env_key`** (first set, non-empty environment variable)
3. **Per-model `auth_provider`** (in-memory token minted by `[auth_provider.<name>]`)
4. **`XAI_API_KEY`** (falling back to legacy `GROK_CODE_XAI_API_KEY`)
5. **Placeholder bearer (`mlx-local`)** on non-xAI endpoints when no credential is set

Setting a static `api_key` or resolving `env_key` on a model takes precedence over `auth_provider`, so the helper does not run when a static key is already active.

---

## Custom Credential Helpers (`[auth_provider.<name>]`)

For short-lived tokens, corporate gateways, or custom token-exchange scripts, define a named credential helper in `~/.mlx-agent/config.toml` (or another trusted local config layer — `[auth_provider.*]` is never honored from project `.mlx-agent/config.toml` or `GROK_CONFIG` overlays) and reference it from `[model.<id>]` or `[model_providers.<id>]`.

### Configuration

```toml
# ~/.mlx-agent/config.toml
[auth_provider.corp-sso]
command = "/usr/local/bin/corp-llm-token"
args = ["--audience", "llm-gateway"]    # optional; when set, execs directly without a shell
token_ttl_secs = 3600                   # optional fallback lifetime when output has no expires_in
timeout_secs = 30                       # optional; clamped to 1..=600 (default: 30)
cwd = "~/.config/corp-llm"              # optional working directory (~ expands to home)

[model.corp-model]
model = "internal-coder"
name = "Internal Coder"
base_url = "https://llm.corp.example.com/v1"
auth_provider = "corp-sso"
```

| Field | Required | Default | Description |
|-------|----------|---------|-------------|
| `command` | Yes | — | Command to run. Without `args`, runs via the platform shell; with `args` (even `[]`), executes directly |
| `args` | No | unset | Argument vector for direct execution |
| `token_ttl_secs` | No | unset | Fallback token lifetime in seconds when stdout carries no `expires_in` and the token is not a JWT with `exp`. Set above 60s (the proactive refresh margin) |
| `timeout_secs` | No | `30` | Maximum seconds to wait before killing the helper's process group (clamped to `1..=600`) |
| `cwd` | No | unset | Working directory for the command (`~` expands to your home directory) |

### stdout / stderr Contract

- **stdin** is closed (`/dev/null`). Helpers must run non-interactively.
- **stdout** must print only the credential (capped at 1 MiB) — either a **raw single-line token** or a **JSON object**:

Bare token:

```text
eyJhbGciOiJSUzI1NiIs...
```

JSON payload:

```json
{"access_token": "eyJhbGciOi...", "refresh_token": "ref-tok", "expires_in": 3600}
```

| JSON Field | Required | Meaning |
|------------|----------|---------|
| `access_token` | Yes | Single-line bearer token (no control characters) |
| `refresh_token` | No | Stored in memory and passed back on the next mint via `GROK_AUTH_PROVIDER_REFRESH_TOKEN` |
| `expires_in` | No | Lifetime in seconds; enables proactive refresh before expiry |

Output beginning with `{` is strictly parsed as a JSON token payload and fails closed if invalid or missing `access_token`.

- **stderr** is captured (up to 64 KiB) for failure diagnostics in debug logs so it never corrupts the TUI.

### In-Memory Caching, Rotation, and Env Scrubbing

- **In-memory only:** Minted tokens are cached in process memory per provider name (shared across sessions in the same process) and are never written to disk.
- **Proactive refresh:** `mlx-agent` re-runs the helper when a cached token is within 60 seconds of expiry (from `expires_in`, `token_ttl_secs`, or a JWT `exp` claim), or immediately if you edit `command`, `args`, `token_ttl_secs`, or `cwd`.
- **401 recovery:** If the server rejects a token with `401 Unauthorized`, `mlx-agent` re-runs the helper once and retries (guarded by a 30-second fresh-mint window so a newly minted rejected token does not loop).
- **Rotation environment variables:** On re-mint, `mlx-agent` passes context from the previous cached token to the helper:
  - `GROK_AUTH_EXPIRED=1` — set when re-minting over an expired or `401`-rejected cached token
  - `GROK_AUTH_PROVIDER_ACCESS_TOKEN` — the previous cached access token
  - `GROK_AUTH_PROVIDER_REFRESH_TOKEN` — the previous `refresh_token` (if returned via JSON)
  - `GROK_AUTH_PROVIDER_EXPIRES_AT` — RFC 3339 expiry timestamp of the previous token (if known)
- **First-party env scrubbing:** Before spawning the helper, `mlx-agent` strips first-party credential environment variables (such as `XAI_API_KEY`) from the child environment so third-party helpers cannot inherit them.

Example helper script (read `GROK_AUTH_PROVIDER_REFRESH_TOKEN` from the inherited environment rather than passing it in argv, so the token is not exposed in process listings such as `ps` or `/proc`):

```bash
#!/bin/sh
set -eu

if [ "${GROK_AUTH_EXPIRED:-0}" = "1" ] && [ -n "${GROK_AUTH_PROVIDER_REFRESH_TOKEN:-}" ]; then
    # corp-auth reads GROK_AUTH_PROVIDER_REFRESH_TOKEN from its inherited environment
    exec corp-auth refresh --json
fi

exec corp-auth mint --audience llm-gateway --json
```

---

## mTLS Client Certificates

To authenticate to an HTTPS model gateway with mutual TLS, set `mtls_cert_dir` on the `[model.<id>]` entry:

```toml
[model.mtls-gateway]
model = "internal-model"
name = "Internal mTLS Model"
base_url = "https://llm-mtls.corp.example.com/v1"
mtls_cert_dir = "/etc/certs/llm-client"
```

`mlx-agent` loads the client certificate and private key from `mtls_cert_dir` using:

- `client.crt` and `client.key` (preferred when either file exists in the directory), or
- `tls.crt` and `tls.key` (fallback when neither `client.*` file is present).

Configuration rules enforced for `mtls_cert_dir`:

- `base_url` must be defined in the **same** `[model.<id>]` table and must be an `https://` URL with a host.
- `api_base_url` must not be set on that model or its `[model_providers.<id>]` template (an mTLS identity is pinned to a single destination).
- Requests using `mtls_cert_dir` do not follow HTTP redirects.

---

## MCP Server Authentication

Remote HTTP and SSE MCP servers configured under `[mcp_servers.<name>]` support four authentication modes:

- **Stored header (`mlx-agent mcp add -H Authorization`):** The value goes to the credential store and `config.toml` holds a `secret:` ref that resolves only for that server, config file, and URL scheme, host, and port.
- **Environment variable token (`bearer_token_env_var` or `${VAR}` in `headers`):** Reads a static token from your environment.
- **Token file (`bearer_token_file`):** Points to an absolute or `~/` file path that `mlx-agent` re-reads on every request (whitespace trimmed), allowing an external credential helper or sidecar to rotate short-lived tokens atomically without restarting.
- **MCP OAuth:** For OAuth-enabled remote MCP servers, `mlx-agent` keeps tokens in the credential store.

The credential store is `credentials.enc` in the agent home, encrypted with a key held in the macOS keychain, Windows Credential Manager, or the Linux Secret Service (GNOME Keyring); `credentials.json` (owner-only, `0600`) is the file store, used when the keychain cannot be. `[credentials] store` and `MLX_AGENT_CREDENTIALS_STORE` choose it. Configured headers are not sent on a redirect to another scheme, host, or port. See [Secrets and the credential store](07-mcp-servers.md#secrets-and-the-credential-store).

See [MCP Servers](07-mcp-servers.md) for full MCP authentication examples.

---

## Troubleshooting

### Local server unreachable

If `mlx-agent` cannot load models from a standalone local server, verify the server is running and answering `/v1/models`:

```bash
curl -sS http://127.0.0.1:8080/v1/models
```

If your server listens on another host or port, pass `GROK_XAI_API_BASE_URL` and `GROK_MODELS_BASE_URL` (or launch via `mlx agent`, which spawns and wires `mlx serve` automatically).

### `401 Unauthorized` or missing `env_key`

- Confirm the environment variable named by `env_key` is exported and non-empty in the shell launching `mlx-agent`.
- For Anthropic Messages endpoints that expect an `x-api-key` header instead of `Authorization: Bearer`, set `auth_scheme = "x_api_key"` (or provide the header in `extra_headers`).
- If using `[auth_provider.<name>]`, run the helper command directly from your terminal and verify it prints a valid single-line token or JSON payload to stdout and exits with status `0`. Capture helper stderr with `--debug` or by writing `GROK_LOG_FILE` to a private user-owned directory (never `/tmp`), and review/redact debug logs before sharing:

  ```bash
  mkdir -p ~/.mlx-agent/debug && chmod 700 ~/.mlx-agent/debug
  GROK_LOG_FILE=~/.mlx-agent/debug/mlx-agent.log mlx-agent
  ```

### Diagnostic commands

```bash
mlx-agent doctor      # Check terminal, clipboard, color, input, and notification setup
mlx-agent inspect     # Show discovered config layers, models, MCP servers, and extensions
mlx-agent models      # Query and print the resolved model catalog
```

(When installed via `@mlx-node/cli`, you can run these as `mlx agent doctor`, `mlx agent inspect`, and `mlx agent models` — they execute directly without spawning `mlx serve`.)
