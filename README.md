# Forja

**The autonomous software factory. Built to build.**

[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue)](LICENSE)
[![Release](https://img.shields.io/github/v/release/AndersonAdelino/forja?include_prereleases)](https://github.com/AndersonAdelino/forja/releases)
![Platform: Windows](https://img.shields.io/badge/platform-Windows-0078D4)

Forja is a local-first desktop app for software engineering. A small background daemon supervises agents on your machine, keeps their output and history, and stops them cleanly when asked. Its first customer is Forja itself.

> **Early development (v0.0.6 Foundation).** You hire a Full Stack employee for a project, give it a task, answer its requests, and review what it did, with the checks Forja ran, before approving. It is a first step, not a finished product: read the limits below.

![A finished task waiting for review](docs/assets/home-review.png)

| Answer a request | Read the changes | Approve |
|---|---|---|
| ![Permission request](docs/assets/home-permission.png) | ![Checks and diff](docs/assets/review.png) | ![Approved task](docs/assets/approved.png) |

## What works today

| Capability | Detail |
|---|---|
| First-run setup | Checks Git and OpenCode, can open OpenCode's login window, and can prepare a folder with Git after asking |
| Projects and checks | Register a local project and up to 6 check commands (arguments only, no shell); Forja suggests some, you confirm |
| Employees and memory | Role Full Stack, per project, with notes written only by you and sent with every task |
| Tasks | Start `supervised` (default) or `auto_edits`, watch live, stop. One run at a time |
| Permissions | Requests wait for you (Allow once or Deny) and are denied after 120 s |
| Evidence | A secret scan and your checks run on a clean copy of the result, next to the changed files and the diff. Approve waits for them |
| Review | Approve or ask for another version. The work stays on the local branch `forja/run-<id>`; nothing is merged or pushed |
| Agent | OpenCode over ACP (tested with 1.19.6), model `opencode-go/deepseek-v4.1-flash` by default, in a fresh git worktree |
| Languages | English and Brazilian Portuguese |
| Local and private | Authenticated named pipe with a per-user ACL, no network port. Agent processes are refused on it. Forja never reads OpenCode's credentials |
| Data safety | Backup before a database upgrade, log and journal retention, result branches deleted only when you ask |

## Limits

Details in [docs/FOUNDATION_VALIDATION.md](docs/FOUNDATION_VALIDATION.md) and [docs/SECURITY.md](docs/SECURITY.md).

- **A worktree is not a sandbox.** The agent and your checks run as your user. OpenCode edits inside its worktree, and by default runs commands, without asking.
- A deliberate agent can still get around the IPC check (WMI, Task Scheduler) until FOR-51. Do not give it untrusted prompts or repositories.
- OpenCode 2 support was not tested logged in.
- Cold start misses its 2 s budget, and a task waiting for review keeps part of a CPU core busy with its animation.
- Accessibility is checked with axe-core only; no manual screen reader pass.
- Going back to v0.0.5 means restoring the backup taken at upgrade ([steps](docs/FOUNDATION_VALIDATION.md#upgrade-from-v005-and-rollback)).
- Files ignored by `.gitignore` are not kept. Cancelling does not undo anything.
- Windows only. Forja does not manage your OpenCode keys or quota.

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
| v0.0.5 First Employee | First role with permissions and basic memory (done) |
| v0.0.6 Foundation | Evidence gate, backups, new interface in two languages (this release) |
| v0.1.0 Self-Build | Forja completes a real task on itself, with human approval |

Details in [docs/ROADMAP.md](docs/ROADMAP.md).

## Documentation

[Vision](docs/VISION.md) · [Principles](docs/PRINCIPLES.md) · [Architecture](docs/ARCHITECTURE.md) · [Operating model](docs/OPERATING_MODEL.md) · [Performance](docs/PERFORMANCE.md) · [Security](docs/SECURITY.md) · [Technical decision](docs/adr/0001-technical-foundation.md)

Historical records are in Portuguese: Genesis [benchmark](docs/GENESIS_BENCHMARK.md), [installer](docs/GENESIS_INSTALLER.md), [validation](docs/GENESIS_VALIDATION.md) and `docs/research/`.

## Contributing

Issues and discussion are welcome. Agents and humans follow [AGENTS.md](AGENTS.md): small commits, tests with evidence, and no merge or release without human approval.

## License

Copyright 2026 Zenithon LTDA. Licensed under the [Apache License 2.0](LICENSE). Third-party notices: [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md).
