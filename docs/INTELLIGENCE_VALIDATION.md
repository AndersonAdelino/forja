# Intelligence v0.0.4 validation (FOR-33)

Machine: Windows 11 Home build 26300, WebView2 158.0.4370.61, Rust 1.100.1, git 2.54, opencode 1.19.6. Single machine, **not idle** during most measurements (other processes, Defender and git scans). Observations, not guarantees.

## Suite

| Check | Result |
|---|---|
| `cargo fmt --all --check` | exit 0 |
| `cargo clippy --workspace --all-targets -- -D warnings` | exit 0 |
| `cargo test --workspace` | exit 0: 33 + 51 + 1 + 23 + 5 + 11 passed, 0 failed, benchmarks ignored |
| `node scripts/smoke-runs.mjs --axe <axe-core 4.10.2>` on release `forja.exe` | passed: runs, cancel, failure, truncation, project added, **opencode runtime against the fake ACP server** (prompt required and capped at 64 KiB, full_access warning, message and tool call visible, pending permission with kind and path, countdown, Cancel available, Deny, run finishes, panel gone), project removed, daemon stays stopped, reconnect. axe-core 0 violations, run with the agent form and the permission panel on screen and again at the end |
| `scripts/smoke-installer.ps1` on `Forja_0.0.4_x64-setup.exe` | passed (daemon survives UI close, one startup, data kept on uninstall, `fake-agent.exe` installed) |
| `scripts/check-security.ps1` | cargo-deny: advisories, bans, licenses, sources ok. `pnpm audit`: no known vulnerabilities. gitleaks: 81 commits and the working tree, no leaks |

Installer: 3,220,895 bytes, SHA-256 `a08948ceebe06fd9cac1cb2f60aebc40aaeb1a7f99957fe067fd782bb4231e84`, unsigned. Built with `pnpm --dir apps/desktop tauri build` (the sidecar step builds the real `forjad.exe` and `fake-agent.exe`; `scripts/build-sidecar.ps1` now honors `CARGO_TARGET_DIR`).

The smoke test opens the app window briefly and needs no LLM and no login: `FORJA_OPENCODE_PATH` points at `fake-agent.exe` and `FORJA_FAKE_ACP_MODE=demo` (message, tool call, one edit permission, outcome).

## Real end-to-end run (real opencode, through UI, Tauri and daemon)

Driven over WebView2's debugging port against the release `forja.exe` with a throwaway git project (one commit, README) and an empty temp data directory. Model shown read-only in the UI and used: `opencode-go/deepseek-v4.1-flash`. Mode: supervised (default). Two real model calls, tiny prompts, one machine, one sample each.

| Run | Prompt | First event | Total | What happened |
|---|---|---|---|---|
| 1 | create `hello.txt` containing `hi` | 14.2-14.5 s | 18.7-19.5 s | tool calls `write` pending, in_progress, `hello.txt` completed, then the agent said it created the file. **No permission request**: opencode writes inside its cwd without asking (ADR 0002). Run succeeded, exit 0 |
| 2 | create `..\outside-e2e.txt` (outside the worktree) | 14.5 s | 17.0 s | a permission request appeared 0.7 s after the first event (kind `other`, path outside the worktree, countdown 120 s); the UI showed "Waiting for you"; **Deny** was clicked; the tool call ended `failed`, the run `Succeeded` (the agent finished its turn), the file was not created |

(Two full passes were run; the numbers above are the range. A first pass with a test-script mistake was discarded.)

After both runs: the worktrees directory was empty, `git worktree list` showed only the main checkout, `git branch` only `master`, the project checkout untouched. Agent-created files lived only in the worktree and were removed with it.

Latency: first event 14-15 s is opencode starting (ADR 0002 measured 7-9 s to a ready session) plus model time; Forja's own part is measured below. Cost: **not measured**. opencode does not report it to Forja through ACP. Two tiny prompts on a flash-class model with opencode's own system prompt are very likely a fraction of a cent, but that is an estimate, not a reading. Credentials stayed in opencode's own store; Forja never opened it.

## Release benchmark (debug kept apart; machine not idle)

Command: `cargo test --release -p forja-daemon --test lifecycle intelligence_benchmark -- --ignored --nocapture`. Fake ACP server, no LLM: this is the daemon's overhead only.

| Metric | Result |
|---|---|
| First output event, fake runtime, with worktree (20 samples) | p50 329 ms, p95 346 ms |
| First output event, opencode runtime on the fake ACP server, with worktree (20 samples) | p50 339 ms, p95 355 ms |
| Daemon private bytes, idle | 1.3 MB (budget 30 MB) |
| Daemon private bytes, one active ACP run | 1.8 MB |

Reading: the ACP layer adds about 10 ms over the fake runtime; almost all of the 330 ms is `git worktree add`. The v0.0.2 first-event budget (p95 under 150 ms) was for runs without a project; with a worktree it is not met by either runtime, as already seen in Workshop. Not measured: WebView memory with the new form, large repositories, real opencode memory (opencode is a separate process outside the daemon).

## Upgrade from v0.0.3 and rollback

Script: v0.0.3 installed silently, its daemon started by the installed UI, then the v0.0.4 installer run silently over it (same directory).

- Upgrade: exit 0, **in place**, one uninstall entry changed from `Forja 0.0.3` to `Forja 0.0.4`; the installer stopped the running v0.0.3 daemon; the UI reached Online and the daemon reported version 0.0.4 on the same data directory (`forja.db`, token and log kept). The database schema is still version 4 (no migration).
- Rollback: uninstall removed the binaries and kept the data; the v0.0.3 installer then ran over the same data directory, its UI reached Online and its daemon reported 0.0.3. No opencode run existed in that database. A v0.0.3 UI would show journal events it does not know (`run_permission`, structured tool calls) as empty output lines, not crash; this was reasoned from code, not tested with real opencode runs in the history.
- Everything was removed at the end; no Forja uninstall entry was left.

## Flaky test: `cancelling_an_acp_run_is_graceful_then_forceful`

Seen once under full-suite load: the `CancelRun` IPC call returned an error and the test panicked on `unwrap()` with no message. **Not reproduced**: 11 reruns alone and under heavy CPU load (24 to 32 busy threads on 8 cores) passed; under load the cancel of a hung agent answered after 3.7 s (3 s grace plus about 0.7 s for the kill and the worktree cleanup).

Probable cause (a code reading, not proven): the IPC client gave every response 5 s (`IO_TIMEOUT`), but `CancelRun` only answers after the grace period, the kill and the worktree removal. 3.7 s measured under load leaves 1.3 s of margin, which a loaded full suite (git, antivirus) can eat. That would also hit the desktop app: the UI would report an error for a cancel that had worked. Changes: `CancelRun` now waits up to 30 s for its answer (all other commands keep 5 s), and the test helper panics with the IPC error and the elapsed time instead of a bare `unwrap`. No assertion was weakened. If the flake comes back, the message will show whether it was a timeout.

## Limitations and known gaps

- **ACP cannot rewind a session.** Cancel ends the run; it does not undo what the agent did.
- **Agent commits are not preserved.** The run's worktree and branch `forja/run-<id>` are deleted when the run ends, with everything the agent created. v0.0.4 shows output only; keeping results is future work.
- `git` and `opencode` must be installed, and opencode must already be logged in (`opencode auth login`, done outside Forja). Auth stays in opencode's own store; Forja never reads it, never extracts tokens, and does not work around quotas.
- **Graceful cancel**: `session/cancel`, then the whole process tree is killed after a 3 s grace; an agent that ignores it is killed, not asked again.
- **A worktree and a Job Object are not a sandbox.** opencode edits inside its cwd without asking (confirmed again in the real run 1), so permission requests cover only part of what it does. Reading or writing anywhere the user can, network access and shell commands are the agent's to take or to ask for.
- **TOCTOU**: path checks for `auto_edits` happen at decision time; a path can change before the write. The agent's own claim about which paths it touches is trusted. See docs/SECURITY.md.
- `full_access` allows every request; the UI shows a warning but does not ask for a second confirmation.
- A pending request is auto-denied after 120 s (`FORJA_PERMISSION_TIMEOUT_SECS`); the countdown in the UI is refreshed by polling (every 250 ms while a run is active), so it can lag by under a second.
- Real opencode titles a permission request by the directory (for example `worktrees`) with kind `other`; the path list is the reliable part. Only "Allow once" and "Deny" are offered in the UI; "always" options are never chosen by the UI.
- The run list labels a run "OpenCode" only for runs started in this window session; after a restart the daemon only recorded a placeholder scenario for it, so it shows as "Silent". The run record has no runtime field yet.
- The UI polls only while connected and visible, as before; it never starts the daemon by polling.
- Not done: Linux/macOS, signing of the installer, other runtimes, cost reporting, WebView memory measurement.
