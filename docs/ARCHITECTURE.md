# Arquitetura

Baseline Genesis: Tauri 2 + React/TypeScript, daemon Rust user-mode independente (forjad), Tokio, SQLite/WAL via rusqlite bundled, IPC local autenticado (interprocess candidato). UI descartável, não autoridade; daemon dono do estado. Named pipes no Windows, sockets locais no Unix futuramente. ACL do usuário, instância única, framing limitado/versionado, request IDs, replay por sequência; não abrir porta TCP. Daemon sobrevive ao fechamento da UI se houver trabalho ativo, encerra de forma controlada quando ocioso conforme política.

SQLite: thread dedicada, fila limitada, transações curtas, migrations, synchronous FULL inicialmente, busy timeout, estado atual + journal na mesma transação; backup por API SQLite. Não criar event sourcing integral. Dados em diretório de aplicação do usuário; sem segredos no DB.

Organização conceitual inicial: apps/desktop (Tauri), crates/forja-core, forja-daemon, forja-runtime, forja-protocol. Criar apenas crates que tenham código necessário agora. Runtime real, worktrees e supervisor completo entram depois de Genesis.

Futuro: interface interna de runtime neutra, ACP v1 quando suportado, adaptadores nativos quando vantajosos (OpenCode ACP primeiro, Codex App Server e Claude Code local conforme testes e termos oficiais). Git CLI; worktrees por run; Windows Job Objects com controle de árvore de processos; pipes por padrão e PTY somente quando necessário. Eventos normalizados, journal durável, leases com fencing, idempotência e reconciliação antes de retry. Não tratar worktree/Job Object como sandbox.

Referências: docs/research/; ADR 0001. Decisões experimentais devem ser registradas com dados.
