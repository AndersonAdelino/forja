use std::io;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::backup::Backup;
use rusqlite::types::Type;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot};

use crate::{
    AppPaths, Employee, MemoryNote, Project, Run, RunResult, RunState, RunUpdate, Scenario,
    WorkItem, employees, memory, projects, runs, work_items,
};

const QUEUE_CAPACITY: usize = 64;
const SCHEMA_VERSION: u32 = 8;
pub const MAX_REPLAY_EVENTS: usize = 100;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DaemonStatus {
    Running,
    Stopped,
}

impl DaemonStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Stopped => "stopped",
        }
    }
}

impl FromStr for DaemonStatus {
    type Err = io::Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "running" => Ok(Self::Running),
            "stopped" => Ok(Self::Stopped),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unknown daemon status in SQLite",
            )),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StatusRecord {
    pub status: DaemonStatus,
    pub updated_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Event {
    pub seq: u64,
    pub event_type: String,
    pub payload_json: String,
    pub created_at: u64,
}

pub struct Store {
    sender: Option<mpsc::Sender<Command>>,
    worker: Option<JoinHandle<()>>,
}

impl Store {
    pub fn open(paths: &AppPaths) -> io::Result<Self> {
        paths.ensure_root()?;
        let database_path = paths.database_path();
        let mut connection = Connection::open(database_path).map_err(sql_error)?;
        configure(&connection)?;
        migrate(&mut connection)?;

        let (sender, receiver) = mpsc::channel(QUEUE_CAPACITY);
        let worker = thread::Builder::new()
            .name("forja-sqlite".to_owned())
            .spawn(move || run_worker(connection, receiver))
            .map_err(|error| io::Error::other(format!("could not start SQLite thread: {error}")))?;
        Ok(Self {
            sender: Some(sender),
            worker: Some(worker),
        })
    }

    pub fn handle(&self) -> StoreHandle {
        StoreHandle {
            sender: self
                .sender
                .as_ref()
                .expect("open store always has a sender")
                .clone(),
        }
    }

    pub async fn shutdown(mut self) -> io::Result<()> {
        if let Some(sender) = self.sender.take() {
            sender
                .send(Command::Shutdown)
                .await
                .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "SQLite thread stopped"))?;
        }
        if let Some(worker) = self.worker.take() {
            tokio::task::spawn_blocking(move || worker.join())
                .await
                .map_err(|error| io::Error::other(format!("SQLite join failed: {error}")))?
                .map_err(|_| io::Error::other("SQLite thread panicked"))?;
        }
        Ok(())
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        if let Some(sender) = self.sender.take() {
            let _ = sender.try_send(Command::Shutdown);
        }
        // A detached worker is only a fallback for abnormal shutdown. Normal callers use
        // shutdown().await, which joins the dedicated thread deterministically.
    }
}

#[derive(Clone)]
pub struct StoreHandle {
    sender: mpsc::Sender<Command>,
}

impl StoreHandle {
    pub async fn record_status(&self, status: DaemonStatus) -> io::Result<u64> {
        let (response, receive) = oneshot::channel();
        self.sender
            .send(Command::RecordStatus { status, response })
            .await
            .map_err(|_| disconnected())?;
        receive.await.map_err(|_| disconnected())?
    }

    pub async fn latest_status(&self) -> io::Result<Option<StatusRecord>> {
        let (response, receive) = oneshot::channel();
        self.sender
            .send(Command::LatestStatus { response })
            .await
            .map_err(|_| disconnected())?;
        receive.await.map_err(|_| disconnected())?
    }

    pub async fn replay(&self, after: u64, limit: usize) -> io::Result<Vec<Event>> {
        if limit == 0 || limit > MAX_REPLAY_EVENTS {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("replay limit must be between 1 and {MAX_REPLAY_EVENTS}"),
            ));
        }
        let (response, receive) = oneshot::channel();
        self.sender
            .send(Command::Replay {
                after,
                limit,
                response,
            })
            .await
            .map_err(|_| disconnected())?;
        receive.await.map_err(|_| disconnected())?
    }

    /// Output of one run after the cursor, oldest first.
    pub async fn run_output(&self, id: u64, after: u64, limit: usize) -> io::Result<Vec<Event>> {
        if limit == 0 || limit > MAX_REPLAY_EVENTS {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("replay limit must be between 1 and {MAX_REPLAY_EVENTS}"),
            ));
        }
        self.with(move |connection| runs::output(connection, id, after, limit))
            .await
    }

    /// Runs `work` on the SQLite thread, keeping the single-writer rule.
    async fn with<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Connection) -> io::Result<T> + Send + 'static,
    ) -> io::Result<T> {
        let (response, receive) = oneshot::channel();
        self.sender
            .send(Command::With(Box::new(move |connection| {
                let _ = response.send(work(connection));
            })))
            .await
            .map_err(|_| disconnected())?;
        receive.await.map_err(|_| disconnected())?
    }

    /// Appends journal events as `(event_type, payload_json)` in one transaction (one fsync).
    pub async fn append_events(&self, events: Vec<(String, String)>) -> io::Result<()> {
        self.with(move |connection| {
            let now = i64::try_from(unix_timestamp())
                .map_err(|_| io::Error::other("current timestamp exceeds SQLite INTEGER"))?;
            let transaction = connection.transaction().map_err(sql_error)?;
            for (event_type, payload_json) in &events {
                transaction
                    .execute(
                        "INSERT INTO events (event_type, payload_json, created_at)
                         VALUES (?1, ?2, ?3)",
                        params![event_type, payload_json, now],
                    )
                    .map_err(sql_error)?;
            }
            transaction.commit().map_err(sql_error)
        })
        .await
    }

    /// Records a new `starting` run; fails with `AlreadyExists` while another run is active.
    pub async fn start_run(&self, scenario: Scenario) -> io::Result<Run> {
        self.with(move |connection| runs::start(connection, &scenario, None))
            .await
    }

    /// Like [`Self::start_run`] for a work item, which moves to `running` with it.
    /// `AlreadyExists` when the item cannot start.
    pub async fn start_work_item_run(&self, scenario: Scenario, item: u64) -> io::Result<Run> {
        self.with(move |connection| runs::start(connection, &scenario, Some(item)))
            .await
    }

    pub async fn create_work_item(
        &self,
        employee_id: u64,
        title: String,
        description: String,
    ) -> io::Result<WorkItem> {
        self.with(move |connection| {
            work_items::create(connection, employee_id, &title, &description)
        })
        .await
    }

    /// `NotFound` for an unknown id.
    pub async fn get_work_item(&self, id: u64) -> io::Result<WorkItem> {
        self.with(move |connection| work_items::get(connection, id))
            .await
    }

    /// Newest first, without descriptions.
    pub async fn list_work_items(
        &self,
        project_id: u64,
        employee_id: Option<u64>,
        limit: usize,
    ) -> io::Result<Vec<WorkItem>> {
        self.with(move |connection| work_items::list(connection, project_id, employee_id, limit))
            .await
    }

    /// The human accepts or rejects an item in review. Nothing else changes.
    pub async fn decide_work_item(&self, id: u64, accept: bool) -> io::Result<WorkItem> {
        self.with(move |connection| work_items::decide(connection, id, accept))
            .await
    }

    /// `AlreadyExists` while the item runs. Runs, journal and result branches stay.
    pub async fn delete_work_item(&self, id: u64) -> io::Result<WorkItem> {
        self.with(move |connection| work_items::delete(connection, id))
            .await
    }

    pub async fn add_memory_note(
        &self,
        employee_id: u64,
        content: String,
    ) -> io::Result<MemoryNote> {
        self.with(move |connection| memory::add(connection, employee_id, &content))
            .await
    }

    pub async fn edit_memory_note(&self, id: u64, content: String) -> io::Result<MemoryNote> {
        self.with(move |connection| memory::edit(connection, id, &content))
            .await
    }

    pub async fn delete_memory_note(&self, id: u64) -> io::Result<MemoryNote> {
        self.with(move |connection| memory::delete(connection, id))
            .await
    }

    /// Oldest first. `NotFound` for an unknown employee.
    pub async fn list_memory_notes(&self, employee_id: u64) -> io::Result<Vec<MemoryNote>> {
        self.with(move |connection| memory::list(connection, employee_id))
            .await
    }

    /// `NotFound` for an unknown id.
    pub async fn get_employee(&self, id: u64) -> io::Result<Employee> {
        self.with(move |connection| employees::get(connection, id))
            .await
    }

    /// Records the worktree of a run before its agent is spawned.
    pub async fn set_run_worktree(
        &self,
        id: u64,
        project_id: u64,
        branch: String,
        worktree_path: String,
        base_commit: String,
    ) -> io::Result<()> {
        self.with(move |connection| {
            runs::set_worktree(
                connection,
                id,
                project_id,
                &branch,
                &worktree_path,
                &base_commit,
            )
        })
        .await
    }

    /// Records what happened to a run's work.
    pub async fn set_run_result(&self, id: u64, result: RunResult) -> io::Result<()> {
        self.with(move |connection| runs::set_result(connection, id, &result))
            .await
    }

    pub async fn recover_runs(&self) -> io::Result<Option<Run>> {
        self.with(runs::recover).await
    }

    pub async fn transition_run(
        &self,
        id: u64,
        next: RunState,
        update: RunUpdate,
    ) -> io::Result<Run> {
        self.with(move |connection| runs::transition(connection, id, next, update))
            .await
    }

    pub async fn get_run(&self, id: u64) -> io::Result<Option<Run>> {
        self.with(move |connection| runs::get(connection, id)).await
    }

    /// Newest first.
    pub async fn list_runs(&self, limit: usize) -> io::Result<Vec<Run>> {
        self.with(move |connection| runs::list(connection, limit))
            .await
    }

    /// Registers a local Git repository. `AlreadyExists` for a duplicate path, `InvalidInput`
    /// for a bad path or name.
    pub async fn add_project(&self, path: String, name: Option<String>) -> io::Result<Project> {
        self.with(move |connection| projects::add(connection, &path, name.as_deref()))
            .await
    }

    /// `NotFound` for an unknown id.
    pub async fn get_project(&self, id: u64) -> io::Result<Project> {
        self.with(move |connection| projects::get(connection, id))
            .await
    }

    /// Newest first.
    pub async fn list_projects(&self, limit: usize) -> io::Result<Vec<Project>> {
        self.with(move |connection| projects::list(connection, limit))
            .await
    }

    /// Forgets the project. Files on disk are never touched. `AlreadyExists` while it has
    /// employees.
    pub async fn remove_project(&self, id: u64) -> io::Result<Project> {
        self.with(move |connection| projects::remove(connection, id))
            .await
    }

    /// `NotFound` for an unknown project, `AlreadyExists` for a name taken in it,
    /// `InvalidInput` for a bad name or unknown role.
    pub async fn hire_employee(
        &self,
        project_id: u64,
        name: String,
        role_id: String,
        role_version: u32,
    ) -> io::Result<Employee> {
        self.with(move |connection| {
            employees::hire(connection, project_id, &name, &role_id, role_version)
        })
        .await
    }

    /// Newest first. `NotFound` for an unknown project.
    pub async fn list_employees(&self, project_id: u64, limit: usize) -> io::Result<Vec<Employee>> {
        self.with(move |connection| employees::list(connection, project_id, limit))
            .await
    }

    /// `NotFound` for an unknown id.
    pub async fn remove_employee(&self, id: u64) -> io::Result<Employee> {
        self.with(move |connection| employees::remove(connection, id))
            .await
    }

    /// Returns the newest events, oldest first.
    pub async fn recent(&self, limit: usize) -> io::Result<Vec<Event>> {
        let newest = self.latest_seq().await?;
        let span = u64::try_from(limit).unwrap_or(u64::MAX);
        // ponytail: relies on a gapless journal; query DESC LIMIT once retention deletes rows.
        self.replay(newest.saturating_sub(span), limit).await
    }

    async fn latest_seq(&self) -> io::Result<u64> {
        let (response, receive) = oneshot::channel();
        self.sender
            .send(Command::LatestSeq { response })
            .await
            .map_err(|_| disconnected())?;
        receive.await.map_err(|_| disconnected())?
    }

    /// Creates a consistent backup using SQLite's online backup API.
    pub async fn backup_to(&self, path: impl Into<PathBuf>) -> io::Result<()> {
        let (response, receive) = oneshot::channel();
        self.sender
            .send(Command::Backup {
                path: path.into(),
                response,
            })
            .await
            .map_err(|_| disconnected())?;
        receive.await.map_err(|_| disconnected())?
    }
}

enum Command {
    With(Box<dyn FnOnce(&mut Connection) + Send>),
    RecordStatus {
        status: DaemonStatus,
        response: oneshot::Sender<io::Result<u64>>,
    },
    LatestStatus {
        response: oneshot::Sender<io::Result<Option<StatusRecord>>>,
    },
    LatestSeq {
        response: oneshot::Sender<io::Result<u64>>,
    },
    Replay {
        after: u64,
        limit: usize,
        response: oneshot::Sender<io::Result<Vec<Event>>>,
    },
    Backup {
        path: PathBuf,
        response: oneshot::Sender<io::Result<()>>,
    },
    Shutdown,
}

fn run_worker(mut connection: Connection, mut receiver: mpsc::Receiver<Command>) {
    while let Some(command) = receiver.blocking_recv() {
        match command {
            Command::RecordStatus { status, response } => {
                let _ = response.send(apply_status(&mut connection, status));
            }
            Command::LatestStatus { response } => {
                let _ = response.send(read_latest_status(&connection));
            }
            Command::Replay {
                after,
                limit,
                response,
            } => {
                let _ = response.send(read_replay(&connection, after, limit));
            }
            Command::LatestSeq { response } => {
                let latest =
                    connection.query_row("SELECT COALESCE(MAX(seq), 0) FROM events", [], |row| {
                        sqlite_u64(row.get(0)?, 0)
                    });
                let _ = response.send(latest.map_err(sql_error));
            }
            Command::Backup { path, response } => {
                let _ = response.send(backup(&connection, &path));
            }
            Command::With(work) => work(&mut connection),
            Command::Shutdown => break,
        }
    }
}

pub(crate) fn configure(connection: &Connection) -> io::Result<()> {
    connection
        .busy_timeout(Duration::from_secs(5))
        .map_err(sql_error)?;
    let journal_mode: String = connection
        .query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))
        .map_err(sql_error)?;
    if !journal_mode.eq_ignore_ascii_case("wal") && journal_mode != "memory" {
        return Err(io::Error::other(format!(
            "unexpected SQLite journal mode: {journal_mode}"
        )));
    }
    connection
        .pragma_update(None, "synchronous", "FULL")
        .map_err(sql_error)?;
    connection
        .pragma_update(None, "foreign_keys", "ON")
        .map_err(sql_error)
}

pub(crate) fn migrate(connection: &mut Connection) -> io::Result<()> {
    let current: u32 = connection
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(sql_error)?;
    if current > SCHEMA_VERSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("database schema {current} is newer than supported schema {SCHEMA_VERSION}"),
        ));
    }
    if current == SCHEMA_VERSION {
        return Ok(());
    }

    let transaction = connection.transaction().map_err(sql_error)?;
    if current < 1 {
        transaction.execute_batch(SCHEMA_V1).map_err(sql_error)?;
    }
    if current < 2 {
        transaction.execute_batch(runs::SCHEMA).map_err(sql_error)?;
    }
    if current < 3 {
        transaction
            .execute_batch(projects::SCHEMA)
            .map_err(sql_error)?;
    }
    if current < 4 {
        // Additive: runs started without a project keep NULLs.
        transaction
            .execute_batch(
                "ALTER TABLE runs ADD COLUMN project_id INTEGER;
                 ALTER TABLE runs ADD COLUMN branch TEXT;
                 ALTER TABLE runs ADD COLUMN worktree_path TEXT;",
            )
            .map_err(sql_error)?;
    }
    if current < 5 {
        // Additive: older runs keep NULLs (unknown base, no recorded result).
        transaction
            .execute_batch(
                "ALTER TABLE runs ADD COLUMN base_commit TEXT;
                 ALTER TABLE runs ADD COLUMN result_json TEXT;",
            )
            .map_err(sql_error)?;
    }
    if current < 6 {
        transaction
            .execute_batch(employees::SCHEMA)
            .map_err(sql_error)?;
    }
    if current < 7 {
        // Additive: existing runs keep a NULL work item.
        transaction
            .execute_batch(work_items::SCHEMA)
            .map_err(sql_error)?;
    }
    if current < 8 {
        transaction
            .execute_batch(memory::SCHEMA)
            .map_err(sql_error)?;
    }
    transaction
        .pragma_update(None, "user_version", SCHEMA_VERSION)
        .map_err(sql_error)?;
    transaction.commit().map_err(sql_error)
}

const SCHEMA_V1: &str = "CREATE TABLE daemon_state (
                id INTEGER PRIMARY KEY CHECK (id = 1),
                status TEXT NOT NULL,
                updated_at INTEGER NOT NULL
            );
            CREATE TABLE events (
                seq INTEGER PRIMARY KEY AUTOINCREMENT,
                event_type TEXT NOT NULL,
                payload_json TEXT NOT NULL,
                created_at INTEGER NOT NULL
            );
            CREATE INDEX events_after_seq ON events(seq);";

fn apply_status(connection: &mut Connection, status: DaemonStatus) -> io::Result<u64> {
    let timestamp = unix_timestamp();
    let payload_json = serde_json::to_string(&serde_json::json!({ "status": status }))
        .map_err(io::Error::other)?;
    let timestamp_sql = i64::try_from(timestamp)
        .map_err(|_| io::Error::other("current timestamp exceeds SQLite INTEGER"))?;
    let transaction = connection.transaction().map_err(sql_error)?;
    transaction
        .execute(
            "INSERT INTO daemon_state (id, status, updated_at) VALUES (1, ?1, ?2)
             ON CONFLICT(id) DO UPDATE SET status = excluded.status, updated_at = excluded.updated_at",
            params![status.as_str(), timestamp_sql],
        )
        .map_err(sql_error)?;
    transaction
        .execute(
            "INSERT INTO events (event_type, payload_json, created_at) VALUES (?1, ?2, ?3)",
            params!["daemon_status", payload_json, timestamp_sql],
        )
        .map_err(sql_error)?;
    let sequence = transaction.last_insert_rowid();
    let sequence = u64::try_from(sequence)
        .map_err(|_| io::Error::other("SQLite returned a negative event sequence"))?;
    transaction.commit().map_err(sql_error)?;
    Ok(sequence)
}

fn read_latest_status(connection: &Connection) -> io::Result<Option<StatusRecord>> {
    connection
        .query_row(
            "SELECT status, updated_at FROM daemon_state WHERE id = 1",
            [],
            |row| {
                let raw_status: String = row.get(0)?;
                let status = DaemonStatus::from_str(&raw_status).map_err(|error| {
                    rusqlite::Error::FromSqlConversionFailure(0, Type::Text, Box::new(error))
                })?;
                Ok(StatusRecord {
                    status,
                    updated_at: sqlite_u64(row.get(1)?, 1)?,
                })
            },
        )
        .optional()
        .map_err(sql_error)
}

fn read_replay(connection: &Connection, after: u64, limit: usize) -> io::Result<Vec<Event>> {
    let after = i64::try_from(after).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "replay cursor exceeds SQLite INTEGER",
        )
    })?;
    let limit = i64::try_from(limit).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "replay limit exceeds SQLite INTEGER",
        )
    })?;
    let mut statement = connection
        .prepare(
            "SELECT seq, event_type, payload_json, created_at
             FROM events WHERE seq > ?1 ORDER BY seq ASC LIMIT ?2",
        )
        .map_err(sql_error)?;
    let rows = statement
        .query_map(params![after, limit], row_to_event)
        .map_err(sql_error)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(sql_error)
}

pub(crate) fn row_to_event(row: &rusqlite::Row<'_>) -> rusqlite::Result<Event> {
    Ok(Event {
        seq: sqlite_u64(row.get(0)?, 0)?,
        event_type: row.get(1)?,
        payload_json: row.get(2)?,
        created_at: sqlite_u64(row.get(3)?, 3)?,
    })
}

fn backup(connection: &Connection, path: &Path) -> io::Result<()> {
    let mut destination = Connection::open(path).map_err(sql_error)?;
    {
        let backup = Backup::new(connection, &mut destination).map_err(sql_error)?;
        backup
            .run_to_completion(16, Duration::from_millis(5), None)
            .map_err(sql_error)?;
    }
    destination
        .pragma_update(None, "synchronous", "FULL")
        .map_err(sql_error)
}

pub(crate) fn sqlite_u64(value: i64, column: usize) -> rusqlite::Result<u64> {
    u64::try_from(value).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(column, Type::Integer, Box::new(error))
    })
}

pub(crate) fn unix_timestamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

pub(crate) fn sql_error(error: rusqlite::Error) -> io::Error {
    io::Error::other(error)
}

fn disconnected() -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, "SQLite thread stopped")
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    use rusqlite::Connection;

    use super::{DaemonStatus, Store, apply_status, configure, migrate, read_latest_status};
    use crate::AppPaths;

    #[test]
    fn migrations_are_idempotent_and_state_rolls_back_with_journal() {
        let mut connection = Connection::open_in_memory().unwrap();
        configure(&connection).unwrap();
        migrate(&mut connection).unwrap();
        migrate(&mut connection).unwrap();
        let version: u32 = connection
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(version, super::SCHEMA_VERSION);

        apply_status(&mut connection, DaemonStatus::Running).unwrap();
        connection
            .execute_batch(
                "CREATE TRIGGER reject_next_event BEFORE INSERT ON events
                 BEGIN SELECT RAISE(ABORT, 'forced journal failure'); END;",
            )
            .unwrap();
        assert!(apply_status(&mut connection, DaemonStatus::Stopped).is_err());
        assert_eq!(
            read_latest_status(&connection).unwrap().unwrap().status,
            DaemonStatus::Running
        );
        let event_count: i64 = connection
            .query_row("SELECT COUNT(*) FROM events", [], |row| row.get(0))
            .unwrap();
        assert_eq!(event_count, 1);
    }

    #[test]
    fn a_genesis_v1_database_upgrades_without_losing_events() {
        let mut connection = Connection::open_in_memory().unwrap();
        configure(&connection).unwrap();
        connection.execute_batch(super::SCHEMA_V1).unwrap();
        connection.pragma_update(None, "user_version", 1).unwrap();
        apply_status(&mut connection, DaemonStatus::Running).unwrap();

        migrate(&mut connection).unwrap();

        let version: u32 = connection
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(version, super::SCHEMA_VERSION);
        let events: i64 = connection
            .query_row("SELECT COUNT(*) FROM events", [], |row| row.get(0))
            .unwrap();
        assert_eq!(events, 1);
        assert!(crate::runs::list(&connection, 1).unwrap().is_empty());
        assert!(crate::projects::list(&connection, 1).unwrap().is_empty());
    }

    #[test]
    fn a_v2_database_with_runs_upgrades_keeping_its_data() {
        let mut connection = Connection::open_in_memory().unwrap();
        configure(&connection).unwrap();
        connection.execute_batch(super::SCHEMA_V1).unwrap();
        connection.execute_batch(crate::runs::SCHEMA).unwrap();
        connection.pragma_update(None, "user_version", 2).unwrap();
        apply_status(&mut connection, DaemonStatus::Running).unwrap();
        // Raw SQL: `runs::start` already reads the v4 columns this schema lacks.
        connection
            .execute_batch(
                "INSERT INTO runs (state, scenario_json, created_at, updated_at)
                     VALUES ('starting', '{\"name\":\"hang\"}', 1, 1);
                 INSERT INTO events (event_type, payload_json, created_at)
                     VALUES ('run_state', '{}', 1);",
            )
            .unwrap();

        migrate(&mut connection).unwrap();

        let version: u32 = connection
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(version, super::SCHEMA_VERSION);
        // 1 status event + 1 run_state event, and the run itself, survive.
        let events: i64 = connection
            .query_row("SELECT COUNT(*) FROM events", [], |row| row.get(0))
            .unwrap();
        assert_eq!(events, 2);
        assert_eq!(crate::runs::list(&connection, 5).unwrap().len(), 1);
        assert!(crate::projects::list(&connection, 5).unwrap().is_empty());
    }

    #[test]
    fn a_v3_database_with_runs_upgrades_keeping_its_data() {
        let mut connection = Connection::open_in_memory().unwrap();
        configure(&connection).unwrap();
        connection.execute_batch(super::SCHEMA_V1).unwrap();
        connection.execute_batch(crate::runs::SCHEMA).unwrap();
        connection.execute_batch(crate::projects::SCHEMA).unwrap();
        connection.pragma_update(None, "user_version", 3).unwrap();
        // Raw SQL: `runs::start` already reads the v4 columns this schema lacks.
        connection
            .execute_batch(
                "INSERT INTO runs (state, scenario_json, created_at, updated_at)
                     VALUES ('starting', '{\"name\":\"hang\"}', 1, 1);
                 INSERT INTO events (event_type, payload_json, created_at)
                     VALUES ('run_state', '{}', 1);",
            )
            .unwrap();
        let run_id = 1;
        connection
            .execute(
                "INSERT INTO projects (name, path, created_at) VALUES ('p', 'C:\\p', 1)",
                [],
            )
            .unwrap();

        migrate(&mut connection).unwrap();

        let version: u32 = connection
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(version, super::SCHEMA_VERSION);
        let kept = crate::runs::get(&connection, run_id).unwrap().unwrap();
        assert_eq!(kept.scenario, crate::Scenario::Hang);
        assert_eq!(kept.state, crate::RunState::Starting);
        assert_eq!(
            (kept.project_id, kept.branch, kept.worktree_path),
            (None, None, None)
        );
        assert_eq!(crate::projects::list(&connection, 5).unwrap().len(), 1);

        crate::runs::set_worktree(&connection, run_id, 1, "forja/run-1", "C:\\w", "abc").unwrap();
        let updated = crate::runs::get(&connection, run_id).unwrap().unwrap();
        assert_eq!(updated.project_id, Some(1));
        assert_eq!(updated.branch.as_deref(), Some("forja/run-1"));
        assert_eq!(updated.worktree_path.as_deref(), Some("C:\\w"));
    }

    #[test]
    fn a_v4_database_upgrades_to_v5_keeping_runs_and_takes_a_result() {
        let mut connection = Connection::open_in_memory().unwrap();
        configure(&connection).unwrap();
        connection.execute_batch(super::SCHEMA_V1).unwrap();
        connection.execute_batch(crate::runs::SCHEMA).unwrap();
        connection.execute_batch(crate::projects::SCHEMA).unwrap();
        connection
            .execute_batch(
                "ALTER TABLE runs ADD COLUMN project_id INTEGER;
                 ALTER TABLE runs ADD COLUMN branch TEXT;
                 ALTER TABLE runs ADD COLUMN worktree_path TEXT;
                 INSERT INTO runs (state, scenario_json, created_at, updated_at, project_id,
                         branch, worktree_path)
                     VALUES ('succeeded', '{\"name\":\"hang\"}', 1, 1, 7, 'forja/run-1', 'w');",
            )
            .unwrap();
        connection.pragma_update(None, "user_version", 4).unwrap();

        migrate(&mut connection).unwrap();

        let run = crate::runs::get(&connection, 1).unwrap().unwrap();
        assert_eq!(run.branch.as_deref(), Some("forja/run-1"));
        assert_eq!(run.project_id, Some(7));
        assert_eq!((run.base_commit, run.result), (None, None));
        let result = crate::RunResult::Kept {
            files: vec!["a b.txt".to_owned()],
            total_files: 3,
        };
        crate::runs::set_result(&connection, 1, &result).unwrap();
        let run = crate::runs::get(&connection, 1).unwrap().unwrap();
        assert_eq!(run.result, Some(result));
    }

    #[test]
    fn a_v5_database_upgrades_to_v6_keeping_projects_runs_and_events() {
        let mut connection = Connection::open_in_memory().unwrap();
        configure(&connection).unwrap();
        connection.execute_batch(super::SCHEMA_V1).unwrap();
        connection.execute_batch(crate::runs::SCHEMA).unwrap();
        connection.execute_batch(crate::projects::SCHEMA).unwrap();
        connection
            .execute_batch(
                "ALTER TABLE runs ADD COLUMN project_id INTEGER;
                 ALTER TABLE runs ADD COLUMN branch TEXT;
                 ALTER TABLE runs ADD COLUMN worktree_path TEXT;
                 ALTER TABLE runs ADD COLUMN base_commit TEXT;
                 ALTER TABLE runs ADD COLUMN result_json TEXT;
                 INSERT INTO projects (name, path, created_at) VALUES ('p', 'C:\\p', 1);
                 INSERT INTO runs (state, scenario_json, created_at, updated_at, project_id,
                         base_commit)
                     VALUES ('succeeded', '{\"name\":\"hang\"}', 1, 1, 1, 'abc');
                 INSERT INTO events (event_type, payload_json, created_at)
                     VALUES ('run_state', '{}', 1);",
            )
            .unwrap();
        connection.pragma_update(None, "user_version", 5).unwrap();

        migrate(&mut connection).unwrap();

        let version: u32 = connection
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(version, super::SCHEMA_VERSION);
        assert_eq!(crate::projects::list(&connection, 5).unwrap()[0].name, "p");
        let run = crate::runs::get(&connection, 1).unwrap().unwrap();
        assert_eq!(run.base_commit.as_deref(), Some("abc"));
        let events: i64 = connection
            .query_row("SELECT COUNT(*) FROM events", [], |row| row.get(0))
            .unwrap();
        assert_eq!(events, 1);
        crate::employees::hire(&mut connection, 1, "Ada", "full-stack", 1).unwrap();
    }

    #[test]
    fn a_v6_database_upgrades_keeping_employees_runs_and_events() {
        let mut connection = Connection::open_in_memory().unwrap();
        configure(&connection).unwrap();
        connection.execute_batch(super::SCHEMA_V1).unwrap();
        connection.execute_batch(crate::runs::SCHEMA).unwrap();
        connection.execute_batch(crate::projects::SCHEMA).unwrap();
        connection.execute_batch(crate::employees::SCHEMA).unwrap();
        connection
            .execute_batch(
                "ALTER TABLE runs ADD COLUMN project_id INTEGER;
                 ALTER TABLE runs ADD COLUMN branch TEXT;
                 ALTER TABLE runs ADD COLUMN worktree_path TEXT;
                 ALTER TABLE runs ADD COLUMN base_commit TEXT;
                 ALTER TABLE runs ADD COLUMN result_json TEXT;
                 INSERT INTO projects (name, path, created_at) VALUES ('p', 'C:\\p', 1);
                 INSERT INTO employees (project_id, name, role_id, role_version, created_at)
                     VALUES (1, 'Ada', 'full-stack', 1, 1);
                 INSERT INTO runs (state, scenario_json, created_at, updated_at, project_id)
                     VALUES ('succeeded', '{\"name\":\"hang\"}', 1, 1, 1);
                 INSERT INTO events (event_type, payload_json, created_at)
                     VALUES ('run_state', '{}', 1);",
            )
            .unwrap();
        connection.pragma_update(None, "user_version", 6).unwrap();

        migrate(&mut connection).unwrap();

        let run = crate::runs::get(&connection, 1).unwrap().unwrap();
        assert_eq!((run.project_id, run.work_item_id), (Some(1), None));
        assert_eq!(crate::employees::get(&connection, 1).unwrap().name, "Ada");
        let events: i64 = connection
            .query_row("SELECT COUNT(*) FROM events", [], |row| row.get(0))
            .unwrap();
        assert_eq!(events, 1);
        crate::work_items::create(&mut connection, 1, "t", "d").unwrap();
        crate::memory::add(&connection, 1, "note").unwrap();
    }

    #[test]
    fn a_current_database_keeps_its_data_and_takes_the_normalized_event_kinds_without_migrating() {
        let mut connection = Connection::open_in_memory().unwrap();
        configure(&connection).unwrap();
        migrate(&mut connection).unwrap();
        connection
            .execute_batch(
                "INSERT INTO runs (state, scenario_json, created_at, updated_at)
                     VALUES ('succeeded', '{\"name\":\"hang\"}', 1, 1);
                 INSERT INTO events (event_type, payload_json, created_at)
                     VALUES ('run_output', '{\"run_id\":1,\"stream\":\"stdout\",\"text\":\"old\"}', 1);",
            )
            .unwrap();

        // Re-opening a current database is a no-op: same version, data intact.
        migrate(&mut connection).unwrap();
        let version: u32 = connection
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(version, super::SCHEMA_VERSION);
        connection
            .execute(
                "INSERT INTO events (event_type, payload_json, created_at)
                 VALUES ('run_tool_call', '{\"run_id\":1,\"title\":\"t\",\"status\":\"completed\",\"input\":\"\"}', 2)",
                [],
            )
            .unwrap();
        let events = crate::runs::output(&connection, 1, 0, 10).unwrap();
        assert_eq!(
            events
                .iter()
                .map(|event| event.event_type.as_str())
                .collect::<Vec<_>>(),
            ["run_output", "run_tool_call"]
        );
        assert!(events[0].payload_json.contains("old"));
    }

    #[test]
    fn store_survives_restart_paginates_replay_and_backs_up() {
        let directory = TestDirectory::new();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let paths = AppPaths::at(directory.path());
            let store = Store::open(&paths).unwrap();
            let handle = store.handle();
            let first = handle.record_status(DaemonStatus::Running).await.unwrap();
            let second = handle.record_status(DaemonStatus::Stopped).await.unwrap();
            let third = handle.record_status(DaemonStatus::Running).await.unwrap();
            assert_eq!((first, second, third), (1, 2, 3));

            let page = handle.replay(0, 2).await.unwrap();
            assert_eq!(
                page.iter().map(|event| event.seq).collect::<Vec<_>>(),
                [1, 2]
            );
            let next = handle.replay(page.last().unwrap().seq, 2).await.unwrap();
            assert_eq!(next.iter().map(|event| event.seq).collect::<Vec<_>>(), [3]);
            let newest = handle.recent(2).await.unwrap();
            assert_eq!(
                newest.iter().map(|event| event.seq).collect::<Vec<_>>(),
                [2, 3]
            );
            assert_eq!(handle.recent(100).await.unwrap().len(), 3);
            handle
                .append_events(vec![
                    ("run_output".to_owned(), r#"{"text":"a"}"#.to_owned()),
                    ("run_output".to_owned(), r#"{"text":"b"}"#.to_owned()),
                ])
                .await
                .unwrap();
            let tail = handle.replay(3, 10).await.unwrap();
            assert_eq!(
                tail.iter().map(|event| event.seq).collect::<Vec<_>>(),
                [4, 5]
            );
            assert_eq!(tail[1].payload_json, r#"{"text":"b"}"#);
            assert!(handle.recent(0).await.is_err());
            assert!(handle.replay(0, 0).await.is_err());
            assert!(handle.replay(0, 101).await.is_err());

            let backup_path = directory.path().join("backup.db");
            handle.backup_to(&backup_path).await.unwrap();
            store.shutdown().await.unwrap();

            let backup = Connection::open(backup_path).unwrap();
            assert_eq!(
                super::read_latest_status(&backup).unwrap().unwrap().status,
                DaemonStatus::Running
            );
            drop(backup);

            let reopened = Store::open(&paths).unwrap();
            assert_eq!(
                reopened
                    .handle()
                    .latest_status()
                    .await
                    .unwrap()
                    .unwrap()
                    .status,
                DaemonStatus::Running
            );
            assert_eq!(reopened.handle().replay(0, 100).await.unwrap().len(), 5);
            reopened.shutdown().await.unwrap();
        });
    }

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new() -> Self {
            let unique = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir()
                .join(format!("forja-store-test-{}-{unique}", std::process::id()));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}
