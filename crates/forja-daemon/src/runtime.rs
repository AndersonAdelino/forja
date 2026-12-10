//! Neutral contract between the supervisor and whatever agent runtime it drives.
//!
//! A runtime starts one agent process (literal executable and argv, never a shell), reports
//! what happens as an ordered stream of [`Event`]s ending in exactly one [`Event::End`], and
//! can be cancelled (the whole process tree dies) or shut down. `FakeAgentRuntime` is the
//! first implementation: the test-only fake agent, one process in a Job Object.
//!
//! The contract is deliberately blocking and thread based, like the rest of the daemon's
//! process handling. The event channel is bounded: a consumer that stops draining slows the
//! agent down instead of growing daemon memory.

use std::ffi::OsString;
use std::io::{self, Read};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use forja_protocol::{PendingPermission, PermissionOption};

use crate::job::{Job, spawn_in_job};
use crate::output::{MAX_EVENT_BYTES, decode};
use crate::permissions::{Answer, AnswerError};

/// Events buffered between a runtime and its consumer.
pub(crate) const EVENT_QUEUE: usize = 64;

/// How to start an agent. Nothing here is interpreted by a shell.
pub(crate) struct StartSpec {
    pub(crate) executable: PathBuf,
    pub(crate) args: Vec<OsString>,
    pub(crate) cwd: Option<PathBuf>,
    /// Added on top of [`agent_env`].
    pub(crate) env: Vec<(OsString, OsString)>,
}

/// The environment an agent (or a check) starts with: the daemon's, minus everything Forja's
/// own (`FORJA_*`) and git's redirections (`GIT_*`). A denylist, not an allowlist: the user's
/// provider keys and tool settings have open-ended names (`ANTHROPIC_API_KEY`, `OPENCODE_*`,
/// proxies, `NODE_*`) and must keep working; Forja keeps its own settings under one prefix
/// and never puts secrets (the IPC token) in the environment. See docs/SECURITY.md.
pub(crate) fn agent_env(
    vars: impl Iterator<Item = (OsString, OsString)>,
) -> Vec<(OsString, OsString)> {
    vars.filter(|(key, _)| {
        let key = key.to_string_lossy().to_ascii_uppercase();
        !key.starts_with("GIT_") && !key.starts_with("FORJA_")
    })
    .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum EndReason {
    Completed,
    /// The agent crashed, exited non-zero or could not be supervised.
    Failed,
    /// `cancel` (or `shutdown`) ended it before it finished on its own.
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct End {
    pub(crate) reason: EndReason,
    pub(crate) exit_code: Option<i32>,
    /// Human-readable detail for the run record, when there is something to say.
    pub(crate) detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Event {
    /// Text from the agent. `stream` is "stdout" or "stderr" for process runtimes.
    Message { stream: &'static str, text: String },
    ToolCall {
        /// Title when the agent gave one.
        name: String,
        /// "pending", "in_progress", "completed", "failed" or the update kind.
        status: String,
        /// Raw input or output, already capped.
        input: String,
    },
    /// A tool call that needed a permission decision (pending, then decided), or a note
    /// about the permission mode of the run. Journaled as `run_permission`.
    PermissionRequest(PermissionNote),
    /// A problem that did not end the session (the end is always [`Event::End`]).
    Error(String),
    /// Always the last event, emitted once, after everything the agent wrote.
    End(End),
}

/// What the journal keeps about one permission request. `decision` is "pending", "allowed",
/// "denied" or "mode" (a run started in a non-default mode); `source` says who or what decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PermissionNote {
    pub(crate) request_id: String,
    pub(crate) title: String,
    pub(crate) kind: String,
    pub(crate) paths: Vec<String>,
    pub(crate) options: Vec<PermissionOption>,
    pub(crate) decision: &'static str,
    pub(crate) source: String,
}

pub(crate) trait Runtime {
    type Session: Session;
    fn start(&self, spec: StartSpec) -> io::Result<(Self::Session, Receiver<Event>)>;
}

#[allow(dead_code)] // process_ids and send_prompt are exercised by the contract tests
pub(crate) trait Session: Send + Sync {
    fn pid(&self) -> u32;
    /// Processes the session currently owns (the agent and its descendants).
    fn process_ids(&self) -> io::Result<Vec<u32>>;
    /// `ErrorKind::Unsupported` for runtimes that take no input.
    fn send_prompt(&self, text: &str) -> io::Result<()>;
    /// Permission requests waiting for a human. Runtimes without any have none.
    fn pending_permissions(&self) -> Vec<PendingPermission> {
        Vec::new()
    }
    /// Answers one pending request (the runtime acts on it shortly after).
    fn answer_permission(&self, _request_id: &str, _answer: Answer) -> Result<(), AnswerError> {
        Err(AnswerError::NotFound)
    }
    /// Ends the run: the whole process tree dies (an ACP agent first gets a short grace after
    /// `session/cancel`; `shutdown` never waits). Idempotent; the stream still ends with `End`.
    fn cancel(&self);
    /// Cancels if still running and releases every thread and handle. Idempotent.
    fn shutdown(&self);
}

pub(crate) struct FakeAgentRuntime;

impl Runtime for FakeAgentRuntime {
    type Session = FakeAgentSession;

    fn start(&self, spec: StartSpec) -> io::Result<(FakeAgentSession, Receiver<Event>)> {
        let mut command = Command::new(&spec.executable);
        command
            .args(&spec.args)
            .env_clear()
            .envs(agent_env(std::env::vars_os()))
            .envs(spec.env.iter().map(|(key, value)| (key, value)))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(cwd) = &spec.cwd {
            command.current_dir(cwd);
        }
        let (mut child, job) = spawn_in_job(&mut command)?;
        let pid = child.id();
        let job = Arc::new(job);
        let cancelled = Arc::new(AtomicBool::new(false));
        let (sender, receiver) = sync_channel(EVENT_QUEUE);

        let mut readers = Vec::new();
        for (pipe, stream) in [
            (child.stdout.take().map(Pipe::Out), "stdout"),
            (child.stderr.take().map(Pipe::Err), "stderr"),
        ] {
            if let Some(pipe) = pipe {
                let sender = sender.clone();
                // On failure the dropped job below kills the agent (kill-on-close).
                readers.push(
                    thread::Builder::new()
                        .name(format!("forja-{stream}"))
                        .spawn(move || read_pipe(pipe, stream, &sender))?,
                );
            }
        }

        let waiter = {
            let (job, cancelled) = (job.clone(), cancelled.clone());
            thread::Builder::new()
                .name("forja-waiter".to_owned())
                .spawn(move || {
                    let status = child.wait();
                    // Read now: a cancel after the agent exited on its own did not cause it.
                    let stopped = cancelled.load(Ordering::SeqCst);
                    let leftover = count_leftover(&job);
                    // Kills descendants that outlived the agent, which also closes the pipes
                    // they inherited, so the readers always reach end of stream.
                    job.terminate();
                    for reader in readers {
                        let _ = reader.join();
                    }
                    // The run must not read as finished while any of its tree still lives.
                    job.wait_gone();
                    // A consumer that went away no longer needs the end.
                    let _ = sender.send(Event::End(end_of(status, leftover, stopped)));
                })?
        };
        let session = FakeAgentSession {
            pid,
            job,
            cancelled,
            waiter: Mutex::new(Some(waiter)),
        };
        Ok((session, receiver))
    }
}

enum Pipe {
    Out(std::process::ChildStdout),
    Err(std::process::ChildStderr),
}

impl Read for Pipe {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Out(pipe) => pipe.read(buffer),
            Self::Err(pipe) => pipe.read(buffer),
        }
    }
}

fn read_pipe(mut pipe: Pipe, stream: &'static str, sender: &SyncSender<Event>) {
    let mut buffer = [0_u8; MAX_EVENT_BYTES];
    let mut carry: Vec<u8> = Vec::new();
    loop {
        let start = carry.len();
        buffer[..start].copy_from_slice(&carry);
        carry.clear();
        let read = match pipe.read(&mut buffer[start..]) {
            Ok(0) | Err(_) => break,
            Ok(read) => read,
        };
        let (text, tail) = decode(&buffer[..start + read]);
        carry = tail;
        if !text.is_empty() && sender.send(Event::Message { stream, text }).is_err() {
            return;
        }
    }
    if !carry.is_empty() {
        let text = String::from_utf8_lossy(&carry).into_owned();
        let _ = sender.send(Event::Message { stream, text });
    }
}

/// Processes still in the job shortly after the agent exited. The wait matters: the agent's
/// console host is a job member that exits a moment later and is not a leftover.
pub(crate) fn count_leftover(job: &Job) -> usize {
    let deadline = Instant::now() + Duration::from_millis(200);
    loop {
        let count = job.process_ids().map_or(0, |ids| ids.len());
        if count == 0 || Instant::now() >= deadline {
            return count;
        }
        thread::sleep(Duration::from_millis(5));
    }
}

fn end_of(status: io::Result<std::process::ExitStatus>, leftover: usize, stopped: bool) -> End {
    let Ok(status) = status else {
        return End {
            reason: EndReason::Failed,
            exit_code: None,
            detail: Some("could not wait for the agent".to_owned()),
        };
    };
    let note =
        (leftover > 0).then(|| format!("{leftover} descendant process(es) terminated at exit"));
    let (reason, detail) = if stopped {
        (EndReason::Cancelled, None)
    } else if status.success() {
        (EndReason::Completed, note)
    } else {
        let exit = format!("agent exited with {status}");
        let detail = note.map_or(exit.clone(), |note| format!("{exit}; {note}"));
        (EndReason::Failed, Some(detail))
    };
    End {
        reason,
        exit_code: status.code(),
        detail,
    }
}

pub(crate) struct FakeAgentSession {
    pid: u32,
    job: Arc<Job>,
    cancelled: Arc<AtomicBool>,
    waiter: Mutex<Option<JoinHandle<()>>>,
}

impl Session for FakeAgentSession {
    fn pid(&self) -> u32 {
        self.pid
    }

    fn process_ids(&self) -> io::Result<Vec<u32>> {
        self.job.process_ids()
    }

    fn send_prompt(&self, _text: &str) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "the fake agent takes no prompt",
        ))
    }

    fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        // Job termination cannot be intercepted or ignored by the processes inside it.
        self.job.terminate();
    }

    fn shutdown(&self) {
        self.cancel();
        let waiter = self.waiter.lock().ok().and_then(|mut waiter| waiter.take());
        if let Some(waiter) = waiter {
            let _ = waiter.join();
        }
    }
}

impl Drop for FakeAgentSession {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// Reusable contract tests: run [`run_contract`] against any [`Runtime`].
#[cfg(test)]
pub(crate) mod contract {
    use std::sync::mpsc::RecvTimeoutError;

    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{OpenProcess, WaitForSingleObject};

    use super::*;

    const SYNCHRONIZE: u32 = 0x0010_0000;
    const LIMIT: Duration = Duration::from_secs(20);

    /// One spec per behavior the suite needs from the runtime under test.
    pub(crate) struct Cases {
        /// Writes "line 1\n" .. "line 5\n" to stdout, then ends successfully.
        pub(crate) stream: StartSpec,
        /// Keeps a tree of at least two descendants alive until cancelled.
        pub(crate) tree: StartSpec,
        /// Crashes (non-zero exit) after writing something.
        pub(crate) crash: StartSpec,
    }

    fn is_gone(process_id: u32) -> bool {
        // SAFETY: a plain query handle; null means the process no longer exists.
        let raw = unsafe { OpenProcess(SYNCHRONIZE, 0, process_id) };
        if raw.is_null() {
            return true;
        }
        // SAFETY: the handle is valid and has SYNCHRONIZE access; it is closed once.
        unsafe {
            let gone = WaitForSingleObject(raw, 5_000) == WAIT_OBJECT_0;
            CloseHandle(raw);
            gone
        }
    }

    /// Everything up to and including `End`, which must be the last event.
    fn drain(events: &Receiver<Event>) -> Vec<Event> {
        let mut seen = Vec::new();
        loop {
            match events.recv_timeout(LIMIT) {
                Ok(event) => {
                    let end = matches!(event, Event::End(_));
                    seen.push(event);
                    if end {
                        break;
                    }
                }
                Err(RecvTimeoutError::Timeout) => panic!("no End within {LIMIT:?}: {seen:?}"),
                Err(RecvTimeoutError::Disconnected) => panic!("stream closed without End"),
            }
        }
        assert!(
            events.recv_timeout(Duration::from_millis(200)).is_err(),
            "events arrived after End"
        );
        seen
    }

    fn end_of(events: &[Event]) -> &End {
        match events.last() {
            Some(Event::End(end)) => end,
            other => panic!("last event is not End: {other:?}"),
        }
    }

    fn stdout(events: &[Event]) -> String {
        events
            .iter()
            .filter_map(|event| match event {
                Event::Message {
                    stream: "stdout",
                    text,
                } => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    pub(crate) fn run_contract<R: Runtime>(runtime: &R, cases: Cases) {
        // Starts, emits in order, ends once with Completed, and releases everything.
        let (session, events) = runtime.start(cases.stream).expect("start");
        assert!(session.pid() > 0);
        let seen = drain(&events);
        assert_eq!(stdout(&seen), "line 1\nline 2\nline 3\nline 4\nline 5\n");
        let end = end_of(&seen);
        assert_eq!(
            (&end.reason, end.exit_code),
            (&EndReason::Completed, Some(0))
        );
        assert_eq!(
            seen.iter().filter(|e| matches!(e, Event::End(_))).count(),
            1
        );
        session.shutdown();
        session.shutdown(); // idempotent
        assert_eq!(session.process_ids().unwrap_or_default(), Vec::<u32>::new());
        if let Err(error) = session.send_prompt("hello") {
            assert_eq!(error.kind(), io::ErrorKind::Unsupported);
        }

        // A crash is an error end carrying the exit code, never a silent close.
        let (session, events) = runtime.start(cases.crash).expect("start");
        let seen = drain(&events);
        let end = end_of(&seen);
        assert_eq!(end.reason, EndReason::Failed);
        assert!(end.exit_code.is_some_and(|code| code != 0));
        assert!(end.detail.is_some());
        session.shutdown();

        // Cancel ends the whole tree and nothing leaks.
        let (session, events) = runtime.start(cases.tree).expect("start");
        let deadline = Instant::now() + LIMIT;
        let ids = loop {
            let ids = session.process_ids().expect("process ids");
            if ids.len() >= 3 {
                break ids;
            }
            assert!(Instant::now() < deadline, "tree only holds {ids:?}");
            thread::sleep(Duration::from_millis(25));
        };
        session.cancel();
        session.cancel(); // idempotent
        let seen = drain(&events);
        assert_eq!(end_of(&seen).reason, EndReason::Cancelled);
        session.shutdown();
        for id in ids {
            assert!(is_gone(id), "process {id} survived cancel");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::contract::{Cases, run_contract};
    use super::*;

    fn spec(args: &[&str]) -> StartSpec {
        // The unit test exe sits somewhere under target/<profile>; the fake agent is built
        // beside forjad.exe, in one of its ancestors.
        let exe = std::env::current_exe().expect("test exe");
        let agent = exe
            .ancestors()
            .map(|dir| dir.join("fake-agent.exe"))
            .find(|path| path.is_file())
            .expect("fake-agent.exe (run `cargo build --bins` first)");
        StartSpec {
            executable: agent,
            args: args.iter().map(OsString::from).collect(),
            cwd: None,
            env: vec![("FORJA_CONTRACT".into(), "1".into())],
        }
    }

    #[test]
    fn the_fake_agent_runtime_honours_the_contract() {
        run_contract(
            &FakeAgentRuntime,
            Cases {
                stream: spec(&["stream", "5"]),
                tree: spec(&["tree", "2"]),
                crash: spec(&["crash", "7"]),
            },
        );
    }

    #[test]
    fn a_missing_executable_is_a_start_error() {
        let mut bad = spec(&["hang"]);
        bad.executable = "does-not-exist.exe".into();
        assert!(FakeAgentRuntime.start(bad).is_err());
    }

    #[test]
    fn dropping_a_live_session_kills_its_tree() {
        let (session, events) = FakeAgentRuntime.start(spec(&["hang"])).unwrap();
        let started = Instant::now();
        drop(session);
        loop {
            match events.recv_timeout(Duration::from_secs(20)) {
                Ok(Event::End(end)) => break assert_eq!(end.reason, EndReason::Cancelled),
                Ok(_) => {}
                Err(error) => panic!("no End after drop: {error}"),
            }
        }
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn nothing_of_the_tree_is_alive_once_the_end_is_reported() {
        use windows_sys::Win32::Foundation::{CloseHandle, WAIT_TIMEOUT};
        use windows_sys::Win32::System::Threading::{OpenProcess, WaitForSingleObject};
        let mut survivors = Vec::new();
        for round in 0..20 {
            let (session, events) = FakeAgentRuntime.start(spec(&["tree", "3"])).unwrap();
            let mut pids: Vec<u32> = Vec::new();
            while pids.len() < 4 {
                if let Ok(Event::Message { text, .. }) =
                    events.recv_timeout(Duration::from_secs(20))
                {
                    pids.extend(
                        text.lines()
                            .filter_map(|l| l.strip_prefix("pid ")?.parse::<u32>().ok()),
                    );
                }
            }
            // SAFETY: SYNCHRONIZE only; closed below. Opened while alive: no pid reuse.
            let handles: Vec<_> = pids
                .iter()
                .map(|&pid| unsafe { OpenProcess(0x0010_0000, 0, pid) })
                .collect();
            session.cancel();
            while !matches!(
                events.recv_timeout(Duration::from_secs(20)),
                Ok(Event::End(_))
            ) {}
            for (i, handle) in handles.into_iter().enumerate() {
                // SAFETY: valid handle, closed once.
                unsafe {
                    if WaitForSingleObject(handle, 0) == WAIT_TIMEOUT {
                        survivors.push((round, i));
                    }
                    CloseHandle(handle);
                }
            }
        }
        assert!(
            survivors.is_empty(),
            "(round, depth) alive at End: {survivors:?}"
        );
    }
}
