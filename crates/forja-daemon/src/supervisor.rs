//! Starts the fake agent and records how the run ends. One run at a time (enforced by SQLite).

use std::io;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use forja_core::{Run, RunState, RunUpdate, Scenario, StoreHandle};

use crate::job::spawn_in_job;

#[derive(Clone)]
pub(crate) struct Supervisor {
    store: StoreHandle,
    agent: PathBuf,
}

impl Supervisor {
    pub(crate) fn new(store: StoreHandle) -> io::Result<Self> {
        // ponytail: the agent is the test-only fake-agent beside forjad.exe; real runtimes
        // replace this lookup in a later version.
        let agent = std::env::current_exe()?.with_file_name("fake-agent.exe");
        Ok(Self { store, agent })
    }

    pub(crate) async fn start(&self, scenario: Scenario) -> io::Result<Run> {
        scenario.validate()?;
        let run = self.store.start_run(scenario).await?;

        // ponytail: output is discarded until bounded streaming (FOR-14).
        let mut command = Command::new(&self.agent);
        command
            .args(scenario.args())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let (mut child, job) = match spawn_in_job(&mut command) {
            Ok(spawned) => spawned,
            Err(error) => {
                let update = RunUpdate {
                    reason: Some(format!("could not start the agent: {error}")),
                    ..RunUpdate::default()
                };
                self.store
                    .transition_run(run.id, RunState::Failed, update)
                    .await?;
                return Err(io::Error::other("could not start the agent"));
            }
        };

        let update = RunUpdate {
            pid: Some(child.id()),
            ..RunUpdate::default()
        };
        let running = match self
            .store
            .transition_run(run.id, RunState::Running, update)
            .await
        {
            Ok(running) => running,
            Err(error) => {
                let _ = child.kill();
                return Err(error);
            }
        };

        let store = self.store.clone();
        let id = running.id;
        tokio::spawn(async move {
            // Dropping the job at the end of this closure kills any descendant that outlived the
            // agent, so a finished run never leaves processes behind.
            let waited = tokio::task::spawn_blocking(move || {
                let status = child.wait();
                let leftover = job.process_ids().map_or(0, |ids| ids.len());
                (status, leftover)
            })
            .await;
            let (state, update) = match waited {
                Ok((Ok(status), leftover)) => {
                    let note = (leftover > 0)
                        .then(|| format!("{leftover} descendant process(es) terminated at exit"));
                    if status.success() {
                        (
                            RunState::Succeeded,
                            RunUpdate {
                                exit_code: status.code(),
                                reason: note,
                                ..RunUpdate::default()
                            },
                        )
                    } else {
                        let reason = format!("agent exited with {status}");
                        (
                            RunState::Failed,
                            RunUpdate {
                                exit_code: status.code(),
                                reason: Some(
                                    note.map_or(reason.clone(), |n| format!("{reason}; {n}")),
                                ),
                                ..RunUpdate::default()
                            },
                        )
                    }
                }
                _ => (
                    RunState::Failed,
                    RunUpdate {
                        reason: Some("could not wait for the agent".to_owned()),
                        ..RunUpdate::default()
                    },
                ),
            };
            // A run closed meanwhile (for example cancelled) rejects this transition on purpose.
            let _ = store.transition_run(id, state, update).await;
        });
        Ok(running)
    }
}
