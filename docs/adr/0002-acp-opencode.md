# ADR 0002: ACP handshake with `opencode acp` (FOR-27 spike)

Date: 2026-12-09. Status: spike result for v0.0.4; supports the "OpenCode ACP v1 as candidate" line in docs/ROADMAP.md.

Spike code: `crates/forja-daemon/examples/acp_spike.rs` (throwaway quality, std threads, only `serde_json`). Run: `acp_spike <opencode.exe> <tempdir> init|new|prompt|cancel|perm [model]`.

## Setup measured

- opencode 1.19.6, Windows 11, debug build of the spike, 5 real calls total with `opencode-go/deepseek-v4.1-flash` (prompts of one line, run in a temp dir outside the repo). No credential file was read or logged; auth is whatever `opencode` already has.
- `opencode acp --help`: flags `--cwd`, `--print-logs`, `--log-level`, `--pure`, `--port`, `--hostname`, `--mdns`, `--cors`. stdio is the ACP channel; stderr stayed silent (sent to null).

## Spawning on Windows

`C:\Users\ander\AppData\Roaming\npm\opencode.cmd` is only a 1-line shim that runs `node_modules\opencode-ai\bin\opencode.exe %*`.

| Way | Works | Notes |
|---|---|---|
| `Command::new("...\\opencode.exe").args(["acp","--cwd",dir])` | yes | Preferred. No shell, no cmd.exe quoting risk. |
| `Command::new("...\\opencode.cmd")` with the same argv | yes | Rust routes .cmd through cmd.exe; works, but adds a shell layer. Avoid. |

Decision: resolve the real `opencode.exe` (from the shim directory, `node_modules\opencode-ai\bin\`) and spawn it with argv only. Pass `--cwd <worktree>` and also set the process current dir. Exit: closing stdin makes the process exit with code 0 in 150 to 1100 ms. No kill was needed in any run. The supervisor should still put it in the Job Object (it may spawn children for tools).

## Handshake, measured

| Step | Latency (several runs) |
|---|---|
| `initialize` | 3.4 to 5.9 s (cold start of the server, dominates) |
| `session/new` | 3.0 to 3.7 s |
| `session/set_config_option` (model) | about 20 ms |
| `session/prompt` "reply with the word ok" | 6.4 s total; first text chunk at about 6.2 s after the request |
| exit after stdin close | 0.15 to 1.1 s |

Handshake to a ready session is therefore about 7 to 9 s. Keep one process warm per runtime rather than per task if it matters.

## Version negotiation

Client sent `protocolVersion: 2`. The server answered a normal `result` with `"protocolVersion": 1` (no error). So the rule is: send the highest version we know, read `result.protocolVersion`, accept it if we support it, otherwise disconnect. Our fallback (re-send with 1 on an error response) was coded but not exercised, because v2 never failed. Forja v0.0.4 speaks v1 only; asking for 2 is optional, offering 1 directly is simpler and is what the roadmap says.

`initialize` result: `agentInfo {name:"OpenCode", version:"1.19.6"}`, `agentCapabilities {loadSession:true, mcpCapabilities{http,sse}, promptCapabilities{embeddedContext,image}, sessionCapabilities{close,fork,list,resume}}`, `authMethods [{id:"opencode-login", name:"Login with opencode", description:"Run `opencode auth login` in the terminal"}]`.

Client capabilities sent: `fs.readTextFile=false, fs.writeTextFile=false, terminal=false`. The agent then used its own tools and never sent `fs/*` or `terminal/*` requests.

## Auth and model selection

- Auth: not done over ACP. `authMethods` only says "run `opencode auth login` in a terminal". We never call `authenticate`; the existing opencode login was used. If not logged in, expect errors and surface "log in with opencode" to the human. Forja must not read or copy the token store (docs/SECURITY.md).
- `session/new` params `{cwd, mcpServers: []}` returned only `sessionId` and `configOptions` (35 KB, 430 model options). There is no `models` or `modes` field in 1.19.6.
- Model: `configOptions` entry `id:"model"` (category model, default `opencode/big-pickle`); a second entry `id:"mode"` (values include `build`, plan-style mode). Select with `session/set_config_option {sessionId, configId:"model", value:"opencode-go/deepseek-v4.1-flash"}`. Response is the full updated `configOptions`, plus a `session/update` of kind `config_option_update`. Values are `provider/model` ids.
- `session/set_model` (unstable) was not used.

## Message shapes seen (v1, newline-delimited JSON, one object per line)

Responses and notifications carry `"jsonrpc":"2.0"`. `session/prompt` result: `{stopReason, usage{inputTokens,outputTokens,totalTokens,cachedReadTokens?,thoughtTokens?}, _meta:{}}`.

`session/update` kinds observed (`params.update.sessionUpdate`):

| Kind | Notes |
|---|---|
| `available_commands_update` | Sent right after the session is touched. About 45 KB: lists the user's installed skills as commands. Must be tolerated and ideally dropped. |
| `config_option_update` | Full `configOptions` again (35 KB) after a model change. |
| `agent_message_chunk` | `content {type:"text", text}`, `messageId`. |
| `agent_thought_chunk` | Same shape; one notification per few tokens. |
| `tool_call` | `toolCallId, title, kind ("edit","other"...), status:"pending", locations[], rawInput{}`. |
| `tool_call_update` | `status` in_progress, completed, failed; `rawInput`, `rawOutput`, `content[]`, `locations`. Title may change between updates. |
| `usage_update` | `used`, `size`, `cost {amount, currency:"USD"}`. Last update before the prompt result. |

Not seen (not triggered): `plan`, `current_mode_update`, `user_message_chunk` (only on load), `session_info_update`.

Stop reasons seen: `end_turn`, `cancelled`.

Token cost of a trivial prompt: about 22k input tokens (system prompt plus skills) on the first turn, then cached (`cachedReadTokens` 23680 on turn 2 of a session). Cost about USD 0.003 per tiny call.

## Permissions

- With default config, the agent in `build` mode wrote `hello.txt` inside the session cwd with NO permission request (tool_call pending, in_progress, completed). So ACP permission requests do not cover in-workspace edits by default.
- Writing outside the cwd triggered a server-to-client request with a numeric id starting at `0`: method `session/request_permission`, `params {sessionId, toolCall{kind:"other", locations[], rawInput{filepath,parentDir}, status:"pending", title}, options[{optionId:"once",kind:"allow_once"},{optionId:"always",kind:"allow_always"},{optionId:"reject",kind:"reject_once"}]}`.
- Reply `{"result":{"outcome":{"outcome":"selected","optionId":"reject"}}}` worked: the tool call became `failed` with "The user rejected permission to use this specific tool call." and the turn ended `end_turn`. The file was not created. Cancelled outcome (`{"outcome":"cancelled"}`) is implemented in the spike but not exercised.

Decision: Forja is the policy point. Default reply is the `reject_once` option found by `kind` (never by hard-coded id), anything not understood is `cancelled`. Approvals are bound to the exact `toolCall` (locations plus rawInput) and never use `allow_always` automatically (docs/SECURITY.md). Because in-cwd edits are not asked, the cwd must be an isolated Git worktree with a clean base and the diff reviewed, as already planned; the `mode` option (plan) is a candidate for read-only tasks and needs its own check.

## Cancel

`session/cancel` is a notification (no id) with `{sessionId}`. Sent 3 s into a prompt; the pending `session/prompt` answered `stopReason:"cancelled"` about 2.2 s later (usage zeros), preceded by a final `usage_update`. The process stayed healthy and exited normally afterwards. Rule: after sending cancel, keep reading until the original prompt response arrives; do not treat the cancel as complete before that. Keep a kill (Job Object) as the hard fallback after a timeout.

## Process exit and errors

- Normal: close stdin, exit code 0 within about 1 s.
- Not tested: opencode crashing mid-turn, malformed input, invalid session id, being not logged in. These need tests with a fake agent (the existing `fake-agent` can be extended) rather than more paid calls.
- Stdout carried only JSON lines in every run. The reader should still ignore non-JSON lines and cap line length (updates reach 45 KB).

## Borrowed from T3 Code (ideas only, no code copied)

Read via `gh api` from `pingdotgg/t3code`: `packages/effect-acp` (`protocol.ts`, `compat.ts`) and the provider code under `apps/server/src/provider/acp/`. `packages/provider-acp` only has a `server` folder, not read further. Ideas:

- Keep raw wire logging as an optional hook (direction, raw or decoded), so unknown agents can be debugged.
- Notifications that fail to decode are dropped through a dedicated hook and do not stop the reader.
- Tolerate unknown content block types by keeping an "unknown" variant with the raw JSON.
- Collisions between our request ids and server ids are avoided by namespacing ids internally; server request ids (here `0`) must be echoed back unchanged.
- A termination error is delivered to all pending requests when the process ends.
- Version differences are absorbed in a compat layer instead of the core types.

T3 Code is MIT (GitHub licence API); nothing was copied. Check again before borrowing more than ideas (docs/SECURITY.md).

## Decisions

1. Spawn `opencode.exe` directly, argv `["acp","--cwd",<worktree>]`, no shell; the path comes from configuration, discovered by resolving the npm shim directory.
2. Speak ACP v1; offer the highest known version and honor the version in the reply.
3. Select model with `session/set_config_option` using ids from the `configOptions` of `session/new`; do not hard-code the model list (430 entries).
4. Permission handling by `kind`, default reject, no automatic `allow_always`; isolation by worktree.
5. Cancel with `session/cancel`, wait for the prompt response, hard kill after a timeout.
6. Drop or summarize large updates (`available_commands_update`, `config_option_update`) before they reach the journal or UI.

## Limitations

- One machine, one version (1.19.6), one model, 5 real calls; timings are from a debug spike with a cold server each run.
- Protocol v2 fallback path and the `cancelled` permission outcome were not exercised.
- No test of crashes, not-logged-in state, MCP servers, `fs/*` or `terminal/*` client capabilities, `session/load` or resume.
- The spike is not production code and has no automated test; it only runs against a real, logged-in opencode.
