# Security

Genesis: daemon without admin rights, local IPC with an ACL restricted to the user plus authentication, single instance, typed protocol and payload limits. Tauri frontend with minimal capabilities; no generic shell exposed, no arbitrary commands, no public network. Host-side validation. Logs without secrets. Local data, migrations and consistent backup.

Future: a worktree is Git isolation, not a sandbox. A Job Object supervises processes; it does not stop them from reading the host. Native jobs of limited trust only with explicit authorization, without production credentials, with a minimal environment. Runtimes with a real sandbox or a VM/container for untrusted code. WSL alone is not a sandbox. An MCP gateway controls only the tools it mediates; it does not replace filesystem/network isolation. Own credentials in the OS store; CLI authentication through official mechanisms, without extracting tokens or working around quotas.

Treat code, issues and documents as untrusted input. Approvals are bound to the exact action; changes to policies, permissions, updates and merges depend on human authorization. Do not repeat ambiguous effects after a crash. Pin versions and check licenses before incorporating code. Roy has no defined license: reference only; the current OpenBot is non-commercial and AGPL requires analysis.

## Run permissions (v0.0.4, FOR-32)

**A worktree and a Job Object are not a sandbox.** The worktree keeps the agent's edits out of the user's checkout; the Job Object kills the process tree. Neither stops the agent (or a command it runs) from reading or writing anywhere the user can, using the network or reading credentials. ADR 0002 measured that `opencode` edits inside its cwd without asking at all, so permission requests are only a partial view of what an agent does. The modes below decide which of the requests that do arrive wait for a human. They do not confine the agent.

Each run has one permission mode, set at `StartRun` (`permission_mode`, default `supervised`, other values are refused):

| Mode | What it does | What it does not do |
| --- | --- | --- |
| `supervised` (default) | Every ACP `session/request_permission` becomes a pending request that the UI must answer (`ListPendingPermissions`, `AnswerPermission`). | Does not see actions the agent takes without asking (edits in its cwd, anything it never requests). |
| `auto_edits` | Allows requests of kind `edit` (and `read`/`search`) when every path in the tool call (`locations`, path-like keys of `rawInput`) is provably inside the run's worktree: absolute or relative, canonicalized, checked with `ensure_inside`. Everything else asks: `delete`, `move`, `execute`, `fetch`, `other`, unknown kinds, no path, any `..`, the worktree's `.git` link, other drives, UNC or device paths, alternate streams, reserved names, symlinks or junctions that resolve outside, paths it cannot inspect. | An allowed edit is not scoped to those paths on the agent's side: the agent could do more than it described. It does not inspect what is written. |
| `full_access` | Allows every request. Explicit opt-in only. The run journals a `mode` note first and every automatic decision as `run_permission`. | Provides no protection at all. Do not use it with untrusted prompts or repositories. |

Rules that hold in every mode:

- Never allow because of an error. Unparseable requests, a missing allow option, an unreadable path, a full queue (8 pending per run), a request that arrives while no prompt runs: denied.
- A pending request is denied after `FORJA_PERMISSION_TIMEOUT_SECS` (default 120), when the run is cancelled (ACP `cancelled` outcome) and when the run ends. Once a cancel was requested, every new request is denied the same way, in every mode. A late answer gets `not_found`; a repeated one `conflict`.
- `allow_always` is chosen only when the human answered with `once: false` and the agent offered it. It is never picked automatically. Options are matched by `kind`, never by id.
- The idle timeout (`FORJA_AGENT_IDLE_SECS`) pauses while a request waits for the human; the overall limit (`FORJA_AGENT_MAX_SECS`) does not.
- Decisions are journaled as `run_permission` events (tool title, kind, paths, options, decision, source) with the same bounds and redaction as other structured events. They share that budget, so a flood of events can drop them (counted in `run_events_truncated`).
- Approvals are bound to the exact request (daemon-assigned `request_id`, per run). Answers are accepted only for the active run.

Known limits: path proof is lexical plus canonicalization at decision time (a path can change between the decision and the write); 8.3 short names that differ from the canonical form ask instead of being allowed; the agent's own claim about which paths it touches is trusted for `auto_edits`.

## Run results (v0.0.5, FOR-34)

When a run on a project ends, its changes (untracked files included, `.gitignore` respected) are committed to the local branch `forja/run-<id>` as `Forja <forja@localhost>`, without a shell, hooks, fsmonitor or signing. The commit is built through the repository's own worktree metadata, not the `.git` file the agent can edit; HEAD and other branches are never moved, and nothing is pushed. Creating the run's worktree runs no hook either (checkout filters such as Git LFS still do). The worktree folder is removed only after the result is recorded. If committing fails, folder and branch stay. The branch is deleted only when nothing changed, or when the user discards the result (which can delete only that run's own branch).

Limits: ignored files are lost with the worktree; clean filters configured by the user (for example Git LFS) still run during the commit; Git may follow junctions the agent created and store their contents in the local branch; whatever the agent writes, secrets included, stays in the local repository until discarded.

## Work items and memory (v0.0.5, FOR-37/38)

A work item reaches `review` when its run ends, however it ends; only the commands `AcceptWorkItem` and `RejectWorkItem` close it, and neither merges, pushes or deletes anything. The role pack limits the permission mode of a work item run (`full_access` is refused).

`DeleteWorkItem` is refused while the item runs and deletes only the item record: runs, journal and result branches stay.

Memory notes are written only through the note commands, never from agent output, and are sent to the model verbatim. A note the journal redaction would mask is refused; that check is pattern based and does not prove a note holds no secret.

Limits: these commands are protected by the IPC token, plus the agent check below. An agent runs as the same user and can read that token.

## Agents cannot use the IPC (v0.0.6, FOR-42, ADR 0003 option c)

Before the handshake the daemon asks the kernel which process opened the pipe (`GetNamedPipeClientProcessId`, not chosen by the client) and checks it with `IsProcessInJob` against every Job Object it currently holds for a run. A client inside one of them, which is the agent and every descendant (`spawn_in_job` assigns the agent before it runs a single instruction, with no breakaway), is disconnected without a reply, whatever token it sends, and the journal gets an `ipc_refused` event with the pid and a reason, never the token. Only jobs created by the daemon count: a client inside another job (a terminal, an IDE, a CI runner) is served normally.

It fails closed: when the client's pid cannot be read, or its process cannot be opened or checked, the connection is refused as well. The whole connection is refused rather than a list of human-only commands, because agents have no legitimate IPC use and a list would need upkeep.

What it stops: an agent, or any program it starts, that reads `ipc-token` and calls `AcceptWorkItem`, `RejectWorkItem`, `AnswerPermission`, `DiscardResult`, `StartWorkItem`, `Shutdown` or any other command, for example with a script or Forja's own client. This is the path that needs no Windows knowledge.

What it does not stop (ADR 0003 measured or reasoned these; an agent at the user's Medium integrity can still do them):

- Leaving the job through WMI (`Win32_Process.Create`) or Task Scheduler: the new process is in no Forja job and passes the check. It also survives the run.
- Injecting code into, or reading the memory of, any other process of the user (the UI included), or driving the UI with synthetic input.
- Editing the SQLite database or any file in the data dir directly, or killing the daemon.
- The check runs once per connection; a pid reused after its process exited is not tracked.

So "agents cannot approve their own work" holds against a naive agent, not a deliberate one. Running agents at Low integrity (ADR 0003 option a1, FOR-51) is the planned boundary for the rest; until it ships, do not give agents untrusted prompts or repositories.

## First-run setup (v0.0.6, FOR-47)

- **Status checks** (`GetSetupStatus`) run `git --version`, `opencode --version` and `opencode auth list` without a shell, with no stdin, `NO_COLOR=1`, 64 KiB of output and 20 s each (OpenCode's two side by side), and cache the result for 15 s. The login answer comes only from the totals `auth list` prints ("N credentials", "N environment variables"): Forja never opens OpenCode's credential store and makes no model call. The output is not logged or kept. A format it does not recognize gives `unknown`, never "logged in".
- **Finding OpenCode** (runs and status alike): `FORJA_OPENCODE_PATH`, else the first folder of PATH and then of the usual install folders (`%USERPROFILE%\.opencode\bin` of the official install script, npm/pnpm/bun global bins, Scoop, WinGet and Chocolatey shims) that holds `opencode.exe` or an `opencode.cmd` shim. A shim is only read, to find the `opencode.exe` it names (relative to the shim with `%dp0%`/`%~dp0`, or absolute); it is never run, and `.ps1` files are ignored. These folders are writable by the user, as PATH is: whoever can write them can choose the program Forja runs.
- **Slow commands do not block the UI**: the desktop sends `GetSetupStatus` and `InitRepository` on a connection of their own, so the shared connection every other command uses stays free; the daemon serves connections concurrently.
- **Login** (`open_opencode_login`, desktop only) starts the `opencode.exe` the daemon resolved (absolute, named `opencode.exe`) with the fixed arguments `auth login` in a new console window. The user types credentials into OpenCode, not into Forja.
- **Download pages** (`open_download_page`) open only two fixed addresses (git-scm.com, opencode.ai) through `explorer.exe`.
- **Folder picker**: the official dialog plugin (`tauri-plugin-dialog`, pinned) is called from Rust only (`pick_project_folder`). The webview gets no dialog permission; the capability file is unchanged.
- **`InitRepository`** is never automatic. It refuses drive roots, the user profile and its parents, Windows, Program Files and ProgramData (and anything inside them), folders already in a repository or inside one, and anything `validate_project_path` refuses (junctions, devices, `..`, network paths). It runs `git init --template=` (no hooks copied) and one commit of the folder's files (`.gitignore` respected) as `Forja <forja@localhost>`, with hooks, fsmonitor and signing off. If a step fails, the `.git` it created is removed. Limits: the user's other git configuration (for example `core.autocrlf`, clean filters) still applies; a nested repository is recorded as a pointer only; a big folder can exceed the 120 s bound per step.

## Data safety and retention (v0.0.6, FOR-44)

- **Backup before migrations.** When the daemon opens a database with an older schema, it first copies it with SQLite's online backup API to `<data dir>/backups/forja-v<from>-<unix ms>.db` (written under a temporary name, then renamed) and keeps the newest 5 such copies. If the copy fails, nothing is migrated and the daemon does not start; the reason goes to `forjad.log`. A new or current database takes no copy.
- **`forjad.log`** is capped at 5 MiB; above that it moves to `forjad.log.1` (replacing the previous one) and starts over. If the rotation fails, lines keep going to the current file.
- **Journal compaction**, at startup and after every run: the output and tool-call events of finished runs are deleted when the run was last updated more than 30 days ago and, oldest run first, while the journal holds more than 256 MiB of payload. Errors, permission decisions, state changes and the run records stay, and each compacted run gets a `run_output_compacted` event with the counts. The active run and every run of a work item that is running or waits for review are never compacted. Sequence numbers are never reused, so replay by cursor stays correct across the gaps. SQLite reuses the freed pages; the file does not shrink (no `VACUUM`).
- **Kept result branches** are deleted only when the human asks: `ListCleanableResults` lists kept results of finished runs whose work item was accepted or rejected, or that never had one; `CleanResults` deletes the branches of the runs it is given and refuses the whole request, deleting nothing, if one of them is not in that list. A run whose work item was deleted is not listed (nobody reviewed it); `DiscardResult` still removes it one at a time. Forja never merges an accepted result, so cleaning it up before merging loses it.

## Evidence gate (v0.0.6, FOR-43)

- **Checks are the human's.** `SetProjectChecks` stores up to 6 commands per project as `{name, program, args}`: argv only, never a shell. `program` is a bare name looked up on PATH (absolute entries only; `.exe`, `.com`, `.cmd`, `.bat`) or an absolute local path; relative, UNC and device paths are refused, and so are control characters, more than 16 arguments or more than 1 KiB of them. Agents cannot set or run checks: they cannot open an IPC session at all (FOR-42). `DetectProjectChecks` only suggests checks from `Cargo.toml`, `package.json` scripts (test, build, lint, with the package manager of the lockfile), pytest configuration and `go.mod`; nothing it suggests is stored or run until the human confirms it.
- **When they run.** After a work item run keeps a result, pending evidence is recorded before the item reaches review; Forja then runs the secret scan and each check, one after the other, while the item stays in review. Checks never accept or reject anything, but while they run `AcceptWorkItem` is refused (`Conflict`, "checks are still running on this result"); `RejectWorkItem` stays allowed. Finished or interrupted evidence no longer holds the decision. A run whose result is only settled by startup recovery (the daemon died during the run) gets no evidence. A `.cmd` or `.bat` program runs through `cmd.exe`, as Windows requires; Rust quotes its arguments.
- **Where.** In a fresh detached `git worktree` of the result commit under `<data dir>/checks/check-<run id>`, created without hooks, never the agent's worktree (which may hold untracked or ignored files). Checkout filters such as Git LFS still run. The copy is removed afterwards, and at startup if a daemon died first.
- **How.** Each check gets its own Job Object (the tree dies on timeout, on stop and with the daemon), no stdin, a 10 minute limit (`FORJA_CHECK_TIMEOUT_SECS`), the agent's environment (below), with git told (`GIT_CONFIG_*`) not to run hooks or an fsmonitor. Only the last 3 KiB of stdout and stderr are stored, control characters replaced and credential-like text masked with the journal's patterns. A check runs the result's code as the user: like the agent, it is supervised, not sandboxed. Do not configure checks on repositories you do not trust.
- **Evidence** is stored per run (`GetEvidence`): per check passed, failed, timed out, could not start or interrupted, with duration, exit code and output tail. A daemon that stops or dies while checks run records them as interrupted; they are never rerun on their own.
- **Diff** (`GetResultDiff`): per-file status and line counts, binary files marked, and a unified diff cut to fit one IPC frame, between the run's base commit and its kept branch, computed with git argv only (no external diff, no textconv). It is not redacted: it is what the agent wrote.
- **Secret scan**: the added lines of that diff (first 8 MiB; binary files skipped) are checked with the journal's redaction patterns, reported as the first check: "no credential-like text found", or the file and line of each hit. Pattern based: finding nothing does not prove there is no secret.
- **Known gap.** A process is created suspended and assigned to its job right after; if the daemon dies in that instant, the suspended process is left outside any job (it never runs, but holds its executable until killed). This applies to agents and checks alike; it was seen once while testing FOR-43.

## Agent environment (v0.0.6, FOR-43 follow-up)

Agents (and checks) start with the daemon's environment minus every `FORJA_*` and `GIT_*` variable, matched case-insensitively. `FORJA_*` is everything Forja-internal: the data directory, test and limit knobs, the opencode path and model. `GIT_*` could point the agent's git at another repository or index. The IPC token is never in the environment; it lives in a file (see the IPC section for what that does not stop).

This is a denylist, not an allowlist, on purpose: the user's own provider keys and tool settings have open-ended names (`ANTHROPIC_API_KEY`, `OPENROUTER_API_KEY`, `OPENCODE_*`, proxy and certificate variables, `NODE_*`), and an allowlist would silently break whichever one it forgot. What the agent needs (`PATH`, `SYSTEMROOT`, `USERPROFILE`, `APPDATA`, `LOCALAPPDATA`, `TEMP`/`TMP`, `HOME`, `XDG_*`) passes through. The cost: any other secret in the daemon's environment also reaches the agent, so keep unrelated secrets out of the environment Forja is started from. The agent can still find the default data directory through `LOCALAPPDATA`; the IPC check (FOR-42), not the environment, is what keeps it out.

## OpenCode 2 (v0.0.6, FOR-52)

OpenCode 2 lets the agent write outside its working folder without asking by default. Unless the user already set `OPENCODE_CONFIG_CONTENT`, Forja starts OpenCode 2 agents with `OPENCODE_CONFIG_CONTENT={"permission":{"external_directory":"ask"}}`, so those writes become permission requests again (measured on 2.5.1). A permission denial that ends the turn is recorded as a failed run, not as a cancel. Not verified: whether an `allow` rule in the user's own OpenCode config files overrides this setting, and anything on 2.x while logged in (ADR 0002 addendum).
