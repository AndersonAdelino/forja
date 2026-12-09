//! ACP (Agent Client Protocol) runtime: one `opencode acp` process per run, speaking
//! newline-delimited JSON-RPC 2.0 over stdio. See docs/adr/0002-acp-opencode.md for the
//! measured facts this follows.
//!
//! The process runs in a Job Object like every other runtime. A driver thread performs the
//! handshake (`initialize`, `session/new`, model selection), waits for the prompt, runs
//! `session/prompt` and maps `session/update` notifications to [`Event`]s. A waiter thread
//! owns the process and always emits the single final [`Event::End`].
//!
//! Permission requests are always answered with the reject option (full permission modes
//! are a later issue). Nothing here reads or logs credentials.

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

use crate::job::{Job, spawn_in_job};
use crate::runtime::{
    EVENT_QUEUE, End, EndReason, Event, Runtime, Session, StartSpec, count_leftover,
};

pub(crate) const DEFAULT_MODEL: &str = "opencode-go/deepseek-v4.1-flash";
/// Longest accepted line from the agent; longer ones (never seen: updates reach 45 KB) are skipped.
const MAX_LINE_BYTES: usize = 1 << 20;
/// Longest text of one `Message` event; the rest of that chunk is dropped.
// ponytail: truncates instead of splitting; the journal has its own per-run budget anyway.
const MAX_MESSAGE_BYTES: usize = 16 * 1024;
const MAX_TOOL_BYTES: usize = 2048;
/// Per handshake step. `session/prompt` has no limit here (hang policy is FOR-31).
const STEP_TIMEOUT: Duration = Duration::from_secs(60);
/// How long the process may outlive a finished session (stdin closed) before it is killed.
const EXIT_GRACE: Duration = Duration::from_secs(5);

pub(crate) struct AcpRuntime {
    pub(crate) model: String,
    /// Sent once the session is ready. `None` waits for [`Session::send_prompt`].
    pub(crate) prompt: Option<String>,
}

enum Input {
    Line(Value),
    Eof,
    Prompt(String),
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
            .envs(spec.env.iter().map(|(key, value)| (key, value)))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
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
        let cancelled = Arc::new(AtomicBool::new(false));
        let (events, receiver) = sync_channel(EVENT_QUEUE);
        let (input, inputs) = sync_channel(EVENT_QUEUE);

        // On any failure below the dropped job kills the agent (kill-on-close).
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| io::Error::other("no stdin"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("no stdout"))?;
        if let Some(prompt) = &self.prompt {
            let _ = input.try_send(Input::Prompt(prompt.clone()));
        }
        let reader = {
            let input = input.clone();
            thread::Builder::new()
                .name("forja-acp-read".to_owned())
                .spawn(move || read_lines(stdout, &input))?
        };
        let driver = {
            let driver = Driver {
                stdin,
                inputs,
                events: events.clone(),
                next_id: 0,
                session_id: String::new(),
                pending_prompt: None,
            };
            let (model, cwd) = (self.model.clone(), cwd.to_string_lossy().into_owned());
            thread::Builder::new()
                .name("forja-acp-drive".to_owned())
                .spawn(move || driver.drive(&model, &cwd))?
        };
        let waiter = {
            let (job, cancelled) = (job.clone(), cancelled.clone());
            thread::Builder::new()
                .name("forja-acp-wait".to_owned())
                .spawn(move || {
                    let (status, forced) = wait_for_exit(&mut child, &job, &driver);
                    let stopped = cancelled.load(Ordering::SeqCst);
                    let leftover = count_leftover(&job);
                    // Also closes pipes inherited by descendants, so the reader finishes.
                    job.terminate();
                    let _ = reader.join();
                    let outcome = driver
                        .join()
                        .unwrap_or_else(|_| Outcome::Failed("the ACP driver panicked".to_owned()));
                    let end = end_of(status, outcome, leftover, stopped, forced);
                    let _ = events.send(Event::End(end));
                })?
        };
        let session = AcpSession {
            pid,
            job,
            cancelled,
            input,
            waiter: Mutex::new(Some(waiter)),
        };
        Ok((session, receiver))
    }
}

/// Waits for the agent to exit. Once the driver is done (stdin closed) a process that does
/// not leave within [`EXIT_GRACE`] is killed; the flag says that happened.
fn wait_for_exit(
    child: &mut std::process::Child,
    job: &Job,
    driver: &JoinHandle<Outcome>,
) -> (io::Result<ExitStatus>, bool) {
    let mut done_at: Option<Instant> = None;
    let mut forced = false;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return (Ok(status), forced),
            Ok(None) => {}
            Err(error) => return (Err(error), forced),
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
            Outcome::Failed(message) if status.success() => (EndReason::Failed, Some(message)),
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
    End {
        reason,
        exit_code,
        detail,
    }
}

/// Parses stdout lines into messages. Non-JSON lines, oversized lines and the huge
/// `available_commands_update` / `config_option_update` payloads are dropped here.
fn read_lines(stdout: ChildStdout, input: &SyncSender<Input>) {
    let mut reader = BufReader::new(stdout);
    let mut line = Vec::new();
    let mut skipping = false;
    loop {
        line.clear();
        let read = (&mut reader)
            .take(MAX_LINE_BYTES as u64 + 1)
            .read_until(b'\n', &mut line);
        let Ok(read) = read else { break };
        if read == 0 {
            break;
        }
        let complete = line.last() == Some(&b'\n');
        if skipping || (!complete && read > MAX_LINE_BYTES) {
            skipping = !complete;
            continue;
        }
        let Ok(value) = serde_json::from_slice::<Value>(&line) else {
            continue;
        };
        if is_noise(&value) {
            continue;
        }
        if input.send(Input::Line(value)).is_err() {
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
}

type Reply = Result<Value, Value>;

impl Driver {
    // Dropping `self` at the end closes stdin, which is how opencode is asked to exit.
    fn drive(mut self, model: &str, cwd: &str) -> Outcome {
        match self.session(model, cwd) {
            Ok(outcome) => outcome,
            Err(message) => {
                let _ = self.events.send(Event::Error(message.clone()));
                Outcome::Failed(message)
            }
        }
    }

    fn session(&mut self, model: &str, cwd: &str) -> Result<Outcome, String> {
        // Offer v2 (opencode 1.19 answers v1 anyway); fall back to v1 on an error.
        let mut reply = self.request("initialize", init_params(2), Some(STEP_TIMEOUT))?;
        if reply.is_err() {
            reply = self.request("initialize", init_params(1), Some(STEP_TIMEOUT))?;
        }
        let version = reply.map_err(|e| failure("initialize", &e))?["protocolVersion"]
            .as_u64()
            .unwrap_or(1);
        if !(1..=2).contains(&version) {
            return Err(format!("unsupported ACP protocol version {version}"));
        }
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
            Some("cancelled") => Outcome::Cancelled("the agent reported cancelled".to_owned()),
            other => Outcome::Failed(format!(
                "agent stopped: {}",
                other.unwrap_or("no stopReason")
            )),
        })
    }

    fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.request(method, params, Some(STEP_TIMEOUT))?
            .map_err(|e| failure(method, &e))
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
        let deadline = limit.map(|limit| Instant::now() + limit);
        loop {
            let input = match deadline {
                None => self
                    .inputs
                    .recv()
                    .map_err(|_| "session dropped".to_owned())?,
                Some(deadline) => self
                    .inputs
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .map_err(|error| match error {
                        RecvTimeoutError::Timeout => format!("timed out waiting for {method}"),
                        RecvTimeoutError::Disconnected => "session dropped".to_owned(),
                    })?,
            };
            match input {
                Input::Line(message) => {
                    if let Some(reply) = self.handle(&message, id)? {
                        return Ok(reply);
                    }
                }
                Input::Prompt(prompt) => {
                    if method != "session/prompt" {
                        self.pending_prompt = Some(prompt);
                    }
                }
                Input::Eof => return Err("the agent closed the connection".to_owned()),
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
                    let params = &message["params"];
                    let action = params["toolCall"]["title"].as_str().unwrap_or("tool call");
                    let _ = self.events.send(Event::PermissionRequest {
                        id: id.to_string(),
                        action: cap(action, MAX_TOOL_BYTES),
                    });
                    self.write(&json!({"jsonrpc": "2.0", "id": id, "result": reject(params)}))?;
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

/// The reject option, found by `kind` (never by id); anything else is `cancelled`.
fn reject(params: &Value) -> Value {
    let options = params["options"].as_array().map_or(&[][..], Vec::as_slice);
    for kind in ["reject_once", "reject_always"] {
        if let Some(id) = options
            .iter()
            .find(|option| option["kind"] == kind)
            .and_then(|option| option["optionId"].as_str())
        {
            return json!({"outcome": {"outcome": "selected", "optionId": id}});
        }
    }
    json!({"outcome": {"outcome": "cancelled"}})
}

fn failure(method: &str, error: &Value) -> String {
    let message = error["message"].as_str().unwrap_or("unknown error");
    format!("{method} failed: {}", cap(message, MAX_TOOL_BYTES))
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
    cancelled: Arc<AtomicBool>,
    input: SyncSender<Input>,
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

    fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        // ponytail: hard kill of the tree, same as every runtime; a graceful session/cancel
        // can come with the timeout policy (FOR-31).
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

impl Drop for AcpSession {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// The real `opencode.exe`: `FORJA_OPENCODE_PATH`, else the binary next to the npm shim
/// (`opencode.cmd`) found on PATH. Never goes through a shell.
pub(crate) fn resolve_opencode() -> io::Result<PathBuf> {
    resolve_in(
        std::env::var_os("FORJA_OPENCODE_PATH"),
        std::env::var_os("PATH"),
    )
}

fn resolve_in(override_path: Option<OsString>, path: Option<OsString>) -> io::Result<PathBuf> {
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
    let shim_exe = |dir: &Path| dir.join(r"node_modules\opencode-ai\bin\opencode.exe");
    for dir in std::env::split_paths(&path.unwrap_or_default()) {
        if dir.join("opencode.cmd").is_file() && shim_exe(&dir).is_file() {
            return Ok(shim_exe(&dir));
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
            model: "test/model".to_owned(),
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

    #[test]
    fn permission_requests_are_rejected_never_allowed() {
        let seen = run("perm", "x");
        assert_eq!(text(&seen), "perm=reject");
        assert!(
            seen.iter()
                .any(|e| matches!(e, Event::PermissionRequest { .. }))
        );
        assert_eq!(text(&run("permnone", "x")), "perm=cancelled");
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
    fn cancelled_stop_reason_is_a_cancelled_end() {
        let seen = run("cancelled", "x");
        assert_eq!(end(&seen).reason, EndReason::Cancelled);
    }

    #[test]
    fn an_error_response_is_an_error_event_and_a_failed_end() {
        let seen = run("promptfail", "x");
        assert!(
            seen.iter()
                .any(|e| matches!(e, Event::Error(m) if m.contains("boom")))
        );
        assert_eq!(end(&seen).reason, EndReason::Failed);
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

    #[test]
    fn opencode_is_resolved_from_the_shim_directory_or_the_override() {
        let root = std::env::temp_dir().join(format!("forja-acp-resolve-{}", std::process::id()));
        let bin = root.join(r"node_modules\opencode-ai\bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(root.join("opencode.cmd"), "").unwrap();
        std::fs::write(bin.join("opencode.exe"), "").unwrap();
        let path = std::env::join_paths([&root]).unwrap();
        assert_eq!(
            resolve_in(None, Some(path.clone())).unwrap(),
            bin.join("opencode.exe")
        );
        let explicit = bin.join("opencode.exe").into_os_string();
        assert!(resolve_in(Some(explicit), None).is_ok());
        assert!(resolve_in(Some("nope.exe".into()), Some(path)).is_err());
        assert!(resolve_in(None, None).is_err());
        let _ = std::fs::remove_dir_all(&root);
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
            model: model_from_env(),
            prompt: Some("Reply with exactly the word: ok".to_owned()),
        };
        let spec = StartSpec {
            executable: resolve_opencode().expect("opencode"),
            args: vec!["acp".into(), "--cwd".into(), repo.clone().into_os_string()],
            cwd: Some(repo.clone()),
            env: Vec::new(),
        };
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
}
