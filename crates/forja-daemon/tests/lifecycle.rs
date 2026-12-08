#![cfg(windows)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use forja_core::{AppPaths, DaemonStatus, Run, RunState, Scenario, Store};
use forja_protocol::{
    Command as IpcCommand, ErrorCode, IpcClient, Request, ResponseBody, ResponsePayload,
};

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
            let mut client = IpcClient::connect(&paths).await.unwrap();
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
        // The single-instance mutex is taken before the pipe is bound, so wait for the pipe.
        let paths = AppPaths::at(directory.path());
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut client = loop {
            match IpcClient::connect(&paths).await {
                Ok(client) => break client,
                Err(error) => {
                    assert!(
                        Instant::now() < deadline,
                        "daemon never became ready: {error}"
                    );
                    thread::sleep(Duration::from_millis(25));
                }
            }
        };

        let first = start(&mut client, Scenario::Silent { ms: 1500 }).await;
        assert_eq!(first.state, RunState::Running);
        assert!(first.pid.is_some());

        let refused = error_code(
            &mut client,
            IpcCommand::StartRun {
                scenario: Scenario::Stream { lines: 1 },
            },
        )
        .await;
        assert_eq!(refused, ErrorCode::Conflict);

        let done = wait_for_state(&mut client, first.id, RunState::Succeeded).await;
        assert_eq!(done.exit_code, Some(0));

        let crashed = start(&mut client, Scenario::Crash { code: 7 }).await;
        let crashed = wait_for_state(&mut client, crashed.id, RunState::Failed).await;
        assert_eq!(crashed.exit_code, Some(7));

        assert_eq!(
            error_code(&mut client, IpcCommand::GetRun { id: 999 }).await,
            ErrorCode::NotFound
        );
        assert_eq!(
            error_code(
                &mut client,
                IpcCommand::StartRun {
                    scenario: Scenario::Flood { bytes: u64::MAX },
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

async fn start(client: &mut IpcClient, scenario: Scenario) -> Run {
    match client
        .call(IpcCommand::StartRun { scenario })
        .await
        .unwrap()
    {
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
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match client.call(IpcCommand::GetRun { id }).await.unwrap() {
            ResponseBody::Run(run) if run.state == expected => return run,
            ResponseBody::Run(run) => {
                assert!(Instant::now() < deadline, "run stuck in {:?}", run.state);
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
