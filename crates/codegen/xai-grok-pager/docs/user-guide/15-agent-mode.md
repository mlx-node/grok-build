# Agent Mode and IDE Integration

Agent mode runs `mlx-agent` as a long-lived server that clients talk to over [ACP](https://agentclientprotocol.com) (JSON-RPC). Use it from IDEs, SDKs, eval harnesses, and custom apps. For a one-shot prompt that prints and exits, use `mlx-agent -p` (or `mlx agent -p`) instead ([headless mode](14-headless-mode.md)).

---

## Automation and SDKs

For scripts, CI, evals, and agent servers, start with always-approve so tools run without interactive permission prompts. Deny rules and hooks still apply.

```bash
# stdio (local process / many SDKs)
mlx-agent agent --always-approve stdio

# WebSocket server
mlx-agent agent --always-approve serve --bind 127.0.0.1:2419 --secret <token>
```

You can also set always-approve per session on `session/new`:

```json
{
  "cwd": "/path/to/project",
  "mcpServers": [],
  "_meta": { "yoloMode": true }
}
```

Interactive TUI users typically leave the default ask mode (or use auto). See [Permissions and safety](22-permissions-and-safety.md).

---

## What is ACP?

The [Agent Client Protocol (ACP)](https://agentclientprotocol.com) defines how clients talk to coding agents over JSON-RPC. With `mlx-agent` it covers:

- Sessions (create, load, resume)
- Prompts and streamed replies
- Tool call updates
- Reasoning / thought streams
- Permission prompts when the session is not always-approve

---

## Transports and Options

`mlx-agent agent` supports three transports:

- **`stdio`** — JSON-RPC over stdin/stdout for local editor integrations and SDKs
- **`serve`** — Authenticated local WebSocket server (`--bind`, `--secret`)
- **`leader`** — Shared background leader daemon that multiple clients can attach to over a Unix socket

Agent options apply to every transport (`stdio`, `serve`, `leader`). Place them after `agent` and before the transport name; transport-specific flags go after the transport (for example `serve --bind`):

```bash
mlx-agent agent --always-approve --model qwen3-coder stdio
mlx-agent agent --always-approve serve --bind 127.0.0.1:2419 --secret <token>
mlx-agent agent leader
```

| Flag | Description |
| ---- | ----------- |
| `-m, --model <MODEL>` | Model ID (for example `qwen3-coder` or `mlx-local`). |
| `--reasoning-effort` / `--effort <LEVEL>` | Reasoning effort for models that support it. |
| `--always-approve` | Run without interactive tool-permission prompts. Alias: `--yolo`. |
| `--agent-profile <PATH>` | Load an agent profile from a file. |
| `--plugin-dir <DIR>` | Load a plugin directory for this process only (repeatable). |
| `--leader` / `--no-leader` | Connect to a shared leader daemon, or force a standalone local agent. Leader mode is **off by default** unless `[cli] use_leader = true` is set in `~/.mlx-agent/config.toml`. |

---

## stdio transport

`stdio` is the common local integration path. The agent speaks JSON-RPC on stdin and stdout:

```bash
mlx-agent agent --always-approve stdio
```

Typical clients: IDE extensions (Zed, Neovim, Emacs), custom tools, and ACP SDKs.

---

## Server mode

```bash
mlx-agent agent --always-approve serve --bind 127.0.0.1:2419 --secret <token>
```

Clients connect over WebSocket and authenticate with the secret token. If you omit `--secret`, `mlx-agent` reads `GROK_AGENT_SECRET` from the environment or prints an auto-generated token at startup. The default bind address is `127.0.0.1:2419`. The server keeps session state across client reconnects, and permissions match other entry points (see [Permissions and safety](22-permissions-and-safety.md)).

---

## Leader daemon

Leader mode runs a single shared agent backend over a local socket (default `~/.mlx-agent/leader.sock`, override with `--leader-socket <PATH>`) so multiple clients can share sessions and MCP connections:

```bash
# Start a leader process directly
mlx-agent agent leader

# Connect a stdio client to the shared leader (off by default)
mlx-agent agent --leader stdio

# Force a standalone agent even when [cli] use_leader = true in config.toml
mlx-agent agent --no-leader stdio
```

Leader mode is **off by default**; enable it persistently with `[cli] use_leader = true` in `~/.mlx-agent/config.toml` or pass `--leader` per invocation. Manage running leader processes with:

```bash
mlx-agent leader list [--json]
mlx-agent leader info [--pid <PID>] [--json]
mlx-agent leader kill
```

---

## ACP protocol basics

Communication follows the JSON-RPC 2.0 format. A typical session lifecycle:

1. **Initialize** — client sends `initialize` with capabilities
2. **Create session** — client sends `session/new` with working directory
3. **Send prompts** — client sends `session/prompt` with user messages
4. **Receive updates** — agent sends `session/update` notifications with streamed content
5. **Handle permissions** — agent may request tool execution approval (or allow or deny based on permission mode)

### Architecture

```
+------------------------------------------+
|           ACP Client                     |
|  (IDE, Editor, Custom Application)       |
+-------------------+----------------------+
                    | JSON-RPC over stdio
+-------------------v----------------------+
|         mlx-agent agent stdio            |
|                                          |
|  +---------+  +---------+  +---------+   |
|  | Session |  |  Tools  |  |   MCP   |   |
|  | Manager |  | Registry|  | Servers |   |
|  +---------+  +---------+  +---------+   |
+------------------------------------------+
```

---

## Streaming updates

ACP streams structured events. Each `session/update` notification carries a `sessionUpdate` field that identifies the update type:

| `sessionUpdate` value | Description                                            |
| --------------------- | ------------------------------------------------------ |
| `agent_message_chunk` | A chunk of the agent's response text.                  |
| `agent_thought_chunk` | A chunk of the agent's internal reasoning.             |
| `tool_call`           | A new tool invocation (title, kind, status, input).    |
| `tool_call_update`    | A status or result update for an in-flight tool call.  |
| `plan`                | The agent's execution plan.                            |

Each update names its type, so a client can render distinct panels for reasoning, tool calls, and response text.

---

## Extension methods

Beyond the base ACP protocol, `mlx-agent` exposes extension methods and notifications under the `x.ai/` namespace (retained for wire-protocol compatibility with ACP clients).

> **Raw JSON-RPC wire names vs ACP SDK method names:**
>
> - **Raw JSON-RPC wire:** Per the ACP extension convention (`agent-client-protocol` 0.10.4), every extension request or notification **must start with a leading underscore (`_`)** in the JSON-RPC `"method"` field — for example `"_x.ai/models/list"`, `"_x.ai/session/info"`, `"_x.ai/task_completed"`, and `"_x.ai/mcp/sdk_call"`. Sending `"x.ai/..."` without the leading `_` over raw JSON-RPC returns `-32601 Method not found`.
> - **ACP SDKs (`ext_method` / `ext_notification`):** When calling through an ACP SDK's extension API (such as Rust `agent-client-protocol`'s `ExtRequest::new` / `ExtNotification::new`), pass the **unprefixed SDK name** (`"x.ai/..."`); the SDK prepends `_` on send and strips `_` on receive.
> - **No leading `_` for standard ACP methods or `_meta` keys:** Base ACP methods (`initialize`, `session/new`, `session/load`, `session/prompt`, `session/update`, `session/set_config_option`) and `_meta` object keys (such as `_meta["x.ai/mcp/servers"]` or `_meta["x.ai/restore_code"]`) do **not** take a leading underscore.

| Category                   | Wire Prefix (Raw JSON-RPC)                     | SDK Prefix (`ext_method`)                      | Examples                                                                  |
| -------------------------- | ---------------------------------------------- | ---------------------------------------------- | ------------------------------------------------------------------------- |
| **Filesystem**             | `_x.ai/fs/*`                                   | `x.ai/fs/*`                                    | `list`, `exists`, `read_file`, `write_file`, `delete_file`                |
| **Git**                    | `_x.ai/git/*`                                  | `x.ai/git/*`                                   | `status`, `stage`, `unstage`, `commit`, `diffs`, `discard`, `branches`    |
| **Git Worktree**           | `_x.ai/git/worktree/*`                         | `x.ai/git/worktree/*`                          | `create`, `remove`, `apply`, `list`, `show`, `gc`                         |
| **Search**                 | `_x.ai/search/*`                               | `x.ai/search/*`                                | `fuzzy/open`, `fuzzy/change`, `fuzzy/close`, `content`                    |
| **Terminal**               | `_x.ai/terminal/*`                             | `x.ai/terminal/*`                              | `create`, `kill`, `output`, `wait_for_exit`, `list`                       |
| **Session Management**     | `_x.ai/session/*`                              | `x.ai/session/*`                               | `info`, `list`, `search`, `rename`, `delete`, `fork`, `usage`, `resolve_local_for_worktree_resume` |
| **Models & Commands**      | `_x.ai/models/*`, `_x.ai/commands/*`           | `x.ai/models/*`, `x.ai/commands/*`             | `models/list`, `commands/list`                                            |
| **Conversation & History** | `_x.ai/*`                                      | `x.ai/*`                                       | `prompt_history`, `rewind/points`, `rewind/execute`, `compact_conversation`, `interject`, `btw`, `recap` |
| **MCP, Plugins & Hooks**   | `_x.ai/mcp/*`, `_x.ai/plugins/*`, `_x.ai/hooks/*` | `x.ai/mcp/*`, `x.ai/plugins/*`, `x.ai/hooks/*` | `mcp/list`, `mcp/toggle`, `mcp/call`, `mcp/upsert`, `mcp/delete`, `mcp/sdk_call` (reverse, agent→client), `plugins/list`, `hooks/list` |
| **Credentials**            | `_x.ai/credentials/*`                          | `x.ai/credentials/*`                           | `status` (store, protection, locked, plaintext value count; see [MCP secrets](07-mcp-servers.md#secrets-and-the-credential-store)) |
| **Tasks & Subagents**      | `_x.ai/task/*`, `_x.ai/subagent/*`             | `x.ai/task/*`, `x.ai/subagent/*`               | `task/list`, `task/kill`, `subagent/list_running`, `subagent/cancel`, `subagent/message` |

This table lists representative methods in each category. Treat the `x.ai/*` extension set as non-exhaustive and discover capabilities from the agent's `initialize` response.

Raw JSON-RPC extension request examples (note the leading `_` on `"method"`):

```json
{"jsonrpc": "2.0", "id": 2, "method": "_x.ai/models/list", "params": {}}
{"jsonrpc": "2.0", "id": 3, "method": "_x.ai/session/info", "params": {"sessionId": "…"}}
```

### Notifications (agent to client)

The agent sends push notifications to clients for real-time updates (with the leading `_` on the raw JSON-RPC wire, and without `_` in SDK `ext_notification` handlers):

| Wire Name (Raw JSON-RPC)    | SDK Name (`ext_notification`) | Description                                                       |
| --------------------------- | ----------------------------- | ----------------------------------------------------------------- |
| `_x.ai/search/fuzzy/status` | `x.ai/search/fuzzy/status`    | Fuzzy search results update                                       |
| `_x.ai/git/worktree/status` | `x.ai/git/worktree/status`    | Worktree creation progress                                        |
| `_x.ai/fs_notify`           | `x.ai/fs_notify`              | Filesystem change notification                                    |
| `_x.ai/fs/index`            | `x.ai/fs/index`               | Full file index update                                            |
| `_x.ai/fs/index/delta`      | `x.ai/fs/index/delta`         | Incremental file index update                                     |
| `_x.ai/session_notification`| `x.ai/session_notification`   | Session-specific updates (diff review, retry state, auto-compact) |
| `_x.ai/session/update`      | `x.ai/session/update`         | Session update (tool calls, content)                              |
| `_x.ai/task_backgrounded`   | `x.ai/task_backgrounded`      | Background command or monitor started                             |
| `_x.ai/task_completed`      | `x.ai/task_completed`         | Background command or monitor completed                           |
| `_x.ai/mcp/server_status`   | `x.ai/mcp/server_status`      | MCP server connection status update                               |
| `_x.ai/mcp/tools_changed`   | `x.ai/mcp/tools_changed`      | MCP server tool catalog changed                                   |

Raw JSON-RPC extension notification example (`params` carries a serialized `SessionNotification` whose `update` is `TaskCompleted { task_snapshot, will_wake }`):

```json
{
  "jsonrpc": "2.0",
  "method": "_x.ai/task_completed",
  "params": {
    "sessionId": "0195f1a2-7b4c-7d8e-9f0a-1b2c3d4e5f60",
    "update": {
      "sessionUpdate": "task_completed",
      "task_snapshot": {
        "task_id": "bg-1",
        "command": "cargo test",
        "cwd": "/workspace",
        "start_time": { "secs_since_epoch": 1700000000, "nanos_since_epoch": 0 },
        "end_time": { "secs_since_epoch": 1700000004, "nanos_since_epoch": 0 },
        "output": "test result: ok. 12 passed; 0 failed\n",
        "output_file": "/Users/you/.mlx-agent/logs/tasks/bg-1.log",
        "truncated": false,
        "output_total_bytes": 37,
        "exit_code": 0,
        "signal": null,
        "completed": true,
        "kind": "bash",
        "block_waited": false,
        "explicitly_killed": false,
        "kill_result_delivered": false,
        "is_backgrounded": true
      },
      "will_wake": false
    }
  }
}
```

---

## Session config options

`session/new` and `session/load` responses include a typed `configOptions` list (standard ACP, not an `x.ai/` extension). Change a live option with `session/set_config_option`.

| `configId` | Category | Effect |
|------------|----------|--------|
| `model` | `model` | Switches the session model (subject to `allowed_models`). Value must be a string id. |
| `reasoning_effort` | `thought_level` | Applies effort to the current model without changing the model (no prompt rewrite, no `allowed_models` gate). Value must be a string id supported by the model (e.g. `none`, `minimal`, `low`, `medium`, `high`, `xhigh`, `max`). Dropped with a warning when the model does not advertise `supportsReasoningEffort`. |

```json
{
  "sessionId": "…",
  "configId": "reasoning_effort",
  "value": { "value": "high" }
}
```

The response is the **complete, updated** option list. A `config_option_update` session notification mirrors it to every subscribed client. In leader mode the proxy snoops `configId: model` so each client's `default_model` stays in sync. Boolean values are rejected; exposing boolean options is not implemented yet.

---

## Session `_meta` options

Optional fields on `session/new`:

| Field | Description |
| ----- | ----------- |
| `rules` | Extra rules appended to the system prompt. |
| `systemPromptOverride` | Replacement system prompt. |
| `agentProfile` | Agent profile name or JSON object. |
| `yoloMode` | When `true`, always-approve for this session. |
| `autoMode` | When `true`, auto permission mode for this session. Superseded when always-approve is already on. |

```json
{
  "cwd": "/path/to/project",
  "mcpServers": [],
  "_meta": { "yoloMode": true }
}
```

---

## ACP SDKs

Official SDK libraries are available for multiple languages:

| Language   | Package                                                                                  |
| ---------- | ---------------------------------------------------------------------------------------- |
| TypeScript | [`@agentclientprotocol/sdk`](https://www.npmjs.com/package/@agentclientprotocol/sdk)     |
| Rust       | [`agent-client-protocol`](https://crates.io/crates/agent-client-protocol)                |
| Python     | [`agent-client-protocol-python`](https://github.com/PsiACE/agent-client-protocol-python) |
| Go         | [`acp-go-sdk`](https://github.com/coder/acp-go-sdk)                                      |
| Kotlin     | [`acp`](https://github.com/agentclientprotocol/kotlin-sdk)                               |

---

## Compatible clients

| Client                                                   | Status      |
| -------------------------------------------------------- | ----------- |
| [Zed](https://zed.dev/docs/ai/external-agents)           | Supported   |
| [Neovim](https://neovim.io) (CodeCompanion, avante.nvim) | Supported   |
| [Emacs](https://github.com/xenodium/agent-shell)         | Supported   |
| [marimo notebook](https://github.com/marimo-team/marimo) | Supported   |
| JetBrains                                                | Coming soon |

---

## Integration example: a TypeScript ACP client

```typescript
import { spawn, ChildProcess } from "child_process";
import * as readline from "readline";

class MlxAgentACPChat {
  private proc!: ChildProcess;
  private sessionId!: string;
  private rl!: readline.Interface;

  constructor(private cwd = ".") {}

  async init() {
    this.proc = spawn("mlx-agent", ["agent", "--always-approve", "stdio"]);
    this.rl = readline.createInterface({ input: this.proc.stdout! });

    await this.request("initialize", {
      protocolVersion: 1,
      clientCapabilities: {
        fs: { readTextFile: true, writeTextFile: true },
        terminal: true,
      },
    });

    const { sessionId } = await this.request("session/new", {
      cwd: this.cwd,
      mcpServers: [],
      _meta: { yoloMode: true },
    });
    this.sessionId = sessionId;
    return this;
  }

  private async request(method: string, params: any): Promise<any> {
    return new Promise((resolve) => {
      const msg = JSON.stringify({ jsonrpc: "2.0", id: 1, method, params });
      this.proc.stdin!.write(msg + "\n");

      this.rl.once("line", (line) => {
        resolve(JSON.parse(line).result || {});
      });
    });
  }

  async *streamPrompt(text: string) {
    const msg = JSON.stringify({
      jsonrpc: "2.0",
      id: 1,
      method: "session/prompt",
      params: {
        sessionId: this.sessionId,
        prompt: [{ type: "text", text }],
      },
    });
    this.proc.stdin!.write(msg + "\n");

    for await (const line of this.rl) {
      const data = JSON.parse(line);

      if (data.method === "session/update") {
        const update = data.params.update;
        yield update; // { sessionUpdate, content, title, ... }
      } else if (data.result) {
        break; // Final response
      }
    }
  }
}

// Usage
const client = await new MlxAgentACPChat(".").init();

for await (const update of client.streamPrompt("List the files in this project")) {
  switch (update.sessionUpdate) {
    case "agent_message_chunk":
      process.stdout.write(update.content?.text || "");
      break;
    case "agent_thought_chunk":
      console.log(`\n[Thinking: ${update.content?.text}]`);
      break;
    case "tool_call":
      console.log(`\n[Tool: ${update.title}]`);
      break;
  }
}
```

---

## Resources

- [ACP Specification](https://agentclientprotocol.com/protocol/prompt-turn)
- [Protocol Introduction](https://agentclientprotocol.com/overview/introduction)
