//! Starts the fake agent and records how the run ends. One run at a time (enforced by SQLite).

use std::io;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use forja_core::paths::{ensure_inside, worktree_path};
use forja_core::{AppPaths, Project, Run, RunState, RunUpdate, Scenario, StoreHandle};
use tokio::sync::Mutex;
use tokio::task::JoinHandle;

use crate::git;
use crate::job::{Job, spawn_in_job};
use crate::output::{Budget, spawn_pump};

#[derive(Clone)]
pub(crate) struct Supervisor {
    store: StoreHandle,
    paths: AppPaths,
    agent: PathBuf,
    slot: Arc<Mutex<Slot>>,
}

#[derive(Default)]
struct Slot {
    closed: bool,
    active: Option<Active>,
}

struct Active {
    id: u64,
    job: Arc<Job>,
    /// Set before terminating the job, so the monitor records why the run ended.
    stop_reason: Arc<OnceLock<&'static str>>,
    monitor: JoinHandle<()>,
}

impl Supervisor {
    pub(crate) fn new(store: StoreHandle, paths: AppPaths) -> io::Result<Self> {
        // ponytail: the agent is the test-only fake-agent beside forjad.exe; real runtimes
        // replace this lookup in a later version.
        let agent = std::env::current_exe()?.with_file_name("fake-agent.exe");
        Ok(Self {
            store,
            paths,
            agent,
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

        let worktree = match &project {
            Some(project) => match self.create_worktree(run.id, project).await {
                Ok(worktree) => Some((project, worktree)),
                Err(error) => {
                    self.fail(run.id, format!("could not create the worktree: {error}"))
                        .await?;
                    return Err(io::Error::other("could not create the worktree"));
                }
            },
            None => None,
        };
        let cwd = worktree.as_ref().map(|(_, (_, path))| path.clone());

        match self.launch(run.id, scenario, cwd).await {
            Ok((running, active)) => {
                slot.active = Some(active);
                Ok(running)
            }
            Err(error) => {
                // FOR-22: the general end-of-run cleanup replaces this start-failure removal.
                if let Some((project, (branch, path))) = worktree {
                    remove_worktree(project.path.clone().into(), path, branch).await;
                }
                // Dropping the job inside `launch` already killed whatever had started.
                let update = RunUpdate {
                    reason: Some(format!("could not start the agent: {error}")),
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
    async fn create_worktree(&self, id: u64, project: &Project) -> io::Result<(String, PathBuf)> {
        let (repo, base) = (PathBuf::from(&project.path), self.paths.worktrees_dir());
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
        if let Err(error) = recorded {
            remove_worktree(project.path.clone().into(), path, branch).await;
            return Err(error);
        }
        Ok((branch, path))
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
    ) -> io::Result<(Run, Active)> {
        let mut command = Command::new(&self.agent);
        command
            .args(scenario.args())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(cwd) = cwd {
            command.current_dir(cwd);
        }
        let (mut child, job) = spawn_in_job(&mut command)?;

        let update = RunUpdate {
            pid: Some(child.id()),
            ..RunUpdate::default()
        };
        let running = self
            .store
            .transition_run(id, RunState::Running, update)
            .await?;

        // Readers drain the pipes even after the storage budget is spent, so the agent never
        // blocks on a full pipe.
        let budget = Arc::new(Budget::default());
        let runtime = tokio::runtime::Handle::current();
        let mut readers = Vec::new();
        if let Some(pipe) = child.stdout.take() {
            let (store, runtime) = (self.store.clone(), runtime.clone());
            readers.push(spawn_pump(
                pipe,
                "stdout",
                id,
                budget.clone(),
                store,
                runtime,
            )?);
        }
        if let Some(pipe) = child.stderr.take() {
            let store = self.store.clone();
            readers.push(spawn_pump(pipe, "stderr", id, budget, store, runtime)?);
        }

        let job = Arc::new(job);
        let stop_reason = Arc::new(OnceLock::new());
        let monitor = tokio::spawn(monitor(
            self.store.clone(),
            id,
            child,
            job.clone(),
            readers,
            stop_reason.clone(),
        ));
        let active = Active {
            id,
            job,
            stop_reason,
            monitor,
        };
        Ok((running, active))
    }
}

/// Best effort: used only when the run never started, so nothing else references the worktree.
async fn remove_worktree(repo: PathBuf, path: PathBuf, branch: String) {
    let _ = tokio::task::spawn_blocking(move || {
        let _ = git::worktree_remove(&repo, &path);
        let _ = git::branch_delete(&repo, &branch);
    })
    .await;
}

impl Active {
    /// Job termination cannot be intercepted or ignored by the processes inside it.
    async fn stop(self, reason: &'static str) {
        if !self.monitor.is_finished() {
            let _ = self.stop_reason.set(reason);
            self.job.terminate();
        }
        let _ = self.monitor.await;
    }
}

/// Processes still in the job shortly after the agent exited. The wait matters: the agent's
/// console host is a job member that exits a moment later and is not a leftover.
fn count_leftover(job: &Job) -> usize {
    let deadline = Instant::now() + Duration::from_millis(200);
    loop {
        let count = job.process_ids().map_or(0, |ids| ids.len());
        if count == 0 || Instant::now() >= deadline {
            return count;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

async fn monitor(
    store: StoreHandle,
    id: u64,
    mut child: Child,
    job: Arc<Job>,
    readers: Vec<std::thread::JoinHandle<()>>,
    stop_reason: Arc<OnceLock<&'static str>>,
) {
    let waited = tokio::task::spawn_blocking(move || {
        let status = child.wait();
        // Read now: a stop requested after the agent exited on its own did not cause the exit.
        let stopped = stop_reason.get().copied();
        let leftover = count_leftover(&job);
        // Kills descendants that outlived the agent, which also closes the pipes they
        // inherited, so the readers always reach end of stream.
        job.terminate();
        // Output must be fully journaled before the run is declared finished.
        for reader in readers {
            let _ = reader.join();
        }
        (status, leftover, stopped)
    })
    .await;

    let (state, update) = match waited {
        Ok((Ok(status), leftover, stopped)) => {
            let note = (leftover > 0)
                .then(|| format!("{leftover} descendant process(es) terminated at exit"));
            let (state, reason) = if let Some(reason) = stopped {
                (RunState::Cancelled, Some(reason.to_owned()))
            } else if status.success() {
                (RunState::Succeeded, note)
            } else {
                let exit = format!("agent exited with {status}");
                let reason = note.map_or(exit.clone(), |note| format!("{exit}; {note}"));
                (RunState::Failed, Some(reason))
            };
            let update = RunUpdate {
                exit_code: status.code(),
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
    // A run closed meanwhile rejects this transition on purpose.
    let _ = store.transition_run(id, state, update).await;
}
