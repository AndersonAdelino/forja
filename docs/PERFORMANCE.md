# Performance

Reference: Windows with 12–24 GB RAM; record hardware, OS, release build, method, version and scenario. Status below is from the last release measurement (FOR-46, 2026-12-10, raw results in [FOUNDATION_VALIDATION.md](FOUNDATION_VALIDATION.md#performance)); "unknown" means not measured.

| Metric | Target | Last measured | Status |
|---|---|---|---|
| Idle daemon (private bytes) | ≤30 MB | 1.3 MiB (working set 7.7 MiB) | met |
| Idle Forja including its WebView processes (private bytes) | ≤250 MB | 242.2 MiB (desktop tree 240.9 + daemon 1.3; working set 375.9 MiB) | met, 8 MiB of margin |
| Idle CPU | close to zero | daemon 0.03%, desktop tree 0.65% | daemon met; desktop unclear (no number in the target, source not identified) |
| Cold start to usable window | p95 <2 s | p50 1875 ms, p95 2292 ms | **not met** |
| Daemon connection (spawn to first answered call) | p95 <500 ms | p50 47 ms, p95 112 ms | met |
| First event, fake runtime, no project (no worktree) | p95 <150 ms | p50 100 ms, p95 125 ms | met |
| First event with a worktree (small repository) | p95 <500 ms | fake p95 469 ms; opencode on fake ACP p95 476 ms; work item p95 494 ms | met, but the target was set in FOR-46 from these numbers: a regression guard, not an improvement |
| Agent handshake (ACP, over the fake runtime with the same worktree) | measured separately, no target | +6 ms p50, +7 ms p95 against the fake ACP server | real OpenCode: unknown |
| Ending a run (first output to run ended) | no target | nothing changed p95 867 ms; one file kept p95 969 ms | measured |
| Hard cancel of the process tree (Heartbeat) | ≤2 s; zero descendants | p95 10 ms; zero descendants | met |
| Duplicate jobs | zero | 0 in 20 rounds of 4 concurrent starts | met |

Why the first-event budget is split: almost all of the time with a project is `git worktree add` and the worktree cleanup, not the daemon. The original 150 ms was set in Heartbeat, before worktrees, and still holds for runs without a project. The agent handshake is reported apart because a real agent's startup (seconds for OpenCode) would hide the daemon's own cost.

Measure the whole process tree, prefer private working set/commit with an explicit method and record working set separately. Repeat cold start (20 rounds if feasible), report the sample and p50/p95. Keep debug apart from release. Record the machine's load before measuring; a loaded machine is a limitation, not an excuse to drop a sample. Measure agent/build/QA peaks once they exist; do not promise limits without measurement. Without data, report "unknown".

Bounded queues and payloads, paginated replay, logs with retention, no aggressive polling; suspend visual collection when the window is closed. Idle employees have no subprocess. Future scheduler with an adaptive budget, RAM reserve and one job by default. Docker/WSL not required. Dependency caching only when safe and measured. Investigate regressions without blocking indefinitely on experimental targets.
