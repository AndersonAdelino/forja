//! Starts the fake agent and records how the run ends. One run at a time (enforced by SQLite).

use std::io;
use std::path::PathBuf;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, OnceLock};

use forja_core::paths::{ensure_inside, worktree_path};
use forja_core::{AppPaths, Project, Run, RunState, RunUpdate, Scenario, StoreHandle};
use tokio::sync::Mutex;
use tokio::task::JoinHandle;

use crate::cleanup::Target;
use crate::git;
use crate::logging::Logger;
use crate::output::Journal;
use crate::runtime::{
    End, EndReason, Event, FakeAgentRuntime, FakeAgentSession, Runtime, Session, StartSpec,
};

#[derive(Clone)]
pub(crate) struct Supervisor {
    store: StoreHandle,
    paths: AppPaths,
    agent: PathBuf,
    logger: Arc<Logger>,
    slot: Arc<Mutex<Slot>>,
}

#[derive(Default)]
struct Slot {
    closed: bool,
    active: Option<Active>,
}

struct Active {
    id: u64,
    session: Arc<FakeAgentSession>,
    /// Set before terminating the job, so the monitor records why the run ended.
    stop_reason: Arc<OnceLock<&'static str>>,
    monitor: JoinHandle<()>,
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
            store,
            paths,
            agent,
            logger,
            slot: Arc::default(),
        })
    }

    /// With a `project_id` the agent runs in a fresh git worktree of that project (branch
    /// `forja/run-<id>`), never in the user's working tree.
    pub(crate) async fn start(
        &self,
        scenario: Scenario,
        project_id: Option<u64>,
    ) -> io::Result<Run> {
        scenario.validate()?;
        // Held across the spawn so shutdown cannot miss a run that is still starting.
        let mut slot = self.slot.lock().await;
        if slot.closed {
            return Err(io::Error::other("daemon is stopping"));
        }
        let project = match project_id {
            Some(id) => Some(self.store.get_project(id).await?),
            None => None,
        };
        let run = self.store.start_run(scenario).await?;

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

        match self.launch(run.id, scenario, cwd, target.clone()).await {
            Ok((running, active)) => {
                slot.active = Some(active);
                Ok(running)
            }
            Err(error) => {
                // Dropping the job inside `launch` already killed whatever had started.
                let mut reason = format!("could not start the agent: {error}");
                if let Some(target) = target {
                    let id = target.id;
                    if let Err(error) = target.clean().await {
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

    /// Creates the run's branch and worktree off the project's HEAD and records them.
    async fn create_worktree(&self, id: u64, project: &Project) -> io::Result<Target> {
        let (repo, base) = (PathBuf::from(&project.path), self.paths.worktrees_dir());
        let (repo_path, cleanup_base) = (repo.clone(), base.clone());
        let branch = format!("forja/run-{id}");
        let creation = branch.clone();
        // Git is blocking and can take seconds: keep it off the IPC runtime threads.
        let path = tokio::task::spawn_blocking(move || -> io::Result<PathBuf> {
            std::fs::create_dir_all(&base)?;
            let path = ensure_inside(&base, &worktree_path(&base, id))
                .map_err(|error| io::Error::other(error.to_string()))?;
            git::worktree_add(&repo, &path, &creation, "HEAD")
                .map_err(|error| io::Error::other(error.to_string()))?;
            Ok(path)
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
            )
            .await;
        let target = Target {
            base: cleanup_base,
            repo: Some(repo_path),
            id,
            path,
        };
        if let Err(error) = recorded {
            let _ = target.clean().await;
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
    }

    /// Hard-terminates the whole tree of an active run and returns the recorded outcome.
    /// Idempotent: a run that already ended is returned unchanged.
    pub(crate) async fn cancel(&self, id: u64) -> io::Result<Run> {
        // Held until the outcome is recorded, so a concurrent cancel sees the final state.
        let mut slot = self.slot.lock().await;
        if let Some(active) = slot.active.take_if(|active| active.id == id) {
            active.stop("cancelled by user").await;
        }
        self.store
            .get_run(id)
            .await?
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "run not found"))
    }

    async fn launch(
        &self,
        id: u64,
        scenario: Scenario,
        cwd: Option<PathBuf>,
        target: Option<Target>,
    ) -> io::Result<(Run, Active)> {
        let spec = StartSpec {
            executable: self.agent.clone(),
            args: scenario.args().into_iter().map(Into::into).collect(),
            cwd,
            env: Vec::new(),
        };
        let (session, events) = FakeAgentRuntime.start(spec)?;

        let update = RunUpdate {
            pid: Some(session.pid()),
            ..RunUpdate::default()
        };
        // On failure the dropped session kills the tree.
        let running = self
            .store
            .transition_run(id, RunState::Running, update)
            .await?;

        let session = Arc::new(session);
        let stop_reason = Arc::new(OnceLock::new());
        let monitor = tokio::spawn(monitor(
            self.store.clone(),
            id,
            session.clone(),
            events,
            stop_reason.clone(),
            target.map(|target| (target, self.logger.clone())),
        ));
        let active = Active {
            id,
            session,
            stop_reason,
            monitor,
        };
        Ok((running, active))
    }
}

impl Active {
    /// Cancelling kills the whole tree; the processes inside cannot intercept it.
    async fn stop(self, reason: &'static str) {
        if !self.monitor.is_finished() {
            let _ = self.stop_reason.set(reason);
            self.session.cancel();
        }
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
                // ponytail: tool calls, permission requests and errors are not persisted
                // yet (new event kinds are a later issue).
                Event::ToolCall { .. } | Event::PermissionRequest { .. } | Event::Error(_) => {}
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

async fn monitor(
    store: StoreHandle,
    id: u64,
    session: Arc<FakeAgentSession>,
    events: Receiver<Event>,
    stop_reason: Arc<OnceLock<&'static str>>,
    cleanup: Option<(Target, Arc<Logger>)>,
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
    // The worktree is gone before anyone can see the run as finished. A failed cleanup never
    // changes the outcome; it is appended to the reason and logged.
    if let Some((target, logger)) = cleanup
        && let Err(error) = target.clean().await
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
    // A run closed meanwhile rejects this transition on purpose.
    let _ = store.transition_run(id, state, update).await;
}
