# Roadmap

- v0.0.1 Genesis: workspace, daemon, IPC, SQLite, Tauri, diagnostics, tests and Windows installer.
- v0.0.2 Heartbeat: fake agent, supervisor, Job Objects, bounded streaming, cancellation and recovery.
- v0.0.3 Workshop: projects, Git CLI, one worktree per execution and cleanup.
- v0.0.4 Intelligence: first real runtime, OpenCode over ACP v1 (validated, see docs/INTELLIGENCE_VALIDATION.md), with permission modes and a prompt and permission UI; other runtimes remain to be evaluated.
- v0.0.5 First Employee: first Full Stack Role Pack, assignment, permissions, basic memory and human review of results (validated, see docs/FIRST_EMPLOYEE_VALIDATION.md; waiting for acceptance).
- v0.0.6 Foundation: independent code review, agents cannot approve their own work (against a naive agent; a stronger boundary is FOR-51), an evidence gate (Forja runs the checks and shows the diff), backup before migrations and retention, CI, a new interface aimed at non-technical people, English and Brazilian Portuguese (validated, see docs/FOUNDATION_VALIDATION.md; waiting for acceptance, including the owner walk-through). See docs/reviews/.
- v0.1.0 Self-Build: a real task of Forja itself → validation → PR → human approval.

Later scope is indicative; do not create every role or integration before proving the minimal cycle. Codex and Claude Code arrive incrementally, without blocking the first flow. No remote backend, mandatory Docker, marketplace, vectors or virtual office in Genesis.

Genesis acceptance: daemon and desktop communicate; state persists; reconnection works; real diagnostics and benchmark method; installer run on Windows; tests and limitations documented. No real LLM implementation.
