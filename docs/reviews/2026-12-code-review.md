# Code review: v0.0.4 and v0.0.5 (FOR-41)

Date: 2026-12-09. Base: `origin/foundation/v0.0.6` (391c06c). Scope: the code merged since tag `v0.0.3` (`git diff v0.0.3..HEAD -- crates apps/desktop/src apps/desktop/src-tauri`), written by sub-agents and merged without review (finding 1 of the pre-0.1 review).

## What was reviewed

Read end to end:

- `crates/forja-daemon/src`: `supervisor.rs`, `runtime.rs`, `acp.rs`, `job.rs`, `permissions.rs`, `git.rs`, `cleanup.rs`, `ipc.rs`, `output.rs`, `main.rs` (startup and shutdown order), `bin/fake_agent/acp.rs` (modes used by the tests).
- `crates/forja-core/src`: `storage.rs` (migrations v4 to v8), `runs.rs`, `work_items.rs`, `employees.rs`, `memory.rs`, `roles.rs`, `projects.rs`, `paths.rs` (`ensure_inside`, `validate_project_path`), `sanitize_log_message` in `lib.rs`.
- `crates/forja-protocol/src`: `types.rs`, `client.rs`.
- `apps/desktop/src-tauri/src/lib.rs` (commands) and the error path of `daemon.rs`.
- `apps/desktop/src`: `Runs.tsx`, `Team.tsx`, `RunResult.tsx` (logic only; the design is redone in FOR-48).

## Method

1. Followed each flow from the IPC command to the SQLite write or the git call: start, cancel, shutdown, natural end, launch failure, permission request and answer, result preservation, discard, startup recovery, work item lifecycle, memory notes.
2. For every suspicion, wrote a test that fails on the current code before changing it. Only suspicions confirmed this way are marked fixed.
3. One manual experiment (Git for Windows 2.x): a junction inside a run worktree pointing at an outside folder, then `git status` and `git worktree remove --force`. Git lists the target's files as untracked worktree content (so `git add -A` stores them, as SECURITY.md already says); `worktree remove` did not delete the target's files, and `std::fs::remove_dir_all`, which runs after it, does not follow junctions.
4. Checks: `cargo fmt --all --check`, `cargo clippy --workspace --exclude forja-desktop --all-targets -- -D warnings`, `cargo test --workspace --exclude forja-desktop`.

## Findings

| # | Severity | Where | Finding | Status |
|---|---|---|---|---|
| 1 | Medium | `crates/forja-daemon/src/permissions.rs:132` | `auto_edits` path proof bypass. `collect_paths` stopped walking `rawInput` once more than 64 paths were collected without marking the request unprovable; deduplication then shrank the list under the limit. 65 copies of an inside path in `locations` hid an outside path in `rawInput`, and the edit was allowed without asking. | Fixed, e49ea07 |
| 2 | Medium | `crates/forja-daemon/src/acp.rs:259` | Hang policy hole. Idle, step and overall limits are checked only between messages. A driver blocked writing a prompt to an agent that stopped reading stdin (a 64 KiB prompt of quotes is a 128 KiB JSON line, more than the pipe holds) never reached a check: the run stayed `running` and held the only run slot until a human cancelled it. The waiter now kills the tree when the driver is still busy one grace period after the overall limit. | Fixed, 613eab2 |
| 3 | Low | `crates/forja-daemon/src/permissions.rs:203` | `auto_edits` allowed edits of the worktree's `.git` file (it is inside the worktree). Rewritten, it points the git commands the agent runs later at the user's checkout. Now asks; checked after resolution, so an 8.3 alias of `.git` is caught. SECURITY.md updated. | Fixed, 9a9ae7b |
| 4 | Low | `crates/forja-daemon/src/output.rs:262` | Redaction dropped the longer of two overlapping masks. `password=sk-<20 chars>+rest` masked only up to `+`; the rest of the secret reached the journal and passed the memory-note credential check. | Fixed, 059202d |
| 5 | Low | `crates/forja-daemon/src/acp.rs:829` | ACP error text from the agent became the run's `reason` with only control characters removed; the journal copy was redacted, the reason (stored, listed, shown) was not. `failure()` now redacts once. | Fixed, e03f90c |
| 6 | Low | `crates/forja-daemon/src/acp.rs:694` | After a cancel, a new permission request from the agent is still added to the book (supervised) or allowed (`auto_edits`/`full_access`) during the cancel grace period (3 s). The run is ending, so a human could allow an action nobody needs. Now denied in every mode once a cancel was requested (fake-agent mode `permaftercancel`). | Fixed, e03ccdd |
| 7 | Low | `crates/forja-daemon/src/acp.rs:541` | The agent's `stopReason` string went into the reason unredacted (only `sanitize_log_message`, 512 chars). Now capped and redacted like error messages (fake-agent mode `oddstop`). | Fixed, 9925f06 |
| 8 | Low | `crates/forja-daemon/src/supervisor.rs:321` | `cancel` holds the run slot until the outcome is recorded, which includes `git` preserve with up to 3 retries of 30 s each. Meanwhile permission listing, answers, starts and discards wait; the desktop client gives up after 5 s (30 s for slow commands). No state is lost; the UI shows errors. FOR-44: the slot is now held only to signal the stop; every cancel (concurrent ones too) waits on a channel the monitor closes when it ends. A start meanwhile is refused by SQLite (one active run). | Fixed, FOR-44 |
| 9 | Info | `crates/forja-daemon/src/git.rs:243` | `git worktree add` runs without the `QUIET` options, so the user's `post-checkout` hook runs when a run starts. Now created with the same options as result commits (no hooks); checkout filters such as Git LFS still run. SECURITY.md updated. | Fixed, b1ba8ff |
| 10 | Info | `crates/forja-daemon/tests/lifecycle.rs` (`Watched`) | Flaky test: `assert_nothing_leaked` checks liveness by pid. In 1 of 4 full runs `a_supervised_run_waits_for_the_human_who_allows_or_denies` reported "agent 1420 survived". A `succeeded` run implies the waiter saw the agent's own handle exit, so this is pid reuse by another process, not a leak. The tests now hold a process handle opened while the process is known to run (`Watched`); ACP agents, which may exit before their pid is known, are also checked to be `fake-agent.exe`. | Fixed, b2cda69 |

Checked and found sound (no finding): one active run (SQLite partial unique index plus the slot mutex; shutdown cannot miss a starting run); single `End` per run and the monitor's ordering (journal, tree gone, preserve, record result, remove folder, then the terminal transition); kill-on-close and suspended spawn in `job.rs`; `Book` answers once, expiry and the queue limit; options chosen by kind, `allow_always` only on a human `once: false`; cleanup only ever deletes `<worktrees>/run-<id>` (`guard`, `ensure_inside` refuses reparse points); `preserve` never moves HEAD or another branch, uses the repository's own worktree metadata, `update-ref` with the old value, private index, hooks, fsmonitor and signing off; discard deletes only `forja/run-<id>` and git refuses a checked-out branch; startup recovery never re-reads a half-deleted folder and keeps worktrees of removed projects; migrations v4 to v8 are additive and run in one transaction; work item transitions (start and end in the run's transaction, `review` on every end, accept/reject only from `review`, delete refused while running, concurrent delete or accept during a start rolls the run back); employee/project/memory removal refuses to drop dependants; prompt composition is deterministic and refuses forged delimiters and oversized input; IPC limits on list sizes and frame fitting.

## Test results

- `cargo fmt --all --check`: clean.
- `cargo clippy --workspace --exclude forja-desktop --all-targets -- -D warnings`: clean.
- `cargo test --workspace --exclude forja-desktop`: green (core 49, daemon unit 58 + 3 ignored real-opencode tests, lifecycle 29 + 4 ignored, protocol 14). One earlier full run failed on finding 10 (pid reuse); the lifecycle suite then passed twice alone and the full suite passed again.
- `tsc`: not run. No TypeScript was changed, and this worktree has no `node_modules`.

New regression tests: `permissions::tests::auto_edits_asks_for_other_kinds_and_paths_hidden_in_raw_input` (padded case), `permissions::tests::the_worktrees_git_link_is_never_an_auto_edit`, `output::tests::credentials_are_masked_and_ordinary_text_is_not` (overlap case), `acp::tests::an_error_response_is_an_error_event_and_a_failed_end` (reason redaction), `acp::tests::an_agent_that_stops_reading_still_hits_the_overall_timeout` (fake-agent mode `deaf`).

## Follow-up (same day)

Items 6, 7, 9 and 10 were fixed on `foundation/for-41-followup`, each with a test that failed first (for 10, a self-check of the watcher). Item 8 stayed open and was fixed in FOR-44. No test reproduces the slow `git` preserve itself (not deterministic); `concurrent_cancels_both_wait_for_the_recorded_outcome` guards the new wait path (it passes on the old code too) and the existing cancel tests pass. Checks after the follow-up: fmt and clippy clean, `cargo test --workspace --exclude forja-desktop` green.

## Not reviewed

- `crates/forja-daemon/tests/lifecycle.rs` beyond the helpers above, and `examples/acp_spike.rs`.
- `instance.rs`, `metrics.rs`, `logging.rs`, `forja-protocol` `auth.rs`, `server.rs`, `frame.rs`, `security.rs` (unchanged since v0.0.3 or outside this diff).
- `daemon.rs` in the desktop crate beyond the error mapping; `Projects.tsx`, `Confirm.tsx`, `App.tsx`, the small TS wrappers, CSS.
- Behaviour with the real `opencode` (the three ignored tests need a login and a paid call) and on a second Windows machine.
- Known limits already listed in SECURITY.md (no sandbox, agent can read the IPC token, junctions followed by `git add`, filter drivers) were not re-argued; self-approval is FOR-42.
