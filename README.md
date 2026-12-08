# Forja

**The Autonomous Software Factory. Built to build.**

Forja é uma fábrica autônoma de software desktop, local-first, dedicada exclusivamente à engenharia de software. Seu primeiro cliente é a própria Forja.

Projeto privado em desenvolvimento; licença pública ainda não definida.

## Genesis — v0.0.1
Fundação Windows: Rust, daemon independente, Tauri 2, React/TypeScript, IPC local autenticado, SQLite e diagnósticos. Não executa agentes reais ainda.

## Desenvolvimento

Pré-requisitos Windows: Rust MSVC (toolchain fixada em `rust-toolchain.toml`), Node.js e pnpm.

```powershell
cargo fmt --all --check
cargo check --workspace --all-targets
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

Segurança (dependências, licenças e segredos; exige `cargo-deny`, `pnpm` e `gitleaks`):

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/check-security.ps1
```

Daemon em primeiro plano e controles em outro terminal:

```powershell
cargo run -p forja-daemon -- run
cargo run -p forja-daemon -- status
cargo run -p forja-daemon -- diagnostics
cargo run -p forja-daemon -- stop
```

Os dados ficam em `%LOCALAPPDATA%\com.groupia.forja`. `FORJA_DATA_DIR` permite usar um diretório isolado em testes. O IPC usa named pipe com ACL do usuário e token aleatório em `ipc-token`; não abre porta TCP. O protocolo é versionado e limita cada frame a 64 KiB.

Desktop:

```powershell
pnpm --dir apps/desktop install --frozen-lockfile
pnpm --dir apps/desktop build
pnpm --dir apps/desktop tauri build --no-bundle
```

## Documentação
- [Visão](docs/VISION.md)
- [Princípios](docs/PRINCIPLES.md)
- [Arquitetura](docs/ARCHITECTURE.md)
- [Modelo operacional](docs/OPERATING_MODEL.md)
- [Desempenho](docs/PERFORMANCE.md)
- [Benchmark Genesis medido](docs/GENESIS_BENCHMARK.md)
- [Instalador Genesis validado](docs/GENESIS_INSTALLER.md)
- [Validação Genesis](docs/GENESIS_VALIDATION.md)
- [Segurança](docs/SECURITY.md)
- [Roadmap](docs/ROADMAP.md)
- [Decisão técnica inicial](docs/adr/0001-technical-foundation.md)

[Planejamento Genesis no Linear](https://linear.app/groupia/project/forja-genesis-187cba877946).

