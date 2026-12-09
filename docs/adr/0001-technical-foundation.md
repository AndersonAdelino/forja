# ADR 0001: Technical foundation

Date: 2026-12-01. Status: Genesis implementation baseline; marked hypotheses require a proof of concept.

Context: local-first Windows desktop, 12–24 GB RAM, minimize time and overhead, first customer is Forja itself.

Choices: Rust + Tokio; Tauri 2 + React/TS; separate user-mode daemon; SQLite WAL with bundled rusqlite; transactional state + journal; local IPC (interprocess as candidate); Git CLI and worktrees for the future; Job Objects for the future supervisor. No mandatory external services.

Deferred alternatives: Electron (reconsider if WebView/IPC prove unworkable); SQLx/pool, PostgreSQL, Redis, microservices, full event sourcing, universal PTY, ACP v2, vector database. Hybrid adapter instead of ACP only. Do not copy Roy without a license.

Criteria: compile and package on Windows, close/reopen the UI and reconnect, persist events, deterministic tests, measured performance. Interprocess, framing, ACL, TS generation, limits and concurrency depend on proofs of concept. Document deviations with evidence.

References: docs/research/001-reference-architecture.md and 002-runtime-desktop-core.md; https://v2.tauri.app/concept/architecture/ ; https://sqlite.org/wal.html ; https://docs.rs/interprocess/latest/interprocess/ ; https://learn.microsoft.com/en-us/windows/win32/procthread/job-objects .
