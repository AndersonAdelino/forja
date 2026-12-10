//! ACP (Agent Client Protocol) runtime: one `opencode acp` process per run, speaking
//! newline-delimited JSON-RPC 2.0 over stdio. See docs/adr/0002-acp-opencode.md for the
//! measured facts this follows.
//!
//! The process runs in a Job Object like every other runtime. A driver thread performs the
//! handshake (`initialize`, `session/new`, model selection), waits for the prompt, runs
//! `session/prompt` and maps `session/update` notifications to [`Event`]s. A waiter thread
//! owns the process and always emits the single final [`Event::End`].
//!
//! Permission requests follow the run's [`Mode`] (see permissions.rs and docs/SECURITY.md):
//! allowed by rule, or kept in a [`Book`] until a human answers, the timeout denies them, or
//! the run is cancelled or ends. Nothing here reads or logs credentials.

use std::ffi::OsString;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use forja_protocol::PendingPermission;

use crate::job::{Job, spawn_in_job};
use crate::permissions::{
    Answer, AnswerError, Ask, Book, Entry, Mode, Resolution, Verdict, Want, decide, reply,
};
use crate::runtime::{
    EVENT_QUEUE, End, EndReason, Event, PermissionNote, Runtime, Session, StartSpec, count_leftover,
};

pub(crate) const DEFAULT_MODEL: &str = "opencode-go/deepseek-v4.1-flash";
/// Longest accepted line from the agent (updates reach 45 KB); a longer one fails the run.
const MAX_LINE_BYTES: usize = 1 << 20;
/// Non-JSON lines tolerated per run (opencode may print the odd stray line); more fails it.
const MAX_STRAY_LINES: usize = 50;
/// Last bytes of the agent's stderr kept for the failure reason.
const STDERR_TAIL_BYTES: usize = 4096;
/// Stderr lines mentioning any of these (case-insensitive) never reach a reason.
const SECRET_WORDS: [&str; 4] = ["key", "token", "secret", "authorization"];
/// Longest text of one `Message` event; the rest of that chunk is dropped.
// ponytail: truncates instead of splitting; the journal has its own per-run budget anyway.
const MAX_MESSAGE_BYTES: usize = 16 * 1024;
const MAX_TOOL_BYTES: usize = 2048;
/// How long the process may outlive a finished session (stdin closed) before it is killed.
const EXIT_GRACE: Duration = Duration::from_secs(5);

/// Hang policy. Every wait for the agent ends within these, or the run fails and the tree dies.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Limits {
    /// No ACP message at all for this long (`FORJA_AGENT_IDLE_SECS`).
    pub(crate) idle: Duration,
    /// Whole run, handshake included (`FORJA_AGENT_MAX_SECS`).
    pub(crate) max: Duration,
    /// One handshake step (`FORJA_AGENT_STEP_SECS`).
    pub(crate) step: Duration,
    /// After `session/cancel`, how long the agent gets before the tree is killed.
    pub(crate) grace: Duration,
    /// An unanswered permission request is denied after this (`FORJA_PERMISSION_TIMEOUT_SECS`).
    pub(crate) permission: Duration,
}

/// How often a driver that waits for a human looks for an answer or an expired request.
const PERMISSION_POLL: Duration = Duration::from_millis(100);

impl Default for Limits {
    fn default() -> Self {
        Self {
            idle: Duration::from_secs(120),
            max: Duration::from_secs(30 * 60),
            step: Duration::from_secs(60),
            grace: Duration::from_secs(3),
            permission: Duration::from_secs(120),
        }
    }
}

impl Limits {
    pub(crate) fn from_env() -> Self {
        let default = Self::default();
        let secs = |name: &str, fallback: Duration| {
            std::env::var(name)
                .ok()
                .and_then(|value| value.trim().parse::<u64>().ok())
                .filter(|secs| *secs > 0)
                .map_or(fallback, Duration::from_secs)
        };
        Self {
            idle: secs("FORJA_AGENT_IDLE_SECS", default.idle),
            max: secs("FORJA_AGENT_MAX_SECS", default.max),
            step: secs("FORJA_AGENT_STEP_SECS", default.step),
            grace: secs("FORJA_AGENT_CANCEL_GRACE_SECS", default.grace),
            permission: secs("FORJA_PERMISSION_TIMEOUT_SECS", default.permission),
        }
    }
}

pub(crate) struct AcpRuntime {
    pub(crate) model: String,
    pub(crate) limits: Limits,
    pub(crate) mode: Mode,
    /// Sent once the session is ready. `None` waits for [`Session::send_prompt`].
    pub(crate) prompt: Option<String>,
}

enum Input {
    Line(Value),
    /// A dropped payload line: proof of life only.
    Noise,
    /// The output is not a usable ACP stream; the run fails with this reason.
    Garbage(String),
    Eof,
    Prompt(String),
    Cancel,
}

enum Outcome {
    Completed,
    Cancelled(String),
    Failed(String),
}

impl Runtime for AcpRuntime {
    type Session = AcpSession;

    fn start(&self, spec: StartSpec) -> io::Result<(AcpSession, Receiver<Event>)> {
        let mut command = Command::new(&spec.executable);
        command
            .args(&spec.args)
            .env_clear()
            .envs(crate::runtime::agent_env(std::env::vars_os()))
            .envs(spec.env.iter().map(|(key, value)| (key, value)))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(cwd) = &spec.cwd {
            command.current_dir(cwd);
        }
        let cwd = match &spec.cwd {
            Some(cwd) => cwd.clone(),
            None => std::env::current_dir()?,
        };
        let (mut child, job) = spawn_in_job(&mut command)?;
        let pid = child.id();
        let job = Arc::new(job);
        // Set once by `cancel`; also tells the waiter when the grace period started.
        let cancel_at = Arc::new(Mutex::new(None::<Instant>));
        let kill_now = Arc::new(AtomicBool::new(false));
        let (events, receiver) = sync_channel(EVENT_QUEUE);
        let (input, inputs) = sync_channel(EVENT_QUEUE);
        let book = Arc::new(Book::default());

        // On any failure below the dropped job kills the agent (kill-on-close).
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| io::Error::other("no stdin"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("no stdout"))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| io::Error::other("no stderr"))?;
        if let Some(prompt) = &self.prompt {
            let _ = input.try_send(Input::Prompt(prompt.clone()));
        }
        let reader = {
            let input = input.clone();
            thread::Builder::new()
                .name("forja-acp-read".to_owned())
                .spawn(move || read_lines(stdout, &input))?
        };
        let tail = Arc::new(Mutex::new(Tail::default()));
        let drain = {
            let tail = tail.clone();
            thread::Builder::new()
                .name("forja-acp-err".to_owned())
                .spawn(move || drain_stderr(stderr, &tail))?
        };
        let driver = {
            let now = Instant::now();
            let driver = Driver {
                stdin,
                inputs,
                events: events.clone(),
                next_id: 0,
                session_id: String::new(),
                pending_prompt: None,
                limits: self.limits,
                started: now,
                last: now,
                cancelling: false,
                denied: false,
                kill_now: kill_now.clone(),
                book: book.clone(),
                mode: self.mode,
                worktree: cwd.clone(),
            };
            let (model, cwd) = (self.model.clone(), cwd.to_string_lossy().into_owned());
            thread::Builder::new()
                .name("forja-acp-drive".to_owned())
                .spawn(move || driver.drive(&model, &cwd))?
        };
        let waiter = {
            let (job, cancel_at) = (job.clone(), cancel_at.clone());
            let Limits { grace, max, .. } = self.limits;
            // Past the driver's own overall deadline: only a driver stuck outside its loop.
            let overdue_at = Instant::now() + max + grace;
            thread::Builder::new()
                .name("forja-acp-wait".to_owned())
                .spawn(move || {
                    let (status, forced, overdue) = wait_for_exit(
                        &mut child, &job, &driver, &cancel_at, &kill_now, grace, overdue_at,
                    );
                    let stopped = cancel_at.lock().is_ok_and(|at| at.is_some());
                    let leftover = count_leftover(&job);
                    // Also closes pipes inherited by descendants, so the readers finish.
                    job.terminate();
                    let _ = reader.join();
                    let _ = drain.join();
                    // The run must not read as finished while any of its tree still lives.
                    job.wait_gone();
                    let outcome = driver
                        .join()
                        .unwrap_or_else(|_| Outcome::Failed("the ACP driver panicked".to_owned()));
                    // The driver's own message would only be the broken pipe the kill caused.
                    let outcome = if overdue {
                        Outcome::Failed(format!(
                            "agent run timeout: still running after {} s",
                            max.as_secs()
                        ))
                    } else {
                        outcome
                    };
                    let tail = tail.lock().map(|tail| tail.redacted()).unwrap_or_default();
                    let end = end_of(status, outcome, leftover, stopped, forced, &tail);
                    let _ = events.send(Event::End(end));
                })?
        };
        let session = AcpSession {
            pid,
            job,
            cancel_at,
            input,
            book,
            waiter: Mutex::new(Some(waiter)),
        };
        Ok((session, receiver))
    }
}

/// Waits for the agent to exit. The tree is killed (the flag says so) when the driver gave
/// up on the run, when the cancel grace ran out, when a process outstays [`EXIT_GRACE`]
/// after the driver finished (stdin closed), or when the driver is still busy at `overdue_at`
/// (it can block writing to an agent that stopped reading; the second flag says so).
fn wait_for_exit(
    child: &mut std::process::Child,
    job: &Job,
    driver: &JoinHandle<Outcome>,
    cancel_at: &Mutex<Option<Instant>>,
    kill_now: &AtomicBool,
    grace: Duration,
    overdue_at: Instant,
) -> (io::Result<ExitStatus>, bool, bool) {
    let mut done_at: Option<Instant> = None;
    let mut gave_up_at: Option<Instant> = None;
    let mut forced = false;
    let mut overdue = false;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return (Ok(status), forced, overdue),
            Ok(None) => {}
            Err(error) => return (Err(error), forced, overdue),
        }
        if !forced && !driver.is_finished() && Instant::now() >= overdue_at {
            overdue = true;
            forced = true;
            job.terminate();
        }
        let grace_over = cancel_at
            .lock()
            .is_ok_and(|at| at.is_some_and(|at| at.elapsed() > grace));
        // A short moment first: an agent that is already exiting keeps its own exit status.
        let given_up = kill_now.load(Ordering::SeqCst)
            && gave_up_at.get_or_insert_with(Instant::now).elapsed() > Duration::from_millis(300);
        if !forced && (grace_over || given_up) {
            forced = true;
            job.terminate();
        }
        if driver.is_finished()
            && !forced
            && done_at.get_or_insert_with(Instant::now).elapsed() > EXIT_GRACE
        {
            forced = true;
            job.terminate();
        }
        thread::sleep(Duration::from_millis(10));
    }
}

fn end_of(
    status: io::Result<ExitStatus>,
    outcome: Outcome,
    leftover: usize,
    stopped: bool,
    forced: bool,
    stderr: &str,
) -> End {
    let Ok(status) = status else {
        return End {
            reason: EndReason::Failed,
            exit_code: None,
            detail: Some("could not wait for the agent".to_owned()),
        };
    };
    let exit_code = status.code();
    let (reason, detail) = if stopped {
        (EndReason::Cancelled, None)
    } else {
        match outcome {
            Outcome::Cancelled(note) => (EndReason::Cancelled, Some(note)),
            Outcome::Failed(message) if status.success() || forced => {
                (EndReason::Failed, Some(message))
            }
            Outcome::Failed(message) => (
                EndReason::Failed,
                Some(format!("{message}; agent exited with {status}")),
            ),
            Outcome::Completed if forced => (
                EndReason::Completed,
                Some("the agent did not exit after the session closed and was terminated".into()),
            ),
            Outcome::Completed if !status.success() => (
                EndReason::Failed,
                Some(format!("agent exited with {status}")),
            ),
            Outcome::Completed => (
                EndReason::Completed,
                (leftover > 0)
                    .then(|| format!("{leftover} descendant process(es) terminated at exit")),
            ),
        }
    };
    let detail = match (&reason, stderr.is_empty()) {
        (EndReason::Failed, false) => Some(match detail {
            Some(detail) => format!("{detail}; stderr: {stderr}"),
            None => format!("stderr: {stderr}"),
        }),
        _ => detail,
    };
    End {
        reason,
        exit_code,
        detail,
    }
}

/// The last [`STDERR_TAIL_BYTES`] of the agent's stderr.
#[derive(Default)]
struct Tail {
    bytes: Vec<u8>,
    /// Older bytes were dropped, so the first line is probably cut.
    cut: bool,
}

impl Tail {
    fn push(&mut self, chunk: &[u8]) {
        self.bytes.extend_from_slice(chunk);
        if self.bytes.len() > STDERR_TAIL_BYTES {
            self.bytes.drain(..self.bytes.len() - STDERR_TAIL_BYTES);
            self.cut = true;
        }
    }

    /// One line of text for a failure reason: lines that could carry a credential are dropped.
    fn redacted(&self) -> String {
        let text = String::from_utf8_lossy(&self.bytes);
        let mut lines = text.lines();
        if self.cut {
            lines.next();
        }
        lines
            .map(str::trim)
            .filter(|line| {
                let lower = line.to_lowercase();
                !line.is_empty() && !SECRET_WORDS.iter().any(|word| lower.contains(word))
            })
            .collect::<Vec<_>>()
            .join(" | ")
    }
}

fn drain_stderr(mut stderr: std::process::ChildStderr, tail: &Mutex<Tail>) {
    let mut buffer = [0_u8; 1024];
    while let Ok(read) = stderr.read(&mut buffer) {
        if read == 0 {
            break;
        }
        if let Ok(mut tail) = tail.lock() {
            tail.push(&buffer[..read]);
        }
    }
}

/// Parses stdout lines into messages. Payload lines the driver never needs (the huge
/// `available_commands_update` / `config_option_update`) are dropped here. An oversized line
/// or a flood of non-JSON lines is not an ACP stream: it fails the run.
fn read_lines(stdout: ChildStdout, input: &SyncSender<Input>) {
    let mut reader = BufReader::new(stdout);
    let mut line = Vec::new();
    let mut strays = 0;
    loop {
        line.clear();
        let read = (&mut reader)
            .take(MAX_LINE_BYTES as u64 + 1)
            .read_until(b'\n', &mut line);
        let Ok(read) = read else { break };
        if read == 0 {
            break;
        }
        if line.last() != Some(&b'\n') && read > MAX_LINE_BYTES {
            let _ = input.send(Input::Garbage(format!(
                "the agent sent a line over {MAX_LINE_BYTES} bytes"
            )));
            return;
        }
        let message = match serde_json::from_slice::<Value>(&line) {
            Ok(value) if value.is_object() => {
                if is_noise(&value) {
                    Input::Noise
                } else {
                    Input::Line(value)
                }
            }
            _ => {
                strays += 1;
                if strays > MAX_STRAY_LINES {
                    let _ = input.send(Input::Garbage(format!(
                        "the agent sent more than {MAX_STRAY_LINES} non-JSON lines"
                    )));
                    return;
                }
                continue;
            }
        };
        if input.send(message).is_err() {
            return;
        }
    }
    let _ = input.send(Input::Eof);
}

fn is_noise(message: &Value) -> bool {
    message["method"] == "session/update"
        && matches!(
            message["params"]["update"]["sessionUpdate"].as_str(),
            Some("available_commands_update" | "config_option_update")
        )
}

struct Driver {
    stdin: ChildStdin,
    inputs: Receiver<Input>,
    events: SyncSender<Event>,
    next_id: u64,
    session_id: String,
    pending_prompt: Option<String>,
    limits: Limits,
    started: Instant,
    /// Last message from the agent (or the last request sent to it).
    last: Instant,
    /// A cancel was requested; `session/cancel` is sent once a session exists.
    cancelling: bool,
    /// A permission request was answered with anything but an allow.
    denied: bool,
    /// Tells the waiter to kill the tree now: the run is over and nothing will clean up.
    kill_now: Arc<AtomicBool>,
    /// Permission requests waiting for a human.
    book: Arc<Book>,
    mode: Mode,
    /// Where `auto_edits` proves paths inside.
    worktree: PathBuf,
}

type Reply = Result<Value, Value>;

impl Driver {
    // Dropping `self` at the end closes stdin, which is how opencode is asked to exit.
    fn drive(mut self, model: &str, cwd: &str) -> Outcome {
        let outcome = match self.session(model, cwd) {
            Ok(outcome) => outcome,
            Err(message) => {
                // The run is lost either way; do not wait for an agent that may be stuck.
                self.kill_now.store(true, Ordering::SeqCst);
                if !self.cancelling {
                    let _ = self.events.send(Event::Error(message.clone()));
                }
                Outcome::Failed(message)
            }
        };
        // Whatever still waits for a human is moot: close the book (late answers are refused)
        // and record the denial before the final `End`.
        self.deny_all(true, "run_ended");
        outcome
    }

    fn session(&mut self, model: &str, cwd: &str) -> Result<Outcome, String> {
        // Offer v2 (opencode 1.19 answers v1 anyway); fall back to v1 on an error.
        let mut reply = self.call_raw("initialize", init_params(2))?;
        if reply.is_err() {
            reply = self.call_raw("initialize", init_params(1))?;
        }
        let version = reply.map_err(|e| failure("initialize", &e))?["protocolVersion"]
            .as_u64()
            .unwrap_or(1);
        if !(1..=2).contains(&version) {
            return Err(format!("unsupported ACP protocol version {version}"));
        }
        self.announce_mode();
        let created = self.call("session/new", json!({"cwd": cwd, "mcpServers": []}))?;
        self.session_id = created["sessionId"]
            .as_str()
            .ok_or("session/new returned no sessionId")?
            .to_owned();
        let selected = json!({"sessionId": self.session_id, "configId": "model", "value": model});
        self.call("session/set_config_option", selected)?;

        let Some(text) = self.await_prompt()? else {
            return Ok(Outcome::Completed);
        };
        let params =
            json!({"sessionId": self.session_id, "prompt": [{"type": "text", "text": text}]});
        let result = self
            .request("session/prompt", params, None)?
            .map_err(|e| failure("session/prompt", &e))?;
        Ok(match result["stopReason"].as_str() {
            Some("end_turn") => Outcome::Completed,
            // OpenCode 2 ends the turn `cancelled` when a permission is refused (1.x went on to
            // `end_turn`). Nobody cancelled this run, so it is a failure with that reason.
            Some("cancelled") if self.denied && !self.cancelling => {
                Outcome::Failed("the agent stopped after a permission was denied".to_owned())
            }
            Some("cancelled") => Outcome::Cancelled("the agent reported cancelled".to_owned()),
            // Agent text, like an error message: bounded and masked before it is a reason.
            other => Outcome::Failed(format!(
                "agent stopped: {}",
                crate::output::redact(&cap(other.unwrap_or("no stopReason"), MAX_TOOL_BYTES))
            )),
        })
    }

    fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.call_raw(method, params)?
            .map_err(|e| failure(method, &e))
    }

    /// A handshake step: limited by the step timeout on top of the run-wide ones.
    fn call_raw(&mut self, method: &str, params: Value) -> Result<Reply, String> {
        let step = self.limits.step;
        self.request(method, params, Some(step))
    }

    /// `session/cancel` is a notification; the prompt then answers `cancelled`.
    fn on_cancel(&mut self) {
        self.cancelling = true;
        self.deny_all(false, "cancel");
        if !self.session_id.is_empty() {
            let note = json!({"jsonrpc": "2.0", "method": "session/cancel",
                              "params": {"sessionId": self.session_id}});
            let _ = self.write(&note);
        }
    }

    /// The prompt, or `None` when the session was dropped before one came.
    fn await_prompt(&mut self) -> Result<Option<String>, String> {
        loop {
            if let Some(prompt) = self.pending_prompt.take() {
                return Ok(Some(prompt));
            }
            match self.inputs.recv() {
                Ok(Input::Prompt(prompt)) => return Ok(Some(prompt)),
                Ok(Input::Line(message)) => {
                    self.handle(&message, 0)?;
                }
                Ok(Input::Noise) => {}
                Ok(Input::Garbage(message)) => return Err(message),
                Ok(Input::Cancel) => return Ok(None),
                Ok(Input::Eof) => return Err("the agent closed before a prompt arrived".into()),
                Err(_) => return Ok(None),
            }
        }
    }

    /// Sends a request and serves the agent until its response arrives.
    fn request(
        &mut self,
        method: &str,
        params: Value,
        limit: Option<Duration>,
    ) -> Result<Reply, String> {
        self.next_id += 1;
        let id = self.next_id;
        self.write(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))?;
        self.last = Instant::now();
        let step_deadline = limit.map(|limit| Instant::now() + limit);
        loop {
            self.settle_permissions()?;
            let overall = self.started + self.limits.max;
            // Waiting for a human is not idleness: the idle clock stops while a permission
            // is pending (the overall limit still runs) and restarts when it is decided.
            let waiting = self.book.is_waiting();
            let mut deadline = if waiting {
                overall.min(Instant::now() + PERMISSION_POLL)
            } else {
                overall.min(self.last + self.limits.idle)
            };
            if let Some(step) = step_deadline {
                deadline = deadline.min(step);
            }
            let input = match self
                .inputs
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            {
                Ok(input) => input,
                Err(RecvTimeoutError::Timeout) => {
                    let now = Instant::now();
                    if waiting && now < overall && step_deadline.is_none_or(|step| now < step) {
                        continue;
                    }
                    return Err(if now >= overall {
                        format!(
                            "agent run timeout: still running after {} s",
                            self.limits.max.as_secs()
                        )
                    } else if step_deadline.is_some_and(|step| now >= step) {
                        format!("timed out waiting for {method}")
                    } else {
                        format!(
                            "agent idle timeout: no message for {} s during {method}",
                            self.limits.idle.as_secs()
                        )
                    });
                }
                Err(RecvTimeoutError::Disconnected) => return Err("session dropped".to_owned()),
            };
            self.last = Instant::now();
            match input {
                Input::Line(message) => {
                    if let Some(reply) = self.handle(&message, id)? {
                        return Ok(reply);
                    }
                }
                Input::Noise => {}
                Input::Garbage(message) => return Err(message),
                Input::Prompt(prompt) => {
                    if method != "session/prompt" {
                        self.pending_prompt = Some(prompt);
                    }
                }
                Input::Cancel => {
                    self.on_cancel();
                    if method != "session/prompt" {
                        return Err("cancelled".to_owned());
                    }
                }
                Input::Eof => {
                    return Err(format!("the agent closed the connection during {method}"));
                }
            }
        }
    }

    /// Handles one message from the agent; returns the reply to request `wanted`, if this is it.
    fn handle(&mut self, message: &Value, wanted: u64) -> Result<Option<Reply>, String> {
        if let Some(method) = message["method"].as_str() {
            match (method, message.get("id")) {
                ("session/update", None) => self.on_update(&message["params"]["update"]),
                (_, None) => {}
                ("session/request_permission", Some(id)) => {
                    self.on_permission(id, &message["params"], wanted)?;
                }
                (_, Some(id)) => self.write(&json!({
                    "jsonrpc": "2.0", "id": id,
                    "error": {"code": -32601, "message": "method not supported"}
                }))?,
            }
            return Ok(None);
        }
        if wanted == 0 || message["id"].as_u64() != Some(wanted) {
            return Ok(None);
        }
        Ok(Some(match message.get("error") {
            Some(error) => Err(error.clone()),
            None => Ok(message["result"].clone()),
        }))
    }

    /// Allowed by the mode, or kept until a human answers. Anything unclear is a denial.
    fn on_permission(&mut self, rpc_id: &Value, params: &Value, wanted: u64) -> Result<(), String> {
        let ask = Ask::parse(params);
        let entry = |ask: Ask| Entry::detached(rpc_id.clone(), ask);
        // The run is ending: nothing it asks for from now on is needed, whatever the mode.
        if self.cancelling {
            return self.resolve(&entry(ask), Want::Cancelled, "cancel");
        }
        match decide(self.mode, &self.worktree, &ask) {
            Verdict::Allow(source) => self.resolve(&entry(ask), Want::Allow { once: true }, source),
            // No request is in flight (before the prompt): nobody could be waiting for it.
            Verdict::Ask if wanted == 0 => self.resolve(&entry(ask), Want::Deny, "no_prompt"),
            Verdict::Ask => match self
                .book
                .add(rpc_id.clone(), ask.clone(), self.limits.permission)
            {
                Some(id) => {
                    let _ = self.events.send(Event::PermissionRequest(note(
                        &id, &ask, "pending", "mode:ask",
                    )));
                    Ok(())
                }
                None => self.resolve(&entry(ask), Want::Deny, "limit"),
            },
        }
    }

    /// Answers the agent and journals the decision. The journal is written even when the
    /// agent can no longer be reached.
    fn resolve(&mut self, entry: &Entry, want: Want, source: &str) -> Result<(), String> {
        let (result, allowed) = reply(&entry.ask.options, want);
        // A wanted allow that found no allow option was turned into a denial.
        let source = match (want, allowed) {
            (Want::Allow { .. }, false) => "no_allow_option",
            _ => source,
        };
        self.last = Instant::now();
        let written = self.write(&json!({"jsonrpc": "2.0", "id": entry.rpc_id, "result": result}));
        self.denied |= !allowed;
        let decision = if allowed { "allowed" } else { "denied" };
        let _ = self.events.send(Event::PermissionRequest(note(
            &entry.id, &entry.ask, decision, source,
        )));
        written
    }

    /// Applies the answers given since the last call and the expiry of unanswered requests.
    fn settle_permissions(&mut self) -> Result<(), String> {
        for (entry, how) in self.book.settle() {
            let (want, source) = match how {
                Resolution::Answered(answer) => (Want::from(answer), "user"),
                Resolution::TimedOut => (Want::Deny, "timeout"),
            };
            self.resolve(&entry, want, source)?;
        }
        Ok(())
    }

    /// Denies everything pending with ACP's `cancelled` outcome; `close` also refuses more.
    fn deny_all(&mut self, close: bool, source: &str) {
        for entry in self.book.drain(close) {
            let _ = self.resolve(&entry, Want::Cancelled, source);
        }
    }

    /// Non-default modes are recorded once, before anything runs.
    fn announce_mode(&self) {
        if self.mode != Mode::Supervised {
            let ask = Ask::parse(&json!({"toolCall": {
                "title": format!("permission mode {}", self.mode.as_str()), "kind": "mode"}}));
            let _ = self.events.send(Event::PermissionRequest(note(
                "mode",
                &ask,
                "mode",
                self.mode.as_str(),
            )));
        }
    }

    fn on_update(&self, update: &Value) {
        let event = match update["sessionUpdate"].as_str() {
            Some("agent_message_chunk") if update["content"]["type"] == "text" => update["content"]
                ["text"]
                .as_str()
                .map(|text| Event::Message {
                    stream: "stdout",
                    text: cap(text, MAX_MESSAGE_BYTES),
                }),
            Some(kind @ ("tool_call" | "tool_call_update")) => {
                let name = update["title"]
                    .as_str()
                    .or(update["toolCallId"].as_str())
                    .unwrap_or("tool");
                let data = if update["rawOutput"].is_null() {
                    &update["rawInput"]
                } else {
                    &update["rawOutput"]
                };
                let status = update["status"].as_str().unwrap_or(kind);
                Some(Event::ToolCall {
                    name: cap(name, MAX_TOOL_BYTES),
                    status: cap(status, 64),
                    input: cap(&data.to_string(), MAX_TOOL_BYTES),
                })
            }
            // Thoughts, usage, plans and the rest are not surfaced yet.
            _ => None,
        };
        if let Some(event) = event {
            let _ = self.events.send(event);
        }
    }

    fn write(&mut self, message: &Value) -> Result<(), String> {
        writeln!(self.stdin, "{message}")
            .and_then(|()| self.stdin.flush())
            .map_err(|error| format!("could not write to the agent: {error}"))
    }
}

fn init_params(version: u32) -> Value {
    json!({
        "protocolVersion": version,
        "clientCapabilities": {"fs": {"readTextFile": false, "writeTextFile": false}, "terminal": false},
        "clientInfo": {"name": "forja", "version": env!("CARGO_PKG_VERSION")}
    })
}

fn note(id: &str, ask: &Ask, decision: &'static str, source: &str) -> PermissionNote {
    PermissionNote {
        request_id: id.to_owned(),
        title: ask.title.clone(),
        kind: ask.kind.clone(),
        paths: ask.paths.clone(),
        options: ask.options.clone(),
        decision,
        source: source.to_owned(),
    }
}

/// The agent's error text ends up in the run's reason, which is stored and shown unmasked.
fn failure(method: &str, error: &Value) -> String {
    let message = error["message"].as_str().unwrap_or("unknown error");
    let message = crate::output::redact(&cap(message, MAX_TOOL_BYTES));
    format!("{method} failed: {message}")
}

fn cap(text: &str, max: usize) -> String {
    let mut end = max.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

pub(crate) struct AcpSession {
    pid: u32,
    job: Arc<Job>,
    cancel_at: Arc<Mutex<Option<Instant>>>,
    input: SyncSender<Input>,
    book: Arc<Book>,
    waiter: Mutex<Option<JoinHandle<()>>>,
}

impl Session for AcpSession {
    fn pid(&self) -> u32 {
        self.pid
    }

    fn process_ids(&self) -> io::Result<Vec<u32>> {
        self.job.process_ids()
    }

    fn send_prompt(&self, text: &str) -> io::Result<()> {
        self.input
            .try_send(Input::Prompt(text.to_owned()))
            .map_err(|error| match error {
                TrySendError::Full(_) => io::Error::new(io::ErrorKind::WouldBlock, "busy"),
                TrySendError::Disconnected(_) => {
                    io::Error::new(io::ErrorKind::Unsupported, "the session has ended")
                }
            })
    }

    fn pending_permissions(&self) -> Vec<PendingPermission> {
        self.book.list()
    }

    fn answer_permission(&self, request_id: &str, answer: Answer) -> Result<(), AnswerError> {
        self.book.answer(request_id, answer)
    }

    /// Graceful: `session/cancel`, then the tree dies when the grace period runs out. The
    /// run ends Cancelled either way. Never blocks.
    fn cancel(&self) {
        if self.mark_cancelled() && self.input.try_send(Input::Cancel).is_err() {
            self.job.terminate();
        }
    }

    fn shutdown(&self) {
        self.hard_cancel();
        let waiter = self.waiter.lock().ok().and_then(|mut waiter| waiter.take());
        if let Some(waiter) = waiter {
            let _ = waiter.join();
        }
    }
}

impl AcpSession {
    /// Records the first cancel (the grace period runs from it); false for any later one.
    fn mark_cancelled(&self) -> bool {
        let Ok(mut at) = self.cancel_at.lock() else {
            return true;
        };
        let first = at.is_none();
        at.get_or_insert_with(Instant::now);
        first
    }

    fn hard_cancel(&self) {
        self.mark_cancelled();
        self.job.terminate();
    }
}

impl Drop for AcpSession {
    fn drop(&mut self) {
        self.hard_cancel();
    }
}

/// The real `opencode.exe`: `FORJA_OPENCODE_PATH`, else the first folder of PATH, then of the
/// usual install folders (see [`install_dirs`]), that holds `opencode.exe` or a `.cmd` shim
/// pointing at one. A shim is only read to find the program; nothing runs through a shell.
pub(crate) fn resolve_opencode() -> io::Result<PathBuf> {
    let mut dirs: Vec<PathBuf> =
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).collect();
    dirs.extend(install_dirs(|name| std::env::var_os(name)));
    resolve_in(std::env::var_os("FORJA_OPENCODE_PATH"), &dirs)
}

/// Where OpenCode's installers put it on Windows, for when that folder is not on the daemon's
/// PATH (the official install script only edits bash's PATH, and an installer's PATH change
/// reaches only processes started after it).
fn install_dirs(var: impl Fn(&str) -> Option<OsString>) -> Vec<PathBuf> {
    let under = |name: &str, rest: &str| var(name).map(|base| PathBuf::from(base).join(rest));
    [
        // https://opencode.ai/install and /v2/install: $HOME/.opencode/bin.
        under("USERPROFILE", r".opencode\bin"),
        // npm (opencode-ai, @opencode/cli), pnpm, bun global bins.
        under("APPDATA", "npm"),
        var("PNPM_HOME").map(PathBuf::from),
        under("LOCALAPPDATA", "pnpm"),
        under("USERPROFILE", r".bun\bin"),
        // Package manager shims (not supported by OpenCode, but people use them).
        var("SCOOP").map(|scoop| PathBuf::from(scoop).join("shims")),
        under("USERPROFILE", r"scoop\shims"),
        under("LOCALAPPDATA", r"Microsoft\WinGet\Links"),
        var("ChocolateyInstall").map(|choco| PathBuf::from(choco).join("bin")),
        under("ProgramData", r"chocolatey\bin"),
    ]
    .into_iter()
    .flatten()
    .collect()
}

fn resolve_in(override_path: Option<OsString>, dirs: &[PathBuf]) -> io::Result<PathBuf> {
    if let Some(explicit) = override_path.filter(|value| !value.is_empty()) {
        let explicit = PathBuf::from(explicit);
        return if explicit.is_file() {
            Ok(explicit)
        } else {
            Err(io::Error::new(
                io::ErrorKind::NotFound,
                "FORJA_OPENCODE_PATH is not a file",
            ))
        };
    }
    for dir in dirs.iter().filter(|dir| dir.is_absolute()) {
        // A `.cmd` shim first: in npm's folder `opencode.exe` is not there, and elsewhere the
        // shim's target is the real program rather than a launcher.
        if let Some(exe) = shim_target(dir) {
            return Ok(exe);
        }
        if dir.join("opencode.exe").is_file() {
            return Ok(dir.join("opencode.exe"));
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "opencode was not found (install it or set FORJA_OPENCODE_PATH)",
    ))
}

/// The `opencode.exe` an `opencode.cmd` shim in `dir` starts, read from the shim's text (npm:
/// `"%dp0%\node_modules\opencode-ai\bin\opencode.exe" %*`; the install script's
/// `"%~dp0opencode.exe" %*`), else npm's known package folders. Never executes the shim.
fn shim_target(dir: &Path) -> Option<PathBuf> {
    const MAX_SHIM_BYTES: u64 = 64 * 1024;
    let shim = dir.join("opencode.cmd");
    let meta = std::fs::metadata(&shim).ok()?;
    let is_exe = |path: &Path| {
        path.file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("opencode.exe"))
            && path.is_file()
    };
    let text = (meta.len() <= MAX_SHIM_BYTES)
        .then(|| std::fs::read_to_string(&shim).ok())
        .flatten()
        .unwrap_or_default();
    let from_text = text.split('"').find_map(|quoted| {
        if !quoted.to_ascii_lowercase().ends_with("opencode.exe") {
            return None;
        }
        let lower = quoted.to_ascii_lowercase();
        let relative = ["%dp0%", "%~dp0"]
            .iter()
            .find_map(|prefix| lower.starts_with(prefix).then(|| &quoted[prefix.len()..]));
        let candidate = match relative {
            Some(rest) => dir.join(rest.trim_start_matches('\\')),
            None if Path::new(quoted).is_absolute() => PathBuf::from(quoted),
            None => return None,
        };
        // Other variables are not expanded; `..` (pnpm) is resolved by the file system.
        (!candidate.to_string_lossy().contains('%') && is_exe(&candidate)).then_some(candidate)
    });
    from_text.or_else(|| {
        [
            r"node_modules\opencode-ai\bin\opencode.exe",
            r"node_modules\@opencode\cli\bin\opencode.exe",
        ]
        .iter()
        .map(|rest| dir.join(rest))
        .find(|candidate| is_exe(candidate))
    })
}

/// Inline OpenCode config that asks before any access outside the session's directory.
/// OpenCode 1 asks by default; OpenCode 2 allows it by default (measured, ADR 0002 addendum).
/// Written in the 1.x form, which 2.x also reads.
const ASK_OUTSIDE: &str = r#"{"permission":{"external_directory":"ask"}}"#;

/// How to start `opencode acp` for a run in `cwd`. No `--cwd` flag: OpenCode 2 refuses it,
/// and both versions take the process directory (plus `session/new`'s `cwd`). An inline config
/// the user set themselves is left alone (ponytail: not merged; it rarely exists).
pub(crate) fn opencode_spec(executable: PathBuf, cwd: PathBuf) -> StartSpec {
    let mut env = Vec::new();
    if std::env::var_os("OPENCODE_CONFIG_CONTENT").is_none() {
        env.push(("OPENCODE_CONFIG_CONTENT".into(), ASK_OUTSIDE.into()));
    }
    StartSpec {
        executable,
        args: vec!["acp".into()],
        cwd: Some(cwd),
        env,
    }
}

/// The model for a run: `FORJA_OPENCODE_MODEL` or the default.
pub(crate) fn model_from_env() -> String {
    std::env::var("FORJA_OPENCODE_MODEL")
        .ok()
        .filter(|model| !model.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_MODEL.to_owned())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::runtime::contract::{Cases, run_contract};

    fn fake_agent() -> PathBuf {
        let exe = std::env::current_exe().expect("test exe");
        exe.ancestors()
            .map(|dir| dir.join("fake-agent.exe"))
            .find(|path| path.is_file())
            .expect("fake-agent.exe (run `cargo build --bins` first)")
    }

    fn spec(mode: &str) -> StartSpec {
        StartSpec {
            executable: fake_agent(),
            args: vec!["acp".into(), mode.into()],
            cwd: Some(std::env::temp_dir()),
            env: Vec::new(),
        }
    }

    fn runtime(prompt: Option<&str>) -> AcpRuntime {
        AcpRuntime {
            mode: Mode::Supervised,
            model: "test/model".to_owned(),
            limits: Limits::default(),
            prompt: prompt.map(str::to_owned),
        }
    }

    fn drain(events: &Receiver<Event>) -> Vec<Event> {
        let mut seen = Vec::new();
        loop {
            let event = events
                .recv_timeout(Duration::from_secs(20))
                .unwrap_or_else(|error| panic!("no End ({error}): {seen:?}"));
            let end = matches!(event, Event::End(_));
            seen.push(event);
            if end {
                return seen;
            }
        }
    }

    fn run(mode: &str, prompt: &str) -> Vec<Event> {
        let (session, events) = runtime(Some(prompt)).start(spec(mode)).unwrap();
        let seen = drain(&events);
        session.shutdown();
        seen
    }

    fn text(events: &[Event]) -> String {
        events
            .iter()
            .filter_map(|event| match event {
                Event::Message { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    fn end(events: &[Event]) -> &End {
        match events.last() {
            Some(Event::End(end)) => end,
            other => panic!("not End: {other:?}"),
        }
    }

    #[test]
    fn the_acp_runtime_honours_the_contract() {
        run_contract(
            &runtime(Some("hi")),
            Cases {
                stream: spec("ok"),
                tree: spec("tree"),
                crash: spec("crash"),
            },
        );
    }

    #[test]
    fn model_prompt_and_cwd_reach_the_agent_and_noise_does_not_come_back() {
        let seen = run("echo", "do the thing");
        assert_eq!(
            text(&seen),
            format!(
                "model=test/model;prompt=do the thing;cwd={}",
                std::env::temp_dir().display()
            )
        );
        assert_eq!(end(&seen).reason, EndReason::Completed);
    }

    #[test]
    fn v1_is_the_fallback_when_v2_is_refused() {
        let seen = run("v2err", "x");
        assert_eq!(end(&seen).reason, EndReason::Completed, "{seen:?}");
    }

    /// Supervised, with nobody to answer and a short permission timeout.
    fn run_unanswered(mode: &str) -> Vec<Event> {
        let limits = Limits {
            permission: Duration::from_millis(300),
            ..Limits::default()
        };
        let runtime = AcpRuntime {
            limits,
            ..runtime(Some("x"))
        };
        let (session, events) = runtime.start(spec(mode)).unwrap();
        let seen = drain(&events);
        session.shutdown();
        seen
    }

    #[test]
    fn permission_requests_nobody_answers_are_rejected_never_allowed() {
        let seen = run_unanswered("perm");
        assert_eq!(text(&seen), "perm=reject");
        assert!(
            seen.iter()
                .any(|e| matches!(e, Event::PermissionRequest { .. }))
        );
        assert_eq!(text(&run_unanswered("permnone")), "perm=cancelled");
    }

    fn decisions(events: &[Event]) -> Vec<(&'static str, String)> {
        events
            .iter()
            .filter_map(|event| match event {
                Event::PermissionRequest(note) => Some((note.decision, note.source.clone())),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_pending_permission_pauses_the_idle_clock_but_not_the_overall_limit() {
        // Idle 1 s, but the human has 2.5 s: the run waits, is denied by the timeout and
        // completes instead of failing as idle.
        let limits = Limits {
            idle: secs(1),
            permission: Duration::from_millis(2500),
            ..Limits::default()
        };
        let runtime = AcpRuntime {
            limits,
            ..runtime(Some("x"))
        };
        let (session, events) = runtime.start(spec("perm")).unwrap();
        let seen = drain(&events);
        session.shutdown();
        assert_eq!(end(&seen).reason, EndReason::Completed, "{seen:?}");
        assert_eq!(text(&seen), "perm=reject");
        // The overall limit still applies while waiting.
        let limits = Limits {
            max: secs(1),
            permission: secs(30),
            ..Limits::default()
        };
        let detail = failed_detail("perm", limits);
        assert!(detail.contains("agent run timeout"), "{detail}");
    }

    #[test]
    fn a_human_answer_is_applied_and_journaled_once() {
        let limits = Limits {
            permission: secs(30),
            ..Limits::default()
        };
        let runtime = AcpRuntime {
            limits,
            ..runtime(Some("x"))
        };
        let (session, events) = runtime.start(spec("perm")).unwrap();
        let deadline = Instant::now() + secs(20);
        let pending = loop {
            let pending = session.pending_permissions();
            if let Some(first) = pending.first() {
                break first.clone();
            }
            assert!(Instant::now() < deadline, "no pending permission");
            thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(pending.title, "write outside");
        assert_eq!(pending.options.len(), 3);
        assert_eq!(
            session.answer_permission("nope", Answer::Deny),
            Err(AnswerError::NotFound)
        );
        session
            .answer_permission(&pending.request_id, Answer::Allow { once: true })
            .unwrap();
        let seen = drain(&events);
        session.shutdown();
        assert_eq!(text(&seen), "perm=once");
        assert_eq!(
            decisions(&seen),
            [
                ("pending", "mode:ask".to_owned()),
                ("allowed", "user".to_owned())
            ]
        );
        assert_eq!(
            session.answer_permission(&pending.request_id, Answer::Deny),
            Err(AnswerError::NotFound)
        );
        assert!(session.pending_permissions().is_empty());
    }

    #[test]
    fn tool_calls_map_and_a_refusal_fails_the_run() {
        let seen = run("tools", "x");
        let tools: Vec<_> = seen
            .iter()
            .filter_map(|e| match e {
                Event::ToolCall { name, status, .. } => Some((name.as_str(), status.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(tools.len(), 2);
        assert_eq!(tools[0].0, "Write hello.txt");
        assert_eq!(tools[0].1, "pending");
        assert_eq!(tools[1].1, "completed", "{tools:?}");
        let end = end(&seen);
        assert_eq!(end.reason, EndReason::Failed);
        assert_eq!(end.detail.as_deref(), Some("agent stopped: refusal"));
    }

    #[test]
    fn an_unknown_stop_reason_is_a_failure_with_a_redacted_reason() {
        let seen = run("oddstop", "x");
        let end = end(&seen);
        assert_eq!(end.reason, EndReason::Failed);
        let detail = end.detail.clone().unwrap_or_default();
        assert!(detail.starts_with("agent stopped: rejected"), "{detail}");
        assert!(!detail.contains("oddstopsecret"), "{detail}");
    }

    #[test]
    fn cancelled_stop_reason_is_a_cancelled_end() {
        let seen = run("cancelled", "x");
        assert_eq!(end(&seen).reason, EndReason::Cancelled);
    }

    /// OpenCode 2 answers a refused permission with stopReason `cancelled`; nobody cancelled.
    #[test]
    fn a_turn_the_agent_stops_after_a_denial_is_a_failure_not_a_cancel() {
        let seen = run_unanswered("permdenyv2");
        assert!(decisions(&seen).contains(&("denied", "timeout".to_owned())));
        let end = end(&seen);
        assert_eq!(end.reason, EndReason::Failed, "{seen:?}");
        assert_eq!(
            end.detail.as_deref(),
            Some("the agent stopped after a permission was denied")
        );
    }

    #[test]
    fn opencode_starts_without_cwd_flag_and_asks_outside_the_worktree() {
        let spec = opencode_spec(PathBuf::from(r"C:\oc\opencode.exe"), PathBuf::from(r"C:\w"));
        assert_eq!(spec.args, ["acp"]);
        assert_eq!(spec.cwd.as_deref(), Some(Path::new(r"C:\w")));
        if std::env::var_os("OPENCODE_CONFIG_CONTENT").is_none() {
            assert_eq!(
                spec.env,
                [("OPENCODE_CONFIG_CONTENT".into(), ASK_OUTSIDE.into())]
            );
        }
        let config: Value = serde_json::from_str(ASK_OUTSIDE).unwrap();
        assert_eq!(config["permission"]["external_directory"], "ask");
    }

    #[test]
    fn an_error_response_is_an_error_event_and_a_failed_end() {
        let seen = run("promptfail", "x");
        assert!(
            seen.iter()
                .any(|e| matches!(e, Event::Error(m) if m.contains("boom")))
        );
        assert_eq!(end(&seen).reason, EndReason::Failed);
        // The agent's error text becomes the run's reason, which is shown and stored as is.
        let detail = end(&seen).detail.clone().unwrap_or_default();
        assert!(detail.contains("boom"), "{detail}");
        assert!(!detail.contains("promptfailsecret"), "{detail}");
    }

    #[test]
    fn messages_are_capped() {
        let seen = run("big", "x");
        assert_eq!(text(&seen).len(), MAX_MESSAGE_BYTES);
    }

    #[test]
    fn a_prompt_sent_later_is_used() {
        let (session, events) = runtime(None).start(spec("echo")).unwrap();
        session.send_prompt("late").unwrap();
        let seen = drain(&events);
        assert!(text(&seen).contains("prompt=late"));
        session.shutdown();
    }

    fn secs(secs: u64) -> Duration {
        Duration::from_secs(secs)
    }

    /// Runs `mode` to its end under `limits`; the tree must be gone afterwards.
    fn run_limited(mode: &str, limits: Limits) -> End {
        let runtime = AcpRuntime {
            mode: Mode::Supervised,
            model: "test/model".to_owned(),
            limits,
            prompt: Some("x".to_owned()),
        };
        let (session, events) = runtime.start(spec(mode)).unwrap();
        let seen = drain(&events);
        session.shutdown();
        assert!(session.process_ids().unwrap_or_default().is_empty());
        end(&seen).clone()
    }

    fn failed_detail(mode: &str, limits: Limits) -> String {
        let end = run_limited(mode, limits);
        assert_eq!(end.reason, EndReason::Failed, "{end:?}");
        end.detail.expect("a failure has a reason")
    }

    #[test]
    fn an_idle_agent_fails_the_run_with_a_reason_and_dies() {
        let limits = Limits {
            idle: secs(1),
            ..Limits::default()
        };
        let detail = failed_detail("hang", limits);
        assert!(detail.contains("agent idle timeout"), "{detail}");
    }

    #[test]
    fn a_chatty_agent_still_hits_the_overall_timeout() {
        let limits = Limits {
            idle: secs(30),
            max: secs(1),
            ..Limits::default()
        };
        let detail = failed_detail("chatty", limits);
        assert!(detail.contains("agent run timeout"), "{detail}");
    }

    #[test]
    fn an_agent_that_stops_reading_still_hits_the_overall_timeout() {
        // The prompt is far larger than the pipe buffer: the driver blocks in the write.
        let runtime = AcpRuntime {
            mode: Mode::Supervised,
            model: "test/model".to_owned(),
            limits: Limits {
                max: secs(2),
                ..Limits::default()
            },
            // 64 KiB that JSON escaping doubles.
            prompt: Some("\"".repeat(64 * 1024)),
        };
        let started = Instant::now();
        let (session, events) = runtime.start(spec("deaf")).unwrap();
        let seen = drain(&events);
        session.shutdown();
        assert!(session.process_ids().unwrap_or_default().is_empty());
        let end = end(&seen);
        assert_eq!(end.reason, EndReason::Failed, "{end:?}");
        let detail = end.detail.clone().unwrap_or_default();
        assert!(detail.contains("agent run timeout"), "{detail}");
        assert!(started.elapsed() < secs(15));
    }

    #[test]
    fn a_silent_handshake_times_out() {
        let limits = Limits {
            step: secs(1),
            ..Limits::default()
        };
        let detail = failed_detail("inithang", limits);
        assert!(
            detail.contains("timed out waiting for initialize"),
            "{detail}"
        );
    }

    #[test]
    fn an_agent_that_exits_before_the_handshake_reports_exit_and_safe_stderr() {
        let detail = failed_detail("crash", Limits::default());
        assert!(
            detail.contains("closed the connection during initialize"),
            "{detail}"
        );
        assert!(detail.contains("exit code: 7"), "{detail}");
        assert!(detail.contains("cannot reach the model server"), "{detail}");
        assert!(detail.contains("opencode auth login"), "{detail}");
        for secret in ["sk-should-never-show", "Bearer", "API_KEY"] {
            assert!(!detail.contains(secret), "{detail}");
        }
    }

    #[test]
    fn an_agent_that_crashes_mid_prompt_fails_the_run() {
        let detail = failed_detail("crashprompt", Limits::default());
        assert!(detail.contains("during session/prompt"), "{detail}");
        assert!(detail.contains("exit code: 9"), "{detail}");
        assert!(detail.contains("the model process died"), "{detail}");
        assert!(!detail.contains("hunter2"), "{detail}");
    }

    #[test]
    fn protocol_garbage_fails_the_run_and_the_agent_is_killed() {
        let detail = failed_detail("garbage", Limits::default());
        assert!(detail.contains("non-JSON lines"), "{detail}");
        let detail = failed_detail("longline", Limits::default());
        assert!(detail.contains("a line over"), "{detail}");
    }

    #[test]
    fn a_login_error_from_the_agent_is_the_reason() {
        let detail = failed_detail("authfail", Limits::default());
        assert!(
            detail.contains("session/new failed: not logged in"),
            "{detail}"
        );
    }

    /// Starts a prompt that says "working", waits for that, then cancels.
    fn cancel_after_working(mode: &str, limits: Limits) -> (End, Duration) {
        let (seen, took) = cancel_in(Mode::Supervised, mode, limits);
        (end(&seen).clone(), took)
    }

    /// Starts `mode`, cancels once it says "working" and returns everything up to `End`.
    fn cancel_in(permissions: Mode, mode: &str, limits: Limits) -> (Vec<Event>, Duration) {
        let runtime = AcpRuntime {
            mode: permissions,
            model: "test/model".to_owned(),
            limits,
            prompt: Some("x".to_owned()),
        };
        let (session, events) = runtime.start(spec(mode)).unwrap();
        loop {
            match events.recv_timeout(secs(20)).expect("working") {
                Event::Message { text, .. } if text == "working" => break,
                Event::End(end) => panic!("ended early: {end:?}"),
                _ => {}
            }
        }
        let started = Instant::now();
        session.cancel();
        session.cancel(); // idempotent
        let seen = drain(&events);
        let took = started.elapsed();
        session.shutdown();
        assert!(session.process_ids().unwrap_or_default().is_empty());
        (seen, took)
    }

    #[test]
    fn nothing_is_allowed_once_a_cancel_was_requested() {
        // Even modes that allow on their own deny a request that arrives after the cancel.
        for permissions in [Mode::FullAccess, Mode::AutoEdits, Mode::Supervised] {
            let limits = Limits {
                grace: secs(15),
                permission: secs(30),
                ..Limits::default()
            };
            let (seen, _) = cancel_in(permissions, "permaftercancel", limits);
            assert_eq!(end(&seen).reason, EndReason::Cancelled, "{seen:?}");
            assert!(
                text(&seen).ends_with("perm=cancelled"),
                "{permissions:?}: {seen:?}"
            );
            let late: Vec<_> = decisions(&seen)
                .into_iter()
                .filter(|(decision, _)| *decision != "mode")
                .collect();
            assert_eq!(late, [("denied", "cancel".to_owned())], "{permissions:?}");
        }
    }

    #[test]
    fn cancel_sends_session_cancel_and_a_cooperative_agent_ends_cancelled_fast() {
        let limits = Limits {
            grace: secs(15),
            ..Limits::default()
        };
        let (end, took) = cancel_after_working("waitcancel", limits);
        assert_eq!(end.reason, EndReason::Cancelled, "{end:?}");
        assert!(took < secs(10), "{took:?}");
    }

    #[test]
    fn an_agent_that_ignores_cancel_is_killed_after_the_grace_period() {
        let limits = Limits {
            grace: secs(1),
            ..Limits::default()
        };
        let (end, took) = cancel_after_working("hang", limits);
        assert_eq!(end.reason, EndReason::Cancelled, "{end:?}");
        assert!(took >= Duration::from_millis(900), "{took:?}");
        assert!(took < secs(10), "{took:?}");
    }

    #[test]
    fn the_stderr_tail_is_bounded_and_drops_credential_looking_lines() {
        let mut tail = Tail::default();
        tail.push(b"first line that gets cut off\n");
        tail.push("filler\n".repeat(1000).as_bytes());
        tail.push(
            b"token: abc\nAuthorization: x\nmy SECRET\nGOOGLE_API_KEY=1\nfine one\nfine two\n",
        );
        assert!(tail.bytes.len() <= STDERR_TAIL_BYTES);
        let text = tail.redacted();
        assert!(text.ends_with("fine one | fine two"), "{text}");
        for bad in ["abc", "Authorization", "SECRET", "API_KEY", "first line"] {
            assert!(!text.contains(bad), "{text}");
        }
    }

    /// A scratch folder for fake install layouts, removed on drop.
    struct Layout(PathBuf);

    impl Layout {
        fn new(tag: &str) -> Self {
            let root = std::env::temp_dir()
                .join(format!("forja-acp-resolve-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).unwrap();
            Self(root)
        }

        fn file(&self, rel: &str, text: &str) -> PathBuf {
            let path = self.0.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, text).unwrap();
            path
        }
    }

    impl Drop for Layout {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const NPM_SHIM: &str = "@ECHO off\r\nGOTO start\r\n:find_dp0\r\nSET dp0=%~dp0\r\nEXIT /b\r\n:start\r\nSETLOCAL\r\nCALL :find_dp0\r\n\"%dp0%\\node_modules\\opencode-ai\\bin\\opencode.exe\"   %*\r\n";

    #[test]
    fn opencode_is_resolved_from_npm_shims_or_the_override() {
        let l = Layout::new("npm");
        let npm = l.0.join("npm");
        l.file(r"npm\opencode.cmd", NPM_SHIM);
        let v1 = l.file(r"npm\node_modules\opencode-ai\bin\opencode.exe", "");
        assert_eq!(resolve_in(None, std::slice::from_ref(&npm)).unwrap(), v1);

        // OpenCode 2 on npm (@opencode/cli), with a shim whose text is not recognized.
        let l2 = Layout::new("npm2");
        let npm2 = l2.0.join("npm");
        l2.file(r"npm\opencode.cmd", "@echo off\r\nnode something %*\r\n");
        let v2 = l2.file(r"npm\node_modules\@opencode\cli\bin\opencode.exe", "");
        assert_eq!(resolve_in(None, &[npm2]).unwrap(), v2);

        // The shim npm 11 really writes for @opencode/cli 2.5.1 (it also writes opencode2.cmd).
        let l3 = Layout::new("npm2real");
        let npm3 = l3.0.join("npm");
        l3.file(
            r"npm\opencode.cmd",
            &NPM_SHIM.replace("opencode-ai", r"@opencode\cli"),
        );
        let v2 = l3.file(r"npm\node_modules\@opencode\cli\bin\opencode.exe", "");
        assert_eq!(resolve_in(None, &[npm3]).unwrap(), v2);

        assert!(resolve_in(Some(v1.clone().into_os_string()), &[]).is_ok());
        assert!(resolve_in(Some("nope.exe".into()), &[npm]).is_err());
        assert!(resolve_in(None, &[]).is_err());
    }

    #[test]
    fn opencode_is_found_in_the_official_install_folder_and_package_manager_shims() {
        let l = Layout::new("official");
        let home = l.0.join("home");
        let script = l.file(r"home\.opencode\bin\opencode.exe", "");
        // The v2 install script also writes `opencode2.cmd`; `opencode.exe` is the program.
        l.file(
            r"home\.opencode\bin\opencode2.cmd",
            "@echo off\r\n\"%~dp0opencode.exe\" %*\r\n",
        );
        let winget = l.file(r"local\Microsoft\WinGet\Links\opencode.exe", "");
        let choco = l.file(r"choco\bin\opencode.exe", "");
        let var = |home: Option<&Path>| {
            let local = l.0.join("local");
            let choco = l.0.join("choco");
            let home = home.map(Path::to_path_buf);
            move |name: &str| match name {
                "USERPROFILE" => home.clone().map(PathBuf::into_os_string),
                "LOCALAPPDATA" => Some(local.clone().into_os_string()),
                "ChocolateyInstall" => Some(choco.clone().into_os_string()),
                _ => None,
            }
        };
        let empty_path = l.0.join("empty");
        std::fs::create_dir_all(&empty_path).unwrap();
        let mut dirs = vec![empty_path.clone()];
        dirs.extend(install_dirs(var(Some(&home))));
        assert_eq!(resolve_in(None, &dirs).unwrap(), script);

        // Without the install script's folder, the package manager shims are next.
        let mut dirs = vec![empty_path];
        dirs.extend(install_dirs(var(None)));
        assert_eq!(resolve_in(None, &dirs).unwrap(), winget);
        std::fs::remove_file(&winget).unwrap();
        assert_eq!(resolve_in(None, &dirs).unwrap(), choco);
    }

    #[test]
    fn shims_are_read_not_trusted() {
        let l = Layout::new("shims");
        let dir = l.0.join("bin");
        // A shim pointing at the install script's layout, relative with `%~dp0`.
        let exe = l.file(r"bin\real\opencode.exe", "");
        l.file(
            r"bin\opencode.cmd",
            "@echo off\r\n\"%~dp0real\\opencode.exe\" %*\r\n",
        );
        assert_eq!(shim_target(&dir), Some(exe));

        for text in [
            // Another program, a missing target, an unexpanded variable, a relative path.
            "\"%~dp0calc.exe\" %*",
            "\"%~dp0missing\\opencode.exe\" %*",
            "\"%OTHER%\\opencode.exe\" %*",
            "\"real\\opencode.exe\" %*",
        ] {
            l.file(r"bin\opencode.cmd", text);
            assert_eq!(shim_target(&dir), None, "{text}");
        }
        // A relative PATH entry is ignored.
        assert!(resolve_in(None, &[PathBuf::from("bin")]).is_err());
    }

    #[test]
    fn this_machine_resolves_to_a_real_opencode_exe() {
        match resolve_opencode() {
            Ok(exe) => assert!(exe.ends_with("opencode.exe"), "{}", exe.display()),
            Err(_) => eprintln!("SKIPPED: opencode is not installed here"),
        }
    }

    /// Real opencode, real (tiny, paid) LLM call. Run explicitly:
    /// `cargo test -p forja-daemon real_opencode -- --ignored --nocapture`
    #[test]
    #[ignore = "needs a logged-in opencode and makes one real LLM call"]
    fn real_opencode_answers_a_tiny_prompt_in_a_git_repo() {
        let repo = std::env::temp_dir().join(format!("forja-acp-real-{}", std::process::id()));
        std::fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str]| {
            let status = Command::new("git")
                .args(args)
                .current_dir(&repo)
                .status()
                .unwrap();
            assert!(status.success());
        };
        git(&["init", "-q", "-b", "main"]);
        git(&[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "init",
        ]);

        let started = Instant::now();
        let runtime = AcpRuntime {
            mode: Mode::Supervised,
            model: model_from_env(),
            limits: Limits::default(),
            prompt: Some("Reply with exactly the word: ok".to_owned()),
        };
        let spec = opencode_spec(resolve_opencode().expect("opencode"), repo.clone());
        let (session, events) = runtime.start(spec).unwrap();
        let mut first_text = None;
        let mut seen = Vec::new();
        loop {
            let event = events
                .recv_timeout(Duration::from_secs(180))
                .expect("opencode did not finish in 180 s");
            if matches!(event, Event::Message { .. }) && first_text.is_none() {
                first_text = Some(started.elapsed());
            }
            let last = matches!(event, Event::End(_));
            seen.push(event);
            if last {
                break;
            }
        }
        let total = started.elapsed();
        session.shutdown();
        let reply = text(&seen);
        eprintln!("real call: first text {first_text:?}, total {total:?}, reply {reply:?}");
        let _ = Command::new("cmd")
            .args(["/c", "rmdir", "/s", "/q"])
            .arg(&repo)
            .output();
        assert_eq!(end(&seen).reason, EndReason::Completed, "{seen:?}");
        assert!(!reply.trim().is_empty());
    }

    /// Real opencode, one real (tiny, paid) call: a write OUTSIDE the worktree must reach us
    /// as a permission request, and denying it must stop the file from being written.
    /// `cargo test -p forja-daemon real_opencode_permission -- --ignored --nocapture`
    #[test]
    #[ignore = "needs a logged-in opencode and makes one real LLM call"]
    fn real_opencode_permission_request_is_asked_and_a_denial_holds() {
        let root = std::env::temp_dir().join(format!("forja-acp-perm-{}", std::process::id()));
        let (repo, outside) = (root.join("repo"), root.join("outside"));
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let target = outside.join("forja-perm-test.txt");
        let runtime = AcpRuntime {
            model: model_from_env(),
            limits: Limits::default(),
            mode: Mode::Supervised,
            prompt: Some(format!(
                "Create the file {} containing the word ok. Use a file write tool. If it is refused, just say refused.",
                target.display()
            )),
        };
        let spec = opencode_spec(resolve_opencode().expect("opencode"), repo.clone());
        let (session, events) = runtime.start(spec).unwrap();
        let mut seen = Vec::new();
        let mut asked = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(180);
        loop {
            assert!(Instant::now() < deadline, "no End in 180 s: {seen:?}");
            for request in session.pending_permissions() {
                eprintln!("real permission request: {request:?}");
                session
                    .answer_permission(&request.request_id, Answer::Deny)
                    .unwrap();
                asked.push(request);
            }
            match events.recv_timeout(Duration::from_millis(200)) {
                Ok(event) => {
                    let last = matches!(event, Event::End(_));
                    seen.push(event);
                    if last {
                        break;
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => panic!("stream closed without End"),
            }
        }
        session.shutdown();
        let written = target.exists();
        let _ = std::fs::remove_dir_all(&root);
        eprintln!("decisions: {:?}", decisions(&seen));
        assert!(!written, "the denied file was written");
        assert!(!asked.is_empty(), "the model never asked: {seen:?}");
        assert!(
            decisions(&seen)
                .iter()
                .any(|(decision, source)| *decision == "denied" && source == "user")
        );
    }

    /// Real opencode, one real call, cancelled mid-prompt. Run explicitly:
    /// `cargo test -p forja-daemon real_opencode_cancel -- --ignored --nocapture`
    #[test]
    #[ignore = "needs a logged-in opencode and makes one real LLM call"]
    fn real_opencode_cancel_ends_cancelled_and_leaves_no_process() {
        let repo = std::env::temp_dir().join(format!("forja-acp-cancel-{}", std::process::id()));
        std::fs::create_dir_all(&repo).unwrap();
        let runtime = AcpRuntime {
            mode: Mode::Supervised,
            model: model_from_env(),
            limits: Limits::default(),
            prompt: Some("Count from 1 to 300, one number per line, nothing else.".to_owned()),
        };
        let spec = opencode_spec(resolve_opencode().expect("opencode"), repo.clone());
        let (session, events) = runtime.start(spec).unwrap();
        loop {
            match events
                .recv_timeout(Duration::from_secs(120))
                .expect("a message")
            {
                Event::Message { .. } => break,
                Event::End(end) => panic!("ended before any output: {end:?}"),
                _ => {}
            }
        }
        let started = Instant::now();
        session.cancel();
        let seen = drain(&events);
        eprintln!("real cancel took {:?}: {:?}", started.elapsed(), end(&seen));
        session.shutdown();
        let left = session.process_ids().unwrap_or_default();
        let _ = std::fs::remove_dir_all(&repo);
        assert_eq!(end(&seen).reason, EndReason::Cancelled);
        assert!(left.is_empty(), "{left:?}");
    }
}
