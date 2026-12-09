# Performance

Initial budgets, not measured results. Reference: Windows with 12–24 GB RAM; record hardware, OS, release build, method, version and scenario.

| Metric | Initial target |
|---|---|
| Idle daemon | ≤30 MB |
| Idle Forja including its WebView processes | ≤250 MB |
| Idle CPU | close to zero |
| Cold start to usable window | p95 <2 s |
| Daemon connection | p95 <500 ms |
| First-event overhead (Heartbeat) | p95 <150 ms |
| Hard cancel of the process tree (Heartbeat) | target ≤2 s; zero descendants |
| Duplicate jobs | zero |

Measure the whole process tree, prefer private working set/commit with an explicit method and record working set separately. Repeat cold start (20 rounds if feasible), report the sample and p50/p95. Keep debug apart from release. Measure agent/build/QA peaks once they exist; do not promise limits without measurement. Without data, report "unknown".

Bounded queues and payloads, paginated replay, logs with retention, no aggressive polling; suspend visual collection when the window is closed. Idle employees have no subprocess. Future scheduler with an adaptive budget, RAM reserve and one job by default. Docker/WSL not required. Dependency caching only when safe and measured. Investigate regressions without blocking indefinitely on experimental targets.
