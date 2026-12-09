# Forja

**The autonomous software factory. Built to build.**

[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue)](LICENSE)
[![Release](https://img.shields.io/github/v/release/AndersonAdelino/forja?include_prereleases)](https://github.com/AndersonAdelino/forja/releases)
![Platform: Windows](https://img.shields.io/badge/platform-Windows-0078D4)

Forja is a local-first desktop app for software engineering. A small background daemon supervises agents on your machine, keeps their output and history, and stops them cleanly when asked. Its first customer is Forja itself.

> **Early development (v0.0.5 First Employee).** You can hire a Full Stack employee for a project, give it memory notes and tasks, and review what it did on a local branch before accepting it. It is a first step, not a finished product: see the limits below.

![Run screen](docs/assets/run-screen.png)

## What works today (v0.0.5 First Employee)

| Capability | Detail |
|---|---|
| Employees | Per project, role Full Stack. Curated memory notes (50 notes, 2 KiB each, 24 KiB in total) written only by you and sent with every task |
| Tasks and review | Create, start (`supervised` or `auto_edits`), watch live, then Accept or Reject with the evidence: run state, branch, changed files. Nothing is merged |
| Kept results | Changes are committed to the local branch `forja/run-<id>`; you can discard it |
| Real agent | OpenCode over ACP, model `opencode-go/deepseek-v4.1-flash` by default, in a fresh git worktree of a registered project. Needs `git` and a logged-in `opencode` on this machine |
| Prompt and live output | A prompt (up to 64 KiB) per run; messages, tool calls and errors stream into the run screen |
| Permissions | `supervised` (default: every request waits for you, Allow once or Deny, auto-denied after 120 s), `auto_edits`, `full_access` (explicit opt-in) |
| Cancel | Graceful (`session/cancel`), then the whole process tree is ended after 3 s |
| Supervised runs | One active run at a time; live output, hard cancel, crash recovery, test agent still available |
| Isolation | One git worktree per run, removed when the run ends and its result is recorded |
| Local and private | Authenticated named-pipe IPC with a per-user ACL; no network port. Forja never reads OpenCode's credentials |

Honest limits (details in [docs/FIRST_EMPLOYEE_VALIDATION.md](docs/FIRST_EMPLOYEE_VALIDATION.md) and [docs/SECURITY.md](docs/SECURITY.md)):

- A worktree is not a sandbox. OpenCode edits inside its worktree without asking, so permission requests are only a partial view of what it does.
- An agent you allow to execute commands runs as your user and could accept its own task.
- Going back to v0.0.4 needs another data folder (`FORJA_DATA_DIR`): the database was upgraded.
- Changes are committed to the local branch `forja/run-<id>` (never pushed, never merged) and the worktree is removed. Files ignored by `.gitignore` are not kept.
- ACP cannot rewind a session. Cancelling ends the run; it does not undo anything.
- Forja does not log you in to OpenCode or manage its keys or quota.

Earlier measurements (release build, see [Heartbeat validation](docs/HEARTBEAT_VALIDATION.md)): first event p95 136 ms on a quiet machine, cancel p95 12 ms, daemon under 3 MB with a run active.

## Install

Download `Forja_<version>_x64-setup.exe` from [Releases](https://github.com/AndersonAdelino/forja/releases). Windows 10/11, per-user install, no admin rights. The installer is **not code-signed yet**, so Windows SmartScreen may warn.

Uninstalling keeps your data in `%LOCALAPPDATA%\com.zenithon.forja`.

## Build from source

Prerequisites: Rust (MSVC, pinned in `rust-toolchain.toml`), Node.js and pnpm.

```powershell
pnpm --dir apps/desktop build:sidecar     # once on a fresh clone
pnpm --dir apps/desktop install --frozen-lockfile
pnpm --dir apps/desktop tauri build       # installer in target/release/bundle/nsis
```

Run the daemon on its own:

```powershell
cargo run -p forja-daemon -- run          # also: status, diagnostics, stop
```

## Test

```powershell
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/check-security.ps1   # cargo-deny, pnpm audit, gitleaks
```

After a release build, `node scripts/smoke-runs.mjs` drives the real window once.

## Roadmap

| Version | Goal |
|---|---|
| v0.0.1 Genesis | Daemon, IPC, SQLite, desktop shell, installer (done) |
| v0.0.2 Heartbeat | Supervised runs, cancel, recovery, run screen (done) |
| v0.0.3 Workshop | Projects, Git, one isolated worktree per run (done) |
| v0.0.4 Intelligence | First real agent runtime (OpenCode over ACP), permissions (done) |
| v0.0.5 First Employee | First role with permissions and basic memory (this release) |
| v0.1.0 Self-Build | Forja completes a real task on itself, with human approval |

Details in [docs/ROADMAP.md](docs/ROADMAP.md).

## Documentation

[Vision](docs/VISION.md) · [Principles](docs/PRINCIPLES.md) · [Architecture](docs/ARCHITECTURE.md) · [Operating model](docs/OPERATING_MODEL.md) · [Performance](docs/PERFORMANCE.md) · [Security](docs/SECURITY.md) · [Technical decision](docs/adr/0001-technical-foundation.md)

Historical records are in Portuguese: Genesis [benchmark](docs/GENESIS_BENCHMARK.md), [installer](docs/GENESIS_INSTALLER.md), [validation](docs/GENESIS_VALIDATION.md) and `docs/research/`.

## Contributing

Issues and discussion are welcome. Agents and humans follow [AGENTS.md](AGENTS.md): small commits, tests with evidence, and no merge or release without human approval.

## License

Copyright 2026 Zenithon LTDA. Licensed under the [Apache License 2.0](LICENSE). Third-party notices: [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md).
