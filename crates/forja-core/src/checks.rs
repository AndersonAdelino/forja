//! Evidence gate (FOR-43): the project checks a human configured, what Forja recorded when it
//! ran them on a result, and the shape of a result's diff.
//!
//! Checks are argv only (no shell) and set only by the human over IPC. The daemon runs them on
//! a fresh copy of the result branch after a work item run keeps a result; the work item stays
//! in review meanwhile. A daemon that stops while checks run leaves them `interrupted`, never
//! rerun on its own.

use std::io;
use std::path::{Component, Path};

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::storage::{sql_error, sqlite_u64, unix_timestamp};
use crate::{RunResult, projects, runs};

/// Checks per project. With [`MAX_CHECK_OUTPUT_BYTES`] this keeps one evidence record inside a
/// single IPC frame.
pub const MAX_CHECKS: usize = 6;
pub const MAX_CHECK_NAME_CHARS: usize = 60;
pub const MAX_CHECK_PROGRAM_BYTES: usize = 260;
pub const MAX_CHECK_ARGS: usize = 16;
/// All arguments of one check together.
pub const MAX_CHECK_ARGS_BYTES: usize = 1024;
/// Output kept per check: the tail, redacted.
pub const MAX_CHECK_OUTPUT_BYTES: usize = 3 * 1024;
/// Journal event: evidence of a run started, finished or was interrupted.
pub const EVIDENCE_EVENT: &str = "run_evidence";
pub const INTERRUPTED_REASON: &str =
    "Forja stopped before the checks finished; they were not rerun";

/// One command the human wants run on every result: `program` is a bare name looked up on
/// PATH or an absolute path; `args` are passed as they are, never through a shell.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CheckSpec {
    pub name: String,
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

impl CheckSpec {
    pub fn validate(&self) -> io::Result<()> {
        let name = self.name.trim();
        if name.is_empty()
            || name != self.name
            || name.chars().count() > MAX_CHECK_NAME_CHARS
            || name.chars().any(char::is_control)
        {
            return Err(invalid(format!(
                "check name must have 1 to {MAX_CHECK_NAME_CHARS} characters, no control \
                 characters and no surrounding spaces"
            )));
        }
        validate_program(&self.program)?;
        if self.args.len() > MAX_CHECK_ARGS {
            return Err(invalid(format!(
                "a check takes at most {MAX_CHECK_ARGS} arguments"
            )));
        }
        if self.args.iter().map(String::len).sum::<usize>() > MAX_CHECK_ARGS_BYTES {
            return Err(invalid(format!(
                "the arguments of a check take at most {MAX_CHECK_ARGS_BYTES} bytes"
            )));
        }
        if self
            .args
            .iter()
            .any(|arg| arg.chars().any(char::is_control))
        {
            return Err(invalid(
                "check arguments must not contain control characters",
            ));
        }
        Ok(())
    }
}

/// A bare file name (`cargo`, `pnpm.cmd`) or an absolute local path. Relative paths would
/// resolve inside the result, which the agent wrote; UNC and device paths are refused.
fn validate_program(program: &str) -> io::Result<()> {
    let bad = |why: &str| Err(invalid(format!("check program {why}")));
    if program.is_empty() || program.len() > MAX_CHECK_PROGRAM_BYTES {
        return bad(&format!("must have 1 to {MAX_CHECK_PROGRAM_BYTES} bytes"));
    }
    if program.trim() != program || program.chars().any(char::is_control) {
        return bad("must not contain control characters or surrounding spaces");
    }
    let path = Path::new(program);
    if !program.contains(['/', '\\', ':']) {
        return if matches!(program, "." | "..") {
            bad("is not a file name")
        } else {
            Ok(())
        };
    }
    if program.starts_with(r"\\") || program.starts_with("//") {
        return bad("must not be a network or device path");
    }
    if !path.is_absolute() {
        return bad("must be a name found on PATH or an absolute path");
    }
    if path
        .components()
        .any(|part| matches!(part, Component::ParentDir | Component::CurDir))
    {
        return bad("must not contain '.' or '..'");
    }
    Ok(())
}

/// The whole list: count and unique names.
pub fn validate_checks(checks: &[CheckSpec]) -> io::Result<()> {
    if checks.len() > MAX_CHECKS {
        return Err(invalid(format!(
            "a project has at most {MAX_CHECKS} checks"
        )));
    }
    for (at, check) in checks.iter().enumerate() {
        check.validate()?;
        if checks[..at]
            .iter()
            .any(|other| other.name.eq_ignore_ascii_case(&check.name))
        {
            return Err(invalid("check names must be unique"));
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceState {
    Running,
    Finished,
    Interrupted,
}

impl EvidenceState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Finished => "finished",
            Self::Interrupted => "interrupted",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Pending,
    Running,
    Passed,
    Failed,
    TimedOut,
    CouldNotStart,
    Interrupted,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CheckResult {
    pub name: String,
    pub program: String,
    pub args: Vec<String>,
    /// Run by Forja itself (the secret scan), not configured by the human.
    pub builtin: bool,
    pub status: CheckStatus,
    pub duration_ms: Option<u64>,
    pub exit_code: Option<i32>,
    /// Tail of stdout and stderr, at most [`MAX_CHECK_OUTPUT_BYTES`], credential-like text
    /// masked. For the secret scan: what it found, or that it found nothing.
    pub output: String,
}

impl CheckResult {
    pub fn pending(spec: &CheckSpec, builtin: bool) -> Self {
        Self {
            name: spec.name.clone(),
            program: spec.program.clone(),
            args: spec.args.clone(),
            builtin,
            status: CheckStatus::Pending,
            duration_ms: None,
            exit_code: None,
            output: String::new(),
        }
    }
}

/// What Forja checked on one run's kept result.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Evidence {
    pub run_id: u64,
    pub state: EvidenceState,
    /// Why checks could not run at all (for example, the result could not be checked out).
    pub error: Option<String>,
    /// The secret scan first, then the project's checks in order.
    pub checks: Vec<CheckResult>,
    pub created_at: u64,
    pub updated_at: u64,
}

/// The built-in check that looks for credential-like text in the added lines of the diff.
pub fn secret_scan_spec() -> CheckSpec {
    CheckSpec {
        name: "Secret scan".to_owned(),
        program: "forja".to_owned(),
        args: vec!["secret-scan".to_owned()],
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DiffStatus {
    Added,
    Modified,
    Deleted,
    TypeChanged,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DiffFile {
    pub path: String,
    pub status: DiffStatus,
    /// `None` for a binary file.
    pub additions: Option<u64>,
    pub deletions: Option<u64>,
    pub binary: bool,
}

/// A kept result against the commit its run started from.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ResultDiff {
    pub run_id: u64,
    pub base_commit: String,
    pub head_commit: String,
    /// Bounded; `total_files` is not.
    pub files: Vec<DiffFile>,
    pub total_files: u64,
    pub additions: u64,
    pub deletions: u64,
    /// Unified diff, cut to fit one IPC frame. Binary files show as "Binary files differ".
    pub patch: String,
    pub patch_truncated: bool,
}

pub(crate) const SCHEMA: &str =
    "ALTER TABLE projects ADD COLUMN checks_json TEXT NOT NULL DEFAULT '[]';
    CREATE TABLE run_evidence (
        run_id INTEGER PRIMARY KEY REFERENCES runs(id),
        state TEXT NOT NULL CHECK (state IN ('running', 'finished', 'interrupted')),
        body_json TEXT NOT NULL,
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL
    );
    CREATE INDEX run_evidence_running ON run_evidence(state) WHERE state = 'running';";

#[derive(Serialize, Deserialize)]
struct Body {
    error: Option<String>,
    checks: Vec<CheckResult>,
}

fn to_sql(value: u64) -> io::Result<i64> {
    i64::try_from(value).map_err(|_| invalid("id out of range"))
}

fn now() -> io::Result<i64> {
    i64::try_from(unix_timestamp())
        .map_err(|_| io::Error::other("current timestamp exceeds SQLite INTEGER"))
}

pub(crate) fn get_checks(connection: &Connection, project_id: u64) -> io::Result<Vec<CheckSpec>> {
    let project = projects::get(connection, project_id)?;
    let json: String = connection
        .query_row(
            "SELECT checks_json FROM projects WHERE id = ?1",
            params![to_sql(project.id)?],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    serde_json::from_str(&json).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

/// Replaces the project's checks. Only the human calls this (agents cannot reach the IPC).
pub(crate) fn set_checks(
    connection: &mut Connection,
    project_id: u64,
    checks: &[CheckSpec],
) -> io::Result<Vec<CheckSpec>> {
    validate_checks(checks)?;
    let json = serde_json::to_string(checks).map_err(io::Error::other)?;
    let now = now()?;
    let transaction = connection.transaction().map_err(sql_error)?;
    let project = projects::get(&transaction, project_id)?;
    transaction
        .execute(
            "UPDATE projects SET checks_json = ?1 WHERE id = ?2",
            params![json, to_sql(project.id)?],
        )
        .map_err(sql_error)?;
    let payload = serde_json::json!({ "project_id": project.id, "checks": checks.len() });
    transaction
        .execute(
            "INSERT INTO events (event_type, payload_json, created_at)
             VALUES ('project_checks_set', ?1, ?2)",
            params![payload.to_string(), now],
        )
        .map_err(sql_error)?;
    transaction.commit().map_err(sql_error)?;
    get_checks(connection, project_id)
}

/// Records pending evidence for a work item run that kept a result: the secret scan and the
/// project's checks as they are now. `None` for any other run, or when it already has evidence.
pub(crate) fn begin(connection: &mut Connection, run_id: u64) -> io::Result<Option<Evidence>> {
    let now = now()?;
    let transaction = connection.transaction().map_err(sql_error)?;
    let Some(run) = runs::get(&transaction, run_id)? else {
        return Err(io::Error::new(io::ErrorKind::NotFound, "run not found"));
    };
    let (Some(RunResult::Kept { .. }), Some(_), Some(project)) =
        (&run.result, run.work_item_id, run.project_id)
    else {
        return Ok(None);
    };
    if read(&transaction, run_id)?.is_some() {
        return Ok(None);
    }
    let mut checks = vec![CheckResult::pending(&secret_scan_spec(), true)];
    // A project removed meanwhile has no checks; the secret scan still runs.
    let configured = match get_checks(&transaction, project) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
        other => other?,
    };
    checks.extend(
        configured
            .iter()
            .map(|spec| CheckResult::pending(spec, false)),
    );
    let body = serde_json::to_string(&Body {
        error: None,
        checks,
    })
    .map_err(io::Error::other)?;
    transaction
        .execute(
            "INSERT INTO run_evidence (run_id, state, body_json, created_at, updated_at)
             VALUES (?1, 'running', ?2, ?3, ?3)",
            params![to_sql(run_id)?, body, now],
        )
        .map_err(sql_error)?;
    journal(&transaction, run_id, EvidenceState::Running, now)?;
    let evidence = read(&transaction, run_id)?;
    transaction.commit().map_err(sql_error)?;
    Ok(evidence)
}

/// Stores progress of evidence that is still running. `false` when it no longer runs (it was
/// marked interrupted), and nothing is written then.
pub(crate) fn save(connection: &mut Connection, evidence: &Evidence) -> io::Result<bool> {
    let now = now()?;
    let body = serde_json::to_string(&Body {
        error: evidence.error.clone(),
        checks: evidence.checks.clone(),
    })
    .map_err(io::Error::other)?;
    let transaction = connection.transaction().map_err(sql_error)?;
    let changed = transaction
        .execute(
            "UPDATE run_evidence SET state = ?1, body_json = ?2, updated_at = ?3
             WHERE run_id = ?4 AND state = 'running'",
            params![evidence.state.as_str(), body, now, to_sql(evidence.run_id)?],
        )
        .map_err(sql_error)?;
    if changed > 0 && evidence.state != EvidenceState::Running {
        journal(&transaction, evidence.run_id, evidence.state, now)?;
    }
    transaction.commit().map_err(sql_error)?;
    Ok(changed > 0)
}

pub(crate) fn get(connection: &Connection, run_id: u64) -> io::Result<Evidence> {
    read(connection, run_id)?.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "this run has no evidence (only work item runs that kept a result do)",
        )
    })
}

/// At startup: evidence a previous daemon left running is interrupted, never rerun.
pub(crate) fn recover(connection: &mut Connection) -> io::Result<u64> {
    let ids: Vec<i64> = {
        let mut statement = connection
            .prepare("SELECT run_id FROM run_evidence WHERE state = 'running'")
            .map_err(sql_error)?;
        let rows = statement
            .query_map([], |row| row.get(0))
            .map_err(sql_error)?;
        rows.collect::<Result<_, _>>().map_err(sql_error)?
    };
    let mut count = 0;
    for id in ids {
        let id = u64::try_from(id).map_err(|_| io::Error::other("negative run id in SQLite"))?;
        let mut evidence = get(connection, id)?;
        evidence.state = EvidenceState::Interrupted;
        evidence.error = Some(INTERRUPTED_REASON.to_owned());
        for check in &mut evidence.checks {
            if matches!(check.status, CheckStatus::Pending | CheckStatus::Running) {
                check.status = CheckStatus::Interrupted;
            }
        }
        if save(connection, &evidence)? {
            count += 1;
        }
    }
    Ok(count)
}

fn journal(connection: &Connection, run_id: u64, state: EvidenceState, now: i64) -> io::Result<()> {
    let payload = serde_json::json!({ "run_id": run_id, "state": state });
    connection
        .execute(
            "INSERT INTO events (event_type, payload_json, created_at) VALUES (?1, ?2, ?3)",
            params![EVIDENCE_EVENT, payload.to_string(), now],
        )
        .map(drop)
        .map_err(sql_error)
}

fn read(connection: &Connection, run_id: u64) -> io::Result<Option<Evidence>> {
    let row = connection
        .query_row(
            "SELECT state, body_json, created_at, updated_at FROM run_evidence WHERE run_id = ?1",
            params![to_sql(run_id)?],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    sqlite_u64(row.get(2)?, 2)?,
                    sqlite_u64(row.get(3)?, 3)?,
                ))
            },
        )
        .optional()
        .map_err(sql_error)?;
    let Some((state, body, created_at, updated_at)) = row else {
        return Ok(None);
    };
    let bad = |error: String| io::Error::new(io::ErrorKind::InvalidData, error);
    let state = match state.as_str() {
        "running" => EvidenceState::Running,
        "finished" => EvidenceState::Finished,
        "interrupted" => EvidenceState::Interrupted,
        other => return Err(bad(format!("unknown evidence state {other}"))),
    };
    let body: Body = serde_json::from_str(&body).map_err(|error| bad(error.to_string()))?;
    Ok(Some(Evidence {
        run_id,
        state,
        error: body.error,
        checks: body.checks,
        created_at,
        updated_at,
    }))
}

#[cfg(test)]
mod tests {
    use std::io::ErrorKind;
    use std::path::Path;

    use super::*;

    fn spec(name: &str, program: &str, args: &[&str]) -> CheckSpec {
        CheckSpec {
            name: name.to_owned(),
            program: program.to_owned(),
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        }
    }

    fn refused(checks: &[CheckSpec]) -> bool {
        validate_checks(checks).is_err_and(|error| error.kind() == ErrorKind::InvalidInput)
    }

    #[test]
    fn checks_are_argv_only_and_bounded() {
        let good = [
            spec("Tests", "cargo", &["test", "--workspace"]),
            spec("Lint", "pnpm.cmd", &["run", "lint"]),
            spec("Abs", r"C:\Tools\go.exe", &["test", "./..."]),
            spec("Args with spaces", "python", &["-c", "print('a b')"]),
        ];
        validate_checks(&good).unwrap();
        validate_checks(&[]).unwrap();

        for program in [
            "",
            " cargo",
            "./run.cmd",
            r"scripts\test.cmd",
            r"..\x.exe",
            r"\\server\share\x.exe",
            r"\\?\C:\x.exe",
            r"C:\a\..\x.exe",
            "C:x.exe",
            "..",
            "a\nb",
            &"x".repeat(MAX_CHECK_PROGRAM_BYTES + 1),
        ] {
            assert!(refused(&[spec("T", program, &[])]), "{program:?}");
        }
        for name in [
            "",
            " T",
            "T ",
            "a\tb",
            &"n".repeat(MAX_CHECK_NAME_CHARS + 1),
        ] {
            assert!(refused(&[spec(name, "cargo", &[])]), "{name:?}");
        }
        let many_args: Vec<&str> = vec!["a"; MAX_CHECK_ARGS + 1];
        assert!(refused(&[spec("T", "cargo", &many_args)]));
        let long = "a".repeat(MAX_CHECK_ARGS_BYTES + 1);
        assert!(refused(&[spec("T", "cargo", &[&long])]));
        assert!(refused(&[spec("T", "cargo", &["a\0b"])]));
        assert!(refused(&[spec("T", "cargo", &[]), spec("t", "go", &[])]));
        let too_many: Vec<CheckSpec> = (0..=MAX_CHECKS)
            .map(|n| spec(&format!("C{n}"), "cargo", &[]))
            .collect();
        assert!(refused(&too_many));
        // Unknown fields are refused, missing args default to none.
        assert!(
            serde_json::from_str::<CheckSpec>(r#"{"name":"a","program":"b","shell":true}"#)
                .is_err()
        );
        assert!(
            serde_json::from_str::<CheckSpec>(r#"{"name":"a","program":"b"}"#)
                .unwrap()
                .args
                .is_empty()
        );
    }

    fn open(path: &Path) -> Connection {
        let mut connection = Connection::open(path).unwrap();
        crate::storage::configure(&connection).unwrap();
        crate::storage::migrate(&mut connection).unwrap();
        connection
    }

    #[test]
    fn evidence_is_persisted_survives_a_restart_and_is_interrupted_by_recovery() {
        let root = std::env::temp_dir().join(format!(
            "forja-evidence-{}-{}",
            std::process::id(),
            unix_timestamp()
        ));
        let repo = root.join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        let database = root.join("forja.db");
        let mut db = open(&database);
        let project = projects::add(&mut db, repo.to_str().unwrap(), None).unwrap();
        assert!(get_checks(&db, project.id).unwrap().is_empty());
        let checks = vec![spec("Tests", "cargo", &["test"])];
        assert_eq!(set_checks(&mut db, project.id, &checks).unwrap(), checks);
        let bad = vec![spec("Bad", "./x.cmd", &[])];
        assert_eq!(
            set_checks(&mut db, project.id, &bad).unwrap_err().kind(),
            ErrorKind::InvalidInput
        );
        assert_eq!(
            get_checks(&db, project.id + 9).unwrap_err().kind(),
            ErrorKind::NotFound
        );
        let employee = crate::employees::hire(&mut db, project.id, "Ada", "full-stack", 1).unwrap();
        let item = crate::work_items::create(&mut db, employee.id, "Task", "").unwrap();

        // A run without a work item, and one whose result is not kept, get no evidence.
        let plain = runs::start(&mut db, &crate::Scenario::Hang, None).unwrap();
        runs::set_result(&db, plain.id, &kept()).unwrap();
        assert_eq!(begin(&mut db, plain.id).unwrap(), None);
        let end = |db: &mut Connection, id| {
            runs::transition(db, id, crate::RunState::Running, Default::default()).unwrap();
            runs::transition(db, id, crate::RunState::Succeeded, Default::default()).unwrap();
        };
        end(&mut db, plain.id);
        let run = runs::start(&mut db, &crate::Scenario::Hang, Some(item.id)).unwrap();
        runs::set_worktree(&db, run.id, project.id, "forja/run-2", "w", "abc").unwrap();
        runs::set_result(&db, run.id, &RunResult::NoChanges).unwrap();
        assert_eq!(begin(&mut db, run.id).unwrap(), None);
        runs::set_result(&db, run.id, &kept()).unwrap();

        let mut evidence = begin(&mut db, run.id).unwrap().unwrap();
        assert_eq!(begin(&mut db, run.id).unwrap(), None, "idempotent");
        end(&mut db, run.id);
        assert_eq!(evidence.state, EvidenceState::Running);
        let names: Vec<_> = evidence.checks.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["Secret scan", "Tests"]);
        assert!(evidence.checks[0].builtin && !evidence.checks[1].builtin);
        evidence.checks[0].status = CheckStatus::Passed;
        evidence.checks[1].status = CheckStatus::Running;
        assert!(save(&mut db, &evidence).unwrap());
        // While checks run the item cannot be accepted (a plain conflict), only rejected.
        let refused = crate::work_items::decide(&mut db, item.id, true).unwrap_err();
        assert_eq!(refused.kind(), ErrorKind::AlreadyExists);
        assert_eq!(
            refused.to_string(),
            "checks are still running on this result"
        );
        let other = crate::work_items::create(&mut db, employee.id, "Other", "").unwrap();
        let second = runs::start(&mut db, &crate::Scenario::Hang, Some(other.id)).unwrap();
        runs::set_worktree(&db, second.id, project.id, "forja/run-3", "w", "abc").unwrap();
        runs::set_result(&db, second.id, &kept()).unwrap();
        begin(&mut db, second.id).unwrap().unwrap();
        end(&mut db, second.id);
        let rejected = crate::work_items::decide(&mut db, other.id, false).unwrap();
        assert_eq!(rejected.state, crate::WorkItemState::Rejected);
        drop(db);

        // The daemon died while the check ran: a restart reads it back and interrupts it.
        let mut db = open(&database);
        assert_eq!(get(&db, run.id).unwrap().checks, evidence.checks);
        assert_eq!(recover(&mut db).unwrap(), 2);
        let after = get(&db, run.id).unwrap();
        assert_eq!(after.state, EvidenceState::Interrupted);
        assert_eq!(after.error.as_deref(), Some(INTERRUPTED_REASON));
        let statuses: Vec<_> = after.checks.iter().map(|c| c.status).collect();
        assert_eq!(statuses, [CheckStatus::Passed, CheckStatus::Interrupted]);
        // Finished or interrupted evidence is never written again.
        assert!(!save(&mut db, &evidence).unwrap());
        assert_eq!(recover(&mut db).unwrap(), 0);
        assert_eq!(get(&db, plain.id).unwrap_err().kind(), ErrorKind::NotFound);
        // Interrupted evidence no longer holds the decision.
        let accepted = crate::work_items::decide(&mut db, item.id, true).unwrap();
        assert_eq!(accepted.state, crate::WorkItemState::Accepted);
        drop(db);
        let _ = std::fs::remove_dir_all(&root);
    }

    fn kept() -> RunResult {
        RunResult::Kept {
            files: vec!["a.txt".to_owned()],
            total_files: 1,
        }
    }
}
