# Forja

**The autonomous software factory. Built to build.**

[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue)](LICENSE)
[![Release](https://img.shields.io/github/v/release/AndersonAdelino/forja?include_prereleases)](https://github.com/AndersonAdelino/forja/releases)
![Platform: Windows](https://img.shields.io/badge/platform-Windows-0078D4)

Forja is a local-first desktop app for software engineering. A small background daemon supervises agents on your machine, keeps their output and history, and stops them cleanly when asked. Its first customer is Forja itself.

> **Early development.** No real AI agent runs yet. Today it supervises a deterministic test agent so the foundation can be proven before anything real depends on it.

![Run screen](docs/assets/run-screen.png)

## What works today (v0.0.2 Heartbeat)

| Capability | Detail |
|---|---|
| Supervised runs | One active run at a time; a second start is refused |
| Live output | Streamed to the UI, bounded, ordered, stored in SQLite |
| Hard cancel | Ends the whole process tree through a Windows Job Object |
| Crash recovery | A killed daemon leaves no stray agent; the orphan run is closed, never relaunched |
| Local and private | Authenticated named-pipe IPC with a per-user ACL; no network port |

Measured on a release build (see [validation](docs/HEARTBEAT_VALIDATION.md)): first event p95 136 ms, cancel p95 12 ms, zero duplicate jobs, daemon under 3 MB with a run active.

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
| v0.0.3 Workshop | Projects, Git, one isolated worktree per run |
| v0.0.4 Intelligence | First real agent runtime |
| v0.0.5 First Employee | First role with permissions and basic memory |
| v0.1.0 Self-Build | Forja completes a real task on itself, with human approval |

Details in [docs/ROADMAP.md](docs/ROADMAP.md).

## Documentation

[Vision](docs/VISION.md) · [Principles](docs/PRINCIPLES.md) · [Architecture](docs/ARCHITECTURE.md) · [Operating model](docs/OPERATING_MODEL.md) · [Performance](docs/PERFORMANCE.md) · [Security](docs/SECURITY.md) · [Technical decision](docs/adr/0001-technical-foundation.md)

Historical records are in Portuguese: Genesis [benchmark](docs/GENESIS_BENCHMARK.md), [installer](docs/GENESIS_INSTALLER.md), [validation](docs/GENESIS_VALIDATION.md) and `docs/research/`.

## Contributing

Issues and discussion are welcome. Agents and humans follow [AGENTS.md](AGENTS.md): small commits, tests with evidence, and no merge or release without human approval.

## License

Copyright 2026 Zenithon LTDA. Licensed under the [Apache License 2.0](LICENSE). Third-party notices: [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md).
