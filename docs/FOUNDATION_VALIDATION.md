# Foundation v0.0.6 validation

FOR-50 completes this document. FOR-46 adds the performance section.

## Performance

Measured 2026-12-10 (FOR-46) in **release** builds; no debug numbers are mixed in. Fake agents and a fake ACP server, no LLM: the figures are Forja's own overhead.

### Environment

| Item | Value |
|---|---|
| CPU | Intel Core i5-10210U @ 1.60 GHz, 8 logical processors |
| RAM | 21,288,177,664 bytes (19.8 GiB) |
| OS | Windows 11 Home Single Language 10.0.26300 build 26300 |
| WebView2 | 158.0.4370.61 |
| Rust | 1.100.1 (20ddd0171 2026-11-25) |
| Code | `e269126` (schema v11) on `foundation/for-46-runtime`; the only uncommitted change was the new `connection_benchmark` test, which does not touch the binaries |
| Binaries | `forja.exe` from `pnpm --dir apps/desktop tauri build --no-bundle`; `forjad.exe` and `fake-agent.exe` from `scripts/build-sidecar.ps1` |

**Machine load.** Not fully idle: other desktop sessions (Orca, Wispr Flow, an esbuild watcher) were open. `Win32_Processor.LoadPercentage` read 6, 17, 9, 19, 15% before the daemon benchmarks, 17, 16, 5, 10, 12% before the cold-start run and 28, 14, 13% right after it; 6.7 GB of RAM free. No build ran during any measurement: all builds finished before the first benchmark.

### Daemon benchmarks

Commands, run one after another:

```
cargo test --release -p forja-daemon --test lifecycle connection_benchmark -- --ignored --nocapture --test-threads=1
cargo test --release -p forja-daemon --test lifecycle heartbeat_benchmark -- --ignored --nocapture --test-threads=1
cargo test --release -p forja-daemon --test lifecycle intelligence_benchmark -- --ignored --nocapture --test-threads=1
cargo test --release -p forja-daemon --test lifecycle employee_benchmark -- --ignored --nocapture --test-threads=1
```

Raw output (nearest-rank percentiles):

```
daemon spawn to first answered call, 20 samples: p50 47.1289ms, p95 111.7993ms, max 462.5109ms
first connect + handshake + call, 20 samples: p50 24.0827ms, p95 34.9703ms, max 35.2019ms
first output event, 50 samples: p50 99.9549ms, p95 125.1726ms, max 261.3489ms
hard cancel of a 4-process tree, 20 samples: p50 7.2122ms, p95 10.1723ms, max 22.7052ms
daemon private bytes with an active run, max of 20: 2547712
duplicate jobs: 0 in 20 rounds of 4 concurrent starts
daemon private bytes, idle: 1388544
first event, fake runtime with worktree, 20 samples: p50 443.5534ms, p95 468.7096ms, max 474.8041ms
first event, opencode runtime (fake ACP) with worktree, 20 samples: p50 449.2039ms, p95 475.8294ms, max 479.3161ms
daemon private bytes with an active ACP run: 1990656
first event, work item (fake ACP) with worktree, 20 samples: p50 451.1273ms, p95 493.7548ms, max 526.4097ms
first output to run ended, nothing changed, 20 samples: p50 816.4981ms, p95 867.3418ms, max 867.4335ms
first output to run ended, one file preserved on a branch, 20 samples: p50 868.4315ms, p95 968.5444ms, max 969.2394ms
```

What each measures:

- **Daemon connection** (`connection_benchmark`, new): a fresh data directory and daemon per round. From spawning `forjad run` until a `Ping` over a new authenticated connection is answered, retrying every 1 ms; and that first successful connect + handshake + call on its own.
- **First event**: `StartRun` sent until the first output chunk is readable through `RunOutput` (1 ms polling). "No project" is the Heartbeat scenario `stream 1` in the daemon's own directory. "With worktree" uses the same small repository for the fake and the opencode runtimes, so only the runtime differs; the difference (+6 ms p50, +7 ms p95) is the ACP handshake against the fake server.
- **Ending a run**: from the first output until the run is `succeeded`, i.e. the daemon dropping or committing the result and removing the worktree.

### Cold start and idle memory

Command: `scripts/benchmark-genesis.ps1 -Iterations 20 -ForjaExe C:\forja\target\release\forja.exe -ForjadExe C:\forja\target\release\forjad.exe`. The script opens the app window 21 times (20 cold starts, then one window left idle for memory and CPU), each with a new data directory and a new daemon; WebView2 and OS caches stay warm between rounds. Method unchanged from [GENESIS_BENCHMARK.md](GENESIS_BENCHMARK.md#método): cold start is `Start-Process` until the native window title says `Online` (set after the first diagnostics render).

| Metric | Result |
|---|---|
| Cold start, 20 samples (ms) | 3024.36, 1993.8, 2260.42, 1874.75, 1808.62, 1849.9, 1980.99, 1961.64, 1919.96, 2291.56, 1883.78, 1872.06, 1831.25, 1905.15, 1859.74, 1840.89, 1876.7, 1838.46, 1837.15, 1866.1 |
| Cold start p50 / p95 / max | 1874.75 / 2291.56 / 3024.36 ms |
| Warm IPC (`forjad diagnostics` internal time) p50 / p95 | 1 / 1 ms |
| Daemon idle, private bytes / working set | 1.32 / 7.68 MiB |
| Desktop tree with WebView2 (8 processes), private bytes p50 / max | 240.48 / 240.91 MiB |
| Desktop tree working set p50 / max | 374.98 / 375.93 MiB |
| Idle total, private bytes (desktop max + daemon max) | 242.22 MiB |
| Idle CPU, daemon / desktop tree | 0.0259% / 0.6484% |

### Reading

- **Cold start is not met** (p95 2292 ms against 2 s). Three of 20 rounds were above 2 s; the first round (3024 ms) is the only fully cold one. The cause was not isolated, and the machine was not idle.
- **Daemon connection is met** with a wide margin. The 765 ms first call seen in the pre-0.1 review was not reproduced; its method was not recorded, so the two numbers are not comparable.
- **First event without a worktree is met** (p95 125 ms). With a worktree it is about 450 ms p50 for every runtime, slightly better than v0.0.5's 485 ms on a loaded machine; no side-by-side run was made.
- **Idle memory is met**, the desktop tree by 9 MiB only. The working set (376 MiB) is reported apart and is not compared to the budget.

Not measured: a real OpenCode handshake (seconds, outside the daemon), large repositories, WebView memory with the team screen open, memory with a run active in the UI.
