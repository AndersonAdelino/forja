use std::io;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use forja_core::{AppPaths, Event, sanitize_log_message};
use forja_protocol::{Command as IpcCommand, DaemonMetrics, IpcClient, ResponseBody};
use serde::Serialize;
use tokio::time::sleep;

const STARTUP_TIMEOUT: Duration = Duration::from_secs(5);
const RETRY_INTERVAL: Duration = Duration::from_millis(50);
const REPLAY_LIMIT: u32 = 20;
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DiagnosticsSnapshot {
    pub(crate) version: String,
    pub(crate) daemon: DaemonMetrics,
    pub(crate) ipc_latency_ms: u64,
    pub(crate) events: Vec<Event>,
}

pub(crate) struct DaemonManager {
    client: Option<IpcClient>,
    daemon_path_override: Option<PathBuf>,
}

impl DaemonManager {
    pub(crate) fn new() -> Self {
        Self {
            client: None,
            daemon_path_override: None,
        }
    }

    pub(crate) async fn snapshot(
        &mut self,
        paths: &AppPaths,
    ) -> Result<DiagnosticsSnapshot, String> {
        let started = Instant::now();
        self.ensure_ready(paths).await?;
        let metrics = match self
            .client
            .as_mut()
            .expect("ready manager has an IPC client")
            .call(IpcCommand::GetDiagnostics)
            .await
        {
            Ok(ResponseBody::Diagnostics(metrics)) => metrics,
            Ok(_) => {
                self.client = None;
                return Err("daemon returned an invalid metrics response".to_owned());
            }
            Err(error) => {
                self.client = None;
                return Err(public_error("could not collect daemon metrics", &error));
            }
        };
        let events = match self
            .client
            .as_mut()
            .expect("ready manager has an IPC client")
            .call(IpcCommand::Recent {
                limit: REPLAY_LIMIT,
            })
            .await
        {
            Ok(ResponseBody::Replay { events }) => events,
            Ok(_) => {
                self.client = None;
                return Err("daemon returned an invalid replay response".to_owned());
            }
            Err(error) => {
                self.client = None;
                return Err(public_error("could not replay the daemon journal", &error));
            }
        };

        Ok(DiagnosticsSnapshot {
            version: metrics.daemon_version.clone(),
            daemon: metrics,
            ipc_latency_ms: elapsed_millis(started.elapsed()),
            events,
        })
    }

    /// Sends one command to an already running daemon. It never starts one: this is what the
    /// UI polls, and polling must not revive a daemon the installer or the user just stopped.
    pub(crate) async fn request(
        &mut self,
        paths: &AppPaths,
        command: IpcCommand,
    ) -> Result<ResponseBody, String> {
        let client = match &mut self.client {
            Some(client) => client,
            None => self.client.insert(
                IpcClient::connect(paths)
                    .await
                    .map_err(|error| public_error("daemon is not reachable", &error))?,
            ),
        };
        client.call(command).await.map_err(|error| {
            self.client = None;
            sanitize_log_message(&error.to_string())
        })
    }

    async fn ensure_ready(&mut self, paths: &AppPaths) -> Result<String, String> {
        if let Some(client) = &mut self.client {
            match client.call(IpcCommand::Ping).await {
                Ok(ResponseBody::Pong { daemon_version }) => return Ok(daemon_version),
                Ok(_) => self.client = None,
                Err(_) => self.client = None,
            }
        }

        if let Ok(client) = IpcClient::connect(paths).await {
            self.client = Some(client);
            return self.ping_connected().await;
        }

        self.spawn_daemon(paths)
            .map_err(|error| public_error("could not start forjad", &error))?;
        let deadline = Instant::now() + STARTUP_TIMEOUT;
        loop {
            sleep(RETRY_INTERVAL).await;
            match IpcClient::connect(paths).await {
                Ok(client) => {
                    self.client = Some(client);
                    return self.ping_connected().await;
                }
                Err(error) => {
                    if Instant::now() >= deadline {
                        self.client = None;
                        return Err(public_error("could not connect to forjad", &error));
                    }
                }
            }
        }
    }

    async fn ping_connected(&mut self) -> Result<String, String> {
        match self
            .client
            .as_mut()
            .expect("client was just connected")
            .call(IpcCommand::Ping)
            .await
        {
            Ok(ResponseBody::Pong { daemon_version }) => Ok(daemon_version),
            Ok(_) => {
                self.client = None;
                Err("daemon returned an invalid ping response".to_owned())
            }
            Err(error) => {
                self.client = None;
                Err(public_error("daemon ping failed", &error))
            }
        }
    }

    fn spawn_daemon(&mut self, paths: &AppPaths) -> io::Result<()> {
        use std::os::windows::process::CommandExt;

        let binary = self.locate_daemon()?;
        // Dropping Child does not terminate it on Windows. The daemon has its own lifecycle
        // and single-instance guard, so closing or reopening this UI cannot kill or duplicate it.
        let child = Command::new(binary)
            .arg("run")
            .env("FORJA_DATA_DIR", paths.root())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW)
            .spawn()?;
        drop(child);
        Ok(())
    }

    fn locate_daemon(&self) -> io::Result<PathBuf> {
        if let Some(path) = &self.daemon_path_override {
            return Ok(path.clone());
        }
        if let Some(path) = std::env::var_os("FORJA_DAEMON_PATH") {
            return Ok(PathBuf::from(path));
        }

        let executable = std::env::current_exe()?;
        let directory = executable.parent().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "desktop executable has no parent directory",
            )
        })?;
        let candidates = [
            directory.join("forjad.exe"),
            directory.join("resources").join("forjad.exe"),
        ];
        candidates
            .into_iter()
            .find(|path| path.is_file())
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    "forjad.exe was not found beside the desktop executable or in resources",
                )
            })
    }
}

/// One command on a fresh connection, closed afterwards. Like [`DaemonManager::request`], it
/// never starts a daemon.
pub(crate) async fn request_once(
    paths: &AppPaths,
    command: IpcCommand,
) -> Result<ResponseBody, String> {
    let mut client = IpcClient::connect(paths)
        .await
        .map_err(|error| public_error("daemon is not reachable", &error))?;
    client
        .call(command)
        .await
        .map_err(|error| sanitize_log_message(&error.to_string()))
}

fn elapsed_millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

fn public_error(context: &str, error: &io::Error) -> String {
    sanitize_log_message(&format!("{context}: {error}"))
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    use forja_core::{AppPaths, DaemonStatus, Event, Project};
    use forja_protocol::{
        AuthToken, Command, DaemonMetrics, ErrorCode, ErrorInfo, IpcServer, Response, ResponseBody,
    };

    use super::DaemonManager;

    #[tokio::test(flavor = "current_thread")]
    async fn manager_connects_and_reads_real_replay() {
        let directory = TestDirectory::new();
        let paths = AppPaths::at(directory.path());
        let token = AuthToken::load_or_create(&paths).unwrap();
        let server = IpcServer::bind(&paths).unwrap();
        let server_token = token.clone();
        let task = tokio::spawn(async move {
            let incoming = server.accept().await.unwrap();
            let mut connection = incoming.authenticate(&server_token).await.unwrap();
            let ping = connection.receive().await.unwrap();
            assert!(matches!(ping.command, Command::Ping));
            connection
                .respond(&Response::success(
                    ping.request_id,
                    ResponseBody::Pong {
                        daemon_version: "0.0.6".to_owned(),
                    },
                ))
                .await
                .unwrap();
            let diagnostics = connection.receive().await.unwrap();
            assert!(matches!(diagnostics.command, Command::GetDiagnostics));
            connection
                .respond(&Response::success(
                    diagnostics.request_id,
                    ResponseBody::Diagnostics(DaemonMetrics {
                        daemon_version: "0.0.6".to_owned(),
                        process_id: 42,
                        uptime_seconds: 3,
                        private_bytes: 1024,
                        working_set_bytes: 2048,
                        cpu_percent_since_start: 0.01,
                    }),
                ))
                .await
                .unwrap();
            let replay = connection.receive().await.unwrap();
            assert!(matches!(replay.command, Command::Recent { limit: 20 }));
            connection
                .respond(&Response::success(
                    replay.request_id,
                    ResponseBody::Replay {
                        events: vec![Event {
                            seq: 1,
                            event_type: "daemon_status".to_owned(),
                            payload_json: serde_json::json!({ "status": DaemonStatus::Running })
                                .to_string(),
                            created_at: 1,
                        }],
                    },
                ))
                .await
                .unwrap();
        });

        let mut manager = DaemonManager::new();
        let snapshot = manager.snapshot(&paths).await.unwrap();
        assert_eq!(snapshot.version, "0.0.6");
        assert_eq!(snapshot.daemon.private_bytes, 1024);
        assert_eq!(snapshot.events.len(), 1);
        task.await.unwrap();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn missing_daemon_binary_has_a_clear_failure() {
        let directory = TestDirectory::new();
        let paths = AppPaths::at(directory.path());
        AuthToken::load_or_create(&paths).unwrap();
        let mut manager = DaemonManager::new();
        manager.daemon_path_override = Some(directory.path().join("missing-forjad.exe"));
        let error = manager.snapshot(&paths).await.unwrap_err();
        assert!(error.contains("could not start forjad"), "{error}");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn polling_never_starts_a_daemon() {
        let directory = TestDirectory::new();
        let paths = AppPaths::at(directory.path());
        AuthToken::load_or_create(&paths).unwrap();
        let mut manager = DaemonManager::new();
        manager.daemon_path_override = Some(directory.path().join("missing-forjad.exe"));
        let error = manager.request(&paths, Command::Ping).await.unwrap_err();
        assert!(error.starts_with("daemon is not reachable"), "{error}");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn project_commands_round_trip_and_typed_errors_stay_readable() {
        let directory = TestDirectory::new();
        let paths = AppPaths::at(directory.path());
        let token = AuthToken::load_or_create(&paths).unwrap();
        let server = IpcServer::bind(&paths).unwrap();
        let project = Project {
            id: 7,
            name: "repo".to_owned(),
            path: "C:\\repo".to_owned(),
            created_at: 1,
        };
        let expected = project.clone();
        let task = tokio::spawn(async move {
            let incoming = server.accept().await.unwrap();
            let mut connection = incoming.authenticate(&token).await.unwrap();
            let add = connection.receive().await.unwrap();
            assert!(matches!(
                &add.command,
                Command::AddProject { path, name: None } if path == "C:\\repo"
            ));
            connection
                .respond(&Response::success(
                    add.request_id,
                    ResponseBody::Project(expected.clone()),
                ))
                .await
                .unwrap();
            let list = connection.receive().await.unwrap();
            assert!(matches!(list.command, Command::ListProjects { limit: 100 }));
            connection
                .respond(&Response::success(
                    list.request_id,
                    ResponseBody::Projects {
                        projects: vec![expected.clone()],
                    },
                ))
                .await
                .unwrap();
            let remove = connection.receive().await.unwrap();
            assert!(matches!(remove.command, Command::RemoveProject { id: 7 }));
            connection
                .respond(&Response::error(
                    remove.request_id,
                    ErrorInfo::new(ErrorCode::NotFound, "project not found"),
                ))
                .await
                .unwrap();
        });

        let mut manager = DaemonManager::new();
        let add = Command::AddProject {
            path: "C:\\repo".to_owned(),
            name: None,
        };
        assert_eq!(
            manager.request(&paths, add).await.unwrap(),
            ResponseBody::Project(project.clone())
        );
        let list = Command::ListProjects { limit: 100 };
        assert_eq!(
            manager.request(&paths, list).await.unwrap(),
            ResponseBody::Projects {
                projects: vec![project]
            }
        );
        let error = manager
            .request(&paths, Command::RemoveProject { id: 7 })
            .await
            .unwrap_err();
        assert_eq!(error, "NotFound: project not found");
        task.await.unwrap();
    }

    /// What `init_repository` relies on: while a slow command waits on its own connection, the
    /// shared connection (every other command, the UI's polling) still gets answers.
    #[tokio::test(flavor = "current_thread")]
    async fn a_slow_command_on_its_own_connection_does_not_block_the_shared_one() {
        use std::sync::Arc;
        use std::time::Duration;
        use tokio::sync::Notify;

        let directory = TestDirectory::new();
        let paths = AppPaths::at(directory.path());
        let token = AuthToken::load_or_create(&paths).unwrap();
        let server = IpcServer::bind(&paths).unwrap();
        let (received, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        let (on_receive, on_release) = (received.clone(), release.clone());
        tokio::spawn(async move {
            loop {
                let incoming = server.accept().await.unwrap();
                let (token, received, release) =
                    (token.clone(), on_receive.clone(), on_release.clone());
                tokio::spawn(async move {
                    let mut connection = incoming.authenticate(&token).await.unwrap();
                    while let Ok(request) = connection.receive().await {
                        let body = match request.command {
                            Command::InitRepository { path } => {
                                received.notify_one();
                                release.notified().await;
                                ResponseBody::RepositoryInitialized { path }
                            }
                            Command::Ping => ResponseBody::Pong {
                                daemon_version: "0.0.6".to_owned(),
                            },
                            other => panic!("unexpected {other:?}"),
                        };
                        let response = Response::success(request.request_id, body);
                        connection.respond(&response).await.unwrap();
                    }
                });
            }
        });

        let init_paths = paths.clone();
        let init = tokio::spawn(async move {
            let command = Command::InitRepository {
                path: "C:\\site".to_owned(),
            };
            super::request_once(&init_paths, command).await
        });
        received.notified().await;
        let mut manager = DaemonManager::new();
        for _ in 0..3 {
            let pong = tokio::time::timeout(
                Duration::from_secs(2),
                manager.request(&paths, Command::Ping),
            )
            .await
            .expect("the shared connection waited for the slow command");
            assert!(matches!(pong, Ok(ResponseBody::Pong { .. })), "{pong:?}");
        }
        assert!(!init.is_finished());
        release.notify_one();
        assert_eq!(
            init.await.unwrap(),
            Ok(ResponseBody::RepositoryInitialized {
                path: "C:\\site".to_owned()
            })
        );
    }

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new() -> Self {
            let unique = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            // The clock alone can repeat between parallel tests, which would share a pipe.
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "forja-desktop-test-{}-{unique}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}
