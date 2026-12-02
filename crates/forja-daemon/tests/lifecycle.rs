#![cfg(windows)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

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

    let stop = command(directory.path(), "stop")
        .output()
        .expect("stop command should run");
    assert!(stop.status.success(), "{}", stderr(&stop));
    let status = daemon.wait_timeout(Duration::from_secs(5));
    assert!(status.success(), "daemon did not stop cleanly: {status}");

    let log = fs::read_to_string(directory.path().join("forjad.log")).unwrap();
    assert_eq!(log.matches("daemon started").count(), 1, "{log}");
    assert_eq!(log.matches("daemon stopped cleanly").count(), 1, "{log}");
    wait_for_status(directory.path(), "stopped", Duration::from_secs(2));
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
