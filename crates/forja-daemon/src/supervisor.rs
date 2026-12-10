//! Starts the fake agent and records how the run ends. One run at a time (enforced by SQLite).

use std::io;
use std::path::PathBuf;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, OnceLock};

use forja_core::paths::{ensure_inside, worktree_path};
use forja_core::{
    AppPaths, MAX_LIST_RUNS, Project, Run, RunResult, RunState, RunUpdate, Scenario, StoreHandle,
    roles,
};
use forja_protocol::PendingPermission;
use tokio::sync::{Mutex, watch};
use tokio::task::JoinHandle;

use crate::acp::{AcpRuntime, Limits, model_from_env, opencode_spec, resolve_opencode};
use crate::checks::Checks;
use crate::cleanup::{self, Target};
use crate::git;
use crate::logging::Logger;
use crate::output::Journal;
use crate::permissions::{Answer, Mode};
use crate::runtime::{End, EndReason, Event, FakeAgentRuntime, Runtime, Session, StartSpec};

/// Longest prompt accepted from a client.
const MAX_PROMPT_BYTES: usize = 64 * 1024;

/// What a run drives, validated before anything is created.
enum Agent {
    Fake(Scenario),
    OpenCode {
        exe: PathBuf,
        prompt: String,
        mode: Mode,
    },
}

#[derive(Clone)]
pub(crate) struct Supervisor {
    store: StoreHandle,
    paths: AppPaths,
    agent: PathBuf,
    logger: Arc<Logger>,
    slot: Arc<Mutex<Slot>>,
    /// Runs the evidence of kept work item results (FOR-43).
    checks: Checks,
}

#[derive(Default)]
struct Slot {
    closed: bool,
    active: Option<Active>,
}

struct Active {
    id: u64,
    session: Arc<dyn Session>,
    /// Set before terminating the job, so the monitor records why the run ended.
    stop_reason: Arc<OnceLock<&'static str>>,
    monitor: JoinHandle<()>,
    /// Closes when the monitor ends, so a cancel can wait without holding the slot.
    done: watch::Receiver<()>,
}

impl Supervisor {
    pub(crate) fn new(
        store: StoreHandle,
        paths: AppPaths,
        logger: Arc<Logger>,
    ) -> io::Result<Self> {
        // ponytail: the agent is the test-only fake-agent beside forjad.exe; real runtimes
        // replace this lookup in a later version.
        let agent = std::env::current_exe()?.with_file_name("fake-agent.exe");
        Ok(Self {
            checks: Checks::new(store.clone(), paths.clone(), logger.clone()),
            store,
            paths,
            agent,
            logger,
            slot: Arc::default(),
        })
    }

    /// With a `project_id` the agent runs in a fresh git worktree of that project (branch
    /// `forja/run-<id>`), never in the user's working tree. Runtime "opencode" needs a project
    /// and a prompt and ignores `scenario` (older clients send a placeholder); "fake" (the
    /// default) needs a scenario and takes no prompt. `permission_mode` (default "supervised")
    /// only applies to "opencode".
    pub(crate) async fn start(
        &self,
        scenario: Option<Scenario>,
        project_id: Option<u64>,
        prompt: Option<String>,
        runtime: Option<String>,
        permission_mode: Option<String>,
    ) -> io::Result<Run> {
        let invalid =
            |message: &str| io::Error::new(io::ErrorKind::InvalidInput, message.to_owned());
        let mode = Mode::parse(permission_mode.as_deref())?;
        let agent = match (runtime.as_deref().unwrap_or("fake"), prompt) {
            ("fake", _) if permission_mode.is_some() => {
                return Err(invalid("the fake runtime has no permissions"));
            }
            ("fake", None) => {
                let scenario =
                    scenario.ok_or_else(|| invalid("the fake runtime needs a scenario"))?;
                scenario.validate()?;
                Agent::Fake(scenario)
            }
            ("fake", Some(_)) => return Err(invalid("the fake runtime takes no prompt")),
            ("opencode", prompt) => {
                if project_id.is_none() {
                    return Err(invalid("the opencode runtime needs a project_id"));
                }
                let prompt = prompt.filter(|prompt| !prompt.trim().is_empty());
                let prompt =
                    prompt.ok_or_else(|| invalid("the opencode runtime needs a prompt"))?;
                if prompt.len() > MAX_PROMPT_BYTES {
                    return Err(invalid("the prompt is too long"));
                }
                Agent::OpenCode {
                    exe: resolve_opencode()?,
                    prompt,
                    mode,
                }
            }
            _ => return Err(invalid("unknown runtime (use \"fake\" or \"opencode\")")),
        };
        // Held across the spawn so shutdown cannot miss a run that is still starting.
        let mut slot = self.slot.lock().await;
        let project = match project_id {
            Some(id) => Some(self.store.get_project(id).await?),
            None => None,
        };
        self.begin(&mut slot, agent, project, None).await
    }

    /// Runs a work item: the prompt comes from the employee's role pack, memory notes and the
    /// task, and the role limits the permission mode. Everything is validated before a run exists.
    pub(crate) async fn start_work_item(
        &self,
        id: u64,
        permission_mode: Option<String>,
    ) -> io::Result<Run> {
        let mut slot = self.slot.lock().await;
        let item = self.store.get_work_item(id).await?;
        let employee = self.store.get_employee(item.employee_id).await?;
        let pack = roles::lookup(&employee.role_id, employee.role_version).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "this version of Forja does not have the employee's role",
            )
        })?;
        let mode = Mode::parse(Some(pack.permission_mode(permission_mode.as_deref())?))?;
        let notes: Vec<String> = self
            .store
            .list_memory_notes(employee.id)
            .await?
            .into_iter()
            .map(|note| note.content)
            .collect();
        let prompt = roles::compose(pack, &notes, &item.title, &item.description)?;
        let agent = Agent::OpenCode {
            exe: resolve_opencode()?,
            prompt,
            mode,
        };
        let project = self.store.get_project(item.project_id).await?;
        self.begin(&mut slot, agent, Some(project), Some(id)).await
    }

    /// Records the run, creates its worktree and launches the agent.
    async fn begin(
        &self,
        slot: &mut Slot,
        agent: Agent,
        project: Option<Project>,
        work_item: Option<u64>,
    ) -> io::Result<Run> {
        if slot.closed {
            return Err(io::Error::other("daemon is stopping"));
        }
        let run = match (work_item, &agent) {
            (Some(item), _) => self.store.start_work_item_run(item).await?,
            (None, Agent::Fake(scenario)) => self.store.start_run(Some(*scenario)).await?,
            (None, Agent::OpenCode { .. }) => self.store.start_run(None).await?,
        };

        let target = match &project {
            Some(project) => match self.create_worktree(run.id, project).await {
                Ok(target) => Some(target),
                Err(error) => {
                    self.fail(run.id, format!("could not create the worktree: {error}"))
                        .await?;
                    return Err(io::Error::other("could not create the worktree"));
                }
            },
            None => None,
        };
        let cwd = target.as_ref().map(|target| target.path.clone());

        match self.launch(run.id, agent, cwd, target.clone()).await {
            Ok((running, active)) => {
                slot.active = Some(active);
                Ok(running)
            }
            Err(error) => {
                // Dropping the job inside `launch` already killed whatever had started.
                let mut reason = format!("could not start the agent: {error}");
                if let Some(target) = target {
                    let id = target.id;
                    if let Err(error) = target.settle(&self.store).await {
                        self.logger
                            .info(&format!("worktree cleanup for run {id} failed: {error}"));
                        reason.push_str(&format!("; worktree cleanup failed: {error}"));
                    }
                }
                let update = RunUpdate {
                    reason: Some(reason),
                    ..RunUpdate::default()
                };
                self.store
                    .transition_run(run.id, RunState::Failed, update)
                    .await?;
                Err(io::Error::other("could not start the agent"))
            }
        }
    }

    /// Deletes the kept branch of a finished run. Nothing else is touched.
    pub(crate) async fn discard_result(&self, id: u64) -> io::Result<Run> {
        // Serializes with starts and other discards.
        let _slot = self.slot.lock().await;
        self.discard(id).await
    }

    /// Deletes the kept branches of `ids`, only when every one is a finished run whose work
    /// item was accepted or rejected, or that had none: otherwise nothing is deleted. Only on
    /// the human's request, never automatically. Stops at the first git failure.
    pub(crate) async fn clean_results(&self, mut ids: Vec<u64>) -> io::Result<Vec<Run>> {
        ids.sort_unstable();
        ids.dedup();
        if ids.is_empty() || ids.len() > MAX_LIST_RUNS {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("give between 1 and {MAX_LIST_RUNS} run ids"),
            ));
        }
        let _slot = self.slot.lock().await;
        for &id in &ids {
            if !self.store.is_result_cleanable(id).await? {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "run {id} has no kept result that was reviewed (accepted or rejected) \
                         or belongs to no task; nothing was deleted"
                    ),
                ));
            }
        }
        let mut cleaned = Vec::with_capacity(ids.len());
        for id in ids {
            cleaned.push(self.discard(id).await?);
        }
        self.logger.info(&format!(
            "cleaned up the kept results of {} runs",
            cleaned.len()
        ));
        Ok(cleaned)
    }

    /// Call with the slot held.
    async fn discard(&self, id: u64) -> io::Result<Run> {
        let missing = || io::Error::new(io::ErrorKind::NotFound, "run not found");
        let run = self.store.get_run(id).await?.ok_or_else(missing)?;
        let (Some(RunResult::Kept { .. }), Some(branch), Some(project)) =
            (run.result, run.branch, run.project_id)
        else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "this run has no kept result to discard",
            ));
        };
        let repo = PathBuf::from(self.store.get_project(project).await?.path);
        tokio::task::spawn_blocking(move || git::discard_run_branch(&repo, id, &branch))
            .await
            .map_err(io::Error::other)?
            .map_err(|error| {
                self.logger
                    .info(&format!("discard of run {id} failed: {error}"));
                io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "could not delete the branch; is it checked out?",
                )
            })?;
        self.store.set_run_result(id, RunResult::Discarded).await?;
        self.store.get_run(id).await?.ok_or_else(missing)
    }

    /// Creates the run's branch and worktree off the project's HEAD and records them.
    async fn create_worktree(&self, id: u64, project: &Project) -> io::Result<Target> {
        let (repo, base) = (PathBuf::from(&project.path), self.paths.worktrees_dir());
        let (repo_path, cleanup_base) = (repo.clone(), base.clone());
        let branch = git::run_branch(id);
        let creation = branch.clone();
        // Git is blocking and can take seconds: keep it off the IPC runtime threads.
        let (path, base_commit) = tokio::task::spawn_blocking(move || -> io::Result<_> {
            std::fs::create_dir_all(&base)?;
            let path = ensure_inside(&base, &worktree_path(&base, id))
                .map_err(|error| io::Error::other(error.to_string()))?;
            let git_error = |error: git::GitError| io::Error::other(error.to_string());
            let base_commit = git::head_commit(&repo).map_err(git_error)?;
            git::worktree_add(&repo, &path, &creation, &base_commit).map_err(git_error)?;
            Ok((path, base_commit))
        })
        .await
        .map_err(io::Error::other)??;
        let recorded = self
            .store
            .set_run_worktree(
                id,
                project.id,
                branch.clone(),
                path.to_string_lossy().into_owned(),
                base_commit.clone(),
            )
            .await;
        let target = Target {
            base: cleanup_base,
            repo: Some(repo_path),
            id,
            path,
            base_commit: Some(base_commit),
        };
        if let Err(error) = recorded {
            let _ = target.settle(&self.store).await;
            return Err(error);
        }
        Ok(target)
    }

    async fn fail(&self, id: u64, reason: String) -> io::Result<()> {
        let update = RunUpdate {
            reason: Some(reason),
            ..RunUpdate::default()
        };
        self.store
            .transition_run(id, RunState::Failed, update)
            .await
            .map(drop)
    }

    /// Refuses new runs, terminates the active tree and waits until its outcome is recorded.
    pub(crate) async fn shutdown(&self) {
        let active = {
            let mut slot = self.slot.lock().await;
            slot.closed = true;
            slot.active.take()
        };
        if let Some(active) = active {
            active.stop("daemon stopped").await;
        }
        // After the run: its end may still have queued checks.
        self.checks.shutdown().await;
    }

    /// Hard-terminates the whole tree of an active run and returns the recorded outcome.
    /// Idempotent: a run that already ended is returned unchanged.
    pub(crate) async fn cancel(&self, id: u64) -> io::Result<Run> {
        // The slot is held only to signal: preserving the result runs git for up to tens of
        // seconds, and permission answers or a discard must not wait for it. Every cancel,
        // concurrent ones included, still waits for the recorded outcome. A start meanwhile
        // is refused by SQLite (one active run).
        let done = {
            let slot = self.slot.lock().await;
            slot.active
                .as_ref()
                .filter(|active| active.id == id)
                .map(|active| {
                    active.request_stop("cancelled by user");
                    active.done.clone()
                })
        };
        if let Some(mut done) = done {
            // Errs once the monitor ended and dropped its sender: that is the signal.
            let _ = done.changed().await;
        }
        self.store
            .get_run(id)
            .await?
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "run not found"))
    }

    /// The permission requests of the active run `id` that wait for a human.
    pub(crate) async fn pending_permissions(&self, id: u64) -> io::Result<Vec<PendingPermission>> {
        let slot = self.slot.lock().await;
        Ok(active_run(&slot, id)?.session.pending_permissions())
    }

    /// Records a human's answer; the run acts on it within a moment. Unknown runs, unknown or
    /// expired requests and repeated answers are errors, never guesses.
    pub(crate) async fn answer_permission(
        &self,
        id: u64,
        request_id: &str,
        answer: Answer,
    ) -> io::Result<()> {
        let slot = self.slot.lock().await;
        active_run(&slot, id)?
            .session
            .answer_permission(request_id, answer)
            .map_err(io::Error::from)
    }

    async fn launch(
        &self,
        id: u64,
        agent: Agent,
        cwd: Option<PathBuf>,
        target: Option<Target>,
    ) -> io::Result<(Run, Active)> {
        let (session, events): (Arc<dyn Session>, Receiver<Event>) = match agent {
            Agent::Fake(scenario) => {
                let spec = StartSpec {
                    executable: self.agent.clone(),
                    args: scenario.args().into_iter().map(Into::into).collect(),
                    cwd,
                    env: Vec::new(),
                };
                let (session, events) = FakeAgentRuntime.start(spec)?;
                (Arc::new(session), events)
            }
            Agent::OpenCode { exe, prompt, mode } => {
                let cwd = cwd.ok_or_else(|| io::Error::other("no worktree for the agent"))?;
                let spec = opencode_spec(exe, cwd);
                let runtime = AcpRuntime {
                    model: model_from_env(),
                    limits: Limits::from_env(),
                    mode,
                    prompt: Some(prompt),
                };
                let (session, events) = runtime.start(spec)?;
                (Arc::new(session), events)
            }
        };

        let update = RunUpdate {
            pid: Some(session.pid()),
            ..RunUpdate::default()
        };
        // On failure the dropped session kills the tree.
        let running = self
            .store
            .transition_run(id, RunState::Running, update)
            .await?;

        let stop_reason = Arc::new(OnceLock::new());
        let (finished, done) = watch::channel(());
        let monitor = tokio::spawn(monitor(
            self.store.clone(),
            id,
            session.clone(),
            events,
            stop_reason.clone(),
            target,
            self.logger.clone(),
            finished,
            self.checks.clone(),
        ));
        let active = Active {
            id,
            session,
            stop_reason,
            monitor,
            done,
        };
        Ok((running, active))
    }
}

fn active_run(slot: &Slot, id: u64) -> io::Result<&Active> {
    slot.active
        .as_ref()
        .filter(|active| active.id == id && !active.monitor.is_finished())
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "run is not active"))
}

impl Active {
    /// Cancelling kills the whole tree; the processes inside cannot intercept it.
    fn request_stop(&self, reason: &'static str) {
        if !self.monitor.is_finished() {
            let _ = self.stop_reason.set(reason);
            self.session.cancel();
        }
    }

    async fn stop(self, reason: &'static str) {
        self.request_stop(reason);
        let _ = self.monitor.await;
    }
}

/// Journals the agent's output until its `End`. Blocking.
fn journal(id: u64, events: &Receiver<Event>, store: StoreHandle) -> Option<End> {
    let mut journal = Journal::new(id, store, tokio::runtime::Handle::current());
    let mut end = None;
    // Queue order is output order, so `End` is only seen after all output was journaled.
    while end.is_none() {
        let Ok(mut event) = events.recv() else { break };
        loop {
            match event {
                Event::Message { stream, text } => journal.message(stream, text),
                Event::End(last) => end = Some(last),
                Event::ToolCall {
                    name,
                    status,
                    input,
                } => journal.tool_call(&name, &status, &input),
                Event::Error(message) => journal.error(&message),
                Event::PermissionRequest(note) => journal.permission(&note),
            }
            match events.try_recv() {
                Ok(next) if end.is_none() => event = next,
                _ => break,
            }
        }
        journal.flush();
    }
    journal.finish();
    end
}

#[allow(clippy::too_many_arguments)]
async fn monitor(
    store: StoreHandle,
    id: u64,
    session: Arc<dyn Session>,
    events: Receiver<Event>,
    stop_reason: Arc<OnceLock<&'static str>>,
    cleanup: Option<Target>,
    logger: Arc<Logger>,
    finished: watch::Sender<()>,
    checks: Checks,
) {
    let waited = tokio::task::spawn_blocking({
        let store = store.clone();
        move || {
            let end = journal(id, &events, store);
            session.shutdown();
            end
        }
    })
    .await;

    let (state, mut update) = match waited {
        Ok(Some(end)) => {
            let (state, reason) = match end.reason {
                EndReason::Cancelled => (
                    RunState::Cancelled,
                    stop_reason
                        .get()
                        .map(|reason| (*reason).to_owned())
                        .or(end.detail),
                ),
                EndReason::Completed => (RunState::Succeeded, end.detail),
                EndReason::Failed => (RunState::Failed, end.detail),
            };
            let update = RunUpdate {
                exit_code: end.exit_code,
                reason,
                ..RunUpdate::default()
            };
            (state, update)
        }
        _ => (
            RunState::Failed,
            RunUpdate {
                reason: Some("could not wait for the agent".to_owned()),
                ..RunUpdate::default()
            },
        ),
    };
    // The worktree is settled before anyone can see the run as finished. A failed cleanup
    // never changes the outcome; it is appended to the reason and logged.
    if let Some(target) = cleanup
        && let Err(error) = target.settle(&store).await.inspect(|result| {
            if let RunResult::Preserved { error } = result {
                logger.info(&format!("kept the worktree of run {id}: {error}"));
            }
        })
    {
        logger.info(&format!("worktree cleanup for run {id} failed: {error}"));
        let note = format!("worktree cleanup failed: {error}");
        update.reason = Some(
            update
                .reason
                .take()
                .map_or(note.clone(), |reason| format!("{reason}; {note}")),
        );
    }
    // Recorded before the item reaches review, so review never shows a result without its
    // pending evidence. Only work item runs that kept a result get one.
    let evidence = match store.begin_evidence(id).await {
        Ok(evidence) => evidence,
        Err(error) => {
            logger.info(&format!("could not record the checks of run {id}: {error}"));
            None
        }
    };
    // A run closed meanwhile rejects this transition on purpose.
    let _ = store.transition_run(id, state, update).await;
    drop(finished);
    if let Some(evidence) = evidence {
        checks.spawn(evidence);
    }
    cleanup::compact_journal(&store, &logger).await;
}
