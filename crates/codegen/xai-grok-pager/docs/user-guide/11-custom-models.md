# Custom Models

`mlx-agent` (part of **mlx-node** and **Portato**) works with local MLX models out of the box and connects to custom model endpoints for alternative providers, self-hosted inference servers, and per-model overrides. This guide explains how model discovery works, how to select models, and how to configure local or third-party endpoints.

---

## Default Models

By default, `mlx-agent` targets a local inference server at `http://127.0.0.1:8080/v1` and auto-discovers models from its `/v1/models` endpoint:

- When launched via `mlx agent`, `mlx-node` spawns `mlx serve` automatically with your `~/.mlx-node/models` checkpoints. Discovered MLX models use the Anthropic Messages protocol (`/v1/messages`) and forward `reasoning_effort` in the request extra body when supported by the server.
- When no local server is reachable at startup, `mlx-agent` falls back to its built-in offline catalog entry (`mlx-local`).
- Alongside local inference, `mlx-agent` supports bring-your-own-key (BYOK) cloud and self-hosted endpoints — including Ollama, vLLM, llama.cpp, Anthropic, OpenAI, OpenRouter, AWS Bedrock, and the xAI API — using `[model.<id>]`, `[model_providers.<id>]`, and `[auth_provider.<name>]`.

List all available models:

```bash
mlx-agent models
# Or through mlx-node:
mlx agent models
```

---

## Selecting a Model

### CLI Flag

```bash
mlx-agent -p "Hello" -m qwen3-coder
# Or through mlx-node:
mlx agent -p "Hello" -m qwen3-coder
```

### Slash Command

In the TUI, switch models during a session:

```
/model qwen3-coder
```

Or use the alias:

```
/m qwen3-coder
```

### Model Picker (Ctrl+M)

Press `Ctrl+M` from the scrollback pane to open the model picker. It lists all available models — discovered from `/v1/models`, built-in, and custom — and lets you switch with a single keystroke. With the prompt focused, `Ctrl+M` toggles multiline input instead; use `/model` to switch without leaving the prompt.

### Config Default

Set a persistent default in `~/.mlx-agent/config.toml`:

```toml
[models]
default = "qwen3-coder"
```

You can also restrict the models offered in your picker with `allowed_models` (glob patterns matching either the catalog key or the model ID; an empty array is unrestricted):

```toml
[models]
default = "qwen3-coder"
allowed_models = ["qwen3-*", "mlx-local"]
```

### Local Model Allowlist (`requirements.toml`)

Administrators on shared workstations can pin the **selectable** set — not only the default — in a local `requirements.toml` file (under `~/.mlx-agent/requirements.toml` or the system config directory). That list **replaces** any user `allowed_models` (it is not a union), so `/model`, `Ctrl+M`, and `-m` cannot offer models outside it:

```toml
[models]
default = "qwen3-coder"
allowed_models = ["qwen3-*", "mlx-local"]
```

A `requirements.toml` pin matches the **model ID** (not a user-chosen catalog key), so a local `[model.<name>]` entry cannot widen the set. User-config `allowed_models` matches either catalog key or model ID. Omit `allowed_models` to leave user config standing; an empty array is unrestricted. A missing, unreadable, or invalid-TOML `requirements.toml` file is skipped (its pins do not apply — `fail_closed = true` applies only to invalid `[[version_overrides]]` in a parsed file, while an enforcing `[sandbox].profile` always fails startup). Inside a parsed `requirements.toml`, a malformed `allowed_models` pin (for example a non-array, a non-string entry, or an invalid glob pattern) fails closed (nothing selectable), and a default or `-m` value outside the pinned set is rejected once the model catalog loads.

---

## Supported API Backends

`mlx-agent` supports three wire protocols. Set `api_backend` in your `[model.*]` or `[model_providers.*]` config to choose which protocol the model uses:

| Value | API | Default |
|-------|-----|---------|
| `"chat_completions"` | OpenAI Chat Completions (`/v1/chat/completions`) | Yes |
| `"responses"` | OpenAI Responses (`/v1/responses`) | |
| `"messages"` | Anthropic Messages (`/v1/messages`) | |

When you omit `api_backend`, `mlx-agent` uses `chat_completions`. (Models discovered from `mlx serve` use `messages` automatically.)

To send provider-specific authentication or version headers — for example, Anthropic's `x-api-key` — use `extra_headers` (or `env_http_headers` for secrets from environment variables). `mlx-agent` sends those headers verbatim with every request to the endpoint.

---

## Configuring Custom Models

Add custom model endpoints in `~/.mlx-agent/config.toml` under `[model.<name>]` sections:

```toml
[model.my-model]
model = "model-id"                                    # Model identifier sent to the API
base_url = "https://api.example.com/v1"               # Endpoint base URL
name = "Display Name"                                 # Shown in the model picker
description = "Model description"                     # Optional description
api_key = "secret:model.my-model.api_key.3f9a1c07"    # Stored key ref from `mlx-agent secrets set-api-key` (optional)
env_key = "MY_PROVIDER_API_KEY"                       # Env var holding the API key (optional; string or array)
api_backend = "chat_completions"                      # "chat_completions", "responses", or "messages"
reasoning_summary = "concise"                         # Responses API only: "none", "auto", "concise", or "detailed"
temperature = 0.7                                     # Sampling temperature
top_p = 0.95                                          # Nucleus sampling parameter
max_completion_tokens = 8192                          # Maximum tokens per response
context_window = 128000                               # Total context window in tokens
extra_headers = { "x-api-key" = "sk-..." }            # Extra request headers, sent verbatim (optional)
query_params = { api-version = "2026-07-22" }         # Query params appended to every request URL (optional)
env_http_headers = { "X-Tenant" = "TENANT_TOKEN" }    # Headers from env vars, resolved at client build (optional)
```

### Credential Resolution

`mlx-agent` resolves the API key for a model in this order:

1. The `api_key` field in the model config: a ref written by `mlx-agent secrets set-api-key` (see [Storing an API key](#storing-an-api-key)) or a key written as text
2. The environment variable(s) named by `env_key` — a single string or an array of names. The first set, non-empty value wins (for example `env_key = ["ANTHROPIC_AUTH_TOKEN", "LC_ANTHROPIC_AUTH_TOKEN"]` for SSH `LC_*` forwarding)
3. A named `[auth_provider.<name>]` referenced by `auth_provider` on the model or its `[model_providers.<id>]` block
4. The `XAI_API_KEY` environment variable (global fallback; `mlx-agent` also accepts `GROK_CODE_XAI_API_KEY` for backward compatibility)

Local endpoints that do not enforce authentication (such as `mlx serve`, Ollama, or llama.cpp) do not require any API key.

### Storing an API key

`mlx-agent secrets set-api-key --provider <id>` (or `--model <key>`) asks for the key without echo, or reads it from stdin with `--secret-stdin`; a key is never taken from the command line. It puts the key in the [credential store](07-mcp-servers.md#secrets-and-the-credential-store) and writes a ref as the table's `api_key` in `~/.mlx-agent/config.toml`:

```toml
[model_providers.corp-gateway]
base_url = "https://llm.internal.example.com/v1"
api_key = "secret:model_providers.corp-gateway.api_key.3f9a1c07"
```

The table must already be in the user `config.toml`. The stored key belongs to that table and is bound to the scheme, host, and port of its `base_url` (for a `[model.<key>]` table, the model's own `base_url`, which may come from its provider). It is read from the store just before each request and sent only there:

- A ref works only where `set-api-key` wrote it: in that table of the user `config.toml`. A ref copied into another table or a project config, or one that comes from an environment variable or another config layer, is refused.
- A model that inherits a provider's stored key gets it only when its `base_url` has the same scheme, host, and port. After you change a `base_url`, run `set-api-key` again.
- Two `[model.<key>]` tables may send the same `model` ID to the same host with different keys (for example, two accounts on one gateway). Each keeps its own key: a session sends the key of the table it runs, and so does a subagent that inherits the session's model. A subagent pinned to that `model` ID (in `[subagents.models]` or an agent definition) runs on one of those tables, with that table's settings and key; pin the `[model.<key>]` key to choose the table.
- When the store has no key for the ref, the key is bound to another host, the key holds a character an HTTP header cannot carry (such as a line break), or the store cannot be read, the turn stops with an error before any request is sent; the error says what to do (for a missing or rebound key, the `set-api-key` command to run).
- Setting a key again writes a new ref, and deletes the old stored key once `config.toml` is written. A key that was written as text is reported, so you can rotate it.
- `env_key` and `auth_provider` in the same table, and a provider's inline `auth`, are not used while `api_key` is set; `set-api-key` says so.

`mlx-agent secrets remove-api-key --provider <id>` (or `--model <key>`) deletes the table's `api_key` and the stored key its ref names. `mlx-agent secrets migrate` moves the `api_key` values written as text in the user `config.toml` into the store (see [`mlx-agent secrets`](07-mcp-servers.md#mlx-agent-secrets)).

A model without an `api_key`, such as a local `mlx serve` model, works as before.

### Context Window

The `context_window` value tells `mlx-agent` when to trigger auto-compaction. When you override a discovered or built-in model, `mlx-agent` inherits that model's context window. When you define a new model and omit `context_window`, `mlx-agent` defaults to 200,000 tokens, so set it explicitly to match your provider or local checkpoint configuration.

### Request Size Limit

`max_request_bytes` is the largest request body your endpoint accepts. `mlx-agent` evicts older inline images from the conversation to stay under it, so a session with many screenshots keeps working instead of being rejected. When you omit it, `mlx-agent` picks the default for the `api_backend`: 30 MB for `messages`, and 50 MiB for `chat_completions` and `responses`. Set it only when your host enforces a different cap.

The cap is a property of the endpoint, so it also works on a shared `[model_providers.<id>]` block, where every model pointing at that provider inherits it; a `max_request_bytes` on the model itself overrides the provider's value.

```toml
[model_providers.messages-gateway]
base_url = "https://gateway.example/v1"
api_backend = "messages"
max_request_bytes = 25000000   # every model on this provider inherits it

[model.claude-sonnet]
model = "claude-sonnet"
model_provider = "messages-gateway"   # inherits 25 MB

[model.claude-opus]
model = "claude-opus"
model_provider = "messages-gateway"
max_request_bytes = 20000000   # per-model override
```

### Global Default Headers

To apply the same headers to *every* model in the catalog — built-in, discovered from `/v1/models`, or custom — set them once under the global `[models]` section instead of repeating them per model:

```toml
[models]
extra_headers = { "X-Request-Tags" = "team=example,env=prod" }
```

These act as a base for each model's inference requests. A per-model `[model.<id>].extra_headers` entry overrides the global default **per key** (matched case-insensitively): a key set on the model wins, while any global-only keys are still inherited by that model. Like the per-model field, they ride on each model's inference calls, which makes them handy for attribution tags (for example, cost tracking) without re-declaring them whenever a new model appears.

### Global Default Values

A few common per-model settings can also be set once under `[models]` as a default for *every* model. A per-model `[model.<id>]` value always wins; the global only fills in where a model (or the server's model list) left the field unset:

```toml
[models]
temperature                      = 0.7
top_p                            = 0.95
max_completion_tokens            = 8192
max_retries                      = 8
rate_limit_retry_threshold       = 4
inference_idle_timeout_secs      = 600
subagent_rate_limit_max_attempts = 8
stream_tool_calls                = true
```

This is a small, fixed set of environment-wide knobs. Settings that identify a specific model (`model`, `base_url`, `api_key`, `context_window`, ...) cannot be defaulted this way, and a few settings with their own dedicated configuration — auto-compaction (`[session]`), the system-prompt label (`[agent]`), and reasoning effort (`[models].default_reasoning_effort`) — keep their existing homes.

`rate_limit_retry_threshold` and `subagent_rate_limit_max_attempts` select different 429 retry paths for subagents. Configuring `rate_limit_retry_threshold` makes the sampler own those retries and disables the separate subagent wait loop (including its 150-second cumulative wait budget). `subagent_rate_limit_max_attempts` applies only when the sampler threshold is unset.

> **Note on `stream_tool_calls`:** this one affects request *shape*, not just sampling. A few endpoints (some BYOK providers) expect it left unset; if a global `stream_tool_calls = true` causes problems for such a model, opt that model out with `stream_tool_calls = false` in its `[model.<id>]` block.

### Request Query Parameters

Some gateways route or version on the query string. `query_params` appends percent-encoded query parameters to every request `mlx-agent` makes for a model. For example, a gateway that selects an API version this way:

```toml
[model.my-gateway]
model = "my-model"
base_url = "https://gateway.example/v1"
api_backend = "responses"
env_key = "GATEWAY_API_KEY"
query_params = { api-version = "2026-07-22" }
```

A key that also appears in the `base_url` query string is overridden (last value wins) rather than duplicated. Query parameters are saved in the session, so do not put secrets in them: use `env_http_headers` for a secret.

### Environment-Variable Headers

`env_http_headers` maps a request header to the name of an environment variable that supplies its value, so a per-request secret never has to be written into `config.toml`:

```toml
[model.gateway]
model = "my-model"
base_url = "https://gateway.example/v1"
env_http_headers = { "X-Tenant-Token" = "GATEWAY_TENANT_TOKEN" }
```

`mlx-agent` reads each variable when it builds the client for a session and places the value in the request headers only, never on disk. A header is skipped when its variable is unset or blank, and a resolved value overrides an `extra_headers` entry of the same name. Use `extra_headers` for a static value and `env_http_headers` for one that comes from the environment.

> **Security note:** Point `base_url` at a trusted `https://` endpoint. Model requests follow a redirect only within the scheme, host, and port of the first request; a redirect to another origin is not followed (the request fails with its 3xx), so no key or header reaches another host.

Both fields also work on a shared `[model_providers.<id>]` block. A model that points at a provider with `model_provider = "<id>"` inherits the provider's `query_params` and `env_http_headers` when it sets none of its own, matching how `extra_headers` is inherited.

### Model Notice

`notice` puts a message above the prompt for as long as the model is selected. The banner cannot be dismissed. It goes away when you switch to a model without a notice.

```toml
[model.legacy]
model = "legacy-model"
base_url = "https://gateway.example/v1"
notice = { severity = "warning", text = "This model is deprecated on Oct 15. Switch to qwen3-coder.", label = "deprecated" }
```

`severity` sets the banner color and is `info`, `warning`, or `critical`. It defaults to `info`. `text` is required, and long text wraps. `label` is an optional short tag shown before the text. A custom models endpoint can send the same object as `notice` or `_meta.notice` on a model entry. To remove a notice a discovered or built-in model carries, set `notice = { text = "" }`.

---

## Overriding Discovered or Built-in Models

You can override specific fields of a discovered `/v1/models` model or built-in model without redefining everything. Only specify the fields you want to change:

```toml
# Override temperature for a locally served model
[model.qwen3-coder]
temperature = 0.5

# Override temperature and max completion tokens on the fallback model
[model.mlx-local]
temperature = 0.4
max_completion_tokens = 16384
```

When you override a known model, `mlx-agent` starts with the discovered or built-in configuration (including its `base_url` and `api_backend`), then applies only the fields you specify. Unspecified fields inherit from the base entry.

### Priority Order

1. Your config (`[model.*]`) — highest priority
2. Models discovered from `/v1/models` (local `mlx serve` or custom endpoint)
3. Built-in offline fallback (`mlx-local`) — lowest priority

---

## Provider Examples

### Local MLX (`mlx serve`)

With `mlx-node`, running `mlx agent` starts `mlx serve` automatically on `http://127.0.0.1:8080/v1` and discovers your models from `~/.mlx-node/models` with no config needed. To point at a remote or non-default `mlx serve` instance, either set `GROK_MODELS_BASE_URL` or define a `[model.*]` block:

```toml
[model.mlx-studio]
model = "qwen3-coder"
base_url = "http://mac-studio.local:8080/v1"
name = "Qwen3 Coder (Mac Studio)"
api_backend = "messages"
context_window = 262144
```

### Anthropic (Claude)

Use Claude models directly via the Anthropic Messages API:

```toml
[model.claude-opus]
model = "claude-opus-4-6"
base_url = "https://api.anthropic.com/v1"
name = "Claude Opus 4.6"
api_backend = "messages"
context_window = 200000
env_http_headers = { "x-api-key" = "ANTHROPIC_API_KEY" }
extra_headers = { "anthropic-version" = "2023-06-01" }
```

The `messages` backend uses the Anthropic Messages protocol. Anthropic authenticates with an `x-api-key` header rather than `Authorization: Bearer`, so pass your key through `env_http_headers` (or `extra_headers`), which `mlx-agent` sends verbatim, or store it with `mlx-agent secrets set-api-key --model <key>` and set `auth_scheme = "x_api_key"`. Keep `base_url` pointed at a trusted `https://` endpoint; a redirect to another origin is not followed (see the security note under [Environment-Variable Headers](#environment-variable-headers)).

### OpenAI (Chat Completions)

```toml
[model.gpt-4o]
model = "gpt-4o"
base_url = "https://api.openai.com/v1"
name = "GPT-4o"
env_key = "OPENAI_API_KEY"
```

`api_backend` defaults to `"chat_completions"`, so you do not need to set it explicitly for OpenAI.

### OpenAI (Responses API)

If your provider supports the Responses API:

```toml
[model.gpt-4o-responses]
model = "gpt-4o"
base_url = "https://api.openai.com/v1"
name = "GPT-4o (Responses)"
api_backend = "responses"
env_key = "OPENAI_API_KEY"
```

On the Responses API, `mlx-agent` asks for a `concise` reasoning summary by default; that is what the reasoning text shown in the UI comes from. `reasoning_summary` changes the request: `detailed` or `auto` for a fuller summary, or `none` to omit the field for gateways that reject it.

### OpenRouter

```toml
[model.openrouter-sonnet]
model = "anthropic/claude-sonnet-4"
base_url = "https://openrouter.ai/api/v1"
name = "Claude Sonnet (OpenRouter)"
env_key = "OPENROUTER_API_KEY"
context_window = 200000
```

### xAI API (BYOK)

To call the xAI API as a per-model BYOK entry while keeping local MLX discovery at `http://127.0.0.1:8080/v1`, pair an explicit `https://` `base_url` with a dedicated environment variable (such as `XAI_BYOK_API_KEY`) rather than exporting global `XAI_API_KEY`:

```toml
[model.xai-grok]
model = "grok-4"
base_url = "https://api.x.ai/v1"
name = "Grok 4 (xAI API)"
api_backend = "responses"
env_key = "XAI_BYOK_API_KEY"
context_window = 256000
```

> **Security note:** In MLX builds, startup `/v1/models` catalog discovery blocks `api.x.ai` directly — use a per-model BYOK entry like `[model.xai-grok]` above (or a supported non-xAI gateway) instead of pointing catalog discovery at `api.x.ai`. Startup `/v1/models` discovery sends `Authorization: Bearer $XAI_API_KEY` to whichever catalog URL is configured, and inference for standard catalog models without per-model URLs falls back to `models_base_url` → `cli_chat_proxy_base_url` (default `http://127.0.0.1:8080/v1`; built-in offline fallback uses `xai_api_base_url`). Note that `[endpoints]` TOML keys in `config.toml` take precedence over `GROK_*` environment defaults — check/remove stale local `[endpoints]` entries and verify effective discovery and inference URLs before exporting a shared `XAI_API_KEY` (setting trusted `https://` values for **both** `xai_api_base_url` and `models_base_url`, and leaving `models_list_url` unset or set to a trusted `https://` URL). For mixed local MLX + cloud setups, use dedicated per-model `env_key` credentials instead.

### AWS Bedrock (Mantle)

Bedrock's OpenAI-compatible gateway rejects `reasoning.summary`, so set `reasoning_summary = "none"`. It authenticates with a Bedrock API key as a bearer token; the example below mints a short-lived one through a named `[auth_provider.<name>]`:

```toml
[auth_provider.bedrock]
command = "aws-bedrock-token"   # prints a Bedrock API key on stdout (e.g. via aws-bedrock-token-generator)
token_ttl_secs = 3600

[model.bedrock-model]
model = "anthropic.claude-sonnet-4-v1"
base_url = "https://bedrock-mantle.us-west-2.api.aws/openai/v1"
name = "Claude Sonnet (Bedrock)"
api_backend = "responses"
reasoning_summary = "none"
auth_provider = "bedrock"
context_window = 200000
```

### Ollama (Local Models)

Run models locally with [Ollama](https://ollama.ai):

```toml
[model.ollama-qwen]
model = "qwen2.5-coder:32b"
base_url = "http://localhost:11434/v1"
name = "Qwen2.5 Coder (Ollama)"
```

Make sure Ollama is running (`ollama serve`) and the model is pulled (`ollama pull qwen2.5-coder:32b`).

### vLLM / llama.cpp (Local OpenAI-Compatible Server)

Any local server implementing OpenAI Chat Completions, OpenAI Responses, or Anthropic Messages works out of the box:

```toml
[model.local-vllm]
model = "Qwen/Qwen3-Coder-30B-A3B-Instruct"
base_url = "http://localhost:8000/v1"
name = "Local vLLM"
context_window = 131072
temperature = 0.7
```

### Together AI

```toml
[model.together-mixtral]
model = "mistralai/Mixtral-8x7B-Instruct-v0.1"
base_url = "https://api.together.xyz/v1"
name = "Mixtral 8x7B"
env_key = "TOGETHER_API_KEY"
```

---

## Custom Models Endpoint

Point `mlx-agent` at a custom OpenAI-compatible `/v1/models` endpoint instead of the default `http://127.0.0.1:8080/v1`. Use this when your models sit behind a shared gateway, a LAN inference box, or a self-hosted inference service.

### Environment Variables

| Variable | Required | Description |
|----------|----------|-------------|
| `GROK_MODELS_BASE_URL` | Yes | Base URL for custom-endpoint inference. `mlx-agent` also fetches the model list from `{base_url}/models`. |
| `GROK_XAI_API_BASE_URL` | Recommended with `XAI_API_KEY` | Base URL for default API-key inference and built-in model fallback (default: `http://127.0.0.1:8080/v1`). Set alongside `GROK_MODELS_BASE_URL` when using a shared cloud `XAI_API_KEY`. |
| `XAI_API_KEY` | Conditional | API key sent as `Authorization: Bearer` when the endpoint requires auth (`GROK_CODE_XAI_API_KEY` is also accepted). Optional for local/LAN servers that ignore auth headers. |
| `GROK_MODELS_LIST_URL` | No | Override the model-list URL for catalog discovery **only** when it differs from `{base_url}/models`. Does **not** change the inference base URL — always pair with `GROK_MODELS_BASE_URL` (or `GROK_CLI_CHAT_PROXY_BASE_URL`). |

### Setup

> Check user and system `config.toml` `[endpoints]` tables first (`[endpoints]` TOML keys take precedence over `GROK_*` environment defaults), and unset any inherited `GROK_MODELS_LIST_URL` (or set it to a trusted `https://` URL) before exporting a shared `XAI_API_KEY`:

```bash
export GROK_MODELS_BASE_URL="https://api.acme.com/v1"
export GROK_XAI_API_BASE_URL="https://api.acme.com/v1"
unset GROK_MODELS_LIST_URL
export XAI_API_KEY="sk-..."
mlx-agent
```

### Config File Alternative

```toml
[endpoints]
models_base_url = "https://api.acme.com/v1"
xai_api_base_url = "https://api.acme.com/v1"

# Override only the API key for a specific model
[model.my-model]
env_key = "ACME_API_KEY"
```

When you use `[endpoints]` with partial model overrides, `mlx-agent` inherits the `base_url` from the endpoints config, so you do not need to repeat it in each `[model.*]` section. A per-model `api_key` (stored with `mlx-agent secrets set-api-key --model my-model`), `env_key`, or `auth_provider` authenticates inference requests for that model; the startup `/v1/models` fetch uses `XAI_API_KEY` when set.

### Auth Behavior

When you set `models_base_url`, `mlx-agent` sends `Authorization: Bearer $XAI_API_KEY` on the startup `/v1/models` request if `XAI_API_KEY` is set. Before exporting a shared `XAI_API_KEY`, set trusted `https://` values for **both** `GROK_XAI_API_BASE_URL` / `[endpoints].xai_api_base_url` and `GROK_MODELS_BASE_URL` / `[endpoints].models_base_url`, and leave `GROK_MODELS_LIST_URL` / `[endpoints].models_list_url` unset or set it to a trusted `https://` URL. Note that in MLX builds, startup `/v1/models` catalog discovery blocks `api.x.ai` directly (use per-model BYOK or a supported non-xAI gateway such as `https://gateway.example.com/v1`). **Never set `GROK_MODELS_LIST_URL` (`[endpoints].models_list_url`) alone with `XAI_API_KEY`**: it changes catalog discovery only, while inference for standard catalog models without per-model URLs still falls back to `models_base_url` → `cli_chat_proxy_base_url` (default `http://127.0.0.1:8080/v1`) and sends `XAI_API_KEY` over plaintext HTTP to localhost. Similarly, setting `GROK_XAI_API_BASE_URL` alone is not safe if `[endpoints].models_base_url` or `models_list_url` is configured. For mixed local + cloud setups, leave `XAI_API_KEY` unset and configure dedicated per-model `env_key` credentials on each cloud `[model.<id>]` entry instead. For non-xAI local or LAN endpoints where `XAI_API_KEY` is unset, `mlx-agent` sends a placeholder bearer token (`mlx-local`) so unauthenticated local servers still return their catalog; endpoints that enforce bearer authentication require `XAI_API_KEY`. Inference requests authenticate separately per model via `api_key`, `env_key`, `auth_provider`, or fallback `XAI_API_KEY`.

---

## Using Custom Models

```bash
# List available models (discovered and custom)
mlx-agent models

# Use in the TUI via slash command
/model my-model

# Use in headless mode
mlx-agent -p "Hello" -m my-model

# Set as default in ~/.mlx-agent/config.toml:
[models]
default = "my-model"
```

---

## Shared / Managed Deployment

A complete config for a team or shared workstation pointing at an internal inference gateway with a short-lived token command:

```toml
# ~/.mlx-agent/config.toml (or managed_config.toml)
[auth_provider.acme]
command = "/usr/local/bin/my-company-auth-provider"
token_ttl_secs = 3600

[model_providers.acme-gateway]
base_url = "https://llm-proxy.acme.com/v1"
api_backend = "messages"
auth_provider = "acme"

[models]
default = "company-coder"

[model.company-coder]
model = "qwen3-coder-30b"
model_provider = "acme-gateway"
name = "Acme Coder (Proxy)"
context_window = 131072
```

To restrict users on that machine to approved model IDs only, place a local `requirements.toml` alongside the system config (or `~/.mlx-agent/requirements.toml`):

```toml
# requirements.toml
[models]
default = "company-coder"
allowed_models = ["qwen3-coder-*", "mlx-local"]
```

---

## Troubleshooting

### Model Not Found

```bash
# List available models
mlx-agent models

# Check ~/.mlx-agent/config.toml for typos in [model.*] sections
```

### Connection Errors

Verify the endpoint is reachable:

```bash
# Default local mlx serve endpoint
curl -s http://127.0.0.1:8080/v1/models

# Authenticated remote endpoint
curl -s https://api.example.com/v1/models \
  -H "Authorization: Bearer $XAI_API_KEY"
```

### Debug Logging

Write debug logs inside a private user-owned directory (never `/tmp`), and review/redact them before sharing (debug logs can include shell commands and tool arguments):

```bash
mkdir -p ~/.mlx-agent/debug && chmod 700 ~/.mlx-agent/debug
RUST_LOG=debug GROK_LOG_FILE=~/.mlx-agent/debug/mlx-agent.log mlx-agent
tail -f ~/.mlx-agent/debug/mlx-agent.log
```

Look for log entries containing `model` or `sampling` to trace model selection and API calls.
