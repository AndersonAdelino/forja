# Workshop v0.0.3 validation (FOR-26)

Machine: Windows 11 Home build 26300, WebView2 158.0.4370.61, Rust 1.100.1, git 2.54. Single machine, **not idle** during most measurements (CPU load 10-100% from unrelated processes, Defender and git scans). Observations, not guarantees.

## Suite

| Check | Result |
|---|---|
| `cargo fmt --all --check` | exit 0 |
| `cargo clippy --workspace --all-targets -- -D warnings` | exit 0 |
| `cargo test --workspace` (run repeatedly) | exit 0, 73 passed, 0 failed, 1 ignored benchmark per suite |
| `node scripts/smoke-runs.mjs --axe` on release `forja.exe` | passed: runs, cancel, failure, truncation, project added with branch and worktree shown, project removed after confirmation, daemon stays stopped, reconnect; axe-core 0 violations |
| `scripts/smoke-installer.ps1` on `Forja_0.0.3_x64-setup.exe` | passed |

Installer: 3,087,107 bytes, SHA-256 `ac561ff2bf1bf66dcfc7443bc0dcabaf10d4c029fed1567a348d1b71aa873b2b`, unsigned.

Open item: two worktree integration tests failed once during the first merge (`run stuck in Failed`) and did not reproduce in 10+ later full runs. Cause not confirmed; the wait helper now prints the run's reason if it recurs. Separately, a test helper that shelled out to `tasklist` hung under load; it now asks the OS directly (`OpenProcess`).

## Upgrade from v0.0.2

v0.0.2 installed silently, its daemon started, then the v0.0.3 installer run silently over it: same publisher and identifier, so it **upgrades in place** (same directory, one uninstall entry 0.0.2 to 0.0.3). The installer hook stopped the running v0.0.2 daemon; the v0.0.3 daemon opened the existing data directory (schema migration v2 to v4 is covered by unit tests with pre-populated databases). Uninstall removed binaries and the registry key and kept the data. Unlike v0.0.1 to v0.0.2, no side-by-side install and no data move.

## Release benchmark (not re-measured on an idle machine)

Commands: `cargo test --release -p forja-daemon --test lifecycle workshop_benchmark -- --ignored --nocapture` and `heartbeat_benchmark`.

| Metric | Result | Note |
|---|---|---|
| Start with worktree (300-file repo, 20 samples) | p50 1.34 s, p95 2.55 s | includes `git worktree add`; machine loaded; no budget set |
| Cancel plus worktree cleanup (20 samples) | p50 0.85 s, p95 2.26 s | worktree dir gone every time; zero entries left |
| Daemon private bytes with an active worktree run | 2.2 MB | |
| First output event, no project | p50 113-158 ms, p95 175-525 ms across 8 interleaved runs | **v0.0.2 measured side by side on the same machine in the same conditions: p50 113-158 ms, p95 178-307 ms. No regression detected.** The v0.0.2 budget of p95 <150 ms (met at 136 ms on a quiet machine) is not met under load by either version |
| Hard cancel, 4-process tree, zero survivors | p50 5.7-12 ms, p95 10-157 ms | spikes under load |
| Duplicate jobs | 0 in 20 rounds | |

Not measured: git cost on large repositories, antivirus impact, WebView memory with the new screen.

## Rollback

Uninstall v0.0.3 (data preserved) and install the v0.0.2 installer from its release. v0.0.3 migrates the database to schema v4; v0.0.2 does not understand it, so use a separate `FORJA_DATA_DIR` or accept losing run history if rolling back.

## Limitations and known gaps

- A run's branch `forja/run-<id>` is deleted with its worktree: agent commits are not preserved in v0.0.3.
- Project registration refuses any path that passes through a symlink or junction.
- A cleanup failure (locked file, missing git) is recorded on the run and retried at the next daemon start.
- `git` must be installed and on PATH for project runs.
- The slot lock is held while git creates the worktree (up to the 30 s git timeout).
