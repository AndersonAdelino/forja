# Heartbeat v0.0.2 validation (FOR-18)

Machine: Windows 11 Home build 26300, WebView2 158.0.4370.61, Rust 1.100.1. Single machine; results are observations, not guarantees.

## Suite

| Check | Result |
|---|---|
| `cargo clippy --workspace --all-targets -- -D warnings` | exit 0 |
| `cargo test --workspace` | exit 0 (daemon lifecycle: 7 passed, 1 ignored benchmark) |
| `pnpm build`, `scripts/check-security.ps1` | exit 0 (at ed55e3b) |
| `scripts/smoke-installer.ps1` on `Forja_0.0.2_x64-setup.exe` | passed; installs `forja.exe`, `forjad.exe`, `fake-agent.exe`; data preserved on uninstall |
| `node scripts/smoke-runs.mjs --axe ...` on release `forja.exe` | passed twice; axe-core: 0 violations |

Installer: 3,012,042 bytes, SHA-256 `710642ad2a338e40dcd19278930856f23d5ab30acbe96bf4d4e6586307d339b6`, unsigned.

## Release benchmark

Command: `cargo test --release -p forja-daemon --test lifecycle heartbeat_benchmark -- --ignored --nocapture`

| Metric | Budget | Measured |
|---|---|---|
| First output event (StartRun sent to first chunk readable, 1 ms polling, includes agent process start) | p95 <150 ms | 50 samples: p50 117 ms, **p95 136 ms**, max 289 ms |
| Hard cancel of a 4-process tree, zero descendants checked via `tasklist` | ≤2 s | 20 samples: p50 5.7 ms, p95 11.6 ms, max 11.7 ms; zero survivors |
| Duplicate jobs (4 concurrent StartRun on separate connections, 20 rounds) | zero | zero (exactly one winner each round) |
| Daemon private bytes with an active 4-process run | ≤30 MB | max 2.17 MB (20 samples) |

Limitations: p95 136 ms is close to the 150 ms budget and the max exceeded it once; machine was not guaranteed idle. The daemon figure excludes the desktop WebView tree (idle total measured in Genesis only; cold start was not re-measured). Journal has no retention.

## Upgrade from v0.0.1 (identifier and publisher changed)

Tested by installing v0.0.1 into a temp directory, then running the v0.0.2 installer silently.

- v0.0.2 does **not** replace the v0.0.1 installation: it records its own registry key (`Zenithon LTDA`) and installs separately, so both can coexist until v0.0.1 is uninstalled by hand.
- Data folder moved from `%LOCALAPPDATA%\com.groupia.forja` to `com.zenithon.forja`: v0.0.1 history is not migrated. Nothing was deleted; the old folder stays on disk.
- Impact: only users of the private-test v0.0.1 prerelease. Not handled in code (YAGNI).

## Rollback

Uninstall v0.0.2 (`uninstall.exe`, data preserved) and reinstall v0.0.1 from its release. v0.0.2 schema v2 is not read by v0.0.1 only if its data folder is shared; the folders differ, so no conflict.

## Known gaps

Daemon death between suspended agent spawn and job assignment could leave one suspended `fake-agent` (untested). UI polling pause with a minimized window untested.
