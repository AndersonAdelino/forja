//! Evidence gate (FOR-43): after a work item run keeps a result, Forja itself scans the diff for
//! credential-like text and runs the project's checks on a fresh copy of the result branch.
//!
//! The copy is a detached `git worktree` under `AppPaths::checks_dir()`, created without hooks,
//! never the agent's worktree (which may hold untracked or ignored files). Each check runs
//! argv only (no shell), inside its own Job Object, with a time limit, no stdin, a cleaned
//! environment and a bounded, redacted output tail. The copy is removed afterwards. Checks of
//! one result run one after the other; results queue behind each other.
//!
//! A check runs the result's code (tests the agent wrote, build scripts) as the user: like the
//! agent, it is supervised, not sandboxed (docs/SECURITY.md).

use std::collections::VecDeque;
use std::ffi::OsString;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use forja_core::paths::ensure_inside;
use forja_core::{
    AppPaths, CheckSpec, CheckStatus, Evidence, EvidenceState, INTERRUPTED_REASON,
    MAX_CHECK_OUTPUT_BYTES, MAX_CHECKS, ResultDiff, RunResult, StoreHandle, sanitize_log_message,
};
use tokio::task::JoinHandle;

use crate::git;
use crate::job::spawn_in_job;
use crate::logging::Logger;
use crate::output::redact;

const DEFAULT_TIMEOUT_SECS: u64 = 600;
/// Raw output kept while a check runs; redaction sees this much before the tail is cut.
const RAW_TAIL_BYTES: usize = 16 * 1024;
/// The secret scan reads at most this much of the diff.
const SCAN_CAP: usize = 8 * 1024 * 1024;
const MAX_FINDINGS: usize = 10;
const MAX_FINDING_CHARS: usize = 200;
/// Raw unified diff read for `GetResultDiff`; the IPC layer cuts it to fit one frame.
const PATCH_CAP: usize = 256 * 1024;
const POLL: Duration = Duration::from_millis(25);
const REMOVE_ATTEMPTS: u32 = 3;

/// Per check: `FORJA_CHECK_TIMEOUT_SECS`, default ten minutes.
fn timeout_from_env() -> Duration {
    let secs = std::env::var("FORJA_CHECK_TIMEOUT_SECS")
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|secs| *secs > 0)
        .unwrap_or(DEFAULT_TIMEOUT_SECS);
    Duration::from_secs(secs)
}

#[derive(Clone)]
pub(crate) struct Checks {
    store: StoreHandle,
    paths: AppPaths,
    logger: Arc<Logger>,
    stop: Arc<AtomicBool>,
    /// One result's checks at a time.
    turn: Arc<tokio::sync::Mutex<()>>,
    tasks: Arc<Mutex<Vec<JoinHandle<()>>>>,
}

impl Checks {
    pub(crate) fn new(store: StoreHandle, paths: AppPaths, logger: Arc<Logger>) -> Self {
        Self {
            store,
            paths,
            logger,
            stop: Arc::default(),
            turn: Arc::default(),
            tasks: Arc::default(),
        }
    }

    /// Runs the evidence in the background; the work item stays in review meanwhile.
    pub(crate) fn spawn(&self, evidence: Evidence) {
        let this = self.clone();
        let handle = tokio::spawn(async move { this.run(evidence).await });
        if let Ok(mut tasks) = self.tasks.lock() {
            tasks.retain(|task| !task.is_finished());
            tasks.push(handle);
        }
    }

    /// Stops the running check (its whole tree), records everything unfinished as
    /// interrupted, removes the copy and waits for all of it.
    pub(crate) async fn shutdown(&self) {
        self.stop.store(true, Ordering::SeqCst);
        let tasks = self
            .tasks
            .lock()
            .map(|mut tasks| std::mem::take(&mut *tasks))
            .unwrap_or_default();
        for task in tasks {
            let _ = task.await;
        }
    }

    async fn run(&self, mut evidence: Evidence) {
        let _turn = self.turn.lock().await;
        let id = evidence.run_id;
        if let Err(error) = self.check(&mut evidence).await {
            self.logger
                .info(&format!("checks of run {id} could not run: {error}"));
            evidence.error = Some(sanitize_log_message(&error));
        }
        let stopped = self.stop.load(Ordering::SeqCst);
        for check in &mut evidence.checks {
            match check.status {
                CheckStatus::Pending | CheckStatus::Running if stopped => {
                    check.status = CheckStatus::Interrupted;
                }
                CheckStatus::Pending | CheckStatus::Running => {
                    check.status = CheckStatus::CouldNotStart;
                }
                _ => {}
            }
        }
        if stopped && evidence.error.is_none() {
            evidence.error = Some(INTERRUPTED_REASON.to_owned());
        }
        evidence.state = if stopped {
            EvidenceState::Interrupted
        } else {
            EvidenceState::Finished
        };
        self.save(&evidence).await;
    }

    async fn save(&self, evidence: &Evidence) {
        if let Err(error) = self.store.save_evidence(evidence.clone()).await {
            self.logger.info(&format!(
                "could not record the checks of run {}: {error}",
                evidence.run_id
            ));
        }
    }

    async fn check(&self, evidence: &mut Evidence) -> Result<(), String> {
        let id = evidence.run_id;
        let (repo, base, head) = locate(&self.store, id)
            .await
            .map_err(|error| error.to_string())?;

        let started = Instant::now();
        evidence.checks[0].status = CheckStatus::Running;
        self.save(evidence).await;
        let scan = {
            let (repo, base, head) = (repo.clone(), base.clone(), head.clone());
            tokio::task::spawn_blocking(move || secret_scan(&repo, &base, &head))
                .await
                .map_err(|error| error.to_string())?
        };
        let scanned = &mut evidence.checks[0];
        scanned.duration_ms = Some(millis(started.elapsed()));
        (scanned.status, scanned.output) = match scan {
            Ok(found) => found,
            Err(error) => (
                CheckStatus::CouldNotStart,
                sanitize_log_message(&format!("could not read the diff: {error}")),
            ),
        };
        self.save(evidence).await;
        if evidence.checks.len() == 1 || self.stop.load(Ordering::SeqCst) {
            return Ok(());
        }

        let base_dir = self.paths.checks_dir();
        let copy = base_dir.join(format!("check-{id}"));
        let prepared = {
            let (repo, copy) = (repo.clone(), copy.clone());
            tokio::task::spawn_blocking(move || -> Result<PathBuf, String> {
                fs::create_dir_all(&base_dir).map_err(|error| error.to_string())?;
                let copy = ensure_inside(&base_dir, &copy).map_err(|error| error.to_string())?;
                remove_copy(Some(&repo), &copy)?;
                git::worktree_add_detached(&repo, &copy, &head)
                    .map_err(|error| error.to_string())?;
                Ok(copy)
            })
            .await
            .map_err(|error| error.to_string())?
        };
        let copy = match prepared {
            Ok(copy) => copy,
            Err(error) => {
                // Whatever half-made copy is left goes too.
                let _ = blocking_remove(Some(repo), copy).await;
                return Err(format!(
                    "could not check out a clean copy of the result: {error}"
                ));
            }
        };

        let env = check_env(std::env::vars_os());
        let timeout = timeout_from_env();
        for index in 1..evidence.checks.len() {
            if self.stop.load(Ordering::SeqCst) {
                break;
            }
            evidence.checks[index].status = CheckStatus::Running;
            self.save(evidence).await;
            let spec = CheckSpec {
                name: evidence.checks[index].name.clone(),
                program: evidence.checks[index].program.clone(),
                args: evidence.checks[index].args.clone(),
            };
            let (cwd, env, stop) = (copy.clone(), env.clone(), self.stop.clone());
            let outcome =
                tokio::task::spawn_blocking(move || run_check(&spec, &cwd, &env, timeout, &stop))
                    .await
                    .map_err(|error| error.to_string())?;
            let check = &mut evidence.checks[index];
            check.status = outcome.status;
            check.exit_code = outcome.exit_code;
            check.duration_ms = Some(outcome.duration_ms);
            check.output = outcome.output;
            self.save(evidence).await;
        }
        if let Err(error) = blocking_remove(Some(repo), copy).await {
            self.logger.info(&format!(
                "could not remove the check copy of run {id}: {error}"
            ));
        }
        Ok(())
    }
}

/// Repository, base commit and result commit of a run's kept result.
async fn locate(store: &StoreHandle, id: u64) -> io::Result<(PathBuf, String, String)> {
    let run = store
        .get_run(id)
        .await?
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "run not found"))?;
    let no_result = || {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "this run has no kept result (it changed nothing, or the result was discarded)",
        )
    };
    let (Some(RunResult::Kept { .. }), Some(project), Some(branch), Some(base)) =
        (run.result, run.project_id, run.branch, run.base_commit)
    else {
        return Err(no_result());
    };
    if branch != git::run_branch(id) {
        return Err(no_result());
    }
    let repo = PathBuf::from(store.get_project(project).await?.path);
    let (lookup, found) = (repo.clone(), branch.clone());
    let head = tokio::task::spawn_blocking(move || git::branch_commit(&lookup, &found))
        .await
        .map_err(io::Error::other)?
        .map_err(|error| match error {
            git::GitError::Refused(why) => io::Error::new(io::ErrorKind::InvalidInput, why),
            other => io::Error::other(other.to_string()),
        })?;
    Ok((repo, base, head))
}

/// `GetResultDiff`: per-file changes and a unified diff of a kept result against its base.
pub(crate) async fn result_diff(store: &StoreHandle, id: u64) -> io::Result<ResultDiff> {
    let (repo, base, head) = locate(store, id).await?;
    tokio::task::spawn_blocking(move || git::result_diff(&repo, id, &base, &head, PATCH_CAP))
        .await
        .map_err(io::Error::other)?
        .map_err(|error| io::Error::other(error.to_string()))
}

fn millis(elapsed: Duration) -> u64 {
    u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
}

/// Looks for credential-like text (the journal's redaction patterns) in the added lines of
/// `base..head`. Pattern based: finding nothing does not prove there is no secret.
fn secret_scan(repo: &Path, base: &str, head: &str) -> Result<(CheckStatus, String), String> {
    let (patch, cut) =
        git::patch(repo, base, head, 0, SCAN_CAP).map_err(|error| error.to_string())?;
    let (findings, total) = scan_patch(&patch);
    let mut report = if total == 0 {
        "No credential-like text found in the added lines.".to_owned()
    } else {
        let mut report = format!("Credential-like text in {total} added line(s):");
        for finding in &findings {
            report.push('\n');
            report.push_str(finding);
        }
        if total > findings.len() {
            report.push_str(&format!("\n...and {} more", total - findings.len()));
        }
        report
    };
    if patch.contains("\nBinary files ") || patch.starts_with("Binary files ") {
        report.push_str("\nBinary files were not scanned.");
    }
    if cut {
        report.push_str(&format!(
            "\nOnly the first {} MiB of the diff were scanned.",
            SCAN_CAP / (1024 * 1024)
        ));
    }
    let status = if total == 0 {
        CheckStatus::Passed
    } else {
        CheckStatus::Failed
    };
    Ok((status, cut_head(&report, MAX_CHECK_OUTPUT_BYTES)))
}

/// `path:line` of each added line the redaction would mask (at most [`MAX_FINDINGS`]), and
/// how many there are. Expects `--unified=0` output with unquoted paths.
fn scan_patch(patch: &str) -> (Vec<String>, usize) {
    let (mut path, mut line, mut header) = (String::new(), 0_u64, false);
    let (mut findings, mut total) = (Vec::new(), 0);
    for text in patch.split('\n') {
        if text.starts_with("diff --git ") {
            header = true;
            path.clear();
            continue;
        }
        if text.starts_with("@@") {
            header = false;
            line = new_start(text);
            continue;
        }
        if header {
            if let Some(name) = text.strip_prefix("+++ ") {
                path = name.strip_prefix("b/").unwrap_or(name).to_owned();
            }
            continue;
        }
        if let Some(added) = text.strip_prefix('+') {
            if redact(added) != added {
                total += 1;
                if findings.len() < MAX_FINDINGS {
                    let at = sanitize_log_message(&format!("{path}:{line}"));
                    findings.push(at.chars().take(MAX_FINDING_CHARS).collect());
                }
            }
            line += 1;
        } else if text.starts_with(' ') {
            line += 1;
        }
    }
    (findings, total)
}

/// The first line number on the new side of a hunk header `@@ -a,b +c,d @@`.
fn new_start(header: &str) -> u64 {
    header
        .split_once(" +")
        .map(|(_, rest)| rest)
        .unwrap_or_default()
        .chars()
        .take_while(char::is_ascii_digit)
        .collect::<String>()
        .parse()
        .unwrap_or(0)
}

/// The daemon's environment for a check: no `GIT_*` or `FORJA_*` variables, and git told not to
/// run hooks or an fsmonitor for anything the check itself does with git.
fn check_env(vars: impl Iterator<Item = (OsString, OsString)>) -> Vec<(OsString, OsString)> {
    let mut env = crate::runtime::agent_env(vars);
    for (key, value) in [
        ("GIT_CONFIG_COUNT", "2"),
        ("GIT_CONFIG_KEY_0", "core.hooksPath"),
        ("GIT_CONFIG_VALUE_0", "/dev/null"),
        ("GIT_CONFIG_KEY_1", "core.fsmonitor"),
        ("GIT_CONFIG_VALUE_1", "false"),
        ("GIT_TERMINAL_PROMPT", "0"),
    ] {
        env.push((key.into(), value.into()));
    }
    env
}

/// An absolute program as given; a bare name on the check's PATH (absolute entries only:
/// a relative one would resolve inside the result), trying `.exe`, `.com`, `.cmd`, `.bat`.
/// Windows runs a `.cmd` or `.bat` through cmd.exe; Rust quotes its arguments for it.
fn resolve(program: &str, env: &[(OsString, OsString)]) -> Result<PathBuf, String> {
    let path = Path::new(program);
    if path.is_absolute() {
        return if path.is_file() {
            Ok(path.to_owned())
        } else {
            Err(format!("{program} was not found"))
        };
    }
    let search = env
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case("PATH"))
        .map(|(_, value)| value.clone())
        .unwrap_or_default();
    for dir in std::env::split_paths(&search).filter(|dir| dir.is_absolute()) {
        if path.extension().is_some() && dir.join(program).is_file() {
            return Ok(dir.join(program));
        }
        for extension in [".exe", ".com", ".cmd", ".bat"] {
            let candidate = dir.join(format!("{program}{extension}"));
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }
    Err(format!("{program} was not found on PATH"))
}

#[derive(Debug)]
struct Outcome {
    status: CheckStatus,
    exit_code: Option<i32>,
    duration_ms: u64,
    output: String,
}

/// Runs one check to its end, its time limit or `stop`, then kills whatever is left of its
/// tree and waits until all of it is gone. Blocking.
fn run_check(
    spec: &CheckSpec,
    cwd: &Path,
    env: &[(OsString, OsString)],
    timeout: Duration,
    stop: &AtomicBool,
) -> Outcome {
    let started = Instant::now();
    let failed = |why: String| Outcome {
        status: CheckStatus::CouldNotStart,
        exit_code: None,
        duration_ms: millis(started.elapsed()),
        output: cut_tail(&redact(&sanitize_log_message(&why))),
    };
    if stop.load(Ordering::SeqCst) {
        return Outcome {
            status: CheckStatus::Interrupted,
            ..failed(String::new())
        };
    }
    let program = match resolve(&spec.program, env) {
        Ok(program) => program,
        Err(why) => return failed(why),
    };
    let mut command = Command::new(&program);
    command
        .args(&spec.args)
        .current_dir(cwd)
        .env_clear()
        .envs(env.iter().map(|(key, value)| (key, value)))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let (mut child, job) = match spawn_in_job(&mut command) {
        Ok(started) => started,
        Err(error) => return failed(format!("could not start {}: {error}", spec.program)),
    };
    let tail = Arc::new(Mutex::new(VecDeque::new()));
    let mut readers = Vec::new();
    let pipes: [Option<Box<dyn Read + Send>>; 2] = [
        child
            .stdout
            .take()
            .map(|pipe| Box::new(pipe) as Box<dyn Read + Send>),
        child
            .stderr
            .take()
            .map(|pipe| Box::new(pipe) as Box<dyn Read + Send>),
    ];
    for mut pipe in pipes.into_iter().flatten() {
        let tail = tail.clone();
        readers.push(thread::spawn(move || {
            let mut chunk = [0_u8; 8192];
            while let Ok(read) = pipe.read(&mut chunk) {
                if read == 0 {
                    break;
                }
                let Ok(mut tail) = tail.lock() else { break };
                tail.extend(&chunk[..read]);
                let excess = tail.len().saturating_sub(RAW_TAIL_BYTES);
                tail.drain(..excess);
            }
        }));
    }
    let (status, ended) = loop {
        match child.try_wait() {
            Ok(Some(status)) => break (Some(status), None),
            Ok(None) => {}
            Err(_) => break (None, Some(CheckStatus::Failed)),
        }
        if stop.load(Ordering::SeqCst) {
            break (None, Some(CheckStatus::Interrupted));
        }
        if started.elapsed() >= timeout {
            break (None, Some(CheckStatus::TimedOut));
        }
        thread::sleep(POLL);
    };
    // The whole tree on a timeout or stop; leftover descendants otherwise. Their pipes close
    // with them, so the readers below always finish.
    job.terminate();
    let status = status.or_else(|| child.wait().ok().filter(|_| ended.is_none()));
    for reader in readers {
        let _ = reader.join();
    }
    job.wait_gone();
    drop(job);
    let raw: Vec<u8> = tail
        .lock()
        .map(|tail| tail.iter().copied().collect())
        .unwrap_or_default();
    let status_of = match (ended, status) {
        (Some(ended), _) => ended,
        (None, Some(status)) if status.success() => CheckStatus::Passed,
        (None, _) => CheckStatus::Failed,
    };
    Outcome {
        status: status_of,
        exit_code: status.and_then(|status| status.code()),
        duration_ms: millis(started.elapsed()),
        output: cut_tail(&redact(&printable(&raw))),
    }
}

/// Text with Windows line ends normalized and control characters other than newline and tab
/// replaced, so the stored tail stays readable and its JSON small.
fn printable(raw: &[u8]) -> String {
    String::from_utf8_lossy(raw)
        .replace("\r\n", "\n")
        .chars()
        .map(|character| match character {
            '\n' | '\t' => character,
            '\r' => '\n',
            other if other.is_control() => ' ',
            other => other,
        })
        .collect()
}

/// The last [`MAX_CHECK_OUTPUT_BYTES`] bytes, on a character boundary.
fn cut_tail(text: &str) -> String {
    let mut start = text.len().saturating_sub(MAX_CHECK_OUTPUT_BYTES);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    text[start..].to_owned()
}

/// The first `max` bytes, on a character boundary.
fn cut_head(text: &str, max: usize) -> String {
    let mut end = text.len().min(max);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

async fn blocking_remove(repo: Option<PathBuf>, copy: PathBuf) -> Result<(), String> {
    tokio::task::spawn_blocking(move || remove_copy(repo.as_deref(), &copy))
        .await
        .map_err(|error| error.to_string())?
}

/// Removes a check copy and its git registration. Idempotent. Retries: a just-killed check may
/// hold files for a moment.
fn remove_copy(repo: Option<&Path>, copy: &Path) -> Result<(), String> {
    let mut last = Ok(());
    for attempt in 0..REMOVE_ATTEMPTS {
        if attempt > 0 {
            thread::sleep(Duration::from_millis(200));
        }
        let mut errors = Vec::new();
        if let Some(repo) = repo {
            if fs::symlink_metadata(copy).is_ok()
                && let Err(error) = git::worktree_remove(repo, copy)
            {
                errors.push(error.to_string());
            }
            let _ = git::worktree_prune(repo);
        }
        if fs::symlink_metadata(copy).is_ok()
            && let Err(error) = fs::remove_dir_all(copy)
        {
            errors.push(format!("could not delete {}: {error}", copy.display()));
        }
        last = if fs::symlink_metadata(copy).is_ok() {
            Err(errors.join("; "))
        } else {
            Ok(())
        };
        if last.is_ok() {
            break;
        }
    }
    last
}

/// Startup: removes check copies a previous daemon left behind. Their evidence was already
/// marked interrupted. Only `check-<n>` folders inside the checks folder are touched.
pub(crate) async fn sweep(store: &StoreHandle, paths: &AppPaths, logger: &Logger) {
    let base = paths.checks_dir();
    for entry in fs::read_dir(&base).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(id) = name
            .strip_prefix("check-")
            .and_then(|n| n.parse::<u64>().ok())
            .filter(|id| name == format!("check-{id}"))
        else {
            continue;
        };
        let Ok(copy) = ensure_inside(&base, &entry.path()) else {
            continue;
        };
        let project = store
            .get_run(id)
            .await
            .ok()
            .flatten()
            .and_then(|run| run.project_id);
        let repo = match project {
            Some(project) => store.get_project(project).await.ok().map(|p| p.path.into()),
            None => None,
        };
        match blocking_remove(repo, copy).await {
            Ok(()) => logger.info(&format!("removed the leftover check copy of run {id}")),
            Err(error) => logger.info(&format!("leftover check copy of run {id}: {error}")),
        }
    }
}

/// Suggestions from files at the repository root. Never stored or run here: the human
/// confirms them with `SetProjectChecks`.
pub(crate) fn detect(repo: &Path) -> Vec<CheckSpec> {
    let spec = |name: &str, program: &str, args: &[&str]| CheckSpec {
        name: name.to_owned(),
        program: program.to_owned(),
        args: args.iter().map(|arg| (*arg).to_owned()).collect(),
    };
    let exists = |name: &str| repo.join(name).is_file();
    let mut found = Vec::new();
    if exists("Cargo.toml") {
        found.push(spec("Rust tests", "cargo", &["test"]));
    }
    if let Some(Ok(package)) = read_small(&repo.join("package.json"))
        .map(|text| serde_json::from_str::<serde_json::Value>(&text))
    {
        let manager = if exists("pnpm-lock.yaml") {
            "pnpm"
        } else if exists("yarn.lock") {
            "yarn"
        } else if exists("bun.lock") || exists("bun.lockb") {
            "bun"
        } else {
            "npm"
        };
        for (script, label) in [("test", "Tests"), ("build", "Build"), ("lint", "Lint")] {
            if package["scripts"][script].is_string() {
                found.push(spec(
                    &format!("{label} ({manager})"),
                    manager,
                    &["run", script],
                ));
            }
        }
    }
    let mentions_pytest = ["pyproject.toml", "setup.cfg", "tox.ini"]
        .iter()
        .any(|name| read_small(&repo.join(name)).is_some_and(|text| text.contains("pytest")));
    if exists("pytest.ini") || mentions_pytest {
        found.push(spec("Python tests", "python", &["-m", "pytest"]));
    }
    if exists("go.mod") {
        found.push(spec("Go tests", "go", &["test", "./..."]));
    }
    found.truncate(MAX_CHECKS);
    found
}

/// At most 1 MiB of a text file.
fn read_small(path: &Path) -> Option<String> {
    let mut text = String::new();
    fs::File::open(path)
        .ok()?
        .take(1024 * 1024)
        .read_to_string(&mut text)
        .ok()?;
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(program: &str, args: &[&str]) -> CheckSpec {
        CheckSpec {
            name: "T".to_owned(),
            program: program.to_owned(),
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        }
    }

    fn real_env() -> Vec<(OsString, OsString)> {
        check_env(std::env::vars_os())
    }

    fn run(program: &str, args: &[&str], timeout: Duration) -> Outcome {
        let stop = AtomicBool::new(false);
        run_check(
            &spec(program, args),
            &std::env::temp_dir(),
            &real_env(),
            timeout,
            &stop,
        )
    }

    const LONG: Duration = Duration::from_secs(60);

    #[test]
    fn a_passing_and_a_failing_check() {
        let passed = run("cmd", &["/c", "echo hello"], LONG);
        assert_eq!(passed.status, CheckStatus::Passed, "{passed:?}");
        assert_eq!(passed.exit_code, Some(0));
        assert!(passed.output.contains("hello"), "{passed:?}");

        let failed = run("cmd.exe", &["/c", "echo broken 1>&2 & exit 3"], LONG);
        assert_eq!(failed.status, CheckStatus::Failed, "{failed:?}");
        assert_eq!(failed.exit_code, Some(3));
        assert!(
            failed.output.contains("broken"),
            "stderr is kept: {failed:?}"
        );
    }

    #[test]
    fn a_missing_program_could_not_start() {
        for program in ["forja-no-such-program", r"C:\forja-no-such-dir\x.exe"] {
            let outcome = run(program, &[], LONG);
            assert_eq!(outcome.status, CheckStatus::CouldNotStart, "{outcome:?}");
            assert!(outcome.output.contains("not found"), "{outcome:?}");
            assert_eq!(outcome.exit_code, None);
        }
    }

    #[test]
    fn a_timeout_kills_the_whole_tree() {
        // ping is a grandchild holding the output pipe: the check only returns once it died.
        let started = Instant::now();
        let outcome = run(
            "cmd",
            &["/c", "ping -n 60 127.0.0.1"],
            Duration::from_secs(1),
        );
        assert_eq!(outcome.status, CheckStatus::TimedOut, "{outcome:?}");
        assert_eq!(outcome.exit_code, None);
        assert!(
            started.elapsed() < Duration::from_secs(15),
            "{:?}",
            started.elapsed()
        );

        let stop = AtomicBool::new(true);
        let stopped = run_check(
            &spec("cmd", &["/c", "echo x"]),
            &std::env::temp_dir(),
            &real_env(),
            LONG,
            &stop,
        );
        assert_eq!(stopped.status, CheckStatus::Interrupted);
    }

    #[test]
    fn output_is_a_bounded_redacted_tail() {
        let outcome = run(
            "cmd",
            &[
                "/c",
                "echo password=hunter2& for /l %i in (1,1,2000) do @echo line %i& echo api_key=abc123",
            ],
            LONG,
        );
        assert_eq!(outcome.status, CheckStatus::Passed, "{outcome:?}");
        assert!(outcome.output.len() <= MAX_CHECK_OUTPUT_BYTES);
        assert!(outcome.output.contains("line 2000"), "{}", outcome.output);
        assert!(!outcome.output.contains("line 1\n"));
        assert!(!outcome.output.contains("abc123") && !outcome.output.contains('\r'));
    }

    #[test]
    fn the_environment_is_cleaned() {
        let mut base: Vec<(OsString, OsString)> = ["SystemRoot", "ComSpec"]
            .iter()
            .filter_map(|key| std::env::var_os(key).map(|value| ((*key).into(), value)))
            .collect();
        // Not the real PATH: only the tail of the output is kept, and a long one (CI runners)
        // pushes the variables checked below out of it.
        let system32 = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
        base.push(("PATH".into(), system32.into()));
        for (key, value) in [
            ("GIT_DIR", "C:\\elsewhere"),
            ("git_work_tree", "x"),
            ("FORJA_DATA_DIR", "C:\\data"),
            ("KEEP_ME", "kept"),
        ] {
            base.push((key.into(), value.into()));
        }
        let env = check_env(base.into_iter());
        let stop = AtomicBool::new(false);
        let outcome = run_check(
            &spec("cmd", &["/c", "set"]),
            &std::env::temp_dir(),
            &env,
            LONG,
            &stop,
        );
        let upper = outcome.output.to_ascii_uppercase();
        assert!(
            outcome.output.contains("KEEP_ME=kept"),
            "{}",
            outcome.output
        );
        assert!(outcome.output.contains("GIT_CONFIG_VALUE_0=/dev/null"));
        assert!(!upper.contains("GIT_DIR=") && !upper.contains("GIT_WORK_TREE="));
        assert!(!upper.contains("FORJA_"), "{}", outcome.output);
    }

    #[test]
    fn a_relative_path_entry_is_never_searched() {
        let env = vec![(OsString::from("PATH"), OsString::from("."))];
        assert!(resolve("cmd", &env).is_err());
        let found = resolve("cmd", &real_env()).unwrap();
        assert!(found.is_absolute() && found.is_file(), "{found:?}");
    }

    #[test]
    fn the_scan_names_the_file_and_line_of_credential_like_text() {
        let patch = "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n\
                     @@ -3,0 +4,2 @@\n+let ok = 1;\n+let key = \"sk-abcdefghijklmnopqrstuv\";\n\
                     diff --git a/notes.txt b/notes.txt\nnew file mode 100644\n--- /dev/null\n\
                     +++ b/notes.txt\n@@ -0,0 +1 @@\n+password=hunter2\n\
                     diff --git a/old.txt b/old.txt\n--- a/old.txt\n+++ /dev/null\n@@ -1 +0,0 @@\n\
                     -token=removed-is-fine\n";
        let (findings, total) = scan_patch(patch);
        assert_eq!(total, 2);
        assert_eq!(findings, ["src/a.rs:5", "notes.txt:1"]);
        assert_eq!(
            scan_patch("diff --git a/x b/x\n+++ b/x\n@@ -1 +1 @@\n+hello\n").1,
            0
        );
        // A header-looking added line inside a hunk is still content.
        let tricky = "diff --git a/x b/x\n+++ b/x\n@@ -0,0 +1,2 @@\n+++ password=hunter2\n+ok\n";
        assert_eq!(scan_patch(tricky), (vec!["x:1".to_owned()], 1));
    }

    #[test]
    fn detection_only_suggests_from_known_files() {
        let root = std::env::temp_dir().join(format!("forja-detect-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        assert!(detect(&root).is_empty());
        fs::write(root.join("Cargo.toml"), "[package]").unwrap();
        fs::write(
            root.join("package.json"),
            r#"{"scripts":{"test":"vitest run","lint":"eslint .","dev":"vite"}}"#,
        )
        .unwrap();
        fs::write(root.join("pnpm-lock.yaml"), "").unwrap();
        fs::write(root.join("pyproject.toml"), "[tool.pytest.ini_options]").unwrap();
        fs::write(root.join("go.mod"), "module x").unwrap();
        let found = detect(&root);
        let shown: Vec<String> = found
            .iter()
            .map(|check| format!("{}|{} {}", check.name, check.program, check.args.join(" ")))
            .collect();
        assert_eq!(
            shown,
            [
                "Rust tests|cargo test",
                "Tests (pnpm)|pnpm run test",
                "Lint (pnpm)|pnpm run lint",
                "Python tests|python -m pytest",
                "Go tests|go test ./...",
            ]
        );
        forja_core::validate_checks(&found).unwrap();
        // Broken JSON suggests nothing for it, and never fails.
        fs::write(root.join("package.json"), "{not json").unwrap();
        assert_eq!(detect(&root).len(), 3);
        let _ = fs::remove_dir_all(&root);
    }
}
