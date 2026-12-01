# ADR 0001 — Fundação técnica

Data: 2026-12-01. Status: baseline de implementação Genesis; hipóteses assinaladas exigem PoC.

Contexto: desktop local-first Windows, 12–24 GB RAM, minimizar tempo e overhead, primeiro cliente a própria Forja.

Escolhas: Rust + Tokio; Tauri 2 + React/TS; daemon separado user-mode; SQLite WAL/rusqlite bundled; estado transacional + journal; IPC local (interprocess candidato); Git CLI e worktrees para futuro; Job Objects para futuro supervisor. Sem serviços externos obrigatórios.

Alternativas adiadas: Electron (reconsiderar se WebView/IPC inviáveis); SQLx/pool, PostgreSQL, Redis, microsserviços, event sourcing integral, PTY universal, ACP v2, banco vetorial. Adapter híbrido em vez de ACP exclusivo. Não copiar Roy sem licença.

Critérios: compilar e empacotar no Windows, fechar/reabrir UI e reconectar, persistir eventos, testes determinísticos, medir performance. Interprocess, framing, ACL, geração TS, limites e concorrência dependem de PoCs. Documentar desvios com evidência.

Referências: docs/research/001-reference-architecture.md e 002-runtime-desktop-core.md; https://v2.tauri.app/concept/architecture/ ; https://sqlite.org/wal.html ; https://docs.rs/interprocess/latest/interprocess/ ; https://learn.microsoft.com/en-us/windows/win32/procthread/job-objects .
