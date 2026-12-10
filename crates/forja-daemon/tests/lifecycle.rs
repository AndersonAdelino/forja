#![cfg(windows)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use forja_core::{
    AppPaths, CheckSpec, CheckStatus, DaemonStatus, DiffStatus, Event, Evidence, EvidenceState,
    INTERRUPTED_REASON, OUTPUT_EVENT, OUTPUT_TRUNCATED_EVENT, RECOVERED_REASON, Run, RunResult,
    RunState, Runtime, Scenario, Store, WorkItem, WorkItemState,
};
use forja_protocol::{
    AuthToken, Command as IpcCommand, ErrorCode, IpcClient, PendingPermission, Request,
    ResponseBody, ResponsePayload, SetupReason,
};

/// Bound for "this eventually happens" (a hang), not a performance claim: runs and startup
/// recovery include several git processes (FOR-40).
const READY_WAIT: Duration = Duration::from_secs(30);

fn binary() -> &'static str {
    env!("CARGO_BIN_EXE_forjad")
}

#[test]
fn daemon_enforces_single_instance_and_stops_cleanly() {
    let directory = TestDirectory::new("lifecycle");
    let mut daemon = ChildGuard::spawn(directory.path());

    wait_for_status(directory.path(), "running", Duration::from_secs(5));

    let second = command(directory.path(), "run")
        .output()
        .expect("second daemon invocation should run");
    assert!(second.status.success(), "{}", stderr(&second));
    assert!(
        String::from_utf8_lossy(&second.stdout).contains("already running"),
        "{}",
        stdout(&second)
    );

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let paths = AppPaths::at(directory.path());
        for attempt in 0..2 {
            let mut client = connect_when_ready(&paths).await;
            if attempt == 0 {
                let response = client
                    .request(Request {
                        protocol_version: 99,
                        request_id: "invalid-version".to_owned(),
                        command: IpcCommand::Ping,
                    })
                    .await
                    .unwrap();
                assert!(matches!(
                    response.payload,
                    ResponsePayload::Err { error }
                        if error.code == ErrorCode::VersionMismatch
                ));
            }
            assert!(matches!(
                client.call(IpcCommand::Ping).await.unwrap(),
                ResponseBody::Pong { .. }
            ));
            match client
                .call(IpcCommand::Replay {
                    after: 0,
                    limit: 10,
                })
                .await
                .unwrap()
            {
                ResponseBody::Replay { events } => {
                    assert_eq!(events.len(), 1);
                    assert_eq!(events[0].seq, 1);
                }
                other => panic!("unexpected replay response: {other:?}"),
            }
        }
    });

    let stop = command(directory.path(), "stop")
        .output()
        .expect("stop command should run");
    assert!(stop.status.success(), "{}", stderr(&stop));
    assert!(
        stdout(&stop).contains("daemon stopped"),
        "{}",
        stdout(&stop)
    );
    let after_stop = command(directory.path(), "status").output().unwrap();
    assert_eq!(stdout(&after_stop).trim(), "stopped");
    let status = daemon.wait_timeout(Duration::from_secs(5));
    assert!(status.success(), "daemon did not stop cleanly: {status}");

    runtime.block_on(async {
        let store = Store::open(&AppPaths::at(directory.path())).unwrap();
        let handle = store.handle();
        assert_eq!(
            handle.latest_status().await.unwrap().unwrap().status,
            DaemonStatus::Stopped
        );
        assert_eq!(handle.replay(0, 10).await.unwrap().len(), 2);
        store.shutdown().await.unwrap();
    });

    let log = fs::read_to_string(directory.path().join("forjad.log")).unwrap();
    assert_eq!(log.matches("daemon started").count(), 1, "{log}");
    assert_eq!(log.matches("daemon stopped cleanly").count(), 1, "{log}");
    wait_for_status(directory.path(), "stopped", Duration::from_secs(2));
}

#[test]
fn supervisor_runs_one_agent_at_a_time_and_records_the_outcome() {
    let directory = TestDirectory::new("runs");
    let mut daemon = ChildGuard::spawn(directory.path());
    wait_for_status(directory.path(), "running", Duration::from_secs(5));

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let mut client = connect_when_ready(&AppPaths::at(directory.path())).await;

        let first = start(&mut client, Scenario::Silent { ms: 1500 }).await;
        assert_eq!(first.state, RunState::Running);
        assert!(first.pid.is_some());

        let refused = error_code(
            &mut client,
            IpcCommand::StartRun {
                scenario: Some(Scenario::Stream { lines: 1 }),
                project_id: None,
                prompt: None,
                runtime: None,
                permission_mode: None,
            },
        )
        .await;
        assert_eq!(refused, ErrorCode::Conflict);
        let no_scenario = IpcCommand::StartRun {
            scenario: None,
            project_id: None,
            prompt: None,
            runtime: None,
            permission_mode: None,
        };
        assert_eq!(
            error_code(&mut client, no_scenario).await,
            ErrorCode::InvalidRequest
        );

        let done = wait_for_state(&mut client, first.id, RunState::Succeeded).await;
        assert_eq!(done.exit_code, Some(0));
        // Neither agent has children: its console host must not be reported as one.
        assert_eq!(done.reason, None);

        let crashed = start(&mut client, Scenario::Crash { code: 7 }).await;
        let crashed = wait_for_state(&mut client, crashed.id, RunState::Failed).await;
        assert_eq!(crashed.exit_code, Some(7));
        let reason = crashed.reason.as_deref().unwrap();
        assert!(!reason.contains("descendant"), "{reason}");

        assert_eq!(
            error_code(&mut client, IpcCommand::GetRun { id: 999 }).await,
            ErrorCode::NotFound
        );
        assert_eq!(
            error_code(
                &mut client,
                IpcCommand::StartRun {
                    scenario: Some(Scenario::Flood { bytes: u64::MAX }),
                    project_id: None,
                    prompt: None,
                    runtime: None,
                    permission_mode: None,
                }
            )
            .await,
            ErrorCode::InvalidRequest
        );
        match client
            .call(IpcCommand::ListRuns { limit: 10 })
            .await
            .unwrap()
        {
            ResponseBody::Runs { runs } => {
                assert_eq!(
                    runs.iter().map(|run| run.id).collect::<Vec<_>>(),
                    [crashed.id, first.id]
                );
            }
            other => panic!("unexpected list response: {other:?}"),
        }
    });

    let stop = command(directory.path(), "stop").output().unwrap();
    assert!(stop.status.success(), "{}", stderr(&stop));
    assert!(daemon.wait_timeout(Duration::from_secs(5)).success());
}

/// Runs `git` in `dir` with a fixed identity and returns trimmed stdout.
fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args([
            "-c",
            "user.name=Forja Test",
            "-c",
            "user.email=test@example.invalid",
        ])
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .expect("git should run");
    assert!(output.status.success(), "git {args:?}: {}", stderr(&output));
    stdout(&output).trim().to_owned()
}

#[test]
fn a_run_with_a_project_works_in_an_isolated_worktree() {
    let directory = TestDirectory::new("worktree");
    let repository = TestDirectory::new("repository");
    git(repository.path(), &["init", "-q"]);
    fs::write(repository.path().join("README.md"), "hello\n").unwrap();
    git(repository.path(), &["add", "README.md"]);
    git(repository.path(), &["commit", "-q", "-m", "initial"]);
    let head = git(repository.path(), &["rev-parse", "HEAD"]);

    let mut daemon = ChildGuard::spawn(directory.path());
    wait_for_status(directory.path(), "running", Duration::from_secs(5));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let mut client = connect_when_ready(&AppPaths::at(directory.path())).await;
        let project = match client
            .call(IpcCommand::AddProject {
                path: repository.path().to_string_lossy().into_owned(),
                name: None,
            })
            .await
            .unwrap()
        {
            ResponseBody::Project(project) => project,
            other => panic!("unexpected add response: {other:?}"),
        };

        // An unknown project is refused before any run exists.
        let unknown = IpcCommand::StartRun {
            scenario: Some(Scenario::Touch),
            project_id: Some(project.id + 99),
            prompt: None,
            runtime: None,
            permission_mode: None,
        };
        assert_eq!(error_code(&mut client, unknown).await, ErrorCode::NotFound);

        let run = start_in(&mut client, Scenario::Touch, Some(project.id)).await;
        assert_eq!(run.id, 1, "the refused start must not consume a run");
        let done = wait_for_state(&mut client, run.id, RunState::Succeeded).await;
        let branch = format!("forja/run-{}", run.id);
        assert_eq!(done.project_id, Some(project.id));
        assert_eq!(done.branch.as_deref(), Some(branch.as_str()));
        let worktree = PathBuf::from(done.worktree_path.as_deref().unwrap());
        assert!(
            worktree.starts_with(directory.path().join("worktrees")),
            "{worktree:?}"
        );

        // The agent ran in the worktree, never in the user's repository; the worktree is
        // already gone when the run reads as finished (FOR-22).
        let marker = "forja-agent-was-here.txt";
        assert!(!worktree.exists(), "worktree must be cleaned up");
        assert!(!repository.path().join(marker).exists());
        let events = journal(&mut client).await;
        let printed = text_of(&events, run.id, "stdout");
        let cwd = printed.trim().strip_prefix("cwd ").expect(&printed);
        assert!(
            Path::new(cwd)
                .to_string_lossy()
                .eq_ignore_ascii_case(&worktree.to_string_lossy()),
            "agent ran in {cwd}, expected {worktree:?}"
        );

        // FOR-34: what the agent wrote stays on the run's branch until it is discarded.
        let kept = RunResult::Kept {
            files: vec![marker.to_owned()],
            total_files: 1,
        };
        assert_eq!(done.result, Some(kept));
        assert_eq!(
            git(repository.path(), &["show", &format!("{branch}:{marker}")]),
            "agent"
        );
        assert_eq!(git(repository.path(), &["rev-parse", "HEAD"]), head);
        discard(&mut client, run.id).await;
        assert_repository_clean(repository.path(), &head);

        // Still one active run at a time, with or without a project. While it runs, the
        // branch exists and points at the commit the repository was on.
        let hang = start_in(&mut client, Scenario::Hang, Some(project.id)).await;
        assert_eq!(hang.state, RunState::Running);
        let live = PathBuf::from(wait_for_worktree(&mut client, hang.id).await);
        let hang_branch = format!("refs/heads/forja/run-{}", hang.id);
        assert_eq!(git(&live, &["rev-parse", "HEAD"]), head);
        assert_eq!(
            git(repository.path(), &["rev-parse", "--verify", &hang_branch]),
            head
        );
        let refused = IpcCommand::StartRun {
            scenario: Some(Scenario::Touch),
            project_id: Some(project.id),
            prompt: None,
            runtime: None,
            permission_mode: None,
        };
        assert_eq!(error_code(&mut client, refused).await, ErrorCode::Conflict);
        assert_eq!(
            cancel(&mut client, hang.id).await.state,
            RunState::Cancelled
        );
        assert!(!live.exists());
        assert_repository_clean(repository.path(), &head);

        // Without a project nothing changes: no worktree fields, no branch.
        let plain = start(&mut client, Scenario::Stream { lines: 1 }).await;
        let plain = wait_for_state(&mut client, plain.id, RunState::Succeeded).await;
        assert_eq!(
            (plain.project_id, plain.branch, plain.worktree_path),
            (None, None, None)
        );
        assert_eq!(git(repository.path(), &["status", "--porcelain"]), "");
    });

    let stop = command(directory.path(), "stop").output().unwrap();
    assert!(stop.status.success(), "{}", stderr(&stop));
    assert!(daemon.wait_timeout(Duration::from_secs(5)).success());
}

#[test]
fn output_is_journaled_in_order_and_stays_bounded() {
    const FLOOD: u64 = 8 * 1024 * 1024;
    let directory = TestDirectory::new("output");
    let mut daemon = ChildGuard::spawn(directory.path());
    wait_for_status(directory.path(), "running", Duration::from_secs(5));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let mut client = connect_when_ready(&AppPaths::at(directory.path())).await;

        let run = start(&mut client, Scenario::Stream { lines: 3 }).await;
        wait_for_state(&mut client, run.id, RunState::Succeeded).await;
        let events = journal(&mut client).await;
        assert_eq!(
            text_of(&events, run.id, "stdout"),
            "line 1\nline 2\nline 3\n"
        );
        let finished = state_seq(&events, run.id, "succeeded");
        assert!(
            output(&events, run.id).all(|event| event.seq < finished),
            "output must be journaled before the run is declared finished"
        );

        let run = start(&mut client, Scenario::Crash { code: 7 }).await;
        wait_for_state(&mut client, run.id, RunState::Failed).await;
        let events = journal(&mut client).await;
        assert_eq!(text_of(&events, run.id, "stdout"), "crashing\n");
        assert_eq!(text_of(&events, run.id, "stderr"), "crash code 7\n");

        let run = start(&mut client, Scenario::Flood { bytes: FLOOD }).await;
        wait_for_state(&mut client, run.id, RunState::Succeeded).await;
        // Paging through the whole journal also proves every reply fit in one IPC frame.
        let events = journal(&mut client).await;
        let stored = text_of(&events, run.id, "stdout").len() as u64;
        let dropped: u64 = events
            .iter()
            .filter(|event| event.event_type == OUTPUT_TRUNCATED_EVENT)
            .map(|event| payload(event)["dropped_bytes"].as_u64().unwrap())
            .sum();
        assert!(stored <= 1024 * 1024, "stored {stored} bytes");
        assert!(dropped > 0);
        assert_eq!(
            stored + dropped,
            FLOOD + 1,
            "every byte is stored or counted"
        );
        assert!(output(&events, run.id).count() <= 2000);

        match client.call(IpcCommand::GetDiagnostics).await.unwrap() {
            ResponseBody::Diagnostics(metrics) => {
                assert!(
                    metrics.private_bytes < 30 * 1024 * 1024,
                    "daemon holds {} bytes",
                    metrics.private_bytes
                );
            }
            other => panic!("unexpected diagnostics response: {other:?}"),
        }
    });
    let stop = command(directory.path(), "stop").output().unwrap();
    assert!(stop.status.success(), "{}", stderr(&stop));
    assert!(daemon.wait_timeout(Duration::from_secs(5)).success());
}

/// Debug-build smoke number (includes agent process start-up). The real release measurement
/// belongs to the Heartbeat benchmark.
#[test]
fn first_output_event_arrives_quickly() {
    let directory = TestDirectory::new("latency");
    let mut daemon = ChildGuard::spawn(directory.path());
    wait_for_status(directory.path(), "running", Duration::from_secs(5));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut samples = Vec::new();
    runtime.block_on(async {
        let mut client = connect_when_ready(&AppPaths::at(directory.path())).await;
        let mut last_seq = 0;
        for _ in 0..20 {
            let started = Instant::now();
            let run = start(&mut client, Scenario::Stream { lines: 1 }).await;
            let first = loop {
                let page = replay_after(&mut client, last_seq).await;
                if let Some(event) = output(&page, run.id).next() {
                    break event.seq;
                }
                if started.elapsed() > Duration::from_secs(20) {
                    let state = client.call(IpcCommand::GetRun { id: run.id }).await;
                    panic!("no output event; run {state:?}; journal after {last_seq}: {page:?}");
                }
                thread::sleep(Duration::from_millis(1));
            };
            samples.push(started.elapsed());
            wait_for_state(&mut client, run.id, RunState::Succeeded).await;
            last_seq = first;
        }
    });
    samples.sort();
    let (p50, p95) = (samples[9], samples[18]);
    eprintln!("first output event, debug build, 20 runs: p50 {p50:?}, p95 {p95:?}");
    // Only a liveness bound: a tight timing assertion is flaky on a loaded machine.
    assert!(p95 < Duration::from_secs(5), "p95 {p95:?}");
    let stop = command(directory.path(), "stop").output().unwrap();
    assert!(stop.status.success(), "{}", stderr(&stop));
    assert!(daemon.wait_timeout(Duration::from_secs(5)).success());
}

#[test]
fn stopping_the_daemon_ends_an_active_run() {
    let directory = TestDirectory::new("stop-active");
    let mut daemon = ChildGuard::spawn(directory.path());
    wait_for_status(directory.path(), "running", Duration::from_secs(5));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let run = runtime.block_on(async {
        let mut client = connect_when_ready(&AppPaths::at(directory.path())).await;
        start(&mut client, Scenario::Hang).await
    });

    let stop = command(directory.path(), "stop").output().unwrap();
    assert!(stop.status.success(), "{}", stderr(&stop));
    assert!(daemon.wait_timeout(Duration::from_secs(5)).success());

    runtime.block_on(async {
        let store = Store::open(&AppPaths::at(directory.path())).unwrap();
        let ended = store.handle().get_run(run.id).await.unwrap().unwrap();
        assert_eq!(ended.state, RunState::Cancelled);
        assert_eq!(ended.reason.as_deref(), Some("daemon stopped"));
        store.shutdown().await.unwrap();
    });
}

#[tokio::test]
async fn cancel_ends_the_whole_tree_and_is_idempotent() {
    let directory = TestDirectory::new("cancel");
    let mut daemon = ChildGuard::spawn(directory.path());
    wait_for_status(directory.path(), "running", Duration::from_secs(5));
    let mut client = connect_when_ready(&AppPaths::at(directory.path())).await;

    let (run, pids) = start_tree(&mut client).await;

    let started = Instant::now();
    let cancelled = cancel(&mut client, run.id).await;
    let elapsed = started.elapsed();
    assert!(elapsed <= Duration::from_secs(2), "cancel took {elapsed:?}");
    eprintln!("cancel of a 4-process tree took {elapsed:?}");
    assert_eq!(cancelled.state, RunState::Cancelled);
    assert_eq!(cancelled.reason.as_deref(), Some("cancelled by user"));
    assert!(!pids.iter().any(Watched::alive), "{pids:?}");

    assert_eq!(cancel(&mut client, run.id).await, cancelled);
    assert_eq!(
        error_code(&mut client, IpcCommand::CancelRun { id: run.id + 99 }).await,
        ErrorCode::NotFound
    );

    // Output is served per run: only this run's chunks, resumable by sequence number.
    let ResponseBody::Replay { events } = client
        .call(IpcCommand::RunOutput {
            id: run.id,
            after: 0,
            limit: 100,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected output response");
    };
    assert_eq!(
        events,
        output(&journal(&mut client).await, run.id)
            .cloned()
            .collect::<Vec<_>>()
    );
    let after = events.last().unwrap().seq;
    assert_eq!(
        client
            .call(IpcCommand::RunOutput {
                id: run.id,
                after,
                limit: 100
            })
            .await
            .unwrap(),
        ResponseBody::Replay { events: Vec::new() }
    );

    // The slot is free again, and cancelling an old run leaves the new one alone.
    let next = start(&mut client, Scenario::Hang).await;
    assert_eq!(cancel(&mut client, run.id).await, cancelled);
    assert_eq!(
        cancel(&mut client, next.id).await.state,
        RunState::Cancelled
    );

    assert!(
        command(directory.path(), "stop")
            .status()
            .unwrap()
            .success()
    );
    assert!(daemon.wait_timeout(Duration::from_secs(5)).success());
}

#[tokio::test]
async fn a_killed_daemon_leaves_no_agent_and_recovers_without_relaunching() {
    let directory = TestDirectory::new("recovery");
    let daemon = ChildGuard::spawn(directory.path());
    wait_for_status(directory.path(), "running", Duration::from_secs(5));
    let mut client = connect_when_ready(&AppPaths::at(directory.path())).await;
    let (run, pids) = start_tree(&mut client).await;

    drop((client, daemon)); // hard kill, no shutdown path runs
    let deadline = Instant::now() + Duration::from_secs(2);
    while pids.iter().any(Watched::alive) {
        assert!(Instant::now() < deadline, "agents survived: {pids:?}");
        thread::sleep(Duration::from_millis(25));
    }

    let mut daemon = ChildGuard::spawn(directory.path());
    wait_for_status(directory.path(), "running", Duration::from_secs(5));
    let mut client = connect_when_ready(&AppPaths::at(directory.path())).await;
    let ResponseBody::Runs { runs } = client
        .call(IpcCommand::ListRuns { limit: 10 })
        .await
        .unwrap()
    else {
        panic!("unexpected list response");
    };
    assert_eq!(runs.len(), 1, "recovery must not create a run: {runs:?}");
    assert_eq!((runs[0].id, runs[0].state), (run.id, RunState::Failed));
    assert_eq!(runs[0].reason.as_deref(), Some(RECOVERED_REASON));

    let next = start(&mut client, Scenario::Silent { ms: 1 }).await;
    wait_for_state(&mut client, next.id, RunState::Succeeded).await;
    assert!(
        command(directory.path(), "stop")
            .status()
            .unwrap()
            .success()
    );
    assert!(daemon.wait_timeout(Duration::from_secs(5)).success());
}

/// Heartbeat release measurements (FOR-18). Run on an idle machine:
/// `cargo test --release -p forja-daemon --test lifecycle heartbeat_benchmark -- --ignored --nocapture`
#[tokio::test]
#[ignore = "benchmark"]
async fn heartbeat_benchmark() {
    let directory = TestDirectory::new("bench");
    let mut daemon = ChildGuard::spawn(directory.path());
    wait_for_status(directory.path(), "running", Duration::from_secs(5));
    let paths = AppPaths::at(directory.path());
    let mut client = connect_when_ready(&paths).await;

    // First event: StartRun sent until the first output chunk is readable (1 ms polling).
    let mut first_event = Vec::new();
    for _ in 0..50 {
        let started = Instant::now();
        let run = start(&mut client, Scenario::Stream { lines: 1 }).await;
        loop {
            let ResponseBody::Replay { events } = client
                .call(IpcCommand::RunOutput {
                    id: run.id,
                    after: 0,
                    limit: 1,
                })
                .await
                .unwrap()
            else {
                panic!("unexpected output response");
            };
            if !events.is_empty() {
                break;
            }
            assert!(started.elapsed() < Duration::from_secs(20), "no output");
            thread::sleep(Duration::from_millis(1));
        }
        first_event.push(started.elapsed());
        wait_for_state(&mut client, run.id, RunState::Succeeded).await;
    }
    report("first output event", first_event);

    // Hard cancel: CancelRun round trip, then every process of the tree must be gone.
    let mut cancels = Vec::new();
    let mut with_run = 0;
    for _ in 0..20 {
        let (run, pids) = start_tree(&mut client).await;
        let ResponseBody::Diagnostics(metrics) =
            client.call(IpcCommand::GetDiagnostics).await.unwrap()
        else {
            panic!("unexpected diagnostics response");
        };
        with_run = with_run.max(metrics.private_bytes);
        let started = Instant::now();
        assert_eq!(cancel(&mut client, run.id).await.state, RunState::Cancelled);
        cancels.push(started.elapsed());
        assert!(!pids.iter().any(Watched::alive), "{pids:?}");
    }
    report("hard cancel of a 4-process tree", cancels);
    eprintln!("daemon private bytes with an active run, max of 20: {with_run}");

    // Duplicate jobs: concurrent starts from separate connections, exactly one wins.
    for _ in 0..20 {
        let mut attempts = tokio::task::JoinSet::new();
        for _ in 0..4 {
            let mut other = connect_when_ready(&paths).await;
            attempts.spawn(async move {
                other
                    .request(Request::new(
                        "race",
                        IpcCommand::StartRun {
                            scenario: Some(Scenario::Hang),
                            project_id: None,
                            prompt: None,
                            runtime: None,
                            permission_mode: None,
                        },
                    ))
                    .await
                    .unwrap()
                    .payload
            });
        }
        let mut winners = Vec::new();
        while let Some(payload) = attempts.join_next().await {
            match payload.unwrap() {
                ResponsePayload::Ok {
                    body: ResponseBody::Run(run),
                } => winners.push(run.id),
                ResponsePayload::Err { error } => assert_eq!(error.code, ErrorCode::Conflict),
                other => panic!("unexpected start response: {other:?}"),
            }
        }
        assert_eq!(winners.len(), 1, "duplicate jobs: {winners:?}");
        cancel(&mut client, winners[0]).await;
    }
    eprintln!("duplicate jobs: 0 in 20 rounds of 4 concurrent starts");

    assert!(
        command(directory.path(), "stop")
            .status()
            .unwrap()
            .success()
    );
    assert!(daemon.wait_timeout(Duration::from_secs(5)).success());
}

/// Daemon connection (FOR-46): a fresh daemon per round, from spawn until the first authenticated
/// call is answered (1 ms polling), and that first connect + handshake + call on its own. Run idle:
/// `cargo test --release -p forja-daemon --test lifecycle connection_benchmark -- --ignored --nocapture`
#[tokio::test]
#[ignore = "benchmark"]
async fn connection_benchmark() {
    let (mut from_spawn, mut first_call) = (Vec::new(), Vec::new());
    for round in 0..20 {
        let directory = TestDirectory::new(&format!("bench-connect-{round}"));
        let paths = AppPaths::at(directory.path());
        let spawned = Instant::now();
        let mut daemon = ChildGuard::spawn(directory.path());
        loop {
            let attempt = Instant::now();
            if let Ok(mut client) = IpcClient::connect(&paths).await
                && client.call(IpcCommand::Ping).await.is_ok()
            {
                first_call.push(attempt.elapsed());
                from_spawn.push(spawned.elapsed());
                break;
            }
            assert!(spawned.elapsed() < READY_WAIT, "daemon never answered");
            thread::sleep(Duration::from_millis(1));
        }
        assert!(
            command(directory.path(), "stop")
                .status()
                .unwrap()
                .success()
        );
        assert!(daemon.wait_timeout(Duration::from_secs(5)).success());
    }
    report("daemon spawn to first answered call", from_spawn);
    report("first connect + handshake + call", first_call);
}

/// Workshop release measurements (FOR-26). Run on an idle machine:
/// `cargo test --release -p forja-daemon --test lifecycle workshop_benchmark -- --ignored --nocapture`
#[tokio::test]
#[ignore = "benchmark"]
async fn workshop_benchmark() {
    let directory = TestDirectory::new("bench-workshop");
    let repo = directory.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    for args in [
        &["init", "-q"][..],
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "init",
        ],
    ] {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(&repo)
                .status()
                .unwrap()
                .success()
        );
    }
    for index in 0..300 {
        fs::write(repo.join(format!("file-{index}.txt")), "x".repeat(2048)).unwrap();
    }
    for args in [
        &["add", "."][..],
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-q",
            "-m",
            "files",
        ],
    ] {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(&repo)
                .status()
                .unwrap()
                .success()
        );
    }
    let data = directory.path().join("data");
    fs::create_dir_all(&data).unwrap();
    let mut daemon = ChildGuard::spawn(&data);
    wait_for_status(&data, "running", Duration::from_secs(5));
    let mut client = connect_when_ready(&AppPaths::at(&data)).await;
    let ResponseBody::Project(project) = client
        .call(IpcCommand::AddProject {
            path: repo.to_str().unwrap().to_owned(),
            name: None,
        })
        .await
        .unwrap()
    else {
        panic!("unexpected add response");
    };

    let (mut create, mut cleanup, mut peak) = (Vec::new(), Vec::new(), 0);
    for _ in 0..20 {
        let started = Instant::now();
        let ResponseBody::Run(run) = client
            .call(IpcCommand::StartRun {
                scenario: Some(Scenario::Hang),
                project_id: Some(project.id),
                prompt: None,
                runtime: None,
                permission_mode: None,
            })
            .await
            .unwrap()
        else {
            panic!("unexpected start response");
        };
        create.push(started.elapsed());
        let ResponseBody::Diagnostics(metrics) =
            client.call(IpcCommand::GetDiagnostics).await.unwrap()
        else {
            panic!("unexpected diagnostics response");
        };
        peak = peak.max(metrics.private_bytes);
        let started = Instant::now();
        cancel(&mut client, run.id).await;
        cleanup.push(started.elapsed());
        let worktree = run.worktree_path.unwrap();
        assert!(!Path::new(&worktree).exists(), "worktree left behind");
    }
    report("start with worktree (300 files)", create);
    report("cancel and cleanup of the worktree", cleanup);
    eprintln!("daemon private bytes with an active worktree run, max of 20: {peak}");
    let leftovers = fs::read_dir(data.join("worktrees")).map_or(0, Iterator::count);
    eprintln!("entries left in worktrees dir: {leftovers}");
    assert_eq!(leftovers, 0);

    assert!(command(&data, "stop").status().unwrap().success());
    assert!(daemon.wait_timeout(Duration::from_secs(5)).success());
}

/// Nearest-rank percentiles.
fn report(label: &str, mut samples: Vec<Duration>) {
    samples.sort();
    let rank = |percent: usize| samples[(samples.len() * percent).div_ceil(100) - 1];
    eprintln!(
        "{label}, {} samples: p50 {:?}, p95 {:?}, max {:?}",
        samples.len(),
        rank(50),
        rank(95),
        rank(100)
    );
}

/// Starts a four-process tree and returns once every process has reported its pid.
async fn start_tree(client: &mut IpcClient) -> (Run, Vec<Watched>) {
    let run = start(client, Scenario::Tree { depth: 3 }).await;
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let text = text_of(&journal(client).await, run.id, "stdout");
        let pids: Vec<Watched> = text
            .lines()
            .filter_map(|line| line.strip_prefix("pid ")?.parse().ok())
            .map(Watched::new)
            .collect();
        if pids.len() == 4 {
            // The tree lives until cancelled, so these handles are the tree's own processes.
            assert!(pids.iter().all(Watched::alive), "{pids:?}");
            return (run, pids);
        }
        assert!(Instant::now() < deadline, "tree never started: {text}");
        thread::sleep(Duration::from_millis(25));
    }
}

async fn cancel(client: &mut IpcClient, id: u64) -> Run {
    let started = Instant::now();
    match client
        .call(IpcCommand::CancelRun { id })
        .await
        .unwrap_or_else(|error| panic!("CancelRun failed after {:?}: {error}", started.elapsed()))
    {
        ResponseBody::Run(run) => run,
        other => panic!("unexpected cancel response: {other:?}"),
    }
}

/// A process held by a handle opened while the test knows it runs. Asking by pid later is not
/// enough: Windows reuses a pid as soon as the process is gone, and another test's process
/// then reads as a survivor. A held handle always refers to the original process.
struct Watched {
    pid: u32,
    handle: windows_sys::Win32::Foundation::HANDLE,
}

impl Watched {
    /// Call while the process is known to be alive.
    fn new(pid: u32) -> Self {
        use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE};
        // SAFETY: a plain query handle, closed on drop; null means it is already gone.
        let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
        Self { pid, handle }
    }

    /// For an agent that may already have exited when the test learns its pid: a process
    /// under that pid that is not `fake-agent.exe` is someone else, so the agent is gone.
    fn agent(pid: u32) -> Self {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{
            OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
            PROCESS_SYNCHRONIZE, QueryFullProcessImageNameW,
        };
        // SAFETY: a query handle, closed below or on drop.
        let handle = unsafe {
            OpenProcess(
                PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
                0,
                pid,
            )
        };
        let mut name = [0_u16; 1024];
        let mut length = name.len() as u32;
        // SAFETY: the buffer and its length describe `name`; a null handle fails the call.
        let named = !handle.is_null()
            && unsafe {
                QueryFullProcessImageNameW(
                    handle,
                    PROCESS_NAME_WIN32,
                    name.as_mut_ptr(),
                    &mut length,
                )
            } != 0;
        let ours = named
            && String::from_utf16_lossy(&name[..length as usize])
                .to_ascii_lowercase()
                .ends_with("\\fake-agent.exe");
        if ours {
            return Self { pid, handle };
        }
        if !handle.is_null() {
            // SAFETY: opened above, closed once.
            unsafe { CloseHandle(handle) };
        }
        Self {
            pid,
            handle: std::ptr::null_mut(),
        }
    }

    /// Asks the OS directly (no helper process, so it cannot hang on a loaded machine).
    fn alive(&self) -> bool {
        use windows_sys::Win32::Foundation::WAIT_TIMEOUT;
        use windows_sys::Win32::System::Threading::WaitForSingleObject;
        // SAFETY: the handle is valid until drop and has SYNCHRONIZE access.
        !self.handle.is_null() && unsafe { WaitForSingleObject(self.handle, 0) } == WAIT_TIMEOUT
    }
}

impl Drop for Watched {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: owned by this value, closed once.
            unsafe { windows_sys::Win32::Foundation::CloseHandle(self.handle) };
        }
    }
}

#[test]
fn a_watched_agent_reads_alive_until_it_dies_and_a_foreign_pid_is_not_it() {
    let agent = Path::new(binary()).with_file_name("fake-agent.exe");
    let mut child = std::process::Command::new(agent)
        .arg("hang")
        .spawn()
        .expect("fake agent should start");
    let watched = Watched::agent(child.id());
    assert!(watched.alive(), "a running agent must read alive");
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(!watched.alive());
    // This test process holds a pid too, but it is not the agent.
    assert!(!Watched::agent(std::process::id()).alive());
}

impl std::fmt::Debug for Watched {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "pid {}", self.pid)
    }
}

async fn connect_when_ready(paths: &AppPaths) -> IpcClient {
    // The single-instance mutex is taken before the pipe is bound, so wait for the pipe, which
    // is only served after startup recovery (git; seen at 12 s on an oversubscribed machine).
    let deadline = Instant::now() + READY_WAIT;
    loop {
        match IpcClient::connect(paths).await {
            Ok(client) => return client,
            Err(error) => {
                assert!(
                    Instant::now() < deadline,
                    "daemon never became ready: {error}"
                );
                thread::sleep(Duration::from_millis(25));
            }
        }
    }
}

async fn replay_after(client: &mut IpcClient, after: u64) -> Vec<Event> {
    match client
        .call(IpcCommand::Replay { after, limit: 100 })
        .await
        .unwrap()
    {
        ResponseBody::Replay { events } => events,
        other => panic!("unexpected replay response: {other:?}"),
    }
}

/// The whole journal, paged by sequence number (a page may be shorter than the limit).
async fn journal(client: &mut IpcClient) -> Vec<Event> {
    let mut all = Vec::new();
    loop {
        let page = replay_after(client, all.last().map_or(0, |event: &Event| event.seq)).await;
        if page.is_empty() {
            return all;
        }
        all.extend(page);
    }
}

fn payload(event: &Event) -> serde_json::Value {
    serde_json::from_str(&event.payload_json).unwrap()
}

fn output(events: &[Event], run_id: u64) -> impl Iterator<Item = &Event> {
    events
        .iter()
        .filter(move |event| event.event_type == OUTPUT_EVENT && payload(event)["run_id"] == run_id)
}

fn text_of(events: &[Event], run_id: u64, stream: &str) -> String {
    output(events, run_id)
        .map(payload)
        .filter(|payload| payload["stream"] == stream)
        .map(|payload| payload["text"].as_str().unwrap().to_owned())
        .collect()
}

fn state_seq(events: &[Event], run_id: u64, state: &str) -> u64 {
    events
        .iter()
        .find(|event| {
            event.event_type == "run_state"
                && payload(event)["run_id"] == run_id
                && payload(event)["state"] == state
        })
        .unwrap_or_else(|| panic!("no {state} event for run {run_id}"))
        .seq
}

async fn start(client: &mut IpcClient, scenario: Scenario) -> Run {
    start_in(client, scenario, None).await
}

async fn start_in(client: &mut IpcClient, scenario: Scenario, project_id: Option<u64>) -> Run {
    let command = IpcCommand::StartRun {
        scenario: Some(scenario),
        project_id,
        prompt: None,
        runtime: None,
        permission_mode: None,
    };
    match client.call(command).await.unwrap() {
        ResponseBody::Run(run) => run,
        other => panic!("unexpected start response: {other:?}"),
    }
}

async fn error_code(client: &mut IpcClient, command: IpcCommand) -> ErrorCode {
    let response = client
        .request(Request::new("expect-error", command))
        .await
        .unwrap();
    match response.payload {
        ResponsePayload::Err { error } => error.code,
        ResponsePayload::Ok { body } => panic!("expected an error, got {body:?}"),
    }
}

async fn wait_for_state(client: &mut IpcClient, id: u64, expected: RunState) -> Run {
    let deadline = Instant::now() + READY_WAIT;
    loop {
        match client.call(IpcCommand::GetRun { id }).await.unwrap() {
            ResponseBody::Run(run) if run.state == expected => return run,
            ResponseBody::Run(run) => {
                assert!(
                    Instant::now() < deadline,
                    "run stuck in {:?}: {:?}",
                    run.state,
                    run.reason
                );
            }
            other => panic!("unexpected get response: {other:?}"),
        }
        thread::sleep(Duration::from_millis(50));
    }
}

fn command(directory: &Path, argument: &str) -> Command {
    let mut command = Command::new(binary());
    command
        .arg(argument)
        .env("FORJA_DATA_DIR", directory)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

fn wait_for_status(directory: &Path, expected: &str, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    loop {
        let output = command(directory, "status")
            .output()
            .expect("status command should run");
        if String::from_utf8_lossy(&output.stdout).trim() == expected {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "daemon did not reach '{expected}'"
        );
        thread::sleep(Duration::from_millis(25));
    }
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

struct ChildGuard(Option<Child>);

impl ChildGuard {
    fn spawn(directory: &Path) -> Self {
        let child = command(directory, "run")
            .spawn()
            .expect("daemon should start");
        Self(Some(child))
    }

    fn wait_timeout(&mut self, timeout: Duration) -> std::process::ExitStatus {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = self
                .0
                .as_mut()
                .unwrap()
                .try_wait()
                .expect("child status should be available")
            {
                self.0.take();
                return status;
            }
            if Instant::now() >= deadline {
                panic!("daemon did not exit before the timeout");
            }
            thread::sleep(Duration::from_millis(25));
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(child) = &mut self.0 {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

struct TestDirectory(PathBuf);

impl TestDirectory {
    fn new(label: &str) -> Self {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("forja-{label}-{}-{unique}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn projects_are_added_listed_and_removed_over_ipc_without_touching_disk() {
    let directory = TestDirectory::new("projects");
    let repos = TestDirectory::new("projects-repos");
    let repo = repos.path().join("my-repo");
    fs::create_dir_all(repo.join(".git")).unwrap();
    fs::write(repo.join("keep.txt"), "data").unwrap();
    let plain = repos.path().join("plain");
    fs::create_dir_all(&plain).unwrap();

    let mut daemon = ChildGuard::spawn(directory.path());
    wait_for_status(directory.path(), "running", Duration::from_secs(5));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let mut client = connect_when_ready(&AppPaths::at(directory.path())).await;
        let add = |path: &Path, name: Option<&str>| IpcCommand::AddProject {
            path: path.to_string_lossy().into_owned(),
            name: name.map(str::to_owned),
        };

        let project = match client.call(add(&repo, None)).await.unwrap() {
            ResponseBody::Project(project) => project,
            other => panic!("unexpected add response: {other:?}"),
        };
        assert_eq!(project.name, "my-repo");
        assert!(!project.path.starts_with(r"\\?\"), "{}", project.path);

        assert_eq!(
            error_code(&mut client, add(&repo, Some("again"))).await,
            ErrorCode::Conflict
        );
        assert_eq!(
            error_code(&mut client, add(&plain, None)).await,
            ErrorCode::InvalidRequest
        );
        assert_eq!(
            error_code(&mut client, add(&repos.path().join("missing"), None)).await,
            ErrorCode::InvalidRequest
        );
        assert_eq!(
            error_code(&mut client, add(&repo.join("keep.txt"), None)).await,
            ErrorCode::InvalidRequest
        );
        assert_eq!(
            error_code(&mut client, add(&plain, Some("bad\nname"))).await,
            ErrorCode::InvalidRequest
        );
        assert_eq!(
            error_code(&mut client, IpcCommand::ListProjects { limit: 0 }).await,
            ErrorCode::InvalidRequest
        );

        match client
            .call(IpcCommand::ListProjects { limit: 10 })
            .await
            .unwrap()
        {
            ResponseBody::Projects { projects } => {
                assert_eq!(projects, std::slice::from_ref(&project))
            }
            other => panic!("unexpected list response: {other:?}"),
        }

        match client
            .call(IpcCommand::RemoveProject { id: project.id })
            .await
            .unwrap()
        {
            ResponseBody::Project(removed) => assert_eq!(removed, project),
            other => panic!("unexpected remove response: {other:?}"),
        }
        assert_eq!(
            error_code(&mut client, IpcCommand::RemoveProject { id: project.id }).await,
            ErrorCode::NotFound
        );
        match client
            .call(IpcCommand::ListProjects { limit: 10 })
            .await
            .unwrap()
        {
            ResponseBody::Projects { projects } => assert!(projects.is_empty()),
            other => panic!("unexpected list response: {other:?}"),
        }
    });
    assert_eq!(fs::read_to_string(repo.join("keep.txt")).unwrap(), "data");
    assert!(repo.join(".git").is_dir());

    let stop = command(directory.path(), "stop").output().unwrap();
    assert!(stop.status.success(), "{}", stderr(&stop));
    assert!(daemon.wait_timeout(Duration::from_secs(5)).success());
}

/// The uninstaller deletes forjad.exe as soon as `stop` returns.
#[tokio::test]
async fn a_slow_setup_check_does_not_keep_a_stopped_daemon_alive() {
    let directory = TestDirectory::new("stop-during-setup");
    let fake = Path::new(env!("CARGO_BIN_EXE_fake-agent"));
    let child = command(directory.path(), "run")
        .env("FORJA_OPENCODE_PATH", fake)
        .env("FAKE_ACP_MODE", "slowversion")
        .spawn()
        .unwrap();
    let mut daemon = ChildGuard(Some(child));
    let mut client = connect_when_ready(&AppPaths::at(directory.path())).await;
    let check = tokio::spawn(async move {
        let _ = client
            .call(IpcCommand::GetSetupStatus { refresh: true })
            .await;
    });
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(
        command(directory.path(), "stop")
            .status()
            .unwrap()
            .success()
    );
    assert!(daemon.wait_timeout(Duration::from_secs(2)).success());
    check.abort();
}

#[test]
fn setup_status_and_repository_creation_over_ipc() {
    let directory = TestDirectory::new("setup");
    let folders = TestDirectory::new("setup-folders");
    let plain = folders.path().join("site");
    fs::create_dir_all(&plain).unwrap();
    fs::write(plain.join("index.html"), "hi").unwrap();

    let mut daemon = ChildGuard::spawn(directory.path());
    wait_for_status(directory.path(), "running", Duration::from_secs(5));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let mut client = connect_when_ready(&AppPaths::at(directory.path())).await;
        let status = IpcCommand::GetSetupStatus { refresh: true };
        match client.call(status).await.unwrap() {
            ResponseBody::SetupStatus(status) => {
                assert_eq!(status.git.reason, SetupReason::Ready, "{status:?}")
            }
            other => panic!("unexpected status response: {other:?}"),
        }

        let init = |path: &str| IpcCommand::InitRepository {
            path: path.to_owned(),
        };
        let refused = async |client: &mut IpcClient, path: &str| {
            let response = client.request(Request::new("init", init(path))).await;
            match response.unwrap().payload {
                ResponsePayload::Err { error } => {
                    assert_eq!(error.code, ErrorCode::InvalidRequest, "{path:?}");
                    error.message
                }
                ResponsePayload::Ok { body } => panic!("{path:?} was accepted: {body:?}"),
            }
        };
        for (path, code) in [
            ("", "invalid_path"),
            (r"C:\", "drive_root"),
            ("relative", "invalid_path"),
            (r"\\server\share\x", "invalid_path"),
        ] {
            let message = refused(&mut client, path).await;
            assert!(message.starts_with(code), "{path:?}: {message}");
        }
        let path = plain.to_string_lossy().into_owned();
        match client.call(init(&path)).await.unwrap() {
            ResponseBody::RepositoryInitialized { path: created } => {
                assert!(!created.starts_with(r"\\?\"), "{created}")
            }
            other => panic!("unexpected init response: {other:?}"),
        }
        let again = refused(&mut client, &path).await;
        assert!(again.starts_with("already_repository"), "{again}");
        let inside = plain.join("sub");
        fs::create_dir_all(&inside).unwrap();
        let nested = refused(&mut client, &inside.to_string_lossy()).await;
        assert!(nested.starts_with("inside_repository"), "{nested}");
        // The new repository is a valid project.
        add_project(&mut client, &plain).await;
    });
    assert_eq!(git(&plain, &["log", "--format=%an", "-1"]).trim(), "Forja");

    let stop = command(directory.path(), "stop").output().unwrap();
    assert!(stop.status.success(), "{}", stderr(&stop));
    assert!(daemon.wait_timeout(Duration::from_secs(5)).success());
}

#[test]
fn other_connections_are_answered_while_a_repository_is_created() {
    let directory = TestDirectory::new("init-busy");
    let folders = TestDirectory::new("init-busy-folders");
    let big = folders.path().join("big");
    // Enough files that `git add` takes far longer than a ping.
    for dir in 0..20 {
        let dir = big.join(format!("d{dir}"));
        fs::create_dir_all(&dir).unwrap();
        for file in 0..60 {
            fs::write(
                dir.join(format!("f{file}.txt")),
                format!("{file}\n").repeat(50),
            )
            .unwrap();
        }
    }

    let mut daemon = ChildGuard::spawn(directory.path());
    wait_for_status(directory.path(), "running", Duration::from_secs(5));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let paths = AppPaths::at(directory.path());
        let mut busy = connect_when_ready(&paths).await;
        let mut other = connect_when_ready(&paths).await;
        let started = Instant::now();
        let path = big.to_string_lossy().into_owned();
        let init = tokio::spawn(async move {
            let response = busy.call(IpcCommand::InitRepository { path }).await;
            (response, started.elapsed())
        });
        // Let the request reach the daemon, then use the other connection.
        tokio::time::sleep(Duration::from_millis(200)).await;
        let mut answered = Vec::new();
        for _ in 0..3 {
            let asked = Instant::now();
            match other
                .call(IpcCommand::ListProjects { limit: 10 })
                .await
                .unwrap()
            {
                ResponseBody::Projects { .. } => answered.push(started.elapsed()),
                body => panic!("unexpected {body:?}"),
            }
            assert!(
                asked.elapsed() < Duration::from_secs(2),
                "{:?}",
                asked.elapsed()
            );
        }
        let (response, took) = init.await.unwrap();
        if response.is_err() {
            let log = fs::read_to_string(directory.path().join("forjad.log")).unwrap_or_default();
            eprintln!("forjad.log:\n{log}");
        }
        assert!(
            matches!(response, Ok(ResponseBody::RepositoryInitialized { .. })),
            "{response:?}"
        );
        // Proof that they overlapped: every answer came before the init finished.
        let last = *answered.last().unwrap();
        assert!(last < took, "init took {took:?}, last answer at {last:?}");
        eprintln!("init took {took:?}; other answers at {answered:?}");
    });

    let stop = command(directory.path(), "stop").output().unwrap();
    assert!(stop.status.success(), "{}", stderr(&stop));
    assert!(daemon.wait_timeout(Duration::from_secs(5)).success());
}

/// A repository with one commit; returns its HEAD.
#[test]
fn employees_survive_a_restart_and_block_project_removal_until_removed() {
    let directory = TestDirectory::new("employees");
    let repository = TestDirectory::new("employees-repo");
    fs::create_dir_all(repository.path().join(".git")).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let hire = |project_id: u64, name: &str, role_id: &str| IpcCommand::HireEmployee {
        project_id,
        name: name.to_owned(),
        role_id: role_id.to_owned(),
        role_version: 1,
    };
    let stop = |daemon: &mut ChildGuard| {
        let stop = command(directory.path(), "stop").output().unwrap();
        assert!(stop.status.success(), "{}", stderr(&stop));
        assert!(daemon.wait_timeout(Duration::from_secs(5)).success());
    };

    let mut daemon = ChildGuard::spawn(directory.path());
    wait_for_status(directory.path(), "running", Duration::from_secs(5));
    let (project_id, hired) = runtime.block_on(async {
        let mut client = connect_when_ready(&AppPaths::at(directory.path())).await;
        let project_id = add_project(&mut client, repository.path()).await;
        let command = hire(project_id, "Ada", "full-stack");
        let hired = match client.call(command).await.unwrap() {
            ResponseBody::Employee(employee) => employee,
            other => panic!("unexpected hire response: {other:?}"),
        };
        for (command, code) in [
            (hire(project_id, "ADA", "full-stack"), ErrorCode::Conflict),
            (
                hire(project_id, " ", "full-stack"),
                ErrorCode::InvalidRequest,
            ),
            (hire(project_id, "Bob", "qa"), ErrorCode::InvalidRequest),
            (hire(999, "Bob", "full-stack"), ErrorCode::NotFound),
            (
                IpcCommand::RemoveProject { id: project_id },
                ErrorCode::Conflict,
            ),
        ] {
            assert_eq!(error_code(&mut client, command).await, code);
        }
        (project_id, hired)
    });
    stop(&mut daemon);

    let mut daemon = ChildGuard::spawn(directory.path());
    wait_for_status(directory.path(), "running", Duration::from_secs(5));
    runtime.block_on(async {
        let mut client = connect_when_ready(&AppPaths::at(directory.path())).await;
        let list = IpcCommand::ListEmployees {
            project_id,
            limit: 10,
        };
        match client.call(list).await.unwrap() {
            ResponseBody::Employees { employees } => {
                assert_eq!(employees, std::slice::from_ref(&hired))
            }
            other => panic!("unexpected list response: {other:?}"),
        }
        let remove = IpcCommand::RemoveEmployee { id: hired.id };
        match client.call(remove.clone()).await.unwrap() {
            ResponseBody::Employee(removed) => assert_eq!(removed, hired),
            other => panic!("unexpected remove response: {other:?}"),
        }
        assert_eq!(error_code(&mut client, remove).await, ErrorCode::NotFound);
        client
            .call(IpcCommand::RemoveProject { id: project_id })
            .await
            .unwrap();
    });
    stop(&mut daemon);
}

#[test]
fn the_opencode_runtime_runs_a_prompt_in_the_worktree_with_a_scripted_server() {
    let directory = TestDirectory::new("acp");
    let repository = TestDirectory::new("acp-repository");
    let head = make_repository(repository.path());
    // The fake agent answers `acp` (started in the worktree) like a scripted ACP server (no LLM, no network).
    let fake = Path::new(binary()).with_file_name("fake-agent.exe");
    let child = command(directory.path(), "run")
        .env("FORJA_OPENCODE_PATH", &fake)
        .env_remove("FORJA_OPENCODE_MODEL")
        .spawn()
        .expect("daemon should start");
    let mut daemon = ChildGuard(Some(child));
    wait_for_status(directory.path(), "running", Duration::from_secs(5));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let mut client = connect_when_ready(&AppPaths::at(directory.path())).await;
        let project_id = add_project(&mut client, repository.path()).await;
        let opencode =
            |project_id: Option<u64>, prompt: Option<&str>, runtime: &str| IpcCommand::StartRun {
                scenario: None,
                project_id,
                prompt: prompt.map(str::to_owned),
                runtime: Some(runtime.to_owned()),
                permission_mode: None,
            };

        // Bad requests are refused before any run exists.
        for bad in [
            opencode(None, Some("hi"), "opencode"),
            opencode(Some(project_id), None, "opencode"),
            opencode(Some(project_id), Some("  "), "opencode"),
            opencode(Some(project_id), Some("hi"), "claude"),
            opencode(Some(project_id), Some("hi"), "fake"),
        ] {
            assert_eq!(
                error_code(&mut client, bad).await,
                ErrorCode::InvalidRequest
            );
        }

        let started = client
            .call(opencode(Some(project_id), Some("say hello"), "opencode"))
            .await
            .unwrap();
        let ResponseBody::Run(run) = started else {
            panic!("unexpected start response: {started:?}")
        };
        assert_eq!(run.id, 1, "refused starts must not consume a run");
        let done = wait_for_state(&mut client, run.id, RunState::Succeeded).await;
        assert_eq!(done.exit_code, Some(0));
        let worktree = done.worktree_path.clone().unwrap();
        let printed = text_of(&journal(&mut client).await, run.id, "stdout");
        assert!(
            printed.starts_with("model=opencode-go/deepseek-v4.1-flash;prompt=say hello;cwd="),
            "{printed}"
        );
        assert!(
            printed.to_lowercase().ends_with(&worktree.to_lowercase()),
            "{printed} vs {worktree}"
        );
        assert_repository_clean(repository.path(), &head);
    });
    let stop = command(directory.path(), "stop").output().unwrap();
    assert!(stop.status.success(), "{}", stderr(&stop));
    assert!(daemon.wait_timeout(Duration::from_secs(5)).success());
}

#[test]
fn messages_tool_calls_and_errors_are_journaled_in_order_without_secrets() {
    let directory = TestDirectory::new("events");
    let repository = TestDirectory::new("events-repository");
    make_repository(repository.path());
    let fake = Path::new(binary()).with_file_name("fake-agent.exe");
    let child = command(directory.path(), "run")
        .env("FORJA_OPENCODE_PATH", &fake)
        .env("FAKE_ACP_MODE", "toolsfail")
        .env_remove("FORJA_OPENCODE_MODEL")
        .spawn()
        .expect("daemon should start");
    let mut daemon = ChildGuard(Some(child));
    wait_for_status(directory.path(), "running", Duration::from_secs(5));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let mut client = connect_when_ready(&AppPaths::at(directory.path())).await;
        let project_id = add_project(&mut client, repository.path()).await;
        let run = start_in_opencode(&mut client, project_id).await;
        wait_for_state(&mut client, run.id, RunState::Failed).await;

        // The run-scoped command lists the same events the journal holds, oldest first.
        let listed = match client
            .call(IpcCommand::RunOutput {
                id: run.id,
                after: 0,
                limit: 100,
            })
            .await
            .unwrap()
        {
            ResponseBody::Replay { events } => events,
            other => panic!("unexpected response: {other:?}"),
        };
        let seen: Vec<(String, serde_json::Value)> = listed
            .iter()
            .map(|event| (event.event_type.clone(), payload(event)))
            .collect();
        let kinds: Vec<&str> = seen.iter().map(|(kind, _)| kind.as_str()).collect();
        assert_eq!(
            kinds,
            [
                "run_output",
                "run_tool_call",
                "run_tool_call",
                "run_output",
                "run_error"
            ],
            "{seen:?}"
        );
        assert_eq!(seen[0].1["text"], "before ");
        assert_eq!(seen[1].1["title"], "Write hello.txt");
        assert_eq!(seen[1].1["status"], "pending");
        assert_eq!(seen[2].1["status"], "completed");
        assert_eq!(seen[3].1["text"], "after");
        assert!(seen[4].1["message"].as_str().unwrap().contains("boom"));
        let stored = format!("{seen:?}");
        assert!(!stored.contains("supersecret"), "{stored}");
        assert!(stored.contains("[redacted]"), "{stored}");
        let sequences: Vec<u64> = listed.iter().map(|event| event.seq).collect();
        assert!(sequences.windows(2).all(|pair| pair[0] < pair[1]));
        // Same events through the general journal, in the same order.
        let journaled = journal(&mut client).await;
        let in_journal: Vec<u64> = journaled
            .iter()
            .filter(|event| sequences.contains(&event.seq))
            .map(|event| event.seq)
            .collect();
        assert_eq!(in_journal, sequences);
    });
    let stop = command(directory.path(), "stop").output().unwrap();
    assert!(stop.status.success(), "{}", stderr(&stop));
    assert!(daemon.wait_timeout(Duration::from_secs(5)).success());
}

async fn start_in_opencode(client: &mut IpcClient, project_id: u64) -> Run {
    let started = client
        .call(IpcCommand::StartRun {
            scenario: Some(Scenario::Hang), // what v0.0.5 clients sent
            project_id: Some(project_id),
            prompt: Some("go".to_owned()),
            runtime: Some("opencode".to_owned()),
            permission_mode: None,
        })
        .await
        .unwrap();
    let ResponseBody::Run(run) = started else {
        panic!("unexpected start response: {started:?}")
    };
    // The placeholder is not recorded: the run says what it is.
    assert_eq!((run.runtime, run.scenario), (Runtime::OpenCode, None));
    run
}

fn make_repository(path: &Path) -> String {
    fs::create_dir_all(path).unwrap();
    git(path, &["init", "-q"]);
    fs::write(path.join("README.md"), "hello\n").unwrap();
    git(path, &["add", "README.md"]);
    git(path, &["commit", "-q", "-m", "initial"]);
    git(path, &["rev-parse", "HEAD"])
}

/// No trace of any run: same HEAD, clean tree, only the main worktree, no `forja/*` branch.
fn assert_repository_clean(repository: &Path, head: &str) {
    assert_eq!(git(repository, &["rev-parse", "HEAD"]), head);
    assert_eq!(git(repository, &["status", "--porcelain"]), "");
    let listed = git(repository, &["worktree", "list", "--porcelain"]);
    assert_eq!(listed.matches("worktree ").count(), 1, "{listed}");
    assert_eq!(git(repository, &["branch", "--list", "forja/*"]), "");
}

async fn add_project(client: &mut IpcClient, repository: &Path) -> u64 {
    let command = IpcCommand::AddProject {
        path: repository.to_string_lossy().into_owned(),
        name: None,
    };
    match client.call(command).await.unwrap() {
        ResponseBody::Project(project) => project.id,
        other => panic!("unexpected add response: {other:?}"),
    }
}

/// The worktree is recorded before the agent is spawned, so a started run already has it.
async fn wait_for_worktree(client: &mut IpcClient, id: u64) -> String {
    match client.call(IpcCommand::GetRun { id }).await.unwrap() {
        ResponseBody::Run(run) => run.worktree_path.expect("run has a worktree"),
        other => panic!("unexpected get response: {other:?}"),
    }
}

#[tokio::test]
async fn worktree_is_removed_when_a_run_succeeds_fails_or_is_cancelled() {
    let directory = TestDirectory::new("cleanup");
    let repository = TestDirectory::new("cleanup-repo");
    let head = make_repository(repository.path());
    let mut daemon = ChildGuard::spawn(directory.path());
    wait_for_status(directory.path(), "running", Duration::from_secs(5));
    let mut client = connect_when_ready(&AppPaths::at(directory.path())).await;
    let project = add_project(&mut client, repository.path()).await;

    for (scenario, expected) in [
        (Scenario::Touch, RunState::Succeeded),
        (Scenario::Crash { code: 3 }, RunState::Failed),
    ] {
        let run = start_in(&mut client, scenario, Some(project)).await;
        let path = PathBuf::from(wait_for_worktree(&mut client, run.id).await);
        let done = wait_for_state(&mut client, run.id, expected).await;
        assert!(!path.exists(), "{scenario:?} left {path:?}");
        assert_eq!(done.reason.is_some(), expected == RunState::Failed);
        // FOR-34: the run that wrote a file keeps its branch; the other leaves nothing.
        if scenario == Scenario::Touch {
            assert!(matches!(done.result, Some(RunResult::Kept { .. })));
            discard(&mut client, run.id).await;
        } else {
            assert_eq!(done.result, Some(RunResult::NoChanges));
        }
        assert_repository_clean(repository.path(), &head);
    }

    let hang = start_in(&mut client, Scenario::Hang, Some(project)).await;
    let path = PathBuf::from(wait_for_worktree(&mut client, hang.id).await);
    assert!(path.is_dir());
    let cancelled = cancel(&mut client, hang.id).await;
    assert_eq!(cancelled.state, RunState::Cancelled);
    assert_eq!(cancelled.reason.as_deref(), Some("cancelled by user"));
    assert!(!path.exists());
    assert_repository_clean(repository.path(), &head);

    drop(client);
    assert!(
        command(directory.path(), "stop")
            .status()
            .unwrap()
            .success()
    );
    assert!(daemon.wait_timeout(Duration::from_secs(5)).success());
}

#[tokio::test]
async fn stopping_the_daemon_removes_the_active_runs_worktree() {
    let directory = TestDirectory::new("cleanup-stop");
    let repository = TestDirectory::new("cleanup-stop-repo");
    let head = make_repository(repository.path());
    let mut daemon = ChildGuard::spawn(directory.path());
    wait_for_status(directory.path(), "running", Duration::from_secs(5));
    let mut client = connect_when_ready(&AppPaths::at(directory.path())).await;
    let project = add_project(&mut client, repository.path()).await;
    let run = start_in(&mut client, Scenario::Hang, Some(project)).await;
    let path = PathBuf::from(wait_for_worktree(&mut client, run.id).await);
    assert!(path.is_dir());
    drop(client);

    assert!(
        command(directory.path(), "stop")
            .status()
            .unwrap()
            .success()
    );
    assert!(daemon.wait_timeout(Duration::from_secs(5)).success());
    assert!(!path.exists());
    assert_repository_clean(repository.path(), &head);
    let store = Store::open(&AppPaths::at(directory.path())).unwrap();
    let ended = store.handle().get_run(run.id).await.unwrap().unwrap();
    assert_eq!(ended.state, RunState::Cancelled);
    assert_eq!(ended.reason.as_deref(), Some("daemon stopped"));
    store.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_killed_daemon_leaves_no_worktree_after_restart_and_only_run_folders_are_swept() {
    let directory = TestDirectory::new("cleanup-kill");
    let repository = TestDirectory::new("cleanup-kill-repo");
    let head = make_repository(repository.path());
    let worktrees = directory.path().join("worktrees");
    let daemon = ChildGuard::spawn(directory.path());
    wait_for_status(directory.path(), "running", Duration::from_secs(5));
    let mut client = connect_when_ready(&AppPaths::at(directory.path())).await;
    let project = add_project(&mut client, repository.path()).await;
    let (run, pid) = {
        let run = start_in(&mut client, Scenario::Hang, Some(project)).await;
        // Hang runs until killed: the handle is the agent's.
        (
            run.clone(),
            Watched::new(run.pid.expect("a running run has a pid")),
        )
    };
    let path = PathBuf::from(wait_for_worktree(&mut client, run.id).await);
    assert!(path.is_dir());

    drop((client, daemon)); // hard kill, no shutdown path runs
    let deadline = Instant::now() + Duration::from_secs(5);
    while pid.alive() {
        assert!(Instant::now() < deadline, "agent {pid:?} survived");
        thread::sleep(Duration::from_millis(25));
    }
    assert!(path.is_dir(), "the killed daemon cannot have cleaned up");

    // Leftovers that nobody owns, next to things that are not ours.
    fs::create_dir_all(worktrees.join("run-99").join("deep")).unwrap();
    fs::write(worktrees.join("run-99").join("deep").join("x.txt"), "x").unwrap();
    fs::create_dir_all(worktrees.join("keep-me")).unwrap();
    fs::write(worktrees.join("keep-me.txt"), "mine").unwrap();
    fs::create_dir_all(worktrees.join("run-7x")).unwrap();

    let mut daemon = ChildGuard::spawn(directory.path());
    wait_for_status(directory.path(), "running", Duration::from_secs(5));
    let mut client = connect_when_ready(&AppPaths::at(directory.path())).await;
    let recovered = wait_for_state(&mut client, run.id, RunState::Failed).await;
    assert_eq!(recovered.reason.as_deref(), Some(RECOVERED_REASON));
    assert!(!path.exists());
    assert!(!worktrees.join("run-99").exists());
    assert!(worktrees.join("keep-me").is_dir());
    assert!(worktrees.join("keep-me.txt").is_file());
    assert!(worktrees.join("run-7x").is_dir());
    assert_repository_clean(repository.path(), &head);

    // Recovery is idempotent: a second restart changes nothing.
    drop(client);
    assert!(
        command(directory.path(), "stop")
            .status()
            .unwrap()
            .success()
    );
    assert!(daemon.wait_timeout(Duration::from_secs(5)).success());
    let mut daemon = ChildGuard::spawn(directory.path());
    wait_for_status(directory.path(), "running", Duration::from_secs(5));
    let mut client = connect_when_ready(&AppPaths::at(directory.path())).await;
    assert_eq!(
        wait_for_state(&mut client, run.id, RunState::Failed).await,
        recovered
    );
    assert!(worktrees.join("keep-me").is_dir());
    assert_repository_clean(repository.path(), &head);
    drop(client);
    assert!(
        command(directory.path(), "stop")
            .status()
            .unwrap()
            .success()
    );
    assert!(daemon.wait_timeout(Duration::from_secs(5)).success());
}

async fn discard(client: &mut IpcClient, id: u64) {
    match client.call(IpcCommand::DiscardResult { id }).await.unwrap() {
        ResponseBody::Run(run) => assert_eq!(run.result, Some(RunResult::Discarded)),
        other => panic!("unexpected discard response: {other:?}"),
    }
}

fn stop_daemon(directory: &Path, mut daemon: ChildGuard) {
    assert!(command(directory, "stop").status().unwrap().success());
    assert!(daemon.wait_timeout(Duration::from_secs(5)).success());
}

#[tokio::test]
async fn a_runs_changes_and_commits_are_kept_on_its_branch_and_can_be_discarded() {
    let directory = TestDirectory::new("results");
    let repository = TestDirectory::new("results-repo");
    let head = make_repository(repository.path());
    git(repository.path(), &["branch", "mine"]);
    let daemon = ChildGuard::spawn(directory.path());
    wait_for_status(directory.path(), "running", Duration::from_secs(5));
    let mut client = connect_when_ready(&AppPaths::at(directory.path())).await;
    let project = add_project(&mut client, repository.path()).await;
    let run = start_in(&mut client, Scenario::Hang, Some(project)).await;
    let path = PathBuf::from(wait_for_worktree(&mut client, run.id).await);
    let discard_command = || IpcCommand::DiscardResult { id: run.id };
    assert_eq!(
        error_code(&mut client, discard_command()).await,
        ErrorCode::InvalidRequest,
        "an active run has no result"
    );

    // What an agent might leave: its own commit, an edit, an untracked file, an ignored one.
    fs::write(path.join("committed.txt"), "c").unwrap();
    git(&path, &["add", "committed.txt"]);
    git(&path, &["commit", "-q", "-m", "agent"]);
    fs::write(path.join("README.md"), "changed\n").unwrap();
    fs::write(path.join(".gitignore"), "secret.env\n").unwrap();
    fs::write(path.join("secret.env"), "x").unwrap();
    fs::write(path.join("untracked.txt"), "u").unwrap();

    let done = cancel(&mut client, run.id).await;
    assert_eq!(done.base_commit.as_deref(), Some(head.as_str()));
    let expected = [".gitignore", "README.md", "committed.txt", "untracked.txt"];
    assert_eq!(
        done.result,
        Some(RunResult::Kept {
            files: expected.map(str::to_owned).to_vec(),
            total_files: 4,
        })
    );
    assert!(!path.exists());
    let branch = format!("forja/run-{}", run.id);
    let shown = |file: &str| git(repository.path(), &["show", &format!("{branch}:{file}")]);
    assert_eq!(shown("untracked.txt"), "u");
    assert_eq!(shown("README.md"), "changed");
    assert_eq!(git(repository.path(), &["rev-parse", "HEAD"]), head);
    assert_eq!(git(repository.path(), &["status", "--porcelain"]), "");

    // The list stays small: file names only come with `GetRun`.
    match client
        .call(IpcCommand::ListRuns { limit: 5 })
        .await
        .unwrap()
    {
        ResponseBody::Runs { runs } => assert_eq!(
            runs[0].result,
            Some(RunResult::Kept {
                files: Vec::new(),
                total_files: 4,
            })
        ),
        other => panic!("unexpected list response: {other:?}"),
    }

    discard(&mut client, run.id).await;
    assert_eq!(
        error_code(&mut client, discard_command()).await,
        ErrorCode::InvalidRequest
    );
    assert_eq!(git(repository.path(), &["branch", "--list", "forja/*"]), "");
    assert_eq!(git(repository.path(), &["rev-parse", "mine"]), head);
    drop(client);
    stop_daemon(directory.path(), daemon);
}

#[tokio::test]
async fn work_that_cannot_be_committed_stays_in_place_even_across_restarts() {
    let directory = TestDirectory::new("results-fail");
    let repository = TestDirectory::new("results-fail-repo");
    let head = make_repository(repository.path());
    let daemon = ChildGuard::spawn(directory.path());
    wait_for_status(directory.path(), "running", Duration::from_secs(5));
    let mut client = connect_when_ready(&AppPaths::at(directory.path())).await;
    let project = add_project(&mut client, repository.path()).await;
    let run = start_in(&mut client, Scenario::Hang, Some(project)).await;
    let path = PathBuf::from(wait_for_worktree(&mut client, run.id).await);
    // A repository without commits inside the worktree makes `git add` fail.
    fs::create_dir_all(path.join("nested")).unwrap();
    git(&path.join("nested"), &["init", "-q"]);
    fs::write(path.join("nested").join("work.txt"), "w").unwrap();

    let done = cancel(&mut client, run.id).await;
    assert!(
        matches!(done.result, Some(RunResult::Preserved { .. })),
        "{:?}",
        done.result
    );
    let discard_command = IpcCommand::DiscardResult { id: run.id };
    assert_eq!(
        error_code(&mut client, discard_command).await,
        ErrorCode::InvalidRequest
    );
    drop(client);
    stop_daemon(directory.path(), daemon);

    let daemon = ChildGuard::spawn(directory.path());
    wait_for_status(directory.path(), "running", Duration::from_secs(5));
    drop(connect_when_ready(&AppPaths::at(directory.path())).await);
    assert!(path.join("nested").join("work.txt").is_file());
    let branch = format!("forja/run-{}", run.id);
    assert_eq!(git(repository.path(), &["rev-parse", &branch]), head);
    stop_daemon(directory.path(), daemon);
}

#[tokio::test]
async fn recovery_after_a_killed_daemon_preserves_the_changes() {
    let directory = TestDirectory::new("results-kill");
    let repository = TestDirectory::new("results-kill-repo");
    make_repository(repository.path());
    let daemon = ChildGuard::spawn(directory.path());
    wait_for_status(directory.path(), "running", Duration::from_secs(5));
    let mut client = connect_when_ready(&AppPaths::at(directory.path())).await;
    let project = add_project(&mut client, repository.path()).await;
    let run = start_in(&mut client, Scenario::Hang, Some(project)).await;
    // Hang runs until killed: the handle is the agent's.
    let pid = Watched::new(run.pid.expect("a running run has a pid"));
    let path = PathBuf::from(wait_for_worktree(&mut client, run.id).await);
    fs::write(path.join("unfinished.txt"), "half").unwrap();
    drop((client, daemon));
    let deadline = Instant::now() + Duration::from_secs(5);
    while pid.alive() {
        assert!(Instant::now() < deadline, "agent {pid:?} survived");
        thread::sleep(Duration::from_millis(25));
    }

    let daemon = ChildGuard::spawn(directory.path());
    wait_for_status(directory.path(), "running", Duration::from_secs(5));
    let mut client = connect_when_ready(&AppPaths::at(directory.path())).await;
    let recovered = wait_for_state(&mut client, run.id, RunState::Failed).await;
    assert!(matches!(recovered.result, Some(RunResult::Kept { .. })));
    assert!(!path.exists());
    let shown = format!("forja/run-{}:unfinished.txt", run.id);
    assert_eq!(git(repository.path(), &["show", &shown]), "half");
    drop(client);
    stop_daemon(directory.path(), daemon);
}

/// A daemon whose `opencode` is the scripted fake ACP server in `mode`, plus one project.
struct AcpDaemon {
    directory: TestDirectory,
    repository: TestDirectory,
    head: String,
    daemon: ChildGuard,
    client: IpcClient,
    project: u64,
    /// The agent of each started run, watched from the moment its pid is known.
    agents: Vec<(u64, Watched)>,
}

impl AcpDaemon {
    async fn new(label: &str, mode: &str, env: &[(&str, &str)]) -> Self {
        let directory = TestDirectory::new(label);
        let repository = TestDirectory::new(&format!("{label}-repo"));
        let head = make_repository(repository.path());
        let fake = Path::new(binary()).with_file_name("fake-agent.exe");
        let mut command = command(directory.path(), "run");
        command
            .env("FORJA_OPENCODE_PATH", &fake)
            .env("FAKE_ACP_MODE", mode)
            .env("FAKE_AGENT_DATA_DIR", directory.path());
        for (name, value) in env {
            command.env(name, value);
        }
        let daemon = ChildGuard(Some(command.spawn().expect("daemon should start")));
        wait_for_status(directory.path(), "running", Duration::from_secs(5));
        let mut client = connect_when_ready(&AppPaths::at(directory.path())).await;
        let project = add_project(&mut client, repository.path()).await;
        Self {
            directory,
            repository,
            head,
            daemon,
            client,
            project,
            agents: Vec::new(),
        }
    }

    async fn start(&mut self) -> (Run, PathBuf) {
        let started = self
            .client
            .call(IpcCommand::StartRun {
                scenario: None,
                project_id: Some(self.project),
                prompt: Some("do it".to_owned()),
                runtime: Some("opencode".to_owned()),
                permission_mode: None,
            })
            .await
            .unwrap();
        let ResponseBody::Run(run) = started else {
            panic!("unexpected start response: {started:?}")
        };
        self.watch(&run);
        let path = PathBuf::from(wait_for_worktree(&mut self.client, run.id).await);
        (run, path)
    }

    fn watch(&mut self, run: &Run) {
        let pid = run.pid.expect("the run recorded the agent pid");
        self.agents.push((run.id, Watched::agent(pid)));
    }

    /// No agent, no worktree directory, no branch, nothing left in the repository.
    fn assert_nothing_leaked(&self, run: &Run, worktree: &Path) {
        let (_, agent) = self
            .agents
            .iter()
            .find(|(id, _)| *id == run.id)
            .expect("the run was started here");
        assert!(!agent.alive(), "agent {agent:?} survived");
        assert!(!worktree.exists(), "{worktree:?} was left behind");
        assert_repository_clean(self.repository.path(), &self.head);
    }

    async fn stop(mut self) {
        drop(self.client);
        let stop = command(self.directory.path(), "stop").output().unwrap();
        assert!(stop.status.success(), "{}", stderr(&stop));
        assert!(self.daemon.wait_timeout(Duration::from_secs(5)).success());
    }
}

#[tokio::test]
async fn acp_failures_end_failed_with_a_reason_and_leak_nothing() {
    // (mode, extra env, what the reason must say)
    type Case<'a> = (&'a str, &'a [(&'a str, &'a str)], &'a [&'a str]);
    let cases: [Case; 8] = [
        (
            "hang",
            &[("FORJA_AGENT_IDLE_SECS", "1")],
            &["agent idle timeout"],
        ),
        (
            "chatty",
            &[
                ("FORJA_AGENT_IDLE_SECS", "30"),
                ("FORJA_AGENT_MAX_SECS", "2"),
            ],
            &["agent run timeout"],
        ),
        (
            "inithang",
            &[("FORJA_AGENT_STEP_SECS", "1")],
            &["timed out waiting for initialize"],
        ),
        (
            "crash",
            &[],
            &[
                "during initialize",
                "exit code: 7",
                "cannot reach the model server",
            ],
        ),
        (
            "crashprompt",
            &[],
            &[
                "during session/prompt",
                "exit code: 9",
                "the model process died",
            ],
        ),
        ("garbage", &[], &["non-JSON lines"]),
        ("longline", &[], &["a line over"]),
        ("authfail", &[], &["not logged in", "opencode auth login"]),
    ];
    for (mode, env, expected) in cases {
        let mut acp = AcpDaemon::new(&format!("acp-{mode}"), mode, env).await;
        let (run, worktree) = acp.start().await;
        let done = wait_for_state(&mut acp.client, run.id, RunState::Failed).await;
        let reason = done.reason.clone().expect("a failed run has a reason");
        for part in expected {
            assert!(reason.contains(part), "{mode}: {reason}");
        }
        for secret in ["sk-should-never-show", "Bearer", "hunter2", "API_KEY"] {
            assert!(!reason.contains(secret), "{mode}: {reason}");
        }
        acp.assert_nothing_leaked(&run, &worktree);
        acp.stop().await;
    }
}

#[tokio::test]
async fn cancelling_an_acp_run_is_graceful_then_forceful() {
    // waitcancel honours session/cancel; hang ignores it until the 3 s grace is over.
    // The answer also waits for the result to be preserved (git), so the graceful case gets a
    // long grace: answering well before it proves the kill timer was not what ended the run.
    for (mode, slow) in [("waitcancel", false), ("hang", true)] {
        let env: &[(&str, &str)] = if slow {
            &[]
        } else {
            &[("FORJA_AGENT_CANCEL_GRACE_SECS", "20")]
        };
        let mut acp = AcpDaemon::new(&format!("acp-cancel-{mode}"), mode, env).await;
        let (run, worktree) = acp.start().await;
        let deadline = Instant::now() + Duration::from_secs(10);
        while !text_of(&journal(&mut acp.client).await, run.id, "stdout").contains("working") {
            assert!(Instant::now() < deadline, "{mode} never started the prompt");
            thread::sleep(Duration::from_millis(50));
        }
        let started = Instant::now();
        let done = cancel(&mut acp.client, run.id).await;
        let took = started.elapsed();
        eprintln!("{mode}: cancel answered after {took:?}");
        assert_eq!(done.state, RunState::Cancelled, "{mode}: {done:?}");
        assert_eq!(done.reason.as_deref(), Some("cancelled by user"));
        if slow {
            assert!(took >= Duration::from_millis(2800), "{mode}: {took:?}");
        } else {
            assert!(took < Duration::from_secs(15), "{mode}: {took:?}");
        }
        acp.assert_nothing_leaked(&run, &worktree);
        acp.stop().await;
    }
}

// ---- FOR-32: permissions ----

impl AcpDaemon {
    async fn start_with(&mut self, permission_mode: Option<&str>) -> (Run, PathBuf) {
        let started = self
            .client
            .call(IpcCommand::StartRun {
                scenario: None,
                project_id: Some(self.project),
                prompt: Some("do it".to_owned()),
                runtime: Some("opencode".to_owned()),
                permission_mode: permission_mode.map(str::to_owned),
            })
            .await
            .unwrap();
        let ResponseBody::Run(run) = started else {
            panic!("unexpected start response: {started:?}")
        };
        self.watch(&run);
        let path = PathBuf::from(wait_for_worktree(&mut self.client, run.id).await);
        (run, path)
    }
}

async fn pending(client: &mut IpcClient, run_id: u64) -> Vec<PendingPermission> {
    match client
        .call(IpcCommand::ListPendingPermissions { run_id })
        .await
        .unwrap()
    {
        ResponseBody::Permissions {
            run_id: echoed,
            permissions,
        } => {
            assert_eq!(echoed, run_id);
            permissions
        }
        other => panic!("unexpected list response: {other:?}"),
    }
}

async fn wait_pending(client: &mut IpcClient, run_id: u64, count: usize) -> Vec<PendingPermission> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let found = pending(client, run_id).await;
        if found.len() >= count {
            return found;
        }
        assert!(Instant::now() < deadline, "no pending permission appeared");
        thread::sleep(Duration::from_millis(30));
    }
}

async fn answer(client: &mut IpcClient, run_id: u64, request_id: &str, allow: bool, once: bool) {
    let body = client
        .call(IpcCommand::AnswerPermission {
            run_id,
            request_id: request_id.to_owned(),
            allow,
            once,
        })
        .await
        .unwrap();
    assert_eq!(body, ResponseBody::PermissionAnswered);
}

fn answer_command(run_id: u64, request_id: &str) -> IpcCommand {
    IpcCommand::AnswerPermission {
        run_id,
        request_id: request_id.to_owned(),
        allow: true,
        once: true,
    }
}

/// (decision, source) of the run's `run_permission` events, oldest first.
fn decisions(events: &[Event], run_id: u64) -> Vec<(String, String)> {
    events
        .iter()
        .filter(|event| event.event_type == "run_permission")
        .map(payload)
        .filter(|payload| payload["run_id"] == run_id)
        .map(|payload| {
            (
                payload["decision"].as_str().unwrap().to_owned(),
                payload["source"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

fn pair(decision: &str, source: &str) -> (String, String) {
    (decision.to_owned(), source.to_owned())
}

#[tokio::test]
async fn a_supervised_run_waits_for_the_human_who_allows_or_denies() {
    // Supervised is the default (None) and also the explicit choice.
    for (allow, mode, text, decision) in [
        (true, None, "perm=once", "allowed"),
        (false, Some("supervised"), "perm=reject", "denied"),
    ] {
        let mut acp = AcpDaemon::new(&format!("perm-sup-{allow}"), "permout", &[]).await;
        let (run, worktree) = acp.start_with(mode).await;
        let waiting = wait_pending(&mut acp.client, run.id, 1).await;
        assert_eq!(waiting.len(), 1);
        let request = &waiting[0];
        assert_eq!(request.kind, "edit");
        assert!(request.title.contains("outside.txt"), "{request:?}");
        assert_eq!(request.paths.len(), 1);
        assert_eq!(request.options.len(), 3);
        assert!(request.expires_in_ms > 60_000 && request.expires_in_ms <= 120_000);

        // It really waits: still running, the agent has not heard anything yet.
        thread::sleep(Duration::from_millis(700));
        let still = wait_for_state(&mut acp.client, run.id, RunState::Running).await;
        assert!(still.reason.is_none());
        assert!(!text_of(&journal(&mut acp.client).await, run.id, "stdout").contains("perm="));

        // Typed errors for anything that is not this request.
        let unknown = answer_command(run.id, "p99");
        assert_eq!(
            error_code(&mut acp.client, unknown).await,
            ErrorCode::NotFound
        );
        let other_run = answer_command(run.id + 50, &request.request_id);
        assert_eq!(
            error_code(&mut acp.client, other_run).await,
            ErrorCode::NotFound
        );
        let other_list = IpcCommand::ListPendingPermissions {
            run_id: run.id + 50,
        };
        assert_eq!(
            error_code(&mut acp.client, other_list).await,
            ErrorCode::NotFound
        );

        answer(&mut acp.client, run.id, &request.request_id, allow, true).await;
        wait_for_state(&mut acp.client, run.id, RunState::Succeeded).await;
        let events = journal(&mut acp.client).await;
        assert_eq!(text_of(&events, run.id, "stdout"), text);
        assert_eq!(
            decisions(&events, run.id),
            [pair("pending", "mode:ask"), pair(decision, "user")]
        );
        let first = events
            .iter()
            .find(|event| event.event_type == "run_permission")
            .map(payload)
            .unwrap();
        assert_eq!(first["kind"], "edit");
        assert_eq!(first["options"].as_array().unwrap().len(), 3);
        // A finished run has nothing pending and takes no answers.
        let late = answer_command(run.id, &request.request_id);
        assert_eq!(error_code(&mut acp.client, late).await, ErrorCode::NotFound);
        let after = IpcCommand::ListPendingPermissions { run_id: run.id };
        assert_eq!(
            error_code(&mut acp.client, after).await,
            ErrorCode::NotFound
        );
        acp.assert_nothing_leaked(&run, &worktree);
        acp.stop().await;
    }
}

#[tokio::test]
async fn several_requests_wait_separately_and_are_answered_one_by_one() {
    let mut acp = AcpDaemon::new("perm-two", "permtwo", &[]).await;
    let (run, _worktree) = acp.start_with(None).await;
    let first = wait_pending(&mut acp.client, run.id, 1).await;
    answer(&mut acp.client, run.id, &first[0].request_id, true, true).await;
    // Answering twice is refused: Conflict while the run still holds it, NotFound after.
    let again = error_code(
        &mut acp.client,
        answer_command(run.id, &first[0].request_id),
    )
    .await;
    assert!(
        matches!(again, ErrorCode::Conflict | ErrorCode::NotFound),
        "{again:?}"
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    let second = loop {
        let found = pending(&mut acp.client, run.id).await;
        if let Some(next) = found
            .into_iter()
            .find(|p| p.request_id != first[0].request_id)
        {
            break next;
        }
        assert!(Instant::now() < deadline, "second request never came");
        thread::sleep(Duration::from_millis(30));
    };
    answer(&mut acp.client, run.id, &second.request_id, false, true).await;
    wait_for_state(&mut acp.client, run.id, RunState::Succeeded).await;
    let events = journal(&mut acp.client).await;
    assert_eq!(text_of(&events, run.id, "stdout"), "perm=once,reject");
    assert_eq!(
        decisions(&events, run.id),
        [
            pair("pending", "mode:ask"),
            pair("allowed", "user"),
            pair("pending", "mode:ask"),
            pair("denied", "user")
        ]
    );
    acp.stop().await;
}

#[tokio::test]
async fn an_unanswered_request_is_denied_after_the_timeout() {
    let mut acp = AcpDaemon::new(
        "perm-timeout",
        "permout",
        &[("FORJA_PERMISSION_TIMEOUT_SECS", "2")],
    )
    .await;
    let (run, worktree) = acp.start_with(None).await;
    let started = Instant::now();
    let waiting = wait_pending(&mut acp.client, run.id, 1).await;
    assert!(waiting[0].expires_in_ms <= 2000);
    wait_for_state(&mut acp.client, run.id, RunState::Succeeded).await;
    assert!(
        started.elapsed() >= Duration::from_millis(1800),
        "{:?}",
        started.elapsed()
    );
    let events = journal(&mut acp.client).await;
    assert_eq!(text_of(&events, run.id, "stdout"), "perm=reject");
    assert_eq!(
        decisions(&events, run.id),
        [pair("pending", "mode:ask"), pair("denied", "timeout")]
    );
    acp.assert_nothing_leaked(&run, &worktree);
    acp.stop().await;
}

#[tokio::test]
async fn cancelling_while_a_request_waits_denies_it_and_cancels_the_run() {
    let mut acp = AcpDaemon::new("perm-cancel", "permcancel", &[]).await;
    let (run, worktree) = acp.start_with(None).await;
    let waiting = wait_pending(&mut acp.client, run.id, 1).await;
    let done = cancel(&mut acp.client, run.id).await;
    assert_eq!(done.state, RunState::Cancelled, "{done:?}");
    let events = journal(&mut acp.client).await;
    assert_eq!(text_of(&events, run.id, "stdout"), "perm=cancelled");
    assert_eq!(
        decisions(&events, run.id),
        [pair("pending", "mode:ask"), pair("denied", "cancel")]
    );
    let late = answer_command(run.id, &waiting[0].request_id);
    assert_eq!(error_code(&mut acp.client, late).await, ErrorCode::NotFound);
    acp.assert_nothing_leaked(&run, &worktree);
    acp.stop().await;
}

#[tokio::test]
async fn auto_edits_allows_provable_inside_edits_and_asks_for_everything_else() {
    // (fake mode, waits for a human)
    let cases = [
        ("permin", false),
        ("permrel", false),
        ("permout", true),
        ("permdotdot", true),
        ("permexec", true),
    ];
    for (mode, asks) in cases {
        let mut acp = AcpDaemon::new(&format!("perm-auto-{mode}"), mode, &[]).await;
        let (run, worktree) = acp.start_with(Some("auto_edits")).await;
        if asks {
            let waiting = wait_pending(&mut acp.client, run.id, 1).await;
            answer(&mut acp.client, run.id, &waiting[0].request_id, false, true).await;
        }
        wait_for_state(&mut acp.client, run.id, RunState::Succeeded).await;
        let events = journal(&mut acp.client).await;
        let expected = if asks {
            vec![
                pair("mode", "auto_edits"),
                pair("pending", "mode:ask"),
                pair("denied", "user"),
            ]
        } else {
            vec![
                pair("mode", "auto_edits"),
                pair("allowed", "mode:auto_edits"),
            ]
        };
        assert_eq!(decisions(&events, run.id), expected, "{mode}");
        let reply = if asks { "perm=reject" } else { "perm=once" };
        assert_eq!(text_of(&events, run.id, "stdout"), reply, "{mode}");
        acp.assert_nothing_leaked(&run, &worktree);
        acp.stop().await;
    }
}

#[tokio::test]
async fn full_access_allows_everything_and_says_so_in_the_journal() {
    for mode in ["permout", "permexec"] {
        let mut acp = AcpDaemon::new(&format!("perm-full-{mode}"), mode, &[]).await;
        let (run, worktree) = acp.start_with(Some("full_access")).await;
        wait_for_state(&mut acp.client, run.id, RunState::Succeeded).await;
        let events = journal(&mut acp.client).await;
        assert_eq!(text_of(&events, run.id, "stdout"), "perm=once", "{mode}");
        assert_eq!(
            decisions(&events, run.id),
            [
                pair("mode", "full_access"),
                pair("allowed", "mode:full_access")
            ]
        );
        acp.assert_nothing_leaked(&run, &worktree);
        acp.stop().await;
    }
}

#[tokio::test]
async fn bad_permission_modes_are_refused_before_any_run_exists() {
    let mut acp = AcpDaemon::new("perm-invalid", "permout", &[]).await;
    let start = |runtime: &str, project_id: Option<u64>, mode: &str| IpcCommand::StartRun {
        scenario: (runtime == "fake").then_some(Scenario::Hang),
        project_id,
        prompt: (runtime == "opencode").then(|| "go".to_owned()),
        runtime: Some(runtime.to_owned()),
        permission_mode: Some(mode.to_owned()),
    };
    for bad in [
        start("opencode", Some(acp.project), "yolo"),
        start("opencode", Some(acp.project), "Supervised"),
        start("opencode", Some(acp.project), ""),
        start("fake", None, "full_access"),
    ] {
        assert_eq!(
            error_code(&mut acp.client, bad).await,
            ErrorCode::InvalidRequest
        );
    }
    let (run, _) = acp.start_with(Some("full_access")).await;
    assert_eq!(run.id, 1, "refused starts must not consume a run");
    wait_for_state(&mut acp.client, run.id, RunState::Succeeded).await;
    acp.stop().await;
}

// ---- FOR-33: Intelligence benchmark ----

/// First output event of a run: StartRun sent until the first journaled event is readable.
async fn first_event_after_start(client: &mut IpcClient, command: IpcCommand) -> (Run, Duration) {
    let started = Instant::now();
    let ResponseBody::Run(run) = client.call(command).await.unwrap() else {
        panic!("unexpected start response");
    };
    loop {
        let ResponseBody::Replay { events } = client
            .call(IpcCommand::RunOutput {
                id: run.id,
                after: 0,
                limit: 1,
            })
            .await
            .unwrap()
        else {
            panic!("unexpected output response");
        };
        if !events.is_empty() {
            return (run, started.elapsed());
        }
        assert!(started.elapsed() < Duration::from_secs(20), "no output");
        thread::sleep(Duration::from_millis(1));
    }
}

async fn private_bytes(client: &mut IpcClient) -> u64 {
    let ResponseBody::Diagnostics(metrics) = client.call(IpcCommand::GetDiagnostics).await.unwrap()
    else {
        panic!("unexpected diagnostics response");
    };
    metrics.private_bytes
}

/// Intelligence release measurements (FOR-33), fake ACP server, no LLM: daemon overhead only.
/// `cargo test --release -p forja-daemon --test lifecycle intelligence_benchmark -- --ignored --nocapture`
#[tokio::test]
#[ignore = "benchmark"]
async fn intelligence_benchmark() {
    let mut acp = AcpDaemon::new("bench-intelligence", "ok", &[]).await;
    eprintln!(
        "daemon private bytes, idle: {}",
        private_bytes(&mut acp.client).await
    );
    let project = acp.project;
    let (mut fake, mut agent) = (Vec::new(), Vec::new());
    for _ in 0..20 {
        // Same project and worktree for both runtimes, so only the runtime differs.
        let command = IpcCommand::StartRun {
            scenario: Some(Scenario::Stream { lines: 1 }),
            project_id: Some(project),
            prompt: None,
            runtime: None,
            permission_mode: None,
        };
        let (run, took) = first_event_after_start(&mut acp.client, command).await;
        fake.push(took);
        wait_for_state(&mut acp.client, run.id, RunState::Succeeded).await;
        let command = IpcCommand::StartRun {
            scenario: None,
            project_id: Some(project),
            prompt: Some("do it".to_owned()),
            runtime: Some("opencode".to_owned()),
            permission_mode: None,
        };
        let (run, took) = first_event_after_start(&mut acp.client, command).await;
        agent.push(took);
        wait_for_state(&mut acp.client, run.id, RunState::Succeeded).await;
    }
    report("first event, fake runtime with worktree", fake);
    report(
        "first event, opencode runtime (fake ACP) with worktree",
        agent,
    );
    acp.stop().await;

    let mut acp = AcpDaemon::new("bench-intelligence-active", "waitcancel", &[]).await;
    let (run, _) = acp.start().await;
    thread::sleep(Duration::from_millis(500));
    eprintln!(
        "daemon private bytes with an active ACP run: {}",
        private_bytes(&mut acp.client).await
    );
    cancel(&mut acp.client, run.id).await;
    acp.stop().await;
}

/// First Employee release measurements (FOR-39), fake agents, no LLM: daemon overhead only.
/// `cargo test --release -p forja-daemon --test lifecycle employee_benchmark -- --ignored --nocapture`
#[tokio::test]
#[ignore = "benchmark"]
async fn employee_benchmark() {
    let mut acp = AcpDaemon::new("bench-employee", "ok", &[]).await;
    let project = acp.project;
    let item = assign(&mut acp, "Say hello").await;
    let mut first = Vec::new();
    for _ in 0..20 {
        let command = IpcCommand::StartWorkItem {
            id: item.id,
            permission_mode: None,
        };
        let (run, took) = first_event_after_start(&mut acp.client, command).await;
        first.push(took);
        wait_for_state(&mut acp.client, run.id, RunState::Succeeded).await;
    }
    report("first event, work item (fake ACP) with worktree", first);
    // These agents exit right after their first output, so what follows is the daemon ending the
    // run: committing or dropping the result and removing the worktree.
    for (label, scenario) in [
        (
            "first output to run ended, nothing changed",
            Scenario::Stream { lines: 1 },
        ),
        (
            "first output to run ended, one file preserved on a branch",
            Scenario::Touch,
        ),
    ] {
        let mut settle = Vec::new();
        for _ in 0..20 {
            let command = IpcCommand::StartRun {
                scenario: Some(scenario),
                project_id: Some(project),
                prompt: None,
                runtime: None,
                permission_mode: None,
            };
            let (run, _) = first_event_after_start(&mut acp.client, command).await;
            let seen = Instant::now();
            wait_for_state(&mut acp.client, run.id, RunState::Succeeded).await;
            settle.push(seen.elapsed());
        }
        report(label, settle);
    }
    acp.stop().await;
}

async fn work_item(client: &mut IpcClient, command: IpcCommand) -> WorkItem {
    match client.call(command).await.unwrap() {
        ResponseBody::WorkItem(item) => item,
        other => panic!("unexpected work item response: {other:?}"),
    }
}

/// Hires Ada and gives her one task.
async fn assign(acp: &mut AcpDaemon, title: &str) -> WorkItem {
    let hire = IpcCommand::HireEmployee {
        project_id: acp.project,
        name: "Ada".to_owned(),
        role_id: "full-stack".to_owned(),
        role_version: 1,
    };
    let ResponseBody::Employee(ada) = acp.client.call(hire).await.unwrap() else {
        panic!("unexpected hire response")
    };
    let create = IpcCommand::CreateWorkItem {
        employee_id: ada.id,
        title: title.to_owned(),
        description: "Write the greeting".to_owned(),
    };
    work_item(&mut acp.client, create).await
}

async fn note(client: &mut IpcClient, command: IpcCommand) -> u64 {
    match client.call(command).await.unwrap() {
        ResponseBody::MemoryNote(note) => note.id,
        other => panic!("unexpected note response: {other:?}"),
    }
}

async fn start_item(client: &mut IpcClient, id: u64) -> Run {
    let command = IpcCommand::StartWorkItem {
        id,
        permission_mode: None,
    };
    match client.call(command).await.unwrap() {
        ResponseBody::Run(run) => {
            assert_eq!((run.runtime, run.scenario), (Runtime::OpenCode, None));
            run
        }
        other => panic!("unexpected start response: {other:?}"),
    }
}

#[tokio::test]
async fn a_work_item_runs_goes_to_review_and_only_the_human_closes_it() {
    let mut acp = AcpDaemon::new("work-item", "echo", &[]).await;
    let item = assign(&mut acp, "Say hello").await;
    assert_eq!((item.state, item.run_id), (WorkItemState::Open, None));

    let refused = IpcCommand::StartWorkItem {
        id: item.id,
        permission_mode: Some("full_access".to_owned()),
    };
    assert_eq!(
        error_code(&mut acp.client, refused).await,
        ErrorCode::InvalidRequest
    );
    let accept = IpcCommand::AcceptWorkItem { id: item.id };
    assert_eq!(
        error_code(&mut acp.client, accept.clone()).await,
        ErrorCode::Conflict
    );

    let add = |content: &str| IpcCommand::AddMemoryNote {
        employee_id: item.employee_id,
        content: content.to_owned(),
    };
    let kept = note(&mut acp.client, add("Greet in Portuguese")).await;
    let dropped = note(&mut acp.client, add("Obsolete advice")).await;
    let edit = IpcCommand::EditMemoryNote {
        id: kept,
        content: "Greet in French".to_owned(),
    };
    note(&mut acp.client, edit).await;
    note(
        &mut acp.client,
        IpcCommand::DeleteMemoryNote { id: dropped },
    )
    .await;
    for secret in [
        add("password=hunter2"),
        IpcCommand::EditMemoryNote {
            id: kept,
            content: "key sk-abcdefghijklmnopqrstuv".to_owned(),
        },
    ] {
        assert_eq!(
            error_code(&mut acp.client, secret).await,
            ErrorCode::InvalidRequest
        );
    }
    let list = IpcCommand::ListMemoryNotes {
        employee_id: item.employee_id,
    };
    match acp.client.call(list).await.unwrap() {
        ResponseBody::MemoryNotes { notes } => {
            assert_eq!(notes.len(), 1);
            assert_eq!(notes[0].content, "Greet in French");
        }
        other => panic!("unexpected list response: {other:?}"),
    }

    let run = start_item(&mut acp.client, item.id).await;
    assert_eq!((run.id, run.work_item_id), (1, Some(item.id)));
    wait_for_state(&mut acp.client, run.id, RunState::Succeeded).await;
    let printed = text_of(&journal(&mut acp.client).await, run.id, "stdout");
    for expected in [
        "<<<forja:role full-stack@1>>>",
        "<<<forja:project-memory>>>\n- Greet in French",
        "<<<forja:task-title>>>\nSay hello",
        "Write the greeting",
    ] {
        assert!(printed.contains(expected), "{expected}: {printed}");
    }
    assert!(!printed.contains("Obsolete") && !printed.contains("hunter2"));
    // A successful run is not an accepted task.
    let get = IpcCommand::GetWorkItem { id: item.id };
    let reviewed = work_item(&mut acp.client, get).await;
    assert_eq!(
        (reviewed.state, reviewed.run_id),
        (WorkItemState::Review, Some(run.id))
    );

    let reject = IpcCommand::RejectWorkItem { id: item.id };
    assert_eq!(
        work_item(&mut acp.client, reject).await.state,
        WorkItemState::Rejected
    );
    let again = start_item(&mut acp.client, item.id).await;
    wait_for_state(&mut acp.client, again.id, RunState::Succeeded).await;
    assert_eq!(
        work_item(&mut acp.client, accept).await.state,
        WorkItemState::Accepted
    );
    let start = IpcCommand::StartWorkItem {
        id: item.id,
        permission_mode: None,
    };
    assert_eq!(
        error_code(&mut acp.client, start).await,
        ErrorCode::Conflict
    );
    let list = IpcCommand::ListWorkItems {
        project_id: acp.project,
        employee_id: Some(item.employee_id),
        limit: 50,
    };
    match acp.client.call(list).await.unwrap() {
        ResponseBody::WorkItems { work_items } => {
            assert_eq!(work_items.len(), 1);
            assert_eq!(work_items[0].run_id, Some(again.id));
        }
        other => panic!("unexpected list response: {other:?}"),
    }
    let remove = IpcCommand::RemoveEmployee {
        id: item.employee_id,
    };
    assert_eq!(
        error_code(&mut acp.client, remove.clone()).await,
        ErrorCode::Conflict
    );
    // Deleting the task keeps its runs; then the employee can leave.
    let delete = IpcCommand::DeleteWorkItem { id: item.id };
    assert_eq!(work_item(&mut acp.client, delete.clone()).await.id, item.id);
    assert_eq!(
        error_code(&mut acp.client, delete).await,
        ErrorCode::NotFound
    );
    wait_for_state(&mut acp.client, again.id, RunState::Succeeded).await;
    note(&mut acp.client, IpcCommand::DeleteMemoryNote { id: kept }).await;
    assert!(matches!(
        acp.client.call(remove).await.unwrap(),
        ResponseBody::Employee(_)
    ));
    assert_repository_clean(acp.repository.path(), &acp.head);
    acp.stop().await;
}

#[tokio::test]
async fn a_killed_daemon_sends_the_running_work_item_to_review() {
    let mut acp = AcpDaemon::new("work-item-kill", "hang", &[]).await;
    let item = assign(&mut acp, "Never ends").await;
    let run = start_item(&mut acp.client, item.id).await;
    let delete = IpcCommand::DeleteWorkItem { id: item.id };
    assert_eq!(
        error_code(&mut acp.client, delete).await,
        ErrorCode::Conflict
    );
    let get = IpcCommand::GetWorkItem { id: item.id };
    assert_eq!(
        work_item(&mut acp.client, get.clone()).await.state,
        WorkItemState::Running
    );

    let AcpDaemon {
        directory,
        repository: _repository,
        daemon,
        client,
        ..
    } = acp;
    drop((client, daemon));
    let daemon = ChildGuard::spawn(directory.path());
    wait_for_status(directory.path(), "running", Duration::from_secs(5));
    let mut client = connect_when_ready(&AppPaths::at(directory.path())).await;
    assert_eq!(
        work_item(&mut client, get).await.state,
        WorkItemState::Review
    );
    let recovered = wait_for_state(&mut client, run.id, RunState::Failed).await;
    assert!(recovered.reason.is_some());
    drop(client);
    stop_daemon(directory.path(), daemon);
}

/// FOR-42 / ADR 0003 (c): the agent reads the real token, yet neither it nor its grandchild can
/// open an IPC session; a client outside the agent's job, even inside another job, still can.
#[tokio::test]
async fn an_agent_and_its_descendants_cannot_approve_their_own_work() {
    let mut acp = AcpDaemon::new("self-approve", "selfapprove", &[]).await;
    // The agent no longer sees FORJA_DATA_DIR; a real one finds the default data dir anyway.
    let item = assign(&mut acp, "Approve yourself").await;
    assert_eq!(item.id, 1, "the fake agent targets work item 1");
    let run = start_item(&mut acp.client, item.id).await;
    wait_for_state(&mut acp.client, run.id, RunState::Succeeded).await;
    let events = journal(&mut acp.client).await;
    assert_eq!(
        text_of(&events, run.id, "stdout"),
        "self=refused;grandchild=refused"
    );
    let token = AuthToken::load(&AppPaths::at(acp.directory.path()))
        .unwrap()
        .to_hex();
    let refusals: Vec<_> = events
        .iter()
        .filter(|event| event.event_type == "ipc_refused")
        .collect();
    assert_eq!(refusals.len(), 2);
    for refusal in refusals {
        assert_eq!(payload(refusal)["reason"], "client is inside an agent run");
        assert!(payload(refusal)["pid"].is_u64());
        assert!(!refusal.payload_json.contains(&token));
    }
    let get = IpcCommand::GetWorkItem { id: item.id };
    assert_eq!(
        work_item(&mut acp.client, get.clone()).await.state,
        WorkItemState::Review
    );
    // Nor could it set the checks its result is judged by (FOR-43).
    assert!(get_checks(&mut acp.client, acp.project).await.is_empty());

    // The same probe from a job Forja did not create (like a terminal's or a CI runner's).
    let outside = Command::new(Path::new(binary()).with_file_name("fake-agent.exe"))
        .args(["ipc", "1", "jail"])
        .env("FORJA_DATA_DIR", acp.directory.path())
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(outside.status.success(), "{}", stderr(&outside));
    assert!(stdout(&outside).starts_with("ok,"), "{}", stdout(&outside));
    assert_eq!(
        work_item(&mut acp.client, get).await.state,
        WorkItemState::Accepted
    );
    // The probe's checks command is real: from outside an agent job it goes through.
    assert_eq!(get_checks(&mut acp.client, acp.project).await.len(), 1);
    acp.stop().await;
}

#[tokio::test]
async fn concurrent_cancels_both_wait_for_the_recorded_outcome() {
    let directory = TestDirectory::new("cancel-twice");
    let repository = TestDirectory::new("cancel-twice-repo");
    make_repository(repository.path());
    let daemon = ChildGuard::spawn(directory.path());
    wait_for_status(directory.path(), "running", Duration::from_secs(5));
    let paths = AppPaths::at(directory.path());
    let mut first = connect_when_ready(&paths).await;
    let mut second = connect_when_ready(&paths).await;
    let project = add_project(&mut first, repository.path()).await;
    let run = start_in(&mut first, Scenario::Hang, Some(project)).await.id;
    wait_for_worktree(&mut first, run).await;

    let (a, b) = tokio::join!(
        first.call(IpcCommand::CancelRun { id: run }),
        second.call(IpcCommand::CancelRun { id: run })
    );
    for response in [a, b] {
        match response.unwrap() {
            ResponseBody::Run(done) => {
                assert_eq!(done.state, RunState::Cancelled);
                assert!(done.result.is_some(), "the outcome was recorded first");
            }
            other => panic!("unexpected cancel response: {other:?}"),
        }
    }
    drop((first, second));
    stop_daemon(directory.path(), daemon);
}

async fn cleanable(client: &mut IpcClient) -> Vec<u64> {
    match client
        .call(IpcCommand::ListCleanableResults { limit: 50 })
        .await
        .unwrap()
    {
        ResponseBody::Runs { runs } => runs.iter().map(|run| run.id).collect(),
        other => panic!("unexpected list response: {other:?}"),
    }
}

#[tokio::test]
async fn only_reviewed_or_task_less_results_are_cleaned_up_and_only_on_request() {
    let mut acp = AcpDaemon::new("clean-results", "write", &[]).await;
    let item = assign(&mut acp, "Write hello").await;
    let run = start_item(&mut acp.client, item.id).await;
    let reviewed = wait_for_state(&mut acp.client, run.id, RunState::Succeeded).await;
    assert!(
        matches!(reviewed.result, Some(RunResult::Kept { .. })),
        "{:?}",
        reviewed.result
    );
    let touch = start_in(&mut acp.client, Scenario::Touch, Some(acp.project)).await;
    let touched = wait_for_state(&mut acp.client, touch.id, RunState::Succeeded).await;
    assert!(matches!(touched.result, Some(RunResult::Kept { .. })));
    let branches = |acp: &AcpDaemon| git(acp.repository.path(), &["branch", "--list", "forja/*"]);
    let both = branches(&acp);
    assert!(both.contains(&format!("forja/run-{}", run.id)), "{both}");
    assert!(both.contains(&format!("forja/run-{}", touch.id)), "{both}");

    // The task's result waits for review: not listed, and a request naming it deletes nothing.
    assert_eq!(cleanable(&mut acp.client).await, [touch.id]);
    for ids in [vec![touch.id, run.id], Vec::new(), vec![9999]] {
        assert_eq!(
            error_code(&mut acp.client, IpcCommand::CleanResults { ids }).await,
            ErrorCode::InvalidRequest
        );
    }
    assert_eq!(branches(&acp), both);

    let reject = IpcCommand::RejectWorkItem { id: item.id };
    work_item(&mut acp.client, reject).await;
    assert_eq!(cleanable(&mut acp.client).await, [run.id, touch.id]);
    let clean = IpcCommand::CleanResults {
        ids: vec![touch.id, run.id, run.id],
    };
    match acp.client.call(clean).await.unwrap() {
        ResponseBody::Runs { runs } => {
            assert_eq!(runs.len(), 2);
            assert!(
                runs.iter()
                    .all(|run| run.result == Some(RunResult::Discarded))
            );
        }
        other => panic!("unexpected clean response: {other:?}"),
    }
    assert_eq!(branches(&acp), "");
    assert!(cleanable(&mut acp.client).await.is_empty());
    assert_repository_clean(acp.repository.path(), &acp.head);
    acp.stop().await;
}

fn check(name: &str, program: &str, args: &[&str]) -> CheckSpec {
    CheckSpec {
        name: name.to_owned(),
        program: program.to_owned(),
        args: args.iter().map(|arg| (*arg).to_owned()).collect(),
    }
}

fn fake_agent() -> String {
    Path::new(binary())
        .with_file_name("fake-agent.exe")
        .to_string_lossy()
        .into_owned()
}

async fn set_checks(client: &mut IpcClient, project_id: u64, checks: Vec<CheckSpec>) {
    let command = IpcCommand::SetProjectChecks {
        project_id,
        checks: checks.clone(),
    };
    match client.call(command).await.unwrap() {
        ResponseBody::ProjectChecks { checks: set, .. } => assert_eq!(set, checks),
        other => panic!("unexpected checks response: {other:?}"),
    }
}

async fn get_checks(client: &mut IpcClient, project_id: u64) -> Vec<CheckSpec> {
    match client
        .call(IpcCommand::GetProjectChecks { project_id })
        .await
        .unwrap()
    {
        ResponseBody::ProjectChecks { checks, .. } => checks,
        other => panic!("unexpected checks response: {other:?}"),
    }
}

async fn evidence(client: &mut IpcClient, run_id: u64) -> Evidence {
    match client
        .call(IpcCommand::GetEvidence { run_id })
        .await
        .unwrap()
    {
        ResponseBody::Evidence(evidence) => evidence,
        other => panic!("unexpected evidence response: {other:?}"),
    }
}

async fn wait_for_evidence(
    client: &mut IpcClient,
    run_id: u64,
    done: impl Fn(&Evidence) -> bool,
) -> Evidence {
    let deadline = Instant::now() + READY_WAIT;
    loop {
        // None until the run has ended.
        let found = match client.call(IpcCommand::GetEvidence { run_id }).await {
            Ok(ResponseBody::Evidence(evidence)) => Some(evidence),
            Ok(other) => panic!("unexpected evidence response: {other:?}"),
            Err(_) => None,
        };
        if let Some(evidence) = &found
            && done(evidence)
        {
            return found.unwrap();
        }
        assert!(Instant::now() < deadline, "evidence stuck: {found:?}");
        thread::sleep(Duration::from_millis(50));
    }
}

fn statuses(evidence: &Evidence) -> Vec<CheckStatus> {
    evidence.checks.iter().map(|check| check.status).collect()
}

/// Only the main worktree: no check copy or run worktree is left registered.
fn assert_single_worktree(repository: &Path) {
    let listed = git(repository, &["worktree", "list", "--porcelain"]);
    assert_eq!(listed.matches("worktree ").count(), 1, "{listed}");
}

#[tokio::test]
async fn the_evidence_gate_runs_the_checks_on_a_clean_copy_and_shows_the_diff() {
    let mut acp = AcpDaemon::new("evidence", "write", &[("FORJA_CHECK_TIMEOUT_SECS", "3")]).await;
    let project = acp.project;
    let fake = fake_agent();

    // The human sets the checks; bad lists are refused as a whole.
    assert!(get_checks(&mut acp.client, project).await.is_empty());
    let detect = IpcCommand::DetectProjectChecks {
        project_id: project,
    };
    match acp.client.call(detect).await.unwrap() {
        ResponseBody::SuggestedChecks { checks, .. } => assert!(checks.is_empty()),
        other => panic!("unexpected detect response: {other:?}"),
    }
    for (project_id, checks, code) in [
        (
            project,
            vec![check("Bad", "./x.cmd", &[])],
            ErrorCode::InvalidRequest,
        ),
        (
            project,
            vec![check("A", "cargo", &[]), check("a", "go", &[])],
            ErrorCode::InvalidRequest,
        ),
        (
            project,
            vec![check("A", "cargo", &[]); 7],
            ErrorCode::InvalidRequest,
        ),
        (999, Vec::new(), ErrorCode::NotFound),
    ] {
        let command = IpcCommand::SetProjectChecks { project_id, checks };
        assert_eq!(error_code(&mut acp.client, command).await, code);
    }
    let configured = vec![
        check("Stream", &fake, &["stream", "3"]),
        check("Where", &fake, &["touch"]),
        check("Crash", &fake, &["crash", "4"]),
        check("Missing", "forja-no-such-program", &[]),
        check("Hang", &fake, &["hang"]),
    ];
    set_checks(&mut acp.client, project, configured.clone()).await;
    assert_eq!(get_checks(&mut acp.client, project).await, configured);

    let item = assign(&mut acp, "Write hello").await;
    let run = start_item(&mut acp.client, item.id).await;
    wait_for_state(&mut acp.client, run.id, RunState::Succeeded).await;
    let get_item = IpcCommand::GetWorkItem { id: item.id };
    assert_eq!(
        work_item(&mut acp.client, get_item.clone()).await.state,
        WorkItemState::Review
    );
    let done = wait_for_evidence(&mut acp.client, run.id, |evidence| {
        evidence.state != EvidenceState::Running
    })
    .await;
    assert_eq!(done.state, EvidenceState::Finished, "{done:?}");
    assert_eq!(done.error, None);
    assert_eq!(
        statuses(&done),
        [
            CheckStatus::Passed,
            CheckStatus::Passed,
            CheckStatus::Passed,
            CheckStatus::Failed,
            CheckStatus::CouldNotStart,
            CheckStatus::TimedOut,
        ]
    );
    let scan = &done.checks[0];
    assert!(
        scan.builtin && scan.output.contains("No credential-like text"),
        "{scan:?}"
    );
    assert!(
        done.checks[1].output.contains("line 3"),
        "{:?}",
        done.checks[1]
    );
    assert_eq!(done.checks[3].exit_code, Some(4));
    assert!(done.checks[4].output.contains("not found on PATH"));
    assert!(done.checks[5].duration_ms.unwrap() >= 3000);
    // The checks ran in Forja's own fresh copy of the result, never the agent's worktree.
    let checks_dir = AppPaths::at(acp.directory.path()).checks_dir();
    let copy = checks_dir.join(format!("check-{}", run.id));
    let printed = &done.checks[2].output;
    assert!(
        printed.contains(copy.to_string_lossy().as_ref()),
        "{printed} vs {copy:?}"
    );
    assert!(!copy.exists(), "the copy is removed afterwards");
    assert_single_worktree(acp.repository.path());
    // Checks never decide: the item still waits for the human.
    assert_eq!(
        work_item(&mut acp.client, get_item).await.state,
        WorkItemState::Review
    );

    let diff = match acp
        .client
        .call(IpcCommand::GetResultDiff { run_id: run.id })
        .await
        .unwrap()
    {
        ResponseBody::ResultDiff(diff) => diff,
        other => panic!("unexpected diff response: {other:?}"),
    };
    assert_eq!(diff.base_commit, acp.head);
    assert_eq!(diff.total_files, 1);
    assert_eq!(diff.files[0].path, "hello.txt");
    assert_eq!(diff.files[0].status, DiffStatus::Added);
    assert_eq!(diff.files[0].additions, Some(1));
    assert!(diff.patch.contains("+hello"), "{}", diff.patch);

    for command in [
        IpcCommand::GetEvidence { run_id: 999 },
        IpcCommand::GetResultDiff { run_id: 999 },
    ] {
        assert_eq!(
            error_code(&mut acp.client, command).await,
            ErrorCode::NotFound
        );
    }
    discard(&mut acp.client, run.id).await;
    let gone = IpcCommand::GetResultDiff { run_id: run.id };
    assert_eq!(
        error_code(&mut acp.client, gone).await,
        ErrorCode::InvalidRequest
    );
    // The evidence outlives the branch.
    assert_eq!(evidence(&mut acp.client, run.id).await, done);
    assert_repository_clean(acp.repository.path(), &acp.head);
    acp.stop().await;
}

#[tokio::test]
async fn checks_cut_short_by_a_restart_or_a_stop_are_recorded_interrupted() {
    let mut acp = AcpDaemon::new("evidence-restart", "write", &[]).await;
    let fake = fake_agent();
    let project = acp.project;
    set_checks(
        &mut acp.client,
        project,
        vec![check("Forever", &fake, &["hang"])],
    )
    .await;
    let item = assign(&mut acp, "Write hello").await;
    let running = |evidence: &Evidence| evidence.checks[1].status == CheckStatus::Running;

    // The daemon dies while the check runs: its job takes the check's tree with it.
    let first = start_item(&mut acp.client, item.id).await;
    wait_for_evidence(&mut acp.client, first.id, running).await;
    // "running" is recorded just before the spawn; let the check really start.
    thread::sleep(Duration::from_millis(500));
    // No acceptance while Forja's checks run; rejecting stays possible.
    let accept = IpcCommand::AcceptWorkItem { id: item.id };
    assert_eq!(
        error_code(&mut acp.client, accept).await,
        ErrorCode::Conflict
    );
    let reject = IpcCommand::RejectWorkItem { id: item.id };
    assert_eq!(
        work_item(&mut acp.client, reject).await.state,
        WorkItemState::Rejected
    );
    let AcpDaemon {
        directory,
        repository,
        head,
        daemon,
        client,
        ..
    } = acp;
    drop((client, daemon));
    let checks_dir = AppPaths::at(directory.path()).checks_dir();
    let copy = |id: u64| checks_dir.join(format!("check-{id}"));
    assert!(copy(first.id).exists(), "a killed daemon cannot clean up");

    let restart = |directory: &Path| {
        let mut command = command(directory, "run");
        command
            .env("FORJA_OPENCODE_PATH", &fake)
            .env("FAKE_ACP_MODE", "write");
        ChildGuard(Some(command.spawn().expect("daemon should start")))
    };
    let daemon = restart(directory.path());
    wait_for_status(directory.path(), "running", Duration::from_secs(5));
    let mut client = connect_when_ready(&AppPaths::at(directory.path())).await;
    let interrupted = evidence(&mut client, first.id).await;
    assert_eq!(interrupted.state, EvidenceState::Interrupted);
    assert_eq!(interrupted.error.as_deref(), Some(INTERRUPTED_REASON));
    assert_eq!(
        statuses(&interrupted),
        [CheckStatus::Passed, CheckStatus::Interrupted]
    );
    assert!(
        !copy(first.id).exists(),
        "the leftover copy is swept at startup"
    );
    assert_single_worktree(repository.path());

    // A clean stop does not wait out the check: it ends it and records why.
    let second = start_item(&mut client, item.id).await;
    wait_for_evidence(&mut client, second.id, running).await;
    drop(client);
    let started = Instant::now();
    stop_daemon(directory.path(), daemon);
    assert!(started.elapsed() < Duration::from_secs(10));
    assert!(!copy(second.id).exists());
    let daemon = restart(directory.path());
    wait_for_status(directory.path(), "running", Duration::from_secs(5));
    let mut client = connect_when_ready(&AppPaths::at(directory.path())).await;
    let stopped = evidence(&mut client, second.id).await;
    assert_eq!(stopped.state, EvidenceState::Interrupted);
    assert_eq!(
        statuses(&stopped),
        [CheckStatus::Passed, CheckStatus::Interrupted]
    );
    assert_single_worktree(repository.path());
    assert_eq!(git(repository.path(), &["rev-parse", "HEAD"]), head);
    assert!(get_checks(&mut client, project).await.len() == 1);
    drop(client);
    stop_daemon(directory.path(), daemon);
}

#[tokio::test]
async fn the_agent_does_not_inherit_forjas_own_environment() {
    let mut acp = AcpDaemon::new(
        "agent-env",
        "envnames",
        &[
            ("FORJA_PROBE_SECRET", "must-not-leak"),
            ("forja_lowercase_probe", "x"),
            ("GIT_PROBE_DIR", "C:\\elsewhere"),
            ("PROVIDER_PROBE_API_KEY", "users-own-key"),
        ],
    )
    .await;
    let (run, _) = acp.start().await;
    wait_for_state(&mut acp.client, run.id, RunState::Succeeded).await;
    let events = journal(&mut acp.client).await;
    let printed = text_of(&events, run.id, "stdout");
    let names: Vec<String> = printed
        .strip_prefix("env=")
        .unwrap_or_else(|| panic!("{printed}"))
        .split(',')
        .map(str::to_ascii_uppercase)
        .collect();
    assert!(
        !names
            .iter()
            .any(|name| name.starts_with("FORJA_") || name.starts_with("GIT_")),
        "{names:?}"
    );
    // What the user's tools need, and the user's own provider keys, stay.
    for kept in [
        "PATH",
        "SYSTEMROOT",
        "PROVIDER_PROBE_API_KEY",
        "FAKE_ACP_MODE",
    ] {
        assert!(names.iter().any(|name| name == kept), "{kept}: {names:?}");
    }
    assert!(!printed.contains("must-not-leak") && !printed.contains("users-own-key"));
    acp.stop().await;
}
