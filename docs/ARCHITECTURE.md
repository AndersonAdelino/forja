# Architecture

Genesis baseline: Tauri 2 + React/TypeScript, independent user-mode Rust daemon (forjad), Tokio, SQLite/WAL through bundled rusqlite, authenticated local IPC (interprocess as candidate). The UI is disposable, not an authority; the daemon owns the state. Named pipes on Windows, local sockets on Unix later. Per-user ACL, single instance, bounded and versioned framing, request IDs, replay by sequence; no TCP port. The daemon survives the UI being closed if work is active, and shuts down in a controlled way when idle according to policy.

SQLite: dedicated thread, bounded queue, short transactions, migrations, synchronous FULL initially, busy timeout, current state + journal in the same transaction; backup through the SQLite API. No full event sourcing. Data in the user's application directory; no secrets in the database.

Initial conceptual layout: apps/desktop (Tauri), crates/forja-core, forja-daemon, forja-runtime, forja-protocol. Create only the crates whose code is needed now. Real runtime, worktrees and the full supervisor come after Genesis.

Future: a neutral internal runtime interface, ACP v1 where supported, native adapters where advantageous (OpenCode ACP first, Codex App Server and local Claude Code according to tests and official terms). Git CLI; one worktree per run; Windows Job Objects with process-tree control; pipes by default and PTY only when necessary. Normalized events, durable journal, leases with fencing, idempotency and reconciliation before retry. A worktree or Job Object must not be treated as a sandbox.

References: docs/research/; ADR 0001. Experimental decisions must be recorded with data.
