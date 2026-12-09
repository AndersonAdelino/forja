# First Employee v0.0.5 validation (FOR-39)

Machine: Windows 11 Home build 26300, WebView2 158.0.4370.61, opencode 1.19.6. Single machine, **not idle**. Observations, not guarantees.

## What the version adds

An employee (role Full Stack) belongs to a project. It keeps curated memory notes written by the human, receives tasks, and runs them with OpenCode in an isolated worktree. The result stays on the local branch `forja/run-<id>`; the task waits in `review` until the human accepts or rejects it. FOR-39 adds the screen for all of it and `DeleteWorkItem`, which deletes only the task record (runs, journal and branches stay) and is refused while the task runs.

## Suite

`CARGO_TARGET_DIR=C:/forja/target` for every command.

| Check | Result |
|---|---|
| `cargo fmt --all --check` | exit 0 |
| `cargo clippy --workspace --all-targets -- -D warnings` | exit 0 |
| `cargo test --workspace` (debug) | exit 0: 49 + 55 + 1 + 29 + 5 + 13 passed, benchmarks ignored. This is a passing run; other runs of the same code failed, see "Flaky lifecycle tests" |
| `pnpm --dir apps/desktop build` (`tsc --noEmit` and Vite) | exit 0 |
| `node scripts/smoke-runs.mjs --axe <axe-core 4.10.2>` on release `forja.exe`, fake ACP server | passed: everything from v0.0.4, then hire, credential-looking note refused in plain words, note added, task created and started, running task has no delete, permission **Deny**, review with run state, "No changes" and description, **Accept**, remove refused while it has tasks, task and note deleted, employee removed, daemon stays stopped, reconnect, run labels survive a reload. axe-core 0 violations with the team and permission panels on screen, in review, with a confirmation open and at the end |
| `scripts/smoke-installer.ps1 -InstallerPath ...Forja_0.0.5_x64-setup.exe` | passed (daemon survives UI close, one startup, data kept on uninstall) |
| `scripts/check-security.ps1` | cargo-deny: advisories, bans, licenses, sources ok. `pnpm audit`: no known vulnerabilities. gitleaks: 89 commits and the working tree, no leaks |

Installer: `Forja_0.0.5_x64-setup.exe`, 3,368,181 bytes, SHA-256 `6252ad6b19d8061ddba84620dcb5b4fcd38a0fa37d52d745c7cc1bae4dc0ec84`, unsigned. Built with `pnpm --dir apps/desktop tauri build`. The build is not reproducible bit for bit: this hash identifies that file only.

## Real end-to-end (real opencode, through UI, Tauri and daemon)

Release `forja.exe` driven over WebView2's debugging port, empty temp data directory, throwaway git project with one commit. Model `opencode-go/deepseek-v4.1-flash`, mode supervised. Steps: add project, hire "Ada", add the note `End every file you create with the line: # forja`, create a task, **Start task**, review, decide. The tasks never mention `# forja`.

| Task | Decision | Start reply | First event | Total | Branch contents |
|---|---|---|---|---|---|
| `hello.py` prints hi | Accept | 0.66 s | 17.5 s | 25.3 s | `print("hi")` then `# forja` |
| `notes.txt` with one line `ok` | Reject, then Discard | 0.63 s | 24.0 s | 31.7 s | `ok` then `# forja` |

An earlier pass of the same script on a build that differed only by one label gave first event 16.7 s and 19.7 s, total 23.2 s and 27.3 s, same file contents. In that pass the agent said that the note conflicted with "exactly one line" and followed the note.

No permission was requested in any of the four runs: opencode writes inside its cwd without asking (ADR 0002). Review showed the run state, the branch and the changed file. After accept, `forja/run-1` still existed and nothing was merged; after reject and discard, `forja/run-2` was gone. The project checkout and HEAD were untouched, `git worktree list` showed only the main checkout and the worktrees directory was empty. Cost: not measured. Forja never opened opencode's credential store.

## Release benchmark (debug kept apart; machine not idle)

`cargo test --release -p forja-daemon --test lifecycle employee_benchmark -- --ignored --nocapture` (and `intelligence_benchmark`). Fake agents, no LLM: daemon overhead only. 20 samples each.

| Metric | p50 | p95 |
|---|---|---|
| First event of a work item run (fake ACP, with worktree) | 485 ms | 532 ms |
| First output to run ended, nothing changed (remove worktree and branch) | 966 ms | 1019 ms |
| First output to run ended, one file preserved (commit to branch, remove worktree) | 1017 ms | 1120 ms |
| First event, fake runtime with worktree | 485 ms | 523 ms |
| First event, opencode runtime on fake ACP with worktree | 491 ms | 578 ms |

Daemon private bytes: 1.3 MB idle, 1.8 MB with an active ACP run (budget 30 MB).

Reading: ending a run takes about 1 s in a tiny repository, and keeping a result adds about 50 ms to that. The first-event figures are higher than the v0.0.4 record (p50 329 to 339 ms). The cause was **not investigated**: no side-by-side run of both versions was made. The 150 ms budget is not met for runs with a worktree, as before. Not measured: large repositories, WebView memory with the team screen.

## Upgrade from v0.0.4 and rollback

v0.0.4 installer from the GitHub release (SHA-256 matches the v0.0.4 record), temp install and data directories. A project and one run were created with v0.0.4.

- Upgrade over the running v0.0.4 daemon: exit 0, in place, uninstall entry 0.0.4 to 0.0.5, old daemon stopped by the installer, project and run kept, hiring worked (database migrated from schema 4 to 8).
- Rollback: uninstall 0.0.5 (data kept), install 0.0.4. **It does not open the migrated database.** The window shows Offline with `could not connect to forjad`, which does not name the cause; `forjad run` prints `database schema 8 is newer than supported schema 4`.
- Workaround verified: set `FORJA_DATA_DIR` to a new empty folder before starting Forja (v0.0.4 starts, with no projects), or to a copy of the data folder made **before** upgrading (the project is there). Forja does not make that copy for you. To keep it: close Forja, run `forjad.exe stop`, copy `%LOCALAPPDATA%\com.zenithon.forja`.

```powershell
$env:FORJA_DATA_DIR = "$env:LOCALAPPDATA\forja-rollback"
& "<install folder>\forja.exe"
```

## Flaky lifecycle tests (open, already present before FOR-39)

`cargo test --workspace` does **not** pass reliably on this machine. Several full runs of the `lifecycle` tests failed one to three tests, a different set each time:

- `agent <pid> survived` (the process check right after a run ended), in several ACP and permission tests;
- `cancel_ends_the_whole_tree_and_is_idempotent`, same kind of check;
- `run stuck in Running` after the 10 s wait, in `acp_failures_end_failed_with_a_reason_and_leak_nothing`.

Reproduced on the base commit `70186c1` (branch `employee/v0.0.5`, without FOR-39): 3 of 6 `lifecycle` runs failed with the same messages. FOR-39 adds no process handling. The cause was **not investigated**; Windows reusing a pid under parallel load is a guess, not a finding. No assertion was weakened. Next step: a separate issue that checks the process by handle instead of pid and runs the suite repeatedly. Until then "zero descendants" is not demonstrated by a green suite.

## Limitations and known gaps

- **An agent allowed to execute commands runs as the same user** and could read the IPC token and call the commands itself, including accepting its own task. The review is a human gate only as long as you do not allow such commands blindly.
- **A worktree is not a sandbox.** The agent can read or write anything your account can, and edits inside its worktree without asking.
- **Files ignored by `.gitignore` are lost** with the worktree.
- A task list shows the newest 50 tasks; there is no pagination. The employee list shows up to 100.
- Accept and reject only record a verdict. Merging the branch is done by hand with git.
- A task in review shows file names, not a diff.
- Deleting a task removes the link from the screen to its runs; the runs stay in the daemon, but the run list shows only the newest 10.
- No automatic database backup before a migration (see rollback).
- Only one role (Full Stack) and one active run at a time.
- Not done: Linux/macOS, installer signing, other runtimes, cost reporting, a screen reader pass by a person.

## FOR-40: flaky lifecycle tests

Found after the checks above. Two causes: `TerminateJobObject` is asynchronous, so a run could be recorded as finished while processes of its tree were still alive (product bug, fixed, with a regression test); and git-heavy requests crossed fixed 5 s and 10 s deadlines on slow windows (client timeouts and test waits raised to 30 s). The lifecycle suite then passed 20 of 20 consecutive runs on the fix branch, and `cargo test --workspace --exclude forja-desktop` passed on the merged branch.

The installer listed above was rebuilt after this fix. The installer smoke (`scripts/smoke-installer.ps1`) was repeated on the rebuilt installer and passed. The upgrade, rollback, UI smoke, real-agent and benchmark checks in this document were run on the build before it and were not repeated.

Not reproduced: an agent surviving a hard daemon kill. The cause of the slow windows on the test machine is unknown.
