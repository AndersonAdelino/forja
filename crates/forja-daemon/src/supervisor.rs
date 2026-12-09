//! Starts the fake agent and records how the run ends. One run at a time (enforced by SQLite).

use std::io;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use forja_core::{Run, RunState, RunUpdate, Scenario, StoreHandle};
use tokio::sync::Mutex;
use tokio::task::JoinHandle;

use crate::job::{Job, spawn_in_job};
use crate::output::{Budget, spawn_pump};

#[derive(Clone)]
pub(crate) struct Supervisor {
    store: StoreHandle,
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
    pub(crate) fn new(store: StoreHandle) -> io::Result<Self> {
        // ponytail: the agent is the test-only fake-agent beside forjad.exe; real runtimes
        // replace this lookup in a later version.
        let agent = std::env::current_exe()?.with_file_name("fake-agent.exe");
        Ok(Self {
            store,
            agent,
            slot: Arc::default(),
        })
    }

    pub(crate) async fn start(&self, scenario: Scenario) -> io::Result<Run> {
        scenario.validate()?;
        // Held across the spawn so shutdown cannot miss a run that is still starting.
        let mut slot = self.slot.lock().await;
        if slot.closed {
            return Err(io::Error::other("daemon is stopping"));
        }
        let run = self.store.start_run(scenario).await?;

        match self.launch(run.id, scenario).await {
            Ok((running, active)) => {
                slot.active = Some(active);
                Ok(running)
            }
            Err(error) => {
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

    async fn launch(&self, id: u64, scenario: Scenario) -> io::Result<(Run, Active)> {
        let mut command = Command::new(&self.agent);
        command
            .args(scenario.args())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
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
