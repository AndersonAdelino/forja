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

1. Spawn `opencode.exe` directly, argv `["acp","--cwd",<worktree>]`, no shell; the path comes from configuration, discovered by resolving the npm shim directory. (Superseded by the FOR-52 addendum: argv `["acp"]` with the process directory set, because OpenCode 2 refuses `--cwd`.)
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

## Addendum: OpenCode 2 (FOR-52, v0.0.6)

Date: 2026-12-09. OpenCode 2 ships as npm `@opencode/cli` (measured: 2.5.1, Windows x64 binary 264 MB unpacked). The user's OpenCode 1.19.6 (npm `opencode-ai`, logged in) stayed installed and untouched.

### Safety: how 2.5.1 was run

- The OpenCode docs (`migrate-v1`, `cli/providers`) say V2 reads the same config files as V1, migrates V1 session history into its database, and imports `auth.json` into SQLite. Running 2.x against the user's data folders could therefore rewrite them. It was never run that way.
- The package was fetched with `npm pack` (no install, no postinstall), the binary extracted to a temp folder, and every run had `HOME`, `USERPROFILE`, `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `XDG_STATE_HOME`, `XDG_CACHE_HOME`, `APPDATA`, `LOCALAPPDATA`, `TEMP`, `TMP` pointing at empty temp folders (`opencode debug paths` confirmed db, data, config, state, cache and tmp all inside them). So 2.x was logged out. Prompts used the anonymous free model `opencode/deepseek-v4.1-flash-free` (cost USD 0). Everything was deleted afterwards.
- One check of the shim used `npm install -g --prefix <temp> --ignore-scripts --omit=optional`.

### What differs from 1.19.6 (measured on 2.5.1)

| Item | 1.19.6 | 2.5.1 | Forja change |
|---|---|---|---|
| `--version` | `1.19.6` | `opencode v2.5.1` | `parse_version` drops the `opencode v` prefix |
| `acp --cwd <dir>` | accepted | `Unrecognized flag: --cwd`, help text on stdout, exit 1 | argv is now `["acp"]` for both; the process directory and `session/new.cwd` carry the folder. 1.19.6 re-checked without `--cwd`: prompt, permission and cancel tests pass |
| `acp` flags | `--cwd --pure --port --hostname --mdns --cors --print-logs --log-level` | `--login` plus globals | none needed |
| Write outside the cwd | asks (`session/request_permission`) | **does not ask**: the file was written. Docs: V2 allows `external_directory` by default | Forja sets `OPENCODE_CONFIG_CONTENT={"permission":{"external_directory":"ask"}}` (1.x form; 2.x normalizes it) unless the user already set that variable. With it, 2.5.1 asks again (measured) |
| Permission request shape | `toolCall.kind:"other"`, `rawInput{filepath,parentDir}` | `toolCall.kind:"edit"`, `name:"write"`, `locations[{path}]`, `rawInput{content,path}`; same three options and ids | none (handled by `kind`) |
| Turn after a `reject_once` | `end_turn` | `stopReason:"cancelled"` | a `cancelled` stop with no cancel requested and a denial in the run is now a failed run "the agent stopped after a permission was denied" (fake mode `permdenyv2`) |
| `auth list` | colour text with totals `N credentials`, `N environment variables` | one line per provider (`Nvidia  NVIDIA_API_KEY  environment`) or `No authenticated integrations`; no totals. `--format json`: `[]` or `[{id,name,connections[{type:"env",name}]}]` | for 2.x Forja runs `auth list --standalone --format json` and uses only the list length |
| `auth list` without `--standalone` | n/a | starts the shared background service and leaves it running (240 MB, `~/.local/state/opencode/service.json`) | `--standalone` (1.19.6 refuses that flag with exit 1, so the version is read first; the two checks now run in turn) |

Same as 1.19.6: `initialize` with `protocolVersion: 2` answers `protocolVersion: 1`; `agentInfo {name:"OpenCode", version:"2.5.1"}`; same `authMethods`; extra `sessionCapabilities.additionalDirectories`, `delete`, `_meta.steering`. `session/new` returns `sessionId` and `configOptions` with `model` (default `opencode/big-pickle`, 13 options when logged out) and `mode` (`build`, `plan`). `session/set_config_option` works the same; an unknown model is a JSON-RPC error `-32602 "Invalid params: model not found: opencode-go/deepseek-v4.1-flash"`, which fails the Forja run (it does not silently use another model). Updates: same kinds plus `session_info_update` (session title); `tool_call` carries a `name`. `session/cancel` answered `cancelled` (no `usage`). Closing stdin exits with code 0. `acp` started no background service and left no process.

### Timings (2.5.1, debug spike, temp folders, free model)

| Step | 2.5.1 |
|---|---|
| `--version` | 0.43 to 0.47 s (1.19.6: 1.6 s) |
| `initialize` | 1.5 to 1.9 s |
| `session/new` | 2.4 to 3.4 s |
| `session/prompt` "reply with the word ok" | 2.1 s; through Forja's runtime, first text 8.0 s from start |
| cancel to `cancelled` | 50 ms (spike), 105 ms (Forja test) |
| exit after stdin close | 50 to 100 ms |
| `auth list --standalone --format json` | 4.5 to 7.2 s; whole setup check 4.2 s (1.19.6: 3.8 s) |

### Discovery on Windows

- npm global: `%APPDATA%\npm\opencode.cmd` (and `opencode2.cmd`, `.ps1`) with the same shim text as 1.x, pointing at `node_modules\@opencode\cli\bin\opencode.exe`. Already resolved by FOR-47's code; a fixture with the real text is now in the tests.
- With scripts disabled, that `opencode.exe` is a 229-byte placeholder that prints an error; setup then shows OpenCode as not working.
- Not verified: the `https://opencode.ai/v2/install` bash script (`$HOME/.opencode/bin`) and the standalone zip (any folder: PATH or `FORJA_OPENCODE_PATH`). The docs say 1 and 2 no longer install side by side and Windows package managers are unsupported.

### Evidence

- 2.5.1, temp folders: `cargo test -p forja-daemon --bin forjad -- --ignored real_opencode` with `FORJA_OPENCODE_PATH` at the temp binary and `FORJA_OPENCODE_MODEL=opencode/deepseek-v4.1-flash-free`: 4 passed (tiny prompt `ok`, cancel, permission asked and denied with the file not written, setup `Ready 2.5.1 / NotLoggedIn`).
- 1.19.6, the user's login, default `opencode-go/deepseek-v4.1-flash`: the same 4 passed (3 tiny paid calls; setup `Ready 1.19.6 / Ready`).

### Not verified

- Anything logged in on 2.x: the JSON of `auth list` with a stored credential, `opencode-go/*` models, the user's config and agents under 2.x, and whether `OPENCODE_CONFIG_CONTENT` still wins over an `external_directory: allow` rule in the user's global, project or system config (system config outranks user files in the docs). A logged-in probe needs either the user's consent to let 2.x migrate their real data (back up `~/.local/share/opencode` and `~/.config/opencode` first) or a fresh `opencode auth login` inside the temp folders.
- Child processes of 2.x tools (shell, LSP) under the Job Object; MCP servers; `session/load`.
- Other 2.x versions; only 2.5.1 was measured.
