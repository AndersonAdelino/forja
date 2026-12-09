# Instructions for engineering agents

Read README, docs/PRINCIPLES.md, docs/ARCHITECTURE.md, docs/PERFORMANCE.md, docs/SECURITY.md and the current issue. Consult other documents on demand. Do not load full reports automatically.

- Work only within the scope of the issue and the current version (see docs/ROADMAP.md). Do not implement future features without authorization.
- Prefer deterministic code, minimal dependencies and small commits. Do not restructure out of aesthetic preference.
- Run the relevant tests; record commands, results and limitations. Do not invent evidence. Do not weaken assertions to make them pass.
- Preserve data, credentials and permissions. Do not read personal files, extract tokens, publish secrets or work around provider limits.
- Do not merge, deploy, publish, change security policies or expand privileges without human authorization.
- Keep changes reversible; use your own branch and a PR. Do not run destructive commands in the user's workspace.
- Windows comes first. Do not assume Linux/macOS compatibility without tests.
- Measure performance in release, kept separate from debug; do not declare targets met without measurements.
- Report blockers quickly, with evidence and a next step. Do not create endless review loops.
- Do not advance to the next version until the current one is accepted.
