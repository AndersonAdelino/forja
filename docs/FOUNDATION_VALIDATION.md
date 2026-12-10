# Foundation v0.0.6 validation (FOR-50)

Machine: Windows 11 Home build 26300, WebView2 158.0.4370.61, opencode 1.19.6, Rust 1.100.1. Single machine, **not idle** (other sessions were building). Observations, not guarantees.

## What the version adds

Agents are refused on the IPC, so a naive agent cannot approve its own work (FOR-42). Forja runs the project's checks and a secret scan on a clean copy of the result and shows the diff (FOR-43). Backup before migrations, log and journal retention, explicit cleanup (FOR-44). First-run setup (FOR-47), a new interface in English and Brazilian Portuguese (FOR-48, FOR-49), runtime recorded per run (FOR-46), OpenCode 2 support (FOR-52).

## Suite

`CARGO_TARGET_DIR=C:/forja/target` for every command; real sidecars built with `scripts/build-sidecar.ps1`.

| Check | Result |
|---|---|
| `cargo fmt --all --check` | exit 0 |
| `cargo clippy --workspace --all-targets -- -D warnings` | exit 0 |
| `cargo test --workspace` (debug) | exit 0: 59 + 86 + 1 + 39 + 7 + 18 = 210 passed, 9 ignored (benchmarks). One full run on the final code; flakiness over repeated runs was not measured |
| `pnpm --dir apps/desktop build` (inside `tauri build`) | exit 0 |
| `node scripts/smoke-runs.mjs --axe <axe-core 4.10.3> --screenshot-dir <dir>` (release, fake ACP server) | 13 steps passed, 0 axe violations, no console errors. The new first step records every text of the Git and OpenCode items from the first paint: "checking" was shown and "install" never was. Screenshots of the checking state and Home were looked at |
| `scripts/check-security.ps1` | cargo-deny: advisories, bans, licenses, sources ok (warnings: duplicate crates; `serde` 1.0.229, `serde_core` and `serde_derive` are yanked). `pnpm audit`: no known vulnerabilities. gitleaks: history and working tree, no leaks |
| `scripts/smoke-installer.ps1` on the final installer | 3 of 3 passed |
| GitHub Actions CI (Windows) | success on `c997b1f`; see the branch for later commits |

Installer: `C:\forja-artifacts\Forja_0.0.6_x64-setup.exe`, 3,888,219 bytes, SHA-256 `3a9ad7c4af8ce469fccbd347b803ca75edfa0b419215a611f81d0122950ec7cd`, unsigned. Built with `pnpm --dir apps/desktop tauri build` from `65323da`. Not reproducible bit for bit: the hash identifies that file only.

### What was and was not repeated on this build

Two release blockers (animation CPU, "Install OpenCode" during the first-run check) were fixed after the first validation pass, so the installer was rebuilt.

- Repeated: fmt, clippy, `cargo test --workspace` (210 passed; the commits after that run touch only the frontend), `pnpm build`, UI smoke with axe, security checks, installer smoke, CPU of idle, waiting and working.
- **Not repeated** (measured on the earlier build `cc80542`, SHA-256 `7659a491...37f7`): the real opencode end-to-end, upgrade and rollback, cold start and memory, README screenshots.

### Found and fixed during validation

- **Uninstall left `forjad.exe` behind** (installer smoke failed 4 of 5 times). `forjad stop` returned after 0.14 s while the process lived 7.9 s more, waiting for the first-run OpenCode probes. The daemon now exits without waiting for blocking work, except a repository being created. Regression test `a_slow_setup_check_does_not_keep_a_stopped_daemon_alive` fails without the fix. One other smoke attempt timed out waiting for the window title `Online`; it did not repeat and its cause is unknown.
- **gitleaks failed** on two made-up keys that the fake ACP server prints to test redaction. `.gitleaks.toml` now allows exactly those two values in exactly that file. This changes the scanning policy: **the owner should confirm it**.
- **CI was red on `foundation/v0.0.6`**: `the_environment_is_cleaned` read only the last 3 KiB of `set`, and the long PATH of the runner pushed the checked variables out. Test setup fixed, assertions unchanged; the product binaries are not affected.

## Real end-to-end (real opencode, through the UI of the installed 0.0.6)

Temp install, data and WebView folders; throwaway git project with `check.js` and an `opencode.json` holding `{"permission":{"edit":"ask"}}` (without it OpenCode 1.19.6 edits its folder without asking, ADR 0002). Model `opencode-go/deepseek-v4.1-flash`, mode supervised. One run. Steps: add project (typed path), configure the check `node check.js`, hire "Ada", create the task (`hello.txt` with the line `hello from forja`), start, **Allow once**, review, diff, approve.

| Moment (seconds after "Start") | Value |
|---|---|
| Start answered | 1.4 |
| First event | 35.7 |
| Permission request on screen | 36.3 (allowed at 39.7 by the script) |
| Task in review | 61.3 |
| Checks finished, shown on Home | 63.9 |
| Approve click to stamp | 0.12 |

Evidence: "No password or key" and the project check passed; `hello.txt` listed as new; the diff showed `+hello from forja`. After approval `forja/run-1` held that file, HEAD and the checkout were untouched and only the main worktree remained. The agent also ran a shell command **without asking** (only `edit` was set to ask). Cost not measured. Forja never opened opencode's credential store.

## Upgrade from v0.0.5 and rollback

v0.0.5 installer from the GitHub release (SHA-256 `6252ad6b...0ec84`, matches the v0.0.5 record). Temp install and data folders. With v0.0.5: one project, one employee, one memory note, one accepted task with its run, one open task.

- Upgrade over the running v0.0.5 daemon: exit 0, in place, uninstall entry 0.0.5 to 0.0.6, old daemon stopped by the installer.
- First start of 0.0.6: schema 8 to 11, `backups/forja-v8-<ms>.db` (schema 8) created and logged in `forjad.log`; project, employee, note, both tasks and the run all present.
- Rollback: uninstall 0.0.6 (data kept), install 0.0.5. It refuses the database: `database schema 11 is newer than supported schema 8`, and leaves it untouched.
- Restore from the backup: verified, all the data above is back in 0.0.5.

Steps to roll back (anything done after the upgrade is **not** in the backup):

```powershell
$app  = "$env:LOCALAPPDATA\Forja"             # install folder
$data = "$env:LOCALAPPDATA\com.zenithon.forja"
# 1. Close Forja, then stop the service and uninstall 0.0.6 (keep the data).
& "$app\forjad.exe" stop
# 2. Install Forja_0.0.5_x64-setup.exe. Do not open it yet.
# 3. Put the new database aside (all three files) and restore the backup.
New-Item -ItemType Directory "$data\after-0.0.6"
Move-Item "$data\forja.db*" "$data\after-0.0.6"
Copy-Item (Get-ChildItem "$data\backups\forja-v8-*.db" | Sort-Object Name | Select-Object -Last 1) "$data\forja.db"
# 4. Open Forja.
```

The test used temp folders, not the default ones above. Result branches (`forja/run-<n>`) created by 0.0.6 stay in your projects; after a restore, run numbers start again from the backup, and a task whose number meets an existing branch fails to start with a generic error (seen in testing with a reset data folder). Start it again, or delete the old branch.

## CPU of the desktop tree on Home (release)

`forja.exe` plus its 6 WebView2 processes (`forjad` and its children excluded), `TotalProcessorTime` over 60 s, window visible and on top, fake agent (`working` is a run that never answers). Percent of **one core** (divide by 8 for the whole machine). Two rounds each; system load 3 to 100% across the sessions.

| Home | Before (`cc80542`) | After (this build) |
|---|---|---|
| Idle, no tasks | 2.8, 3.2 | 2.0, 3.2 |
| Task waiting for review | 50.0, 55.7 (68.0 in another round) | **2.8, 2.6** |
| Task being worked on | 71.2 | **10.2, 8.9** |

- Waiting now costs the same as idle: the character waves three times when it appears, then holds still.
- Working and testing: the large character swaps between two poses every 1.2 s; the small copies on the production line hold still. The target was under 10% of one core: met in one round, 0.2 points over in the other. The same screen with no motion at all cost 5.6% (measured on an intermediate build), so most of the rest is not animation.
- Intermediate builds, for the record: four poses every 280 ms cost 13 to 15%, two poses every 800 ms 10.5 to 11.1%.
- Minimized: the animation timer stops (checked: the pose did not change for 6 s). WebView2 still reports a minimized page as visible, so the window is asked. A window merely covered by another one is not detected here.

## Cold start and memory (build `cc80542`)

`scripts/benchmark-genesis.ps1 -Iterations 20`, load 37 to 80% before it, 51% after.

| Metric | Result |
|---|---|
| Cold start p50 / p95 / max | 2501 / 3659 / 5448 ms (**budget 2 s p95 not met**; FOR-46 measured 1875 / 2292 / 3024 on a quieter machine, before the new interface; no side-by-side run) |
| Desktop tree private bytes, 30 s after launch | 220.5 MiB, working set 368.4 MiB (budget 250 MiB private) |
| Daemon private bytes, max | 1.49 MiB |

The script reported 595.7 MiB for the desktop tree: 2 s after launch it counts the OpenCode processes that the daemon starts for the first-run check. Those are not the UI, but the machine does pay for them for a few seconds.

## Limitations and known gaps

- **Agents can still escape the IPC check** through WMI or Task Scheduler until FOR-51; an agent at your integrity level can also edit the database or drive the UI. A worktree is not a sandbox. See [SECURITY.md](SECURITY.md).
- **OpenCode 2 was not tested logged in.**
- **Native folder picker, "Connect account" and download buttons were not clicked** by any test.
- **No manual screen reader pass**; axe-core only.
- **Cold start budget not met.**
- A working or testing character costs a few percent of a core while it is on screen (table above).
- The minimized pause and the finite wave have no automated test; they were checked by hand-written scripts that are not in the repository.
- Uninstalling may still race with the daemon for a few milliseconds between `stop` returning and the process ending; not observed.
- The first event of a real run took 36 s; it was 17 to 24 s in the v0.0.5 record. One sample, cause not investigated.
- The installer is unsigned. Linux and macOS are untested.

## Owner walk-through

Preencha sozinho, sem ajuda. Use um projeto de teste, não um importante. Anote o tempo de cada passo e a nota **SEQ**: "Como foi este passo?" de 1 (muito difícil) a 7 (muito fácil).

| Feito | Passo | O que fazer | Tempo | SEQ (1 a 7) | Onde travou |
|---|---|---|---|---|---|
| [ ] | 1. Adicionar projeto | **Projetos**, botão **Escolher pasta…** | | | |
| [ ] | 2. Contratar | **Equipe**, digite um nome, **Contratar** | | | |
| [ ] | 3. Criar a tarefa | **Tarefas**, **Nova tarefa**, título e o que deve ser feito, **Criar tarefa** | | | |
| [ ] | 4. Começar | **Começar o trabalho** (deixe "Perguntar antes de cada ação") | | | |
| [ ] | 5. Permissão | Se aparecer um pedido: ler e escolher **Permitir desta vez** ou **Negar** (pode não aparecer) | | | |
| [ ] | 6. Revisar | **Revisar e decidir**, ver os testes e **Ver linha por linha** | | | |
| [ ] | 7. Aprovar | **Aprovar com meu selo** | | | |

### SUS (1 = discordo totalmente, 5 = concordo totalmente)

| # | Frase | Nota |
|---|---|---|
| 1 | Eu gostaria de usar a Forja com frequência. | |
| 2 | Achei a Forja complicada sem necessidade. | |
| 3 | Achei a Forja fácil de usar. | |
| 4 | Acho que precisaria de ajuda de um técnico para usar a Forja. | |
| 5 | As funções da Forja funcionam bem juntas. | |
| 6 | Achei que há muita coisa inconsistente na Forja. | |
| 7 | Imagino que a maioria das pessoas aprenderia a usar a Forja rápido. | |
| 8 | Achei a Forja muito atrapalhada de usar. | |
| 9 | Me senti confiante usando a Forja. | |
| 10 | Precisei aprender muita coisa antes de conseguir usar a Forja. | |

Pontuação: nas ímpares, nota menos 1; nas pares, 5 menos a nota; some tudo e multiplique por 2,5.

## Performance (FOR-46)

Measured before the new interface. The final build is measured in the sections above.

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
