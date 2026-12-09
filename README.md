# Forja

**The Autonomous Software Factory. Built to build.**

Forja is a local-first desktop software factory, dedicated exclusively to software engineering. Its first customer is Forja itself.

Free and open source under the [Apache License 2.0](LICENSE). Early development: not ready for real work.

## Status

- **Genesis (v0.0.1):** Windows foundation. Rust, independent daemon, Tauri 2, React/TypeScript, authenticated local IPC, SQLite and diagnostics.
- **Heartbeat (v0.0.2, in progress):** supervised test agent, process-tree containment, bounded output streaming, cancel and crash recovery.

No real AI agent runs yet.

## Development

Windows prerequisites: Rust MSVC (toolchain pinned in `rust-toolchain.toml`), Node.js and pnpm.

```powershell
cargo fmt --all --check
cargo check --workspace --all-targets
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

The desktop crate expects the sidecar binaries; build them first on a fresh clone:

```powershell
pnpm --dir apps/desktop build:sidecar
```

Security (dependencies, licenses and secrets; needs `cargo-deny`, `pnpm` and `gitleaks`):

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/check-security.ps1
```

Daemon in the foreground, controlled from another terminal:

```powershell
cargo run -p forja-daemon -- run
cargo run -p forja-daemon -- status
cargo run -p forja-daemon -- diagnostics
cargo run -p forja-daemon -- stop
```

Data lives in `%LOCALAPPDATA%\com.zenithon.forja`. `FORJA_DATA_DIR` selects an isolated directory for tests. IPC uses a named pipe with a per-user ACL and a random token in `ipc-token`; no TCP port is opened. The protocol is versioned and caps each frame at 64 KiB.

Desktop:

```powershell
pnpm --dir apps/desktop install --frozen-lockfile
pnpm --dir apps/desktop build
pnpm --dir apps/desktop tauri build --no-bundle
```

After a release build, `node scripts/smoke-runs.mjs` drives the real window (it opens and closes once).

## Documentation

- [Vision](docs/VISION.md)
- [Principles](docs/PRINCIPLES.md)
- [Architecture](docs/ARCHITECTURE.md)
- [Operating model](docs/OPERATING_MODEL.md)
- [Performance](docs/PERFORMANCE.md)
- [Security](docs/SECURITY.md)
- [Roadmap](docs/ROADMAP.md)
- [Initial technical decision](docs/adr/0001-technical-foundation.md)

Historical records, in Portuguese: [Genesis benchmark](docs/GENESIS_BENCHMARK.md), [installer](docs/GENESIS_INSTALLER.md), [validation](docs/GENESIS_VALIDATION.md) and the research notes in `docs/research/`.

## License

Copyright 2026 Zenithon LTDA. Licensed under the [Apache License 2.0](LICENSE).
