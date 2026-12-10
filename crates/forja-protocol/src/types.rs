use forja_core::{
    CheckSpec, Employee, Event, Evidence, MemoryNote, Project, ResultDiff, Run, Scenario, WorkItem,
};
use serde::{Deserialize, Serialize};

pub const PROTOCOL_VERSION: u16 = 1;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Command {
    Ping,
    GetDiagnostics,
    Replay {
        after: u64,
        limit: u32,
    },
    Recent {
        limit: u32,
    },
    StartRun {
        /// The fake agent's behaviour; required for runtime "fake", ignored for "opencode".
        #[serde(default)]
        scenario: Option<Scenario>,
        /// Run inside an isolated worktree of this project; `None` keeps the daemon's directory.
        #[serde(default)]
        project_id: Option<u64>,
        /// Sent to the agent once its session is ready. Required for runtime "opencode".
        #[serde(default)]
        prompt: Option<String>,
        /// "fake" (default) or "opencode". "opencode" needs `project_id` and `prompt`; the run
        /// records runtime "opencode" and no scenario.
        #[serde(default)]
        runtime: Option<String>,
        /// "supervised" (default), "auto_edits" or "full_access". Only for runtime "opencode".
        /// See docs/SECURITY.md for what each mode does and does not protect.
        #[serde(default)]
        permission_mode: Option<String>,
    },
    GetRun {
        id: u64,
    },
    ListRuns {
        limit: u32,
    },
    CancelRun {
        id: u64,
    },
    /// Deletes the branch `forja/run-<id>` kept by a finished run. Answers with the run.
    DiscardResult {
        id: u64,
    },
    /// Kept results that may be cleaned up: finished runs whose work item was accepted or
    /// rejected, or that have none. Oldest first, without file lists. Answers with `Runs`.
    ListCleanableResults {
        limit: u32,
    },
    /// Deletes the kept branches of these runs (1 to 50 ids). Refused as a whole, deleting
    /// nothing, when one of them is not cleanable. Answers with `Runs`: the discarded runs.
    CleanResults {
        ids: Vec<u64>,
    },
    RunOutput {
        id: u64,
        after: u64,
        limit: u32,
    },
    AddProject {
        path: String,
        name: Option<String>,
    },
    ListProjects {
        limit: u32,
    },
    RemoveProject {
        id: u64,
    },
    /// Gives a project a new employee with a built-in role at an exact version.
    HireEmployee {
        project_id: u64,
        name: String,
        role_id: String,
        role_version: u32,
    },
    ListEmployees {
        project_id: u64,
        limit: u32,
    },
    RemoveEmployee {
        id: u64,
    },
    /// Assigns a new task to an employee.
    CreateWorkItem {
        employee_id: u64,
        title: String,
        #[serde(default)]
        description: String,
    },
    /// One work item with its description.
    GetWorkItem {
        id: u64,
    },
    /// Work items of a project, optionally of one employee. Newest first, without descriptions.
    ListWorkItems {
        project_id: u64,
        #[serde(default)]
        employee_id: Option<u64>,
        limit: u32,
    },
    /// Runs an open, reviewed or rejected item with the opencode runtime. Answers with the run.
    /// The role limits `permission_mode`; absent means the role's default.
    StartWorkItem {
        id: u64,
        #[serde(default)]
        permission_mode: Option<String>,
    },
    /// The human's verdict on an item in review. Never merges, pushes or deletes anything.
    AcceptWorkItem {
        id: u64,
    },
    RejectWorkItem {
        id: u64,
    },
    /// Deletes only the item record: runs, journal and result branches stay. Refused while it
    /// runs. Answers with the deleted item.
    DeleteWorkItem {
        id: u64,
    },
    /// Curated memory of an employee, written only by the human. Refused when the content
    /// looks like it holds a credential.
    AddMemoryNote {
        employee_id: u64,
        content: String,
    },
    EditMemoryNote {
        id: u64,
        content: String,
    },
    DeleteMemoryNote {
        id: u64,
    },
    /// All notes of an employee (bounded), oldest first.
    ListMemoryNotes {
        employee_id: u64,
    },
    /// Permission requests of the active run that wait for a human answer.
    ListPendingPermissions {
        run_id: u64,
    },
    /// `allow` picks an allow option (`once`: just this action; otherwise "always" when the
    /// agent offers it, else once); `!allow` denies. Unknown, expired or already answered
    /// requests are typed errors.
    AnswerPermission {
        run_id: u64,
        request_id: String,
        allow: bool,
        once: bool,
    },
    /// What the first run needs: Git, OpenCode and an OpenCode login. Cached by the daemon for
    /// a few seconds; `refresh` checks again now (after the user installed or logged in).
    GetSetupStatus {
        #[serde(default)]
        refresh: bool,
    },
    /// Turns a plain folder into a Git repository with one commit of its files, authored by
    /// Forja, without hooks. Only on an explicit human action. Refused for drive roots, the user
    /// profile and its parents, system folders, and folders already in a repository: the error
    /// message starts with a stable code (see docs/SECURITY.md). Answers with
    /// `RepositoryInitialized`; registering the project is a separate `AddProject`.
    InitRepository {
        path: String,
    },
    /// The checks Forja runs on every kept result of the project's work items, in order. Set
    /// only by the human; argv only, never a shell. Answers with `ProjectChecks`.
    GetProjectChecks {
        project_id: u64,
    },
    /// Replaces the project's checks (at most 6; see `forja_core::CheckSpec`). An empty list
    /// turns them off. Answers with `ProjectChecks`.
    SetProjectChecks {
        project_id: u64,
        checks: Vec<CheckSpec>,
    },
    /// Suggests checks from files in the repository (Cargo.toml, package.json, pyproject.toml,
    /// go.mod). Nothing is stored or run: the human confirms with `SetProjectChecks`.
    /// Answers with `SuggestedChecks`.
    DetectProjectChecks {
        project_id: u64,
    },
    /// What Forja checked on a work item run's kept result. Answers with `Evidence`.
    GetEvidence {
        run_id: u64,
    },
    /// Per-file changes and a bounded unified diff between the run's base commit and its kept
    /// branch. Answers with `ResultDiff`.
    GetResultDiff {
        run_id: u64,
    },
    Shutdown,
}

/// Plain-language state of one setup item; the UI translates it.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SetupReason {
    /// Found and working, or logged in.
    Ready,
    /// Not installed, or not where Forja looks (PATH, `FORJA_OPENCODE_PATH`).
    NotInstalled,
    /// Installed, but it failed, timed out or answered something unexpected.
    NotWorking,
    /// OpenCode works but no provider is configured: run `opencode auth login`.
    NotLoggedIn,
    /// The login cannot be checked because OpenCode is missing or not working.
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ToolCheck {
    pub reason: SetupReason,
    /// The program Forja would run, when found.
    pub path: Option<String>,
    /// For example "2.54.0.windows.1" or "1.19.6", when it answered.
    pub version: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SetupStatus {
    pub git: ToolCheck,
    pub opencode: ToolCheck,
    /// `Ready`, `NotLoggedIn` or `Unknown`; never read from the credential store.
    pub opencode_login: SetupReason,
}

/// One tool call that waits for the human. Strings are capped and redacted by the daemon.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PendingPermission {
    /// Daemon-assigned, unique within the run.
    pub request_id: String,
    pub title: String,
    /// ACP tool kind: "edit", "execute", "other", ...
    pub kind: String,
    /// Paths named by the tool call, as the agent wrote them.
    pub paths: Vec<String>,
    pub options: Vec<PermissionOption>,
    /// Milliseconds until the daemon denies the request on its own.
    pub expires_in_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PermissionOption {
    pub id: String,
    /// "allow_once", "allow_always", "reject_once" or "reject_always".
    pub kind: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub protocol_version: u16,
    pub request_id: String,
    pub command: Command,
}

impl Request {
    pub fn new(request_id: impl Into<String>, command: Command) -> Self {
        Self {
            protocol_version: PROTOCOL_VERSION,
            request_id: request_id.into(),
            command,
        }
    }

    pub fn validate(&self) -> Result<(), ErrorInfo> {
        if self.protocol_version != PROTOCOL_VERSION {
            return Err(ErrorInfo::new(
                ErrorCode::VersionMismatch,
                format!("expected protocol version {PROTOCOL_VERSION}"),
            ));
        }
        let valid_id = !self.request_id.is_empty()
            && self.request_id.len() <= 64
            && self
                .request_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'));
        if !valid_id {
            return Err(ErrorInfo::new(
                ErrorCode::InvalidRequest,
                "request_id must contain 1 to 64 ASCII alphanumeric, '.', '_' or '-' bytes",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Response {
    pub protocol_version: u16,
    pub request_id: String,
    pub payload: ResponsePayload,
}

impl Response {
    pub fn success(request_id: String, body: ResponseBody) -> Self {
        Self {
            protocol_version: PROTOCOL_VERSION,
            request_id,
            payload: ResponsePayload::Ok { body },
        }
    }

    pub fn error(request_id: String, error: ErrorInfo) -> Self {
        Self {
            protocol_version: PROTOCOL_VERSION,
            request_id,
            payload: ResponsePayload::Err { error },
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum ResponsePayload {
    Ok { body: ResponseBody },
    Err { error: ErrorInfo },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ResponseBody {
    Pong {
        daemon_version: String,
    },
    Diagnostics(DaemonMetrics),
    Replay {
        events: Vec<Event>,
    },
    Run(Run),
    Runs {
        runs: Vec<Run>,
    },
    Project(Project),
    Projects {
        projects: Vec<Project>,
    },
    Employee(Employee),
    Employees {
        employees: Vec<Employee>,
    },
    WorkItem(WorkItem),
    WorkItems {
        work_items: Vec<WorkItem>,
    },
    MemoryNote(MemoryNote),
    MemoryNotes {
        notes: Vec<MemoryNote>,
    },
    Permissions {
        run_id: u64,
        permissions: Vec<PendingPermission>,
    },
    PermissionAnswered,
    SetupStatus(SetupStatus),
    RepositoryInitialized {
        /// Canonical path of the new repository.
        path: String,
    },
    ProjectChecks {
        project_id: u64,
        checks: Vec<CheckSpec>,
    },
    SuggestedChecks {
        project_id: u64,
        checks: Vec<CheckSpec>,
    },
    Evidence(Evidence),
    ResultDiff(ResultDiff),
    ShutdownAccepted,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DaemonMetrics {
    pub daemon_version: String,
    pub process_id: u32,
    pub uptime_seconds: u64,
    pub private_bytes: u64,
    pub working_set_bytes: u64,
    pub cpu_percent_since_start: f64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    AuthenticationFailed,
    VersionMismatch,
    InvalidRequest,
    Conflict,
    NotFound,
    Internal,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ErrorInfo {
    pub code: ErrorCode,
    pub message: String,
}

impl ErrorInfo {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ClientHello {
    pub protocol_version: u16,
    pub token: String,
}

impl std::fmt::Debug for ClientHello {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ClientHello")
            .field("protocol_version", &self.protocol_version)
            .field("token", &"[redacted]")
            .finish()
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum HandshakeResponse {
    Ready {
        protocol_version: u16,
        daemon_version: String,
    },
    Error {
        error: ErrorInfo,
    },
}

#[cfg(test)]
mod tests {
    use super::{
        ClientHello, Command, ErrorCode, Request, ResponseBody, SetupReason, SetupStatus, ToolCheck,
    };
    use forja_core::Employee;

    #[test]
    fn request_ids_and_versions_are_validated() {
        assert!(Request::new("desktop-1", Command::Ping).validate().is_ok());
        assert_eq!(
            Request::new("", Command::Ping).validate().unwrap_err().code,
            ErrorCode::InvalidRequest
        );
        assert_eq!(
            Request::new("bad id", Command::Ping)
                .validate()
                .unwrap_err()
                .code,
            ErrorCode::InvalidRequest
        );
        let mut request = Request::new("valid", Command::Ping);
        request.protocol_version = 99;
        assert_eq!(
            request.validate().unwrap_err().code,
            ErrorCode::VersionMismatch
        );
    }

    #[test]
    fn start_run_without_a_permission_mode_still_parses_and_answers_round_trip() {
        let old = r#"{"start_run":{"scenario":{"name":"hang"},"project_id":1,"prompt":"x","runtime":"opencode"}}"#;
        match serde_json::from_str::<Command>(old).unwrap() {
            Command::StartRun {
                permission_mode, ..
            } => assert_eq!(permission_mode, None),
            other => panic!("unexpected command: {other:?}"),
        }
        // Agent runs need no placeholder scenario.
        let agent = r#"{"start_run":{"project_id":1,"prompt":"x","runtime":"opencode"}}"#;
        match serde_json::from_str::<Command>(agent).unwrap() {
            Command::StartRun { scenario, .. } => assert_eq!(scenario, None),
            other => panic!("unexpected command: {other:?}"),
        }
        let answer = Command::AnswerPermission {
            run_id: 3,
            request_id: "p1".to_owned(),
            allow: true,
            once: true,
        };
        let json = serde_json::to_string(&answer).unwrap();
        assert_eq!(serde_json::from_str::<Command>(&json).unwrap(), answer);
        // `once` has no default: an ambiguous answer is refused, not guessed.
        let missing = r#"{"answer_permission":{"run_id":3,"request_id":"p1","allow":true}}"#;
        assert!(serde_json::from_str::<Command>(missing).is_err());
    }

    #[test]
    fn employee_messages_are_additive_to_protocol_v1() {
        // Messages an older client sends keep their meaning.
        let old = r#"{"remove_project":{"id":2}}"#;
        assert_eq!(
            serde_json::from_str::<Command>(old).unwrap(),
            Command::RemoveProject { id: 2 }
        );

        let hire = r#"{"hire_employee":{"project_id":1,"name":"Ada","role_id":"full-stack","role_version":1}}"#;
        let command = serde_json::from_str::<Command>(hire).unwrap();
        assert_eq!(serde_json::to_string(&command).unwrap(), hire);
        // The role version is explicit: there is no "latest".
        let unversioned =
            r#"{"hire_employee":{"project_id":1,"name":"Ada","role_id":"full-stack"}}"#;
        assert!(serde_json::from_str::<Command>(unversioned).is_err());

        let body = ResponseBody::Employee(Employee {
            id: 3,
            project_id: 1,
            name: "Ada".to_owned(),
            role_id: "full-stack".to_owned(),
            role_version: 1,
            created_at: 9,
        });
        let json = serde_json::to_string(&body).unwrap();
        assert!(json.starts_with(r#"{"kind":"employee","id":3,"#), "{json}");
        assert_eq!(serde_json::from_str::<ResponseBody>(&json).unwrap(), body);
    }

    #[test]
    fn work_item_messages_are_additive_to_protocol_v1() {
        // A run record from before work items still parses.
        let old = r#"{"kind":"run","id":1,"state":"failed","scenario":{"name":"hang"},"pid":null,"exit_code":null,"reason":null,"created_at":1,"updated_at":1}"#;
        match serde_json::from_str::<ResponseBody>(old).unwrap() {
            ResponseBody::Run(run) => {
                assert_eq!(run.work_item_id, None);
                assert_eq!(run.runtime, forja_core::Runtime::Fake);
                assert_eq!(run.scenario, Some(forja_core::Scenario::Hang));
            }
            other => panic!("unexpected body: {other:?}"),
        }
        let start = r#"{"start_work_item":{"id":4}}"#;
        assert_eq!(
            serde_json::from_str::<Command>(start).unwrap(),
            Command::StartWorkItem {
                id: 4,
                permission_mode: None
            }
        );
        let list = r#"{"list_work_items":{"project_id":1,"limit":5}}"#;
        assert!(serde_json::from_str::<Command>(list).is_ok());
        let note = r#"{"add_memory_note":{"employee_id":1,"content":"x"}}"#;
        let command = serde_json::from_str::<Command>(note).unwrap();
        assert_eq!(serde_json::to_string(&command).unwrap(), note);
    }

    /// The largest evidence the daemon can store still fits one frame.
    #[test]
    fn the_largest_evidence_fits_one_frame() {
        use forja_core::{
            CheckResult, CheckStatus, Evidence, EvidenceState, MAX_CHECK_ARGS,
            MAX_CHECK_ARGS_BYTES, MAX_CHECK_NAME_CHARS, MAX_CHECK_OUTPUT_BYTES,
            MAX_CHECK_PROGRAM_BYTES, MAX_CHECKS,
        };
        // Worst case for JSON: every byte escaped. The daemon keeps only newlines and tabs
        // among control characters in output, so two bytes per byte is the bound there.
        let check = CheckResult {
            name: "\"".repeat(MAX_CHECK_NAME_CHARS),
            program: "\\".repeat(MAX_CHECK_PROGRAM_BYTES),
            args: vec!["\\".repeat(MAX_CHECK_ARGS_BYTES / MAX_CHECK_ARGS); MAX_CHECK_ARGS],
            builtin: false,
            status: CheckStatus::CouldNotStart,
            duration_ms: Some(u64::MAX),
            exit_code: Some(i32::MIN),
            output: "\n".repeat(MAX_CHECK_OUTPUT_BYTES),
        };
        let evidence = Evidence {
            run_id: u64::MAX,
            state: EvidenceState::Interrupted,
            error: Some("\\".repeat(512)),
            // The secret scan comes on top of the configured checks.
            checks: vec![check; MAX_CHECKS + 1],
            created_at: u64::MAX,
            updated_at: u64::MAX,
        };
        let response = super::Response::success("x".repeat(64), ResponseBody::Evidence(evidence));
        let size = serde_json::to_vec(&response).unwrap().len();
        assert!(size < crate::MAX_FRAME_BYTES, "{size}");
    }

    #[test]
    fn evidence_messages_are_additive_to_protocol_v1() {
        let set = r#"{"set_project_checks":{"project_id":1,"checks":[{"name":"Tests","program":"cargo","args":["test"]}]}}"#;
        let command = serde_json::from_str::<Command>(set).unwrap();
        assert_eq!(serde_json::to_string(&command).unwrap(), set);
        // There is no shell field: unknown fields are refused.
        let shell = r#"{"set_project_checks":{"project_id":1,"checks":[{"name":"T","program":"cmd","shell":"x"}]}}"#;
        assert!(serde_json::from_str::<Command>(shell).is_err());
        for json in [
            r#"{"get_project_checks":{"project_id":1}}"#,
            r#"{"detect_project_checks":{"project_id":1}}"#,
            r#"{"get_evidence":{"run_id":2}}"#,
            r#"{"get_result_diff":{"run_id":2}}"#,
        ] {
            let command = serde_json::from_str::<Command>(json).unwrap();
            assert_eq!(serde_json::to_string(&command).unwrap(), json);
        }
    }

    #[test]
    fn setup_messages_are_additive_to_protocol_v1() {
        let status = r#"{"get_setup_status":{}}"#;
        assert_eq!(
            serde_json::from_str::<Command>(status).unwrap(),
            Command::GetSetupStatus { refresh: false }
        );
        let init = r#"{"init_repository":{"path":"C:\\work\\site"}}"#;
        let command = serde_json::from_str::<Command>(init).unwrap();
        assert_eq!(serde_json::to_string(&command).unwrap(), init);
        // No implicit target: the path is required, and unknown fields are refused.
        assert!(serde_json::from_str::<Command>(r#"{"init_repository":{}}"#).is_err());
        let extra = r#"{"init_repository":{"path":"C:\\x","force":true}}"#;
        assert!(serde_json::from_str::<Command>(extra).is_err());

        let body = ResponseBody::SetupStatus(SetupStatus {
            git: ToolCheck {
                reason: SetupReason::Ready,
                path: Some("C:\\git.exe".to_owned()),
                version: Some("2.54.0".to_owned()),
            },
            opencode: ToolCheck {
                reason: SetupReason::NotInstalled,
                path: None,
                version: None,
            },
            opencode_login: SetupReason::Unknown,
        });
        let json = serde_json::to_string(&body).unwrap();
        assert!(json.contains(r#""reason":"not_installed""#), "{json}");
        assert!(json.contains(r#""opencode_login":"unknown""#), "{json}");
        assert_eq!(serde_json::from_str::<ResponseBody>(&json).unwrap(), body);
    }

    #[test]
    fn handshake_debug_does_not_expose_the_token() {
        let hello = ClientHello {
            protocol_version: 1,
            token: "secret-value".to_owned(),
        };
        let debug = format!("{hello:?}");
        assert!(!debug.contains("secret-value"));
        assert!(debug.contains("[redacted]"));
    }
}
