# ADR 0003: Agents cannot approve their own work (FOR-42)

Date: 2026-12-09. Status: accepted by the owner on 2026-12-09 as option (d) in two steps: (c) in v0.0.6 (FOR-42); (a1) low-integrity agents as a separate issue before v0.1.0, after testing whether a separate opencode login is simple enough for non-technical users. (c) narrows the risk and does not close it; this stays documented until (a1) ships.

Probe: `docs/adr/0003-probe.ps1` (throwaway, Windows PowerShell 5.1 compiling a small C# exe into `%TEMP%`; it deletes its folder, scheduled task and AppContainer profile at the end). Run: `powershell -ExecutionPolicy Bypass -File docs\adr\0003-probe.ps1 [-Opencode <opencode.exe>]`.

## Problem

Every IPC command, human-only or not, is protected by one thing: the 32-byte token in `<data dir>\ipc-token` (`AuthToken::load_or_create`, DACL `D:P(A;;GA;;;<user SID>)`), checked in `IncomingConnection::authenticate`. The pipe has the same user-only DACL. The agent (`opencode.exe`, spawned by `acp.rs` through `job::spawn_in_job`) runs as the same user at the same (Medium) integrity level, inherits the daemon's environment and is only supervised by a Job Object. If it may run commands, it can read the token and send `AcceptWorkItem`, `RejectWorkItem`, `AnswerPermission`, `DiscardResult`, `StartWorkItem`, `Shutdown`... (docs/SECURITY.md, "Limits" of FOR-37/38).

There is a second door the IPC does not cover at all: the SQLite database and every file in the data dir are writable by the same user, and a Medium process of the same user may terminate the daemon. An agent that can run arbitrary code can edit the database directly. Any option that leaves the agent at Medium integrity under the user's token can raise the bar, not close the hole.

## Setup measured

Windows 11 Home 10.0.26300, standard (non-admin) user, no SeDebugPrivilege used. opencode 1.19.6 (a Bun binary, not Node), Node 24.21.0, npm 12.2.2, Git 2.54.0. Each probe child was created suspended, put in a kill-on-close Job Object and resumed, like `spawn_in_job`. The pipe server and the dummy token file use Forja's exact DACL. The probe orchestrator itself already ran inside an unrelated job (the terminal host), which is normal on Windows (Windows Terminal, VS Code, CI runners).

## Measured results

| Test | Medium, in agent job (today) | Low integrity, in agent job | AppContainer (internetClient) |
|---|---|---|---|
| Open the IPC pipe read/write | allowed | **denied** (access denied) | **denied** |
| Open the IPC pipe read-only | allowed | allowed (cannot send the hello) | denied |
| Read the token file (Forja's DACL) | allowed | allowed | **denied** |
| Read the token file with a Medium `NR` label (`S:(ML;;NWNRNX;;;ME)`) | allowed | **denied** | denied |
| `ReadProcessMemory` of a non-job "UI" process | **allowed** (secret hash matched) | denied (error 5) | denied (error 5) |
| `OpenProcess(CREATE_THREAD\|VM_WRITE)` on it (code injection) | **granted** | denied | denied |
| WMI `Win32_Process.Create` | ran a process **outside the job** | denied (WBEM access denied) | not tested |
| `schtasks /create` + `/run` | ran a process **outside the job** | failed | not tested |
| `node --version`, `npm --version`, `git --version` | ok | ok | git ok; node/npm not found (`C:\Program Files\nodejs` has no ALL APPLICATION PACKAGES ACE) |
| Node HTTPS GET | 200 | 200 | not tested (node unavailable) |
| Read `~/.gitconfig` | ok | ok | denied |
| Write a file in `%USERPROFILE%` | ok | denied (EPERM) | not tested |
| `git commit` in a Medium-labeled repo | ok | denied (`index.lock` permission) | ok only after an explicit ACL grant to the container SID |
| `git commit` in a repo labeled Low | n/a | ok | n/a |
| `opencode acp` initialize + `session/new` | ok | **fails at start**: cannot open `~/.local/share/opencode/log/opencode.log` | fails: cannot stat `~/.local/share/opencode` |
| same, with `XDG_DATA/CONFIG/CACHE/STATE_HOME` pointing to a Forja folder labeled Low | ok | **ok** | not tested |

LPAC (AppContainer with ALL_APPLICATION_PACKAGES opt-out) could not even start the .NET probe (status 0x80131702); it was not measured further.

Pipe client identification (option c), with the daemon holding the agent's job handle:

| Client | `GetNamedPipeClientProcessId` + `IsProcessInJob(pid, agent job)` |
|---|---|
| direct child of the agent | true |
| grandchild (`cmd /c probe`) | true |
| a process in an unrelated job | false (but `IsProcessInJob(pid, NULL)` = true) |
| process created by WMI from inside the agent job | **false** (in no job at all) |
| process created by Task Scheduler from inside the agent job | **false** (in the scheduler's job) |

## Options

### (a) Run the agent with less privilege

**(a1) Low integrity level** (same user, `DuplicateTokenEx` + `SetTokenInformation(TokenIntegrityLevel, S-1-16-4096)` + `CreateProcessAsUserW`; worked without any privilege, as Microsoft's low-integrity sample does).

- Prevents (measured): opening the pipe for write, reading the token once it has a Medium `NR` label, reading or injecting into the UI, the daemon or any Medium process, WMI process creation, Task Scheduler. By Mandatory Integrity Control's default no-write-up rule (measured on `%USERPROFILE%` and a Medium repo), it also cannot write the Medium database, data dir, or the user's files. Not measured but documented: UIPI stops Low processes from sending input to Medium windows, so it cannot click "Accept" in the UI.
- Does not prevent: reading the user's files and secrets (no-read-up is not the default for files), network access. It is an integrity boundary for approvals, not a confidentiality sandbox.
- Breaks: everything the agent writes outside the worktree. Measured: opencode dies on its first log write. It works when its XDG folders point to a Forja-owned Low folder, which means a separate opencode state and a separate login for Forja's agent (done with `opencode auth login` under the same environment, an official mechanism, no token copy). The worktree must be labeled Low; its Git admin folder (`<repo>/.git/worktrees/<id>`) too if the agent should run `git add`; `.git/objects` stays Medium, so commits by the agent fail (Forja commits the result itself). Each tool cache the agent uses (npm cache, cargo, pip, temp) needs a Low location; unknown tools fail with "permission denied".
- Complexity: medium. `std::process::Command` cannot take a token, so the spawn needs `CreateProcessAsUserW` with inherited stdio pipes (around 200 lines of unsafe code), plus labeling folders (`SetNamedSecurityInfo` with `LABEL_SECURITY_INFORMATION`), plus a Low agent home per user. No new crate (`windows-sys` features only).
- Windows: Vista or later. Non-technical users: one extra "connect your AI account" step; occasional tool failures that need clear messages.
- Testability: good. The fake agent can try the pipe, the token and the DB and assert denial; same probe matrix in CI.

**(a2) AppContainer / (a3) LPAC.** Strongest isolation (pipe, token, memory all denied), but the container cannot read the user profile, `C:\Program Files\nodejs` or opencode's own install without ACL grants on the user's folders, and `CreateAppContainerProfile` writes per-user profile state. Measured: opencode and node do not start. Making it work means granting the container SID on the worktree, the repo's `.git`, opencode, Node and every tool, i.e. editing ACLs of the user's files on each run. Windows 8+ (LPAC 10 1703+). Too much breakage and invasive ACL editing for now.

**Restricted tokens** (`CreateRestrictedToken`): restricting SIDs without the user SID break access to the profile exactly like AppContainer (profile ACLs name the user SID); deny-only SIDs cannot add a marker the pipe could deny. Not pursued.

### (b) Per-session secret held only in the desktop's memory

- Prevents: reading a secret from disk.
- Does not prevent (measured): a Medium agent reads the desktop's memory with `ReadProcessMemory` and gets `CREATE_THREAD|VM_WRITE` on it without any privilege; the default process DACL grants the owner full access, and SeDebugPrivilege is not needed for the user's own processes. It can also drive the UI with synthetic input (same integrity, no UIPI barrier) or edit the database.
- Extra problem: the daemon outlives the UI; a new UI instance has no way to prove it is "the" UI to a running daemon without another secret, which would then have to live somewhere the agent can read (DPAPI is decryptable by the same user).
- Complexity: medium (handshake, re-pairing after UI restart). Value alone: near zero. Under (a1) it is redundant: a Low agent already cannot reach the pipe or the token.

### (c) Identify the pipe client and refuse agent processes

`GetNamedPipeClientProcessId` (kernel-recorded, not spoofable by the client; Vista+), then `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)` and `IsProcessInJob(process, <each live agent job>)` (XP+, nested jobs Win8+). It must test the daemon's own job handles, never "any job": unrelated jobs are normal (measured). Image path or parent checks add nothing: the agent can copy any binary, and WMI/scheduler children have unrelated parents.

- Prevents (measured): the agent and all its descendants, which `spawn_in_job` guarantees are in the job (created suspended, assigned, then resumed; no breakaway flag), from opening an authenticated IPC session. That is the realistic path: a model running `type ipc-token` and a script, or Forja's own CLI.
- Does not prevent (measured): escaping the job through WMI or Task Scheduler, or injecting into any non-job process of the user; nor (not measured, same rights) killing the daemon and editing the database. Processes escaped this way also survive the run.
- Complexity: small. `interprocess` 2.4.11 already exposes `client_process_id()` on its Windows pipe stream (`local_socket::tokio::Stream::NamedPipe`); the daemon already owns the job handles; `IsProcessInJob` is in `Win32_System_JobObjects`, already enabled. No new dependency, about 60 lines.
- Windows: Vista+ (pipe PID), Win8+ for nested jobs (already required). Non-technical users: no visible effect. Testability: good (fake agent).

### (d) Combinations

- (c) + (b): (b) adds nothing (memory readable).
- (c) + (a1): (a1) carries the security; (c) remains a cheap second check and a clear journal event.
- (c) now, (a1) next: (c) closes the naive path at almost no cost; (a1) is the first option that actually makes the statement "agents cannot approve their own work" true against a deliberate agent, and needs its own issue because of the opencode login and tool-cache work.

## Decision (recommended)

**Option (d): (c) in v0.0.6 (FOR-42), then (a1) Low integrity as its own issue before agents run on untrusted input.** Record in docs/SECURITY.md that after (c) an agent that deliberately escapes the job (WMI, Task Scheduler, injection, direct database edits) can still approve its own work, until (a1).

Rationale: (c) is small, deterministic, invisible to non-technical users and testable, and it stops the only path that needs no Windows knowledge. Only an integrity boundary such as (a1) stops a determined agent, and it is the cheapest real boundary measured (AppContainer breaks opencode and Node outright). (b) is rejected.

### Minimal plan for (c)

1. `forja-protocol/src/server.rs`: `IncomingConnection::client_process_id() -> io::Result<u32>` through `Stream::NamedPipe(pipe) => pipe.client_process_id()`.
2. `forja-daemon/src/job.rs`: `Job::contains(pid) -> io::Result<bool>` (`OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)` + `IsProcessInJob(process, self.handle)`).
3. Supervisor: `is_agent_process(pid)` over the live run jobs. Fail closed: if the PID cannot be read or opened, refuse.
4. `ipc.rs` `serve`: check before `authenticate`; an agent connection is closed without a reply and journaled once (`ipc_refused`, pid, no token). The whole connection is refused, not single commands: agents have no legitimate IPC use, so no command list to maintain.
5. docs/SECURITY.md: new paragraph with what it stops and the measured bypasses.

Tests:

- `job.rs` unit test: a child and a grandchild are `contains == true`; the test process itself is `false` even when the runner already put it in a job (CI).
- `lifecycle.rs`: a fake agent mode that reads the token from the data dir and sends `AcceptWorkItem` for its own item: the connection is refused, the item stays in `review`, the journal has `ipc_refused`; the test client outside the job still accepts it afterwards.
- `server.rs`: `client_process_id()` returns the connecting process id.

### Outline for (a1), for its own issue

Spawn the agent with a Low token (`CreateProcessAsUserW`, stdio pipes, suspended, job assignment as today); Medium `NR`/`NW` label on the token file and on the pipe's security descriptor (`S:(ML;;NWNR;;;ME)`, which also closes the read-only open measured above); worktree labeled Low; opencode XDG folders and `TEMP`, `npm_config_cache` in a Forja-owned Low folder; a UI step to log opencode into that folder. Must be validated with a real prompt and tool calls, which this ADR did not do.

## Open questions for the human

1. Is (c) enough to call the v0.0.6 item done, given it is bypassable by a deliberate agent (documented), with (a1) scheduled later? Or must v0.0.6 include (a1)?
2. For (a1): accept a separate opencode login for Forja's agents (no access to the user's normal opencode sessions and config)?
3. For (a1): accept that the agent cannot write outside its worktree and Forja's agent folder (no global installs, no user caches), and cannot commit itself?

## Limitations

- One machine, one Windows build, one opencode version; no prompt was sent at Low integrity, so tool execution and auth under (a1) are untested.
- The database-edit and daemon-kill paths were reasoned from the measured rights (same user, Medium), not exercised against a real daemon.
- UIPI behavior and WMI/Task Scheduler from an AppContainer were not measured.
- The probe is not product code and has no automated test.

## References

- GetNamedPipeClientProcessId: https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-getnamedpipeclientprocessid
- IsProcessInJob: https://learn.microsoft.com/en-us/windows/win32/api/jobapi/nf-jobapi-isprocessinjob
- Nested jobs: https://learn.microsoft.com/en-us/windows/win32/procthread/nested-jobs
- OpenProcess and SeDebugPrivilege: https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-openprocess ; process access rights: https://learn.microsoft.com/en-us/windows/win32/procthread/process-security-and-access-rights
- Mandatory Integrity Control: https://learn.microsoft.com/en-us/windows/win32/secauthz/mandatory-integrity-control ; label policies (`NO_WRITE_UP`, `NO_READ_UP`): https://learn.microsoft.com/en-us/windows/win32/api/winnt/ns-winnt-system_mandatory_label_ace
- Low integrity processes (sample with `CreateProcessAsUser`): https://learn.microsoft.com/en-us/previous-versions/dotnet/articles/bb625960(v=msdn.10)
- AppContainer isolation: https://learn.microsoft.com/en-us/windows/win32/secauthz/appcontainer-isolation ; CreateAppContainerProfile: https://learn.microsoft.com/en-us/windows/win32/api/userenv/nf-userenv-createappcontainerprofile
- interprocess 2.4.11 `client_process_id`: `src/os/windows/named_pipe/tokio/stream/impl.rs` in the crate source.
