mod daemon;

use daemon::{DaemonManager, DiagnosticsSnapshot};
use forja_core::{
    AppPaths, CheckSpec, Employee, Event, Evidence, MemoryNote, Project, ResultDiff, Run, Scenario,
    WorkItem, sanitize_log_message,
};
use forja_protocol::{Command, PendingPermission, ResponseBody, SetupStatus};
use tauri::State;
use tokio::sync::Mutex;

struct SharedDaemon(Mutex<DaemonManager>);

const RUN_LIST_LIMIT: u32 = 10;
const OUTPUT_PAGE: u32 = 100;
const PROJECT_LIST_LIMIT: u32 = 100;
const EMPLOYEE_LIST_LIMIT: u32 = 100;
const WORK_ITEM_LIST_LIMIT: u32 = 50;
const CLEANABLE_LIST_LIMIT: u32 = 50;

fn data_paths() -> Result<AppPaths, String> {
    AppPaths::discover().map_err(|error| {
        sanitize_log_message(&format!(
            "could not resolve the Forja data directory: {error}"
        ))
    })
}

async fn request(state: State<'_, SharedDaemon>, command: Command) -> Result<ResponseBody, String> {
    let paths = data_paths()?;
    state.0.lock().await.request(&paths, command).await
}

/// For commands that can take seconds to minutes (setup checks, `InitRepository`): a
/// connection of their own, so they never hold the shared one, and its lock, that every other
/// command and the UI's polling wait for. The daemon serves connections concurrently.
async fn request_alone(command: Command) -> Result<ResponseBody, String> {
    daemon::request_once(&data_paths()?, command).await
}

#[tauri::command]
async fn get_diagnostics(state: State<'_, SharedDaemon>) -> Result<DiagnosticsSnapshot, String> {
    let paths = data_paths()?;
    let mut manager = state.0.lock().await;
    manager.snapshot(&paths).await
}

#[tauri::command]
async fn list_runs(state: State<'_, SharedDaemon>) -> Result<Vec<Run>, String> {
    let command = Command::ListRuns {
        limit: RUN_LIST_LIMIT,
    };
    match request(state, command).await? {
        ResponseBody::Runs { runs } => Ok(runs),
        _ => Err(INVALID_RESPONSE.to_owned()),
    }
}

#[tauri::command]
async fn run_output(
    state: State<'_, SharedDaemon>,
    id: u64,
    after: u64,
) -> Result<Vec<Event>, String> {
    let command = Command::RunOutput {
        id,
        after,
        limit: OUTPUT_PAGE,
    };
    match request(state, command).await? {
        ResponseBody::Replay { events } => Ok(events),
        _ => Err(INVALID_RESPONSE.to_owned()),
    }
}

#[tauri::command]
async fn start_run(
    state: State<'_, SharedDaemon>,
    scenario: Option<Scenario>,
    project_id: Option<u64>,
    prompt: Option<String>,
    runtime: Option<String>,
    permission_mode: Option<String>,
) -> Result<Run, String> {
    expect_run(
        request(
            state,
            Command::StartRun {
                scenario,
                project_id,
                prompt,
                runtime,
                permission_mode,
            },
        )
        .await?,
    )
}

/// The model the opencode runtime uses (read-only in the UI). Same rule as the daemon: the
/// daemon inherits this process's environment.
#[tauri::command]
fn opencode_model() -> String {
    std::env::var("FORJA_OPENCODE_MODEL")
        .ok()
        .filter(|model| !model.trim().is_empty())
        .unwrap_or_else(|| "opencode-go/deepseek-v4.1-flash".to_owned())
}

#[tauri::command]
async fn add_project(state: State<'_, SharedDaemon>, path: String) -> Result<Project, String> {
    expect_project(request(state, Command::AddProject { path, name: None }).await?)
}

#[tauri::command]
async fn list_projects(state: State<'_, SharedDaemon>) -> Result<Vec<Project>, String> {
    let command = Command::ListProjects {
        limit: PROJECT_LIST_LIMIT,
    };
    match request(state, command).await? {
        ResponseBody::Projects { projects } => Ok(projects),
        _ => Err(INVALID_RESPONSE.to_owned()),
    }
}

/// Removes only the registration; the daemon never deletes files of the repository.
#[tauri::command]
async fn remove_project(state: State<'_, SharedDaemon>, id: u64) -> Result<Project, String> {
    expect_project(request(state, Command::RemoveProject { id }).await?)
}

/// Git, OpenCode and the OpenCode login, each with a reason code. `refresh` skips the daemon's
/// short cache (use it after the user installed something or logged in).
#[tauri::command]
async fn get_setup_status(refresh: bool) -> Result<SetupStatus, String> {
    match request_alone(Command::GetSetupStatus { refresh }).await? {
        ResponseBody::SetupStatus(status) => Ok(status),
        _ => Err(INVALID_RESPONSE.to_owned()),
    }
}

/// Opens the official OpenCode login (`opencode auth login`) in a new console window for the
/// user to complete. The program is the one the daemon resolved; the arguments are fixed.
#[tauri::command]
async fn open_opencode_login() -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;

    let status = match request_alone(Command::GetSetupStatus { refresh: false }).await? {
        ResponseBody::SetupStatus(status) => status,
        _ => return Err(INVALID_RESPONSE.to_owned()),
    };
    let exe = status
        .opencode
        .path
        .map(std::path::PathBuf::from)
        .filter(|exe| is_opencode_exe(exe))
        .ok_or_else(|| "not_installed: OpenCode was not found".to_owned())?;
    // Dropping the child does not end it: the window lives until the user finishes.
    std::process::Command::new(exe)
        .args(["auth", "login"])
        .creation_flags(CREATE_NEW_CONSOLE)
        .spawn()
        .map(drop)
        .map_err(|error| sanitize_log_message(&format!("could not open the login: {error}")))
}

fn is_opencode_exe(exe: &std::path::Path) -> bool {
    exe.is_absolute()
        && exe.is_file()
        && exe
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("opencode.exe"))
}

/// Official download pages. Keep in sync with `DOWNLOAD_PAGES` in src/setup.ts.
const DOWNLOAD_PAGES: [(&str, &str); 2] = [
    ("git", "https://git-scm.com/downloads/win"),
    ("opencode", "https://opencode.ai/terminal"),
];

/// Opens the official download page of `tool` ("git" or "opencode") in the default browser.
/// Only these fixed addresses can be opened.
#[tauri::command]
fn open_download_page(tool: String) -> Result<(), String> {
    let url = DOWNLOAD_PAGES
        .iter()
        .find(|(name, _)| *name == tool)
        .map(|(_, url)| *url)
        .ok_or_else(|| "unknown tool".to_owned())?;
    let windows = std::env::var_os("SystemRoot").ok_or("SystemRoot is not set")?;
    // explorer.exe hands a URL to the default browser; no shell is involved.
    std::process::Command::new(std::path::Path::new(&windows).join("explorer.exe"))
        .arg(url)
        .spawn()
        .map(drop)
        .map_err(|error| sanitize_log_message(&format!("could not open the page: {error}")))
}

/// Native folder picker. `None` when the user closes it without choosing.
#[tauri::command]
async fn pick_project_folder(
    window: tauri::WebviewWindow,
    title: String,
) -> Result<Option<String>, String> {
    use tauri_plugin_dialog::DialogExt;

    let (sender, receiver) = tokio::sync::oneshot::channel();
    window
        .dialog()
        .file()
        .set_parent(&window)
        .set_title(title)
        .pick_folder(move |folder| {
            let _ = sender.send(folder);
        });
    let folder = receiver
        .await
        .map_err(|_| "the folder picker closed".to_owned())?;
    folder
        .map(|folder| {
            folder
                .into_path()
                .map(|path| path.to_string_lossy().into_owned())
                .map_err(|_| "the chosen folder is not a local path".to_owned())
        })
        .transpose()
}

/// Makes `path` a Git repository with one commit of its files (human action only). Refusals
/// start with a code: `invalid_path`, `drive_root`, `user_profile`, `system_folder`,
/// `already_repository`, `inside_repository`, `git_not_installed`, `git_timed_out`.
/// Resolves to the canonical path; then call `add_project`.
#[tauri::command]
async fn init_repository(path: String) -> Result<String, String> {
    match request_alone(Command::InitRepository { path }).await? {
        ResponseBody::RepositoryInitialized { path } => Ok(path),
        _ => Err(INVALID_RESPONSE.to_owned()),
    }
}

fn expect_project(body: ResponseBody) -> Result<Project, String> {
    match body {
        ResponseBody::Project(project) => Ok(project),
        _ => Err(INVALID_RESPONSE.to_owned()),
    }
}

#[tauri::command]
async fn hire_employee(
    state: State<'_, SharedDaemon>,
    project_id: u64,
    name: String,
    role_id: String,
    role_version: u32,
) -> Result<Employee, String> {
    let command = Command::HireEmployee {
        project_id,
        name,
        role_id,
        role_version,
    };
    expect_employee(request(state, command).await?)
}

#[tauri::command]
async fn list_employees(
    state: State<'_, SharedDaemon>,
    project_id: u64,
) -> Result<Vec<Employee>, String> {
    let command = Command::ListEmployees {
        project_id,
        limit: EMPLOYEE_LIST_LIMIT,
    };
    match request(state, command).await? {
        ResponseBody::Employees { employees } => Ok(employees),
        _ => Err(INVALID_RESPONSE.to_owned()),
    }
}

#[tauri::command]
async fn remove_employee(state: State<'_, SharedDaemon>, id: u64) -> Result<Employee, String> {
    expect_employee(request(state, Command::RemoveEmployee { id }).await?)
}

fn expect_employee(body: ResponseBody) -> Result<Employee, String> {
    match body {
        ResponseBody::Employee(employee) => Ok(employee),
        _ => Err(INVALID_RESPONSE.to_owned()),
    }
}

#[tauri::command]
async fn create_work_item(
    state: State<'_, SharedDaemon>,
    employee_id: u64,
    title: String,
    description: String,
) -> Result<WorkItem, String> {
    let command = Command::CreateWorkItem {
        employee_id,
        title,
        description,
    };
    expect_work_item(request(state, command).await?)
}

/// One work item with its description (`list_work_items` leaves it out).
#[tauri::command]
async fn get_work_item(state: State<'_, SharedDaemon>, id: u64) -> Result<WorkItem, String> {
    expect_work_item(request(state, Command::GetWorkItem { id }).await?)
}

#[tauri::command]
async fn list_work_items(
    state: State<'_, SharedDaemon>,
    project_id: u64,
    employee_id: Option<u64>,
) -> Result<Vec<WorkItem>, String> {
    let command = Command::ListWorkItems {
        project_id,
        employee_id,
        limit: WORK_ITEM_LIST_LIMIT,
    };
    match request(state, command).await? {
        ResponseBody::WorkItems { work_items } => Ok(work_items),
        _ => Err(INVALID_RESPONSE.to_owned()),
    }
}

#[tauri::command]
async fn start_work_item(
    state: State<'_, SharedDaemon>,
    id: u64,
    permission_mode: Option<String>,
) -> Result<Run, String> {
    let command = Command::StartWorkItem {
        id,
        permission_mode,
    };
    expect_run(request(state, command).await?)
}

#[tauri::command]
async fn accept_work_item(state: State<'_, SharedDaemon>, id: u64) -> Result<WorkItem, String> {
    expect_work_item(request(state, Command::AcceptWorkItem { id }).await?)
}

#[tauri::command]
async fn reject_work_item(state: State<'_, SharedDaemon>, id: u64) -> Result<WorkItem, String> {
    expect_work_item(request(state, Command::RejectWorkItem { id }).await?)
}

/// The daemon refuses while the item runs; runs and result branches stay.
#[tauri::command]
async fn delete_work_item(state: State<'_, SharedDaemon>, id: u64) -> Result<WorkItem, String> {
    expect_work_item(request(state, Command::DeleteWorkItem { id }).await?)
}

fn expect_work_item(body: ResponseBody) -> Result<WorkItem, String> {
    match body {
        ResponseBody::WorkItem(item) => Ok(item),
        _ => Err(INVALID_RESPONSE.to_owned()),
    }
}

#[tauri::command]
async fn add_memory_note(
    state: State<'_, SharedDaemon>,
    employee_id: u64,
    content: String,
) -> Result<MemoryNote, String> {
    let command = Command::AddMemoryNote {
        employee_id,
        content,
    };
    expect_note(request(state, command).await?)
}

#[tauri::command]
async fn edit_memory_note(
    state: State<'_, SharedDaemon>,
    id: u64,
    content: String,
) -> Result<MemoryNote, String> {
    expect_note(request(state, Command::EditMemoryNote { id, content }).await?)
}

#[tauri::command]
async fn delete_memory_note(state: State<'_, SharedDaemon>, id: u64) -> Result<MemoryNote, String> {
    expect_note(request(state, Command::DeleteMemoryNote { id }).await?)
}

#[tauri::command]
async fn list_memory_notes(
    state: State<'_, SharedDaemon>,
    employee_id: u64,
) -> Result<Vec<MemoryNote>, String> {
    match request(state, Command::ListMemoryNotes { employee_id }).await? {
        ResponseBody::MemoryNotes { notes } => Ok(notes),
        _ => Err(INVALID_RESPONSE.to_owned()),
    }
}

fn expect_note(body: ResponseBody) -> Result<MemoryNote, String> {
    match body {
        ResponseBody::MemoryNote(note) => Ok(note),
        _ => Err(INVALID_RESPONSE.to_owned()),
    }
}

/// Permission requests of an active run that wait for the human .
#[tauri::command]
async fn list_pending_permissions(
    state: State<'_, SharedDaemon>,
    run_id: u64,
) -> Result<Vec<PendingPermission>, String> {
    match request(state, Command::ListPendingPermissions { run_id }).await? {
        ResponseBody::Permissions { permissions, .. } => Ok(permissions),
        _ => Err(INVALID_RESPONSE.to_owned()),
    }
}

/// `allow: false` denies. `once: true` allows or denies just this action.
#[tauri::command]
async fn answer_permission(
    state: State<'_, SharedDaemon>,
    run_id: u64,
    request_id: String,
    allow: bool,
    once: bool,
) -> Result<(), String> {
    let command = Command::AnswerPermission {
        run_id,
        request_id,
        allow,
        once,
    };
    match request(state, command).await? {
        ResponseBody::PermissionAnswered => Ok(()),
        _ => Err(INVALID_RESPONSE.to_owned()),
    }
}

#[tauri::command]
async fn cancel_run(state: State<'_, SharedDaemon>, id: u64) -> Result<Run, String> {
    expect_run(request(state, Command::CancelRun { id }).await?)
}

/// One run with its list of changed files (`list_runs` leaves it out).
#[tauri::command]
async fn get_run(state: State<'_, SharedDaemon>, id: u64) -> Result<Run, String> {
    expect_run(request(state, Command::GetRun { id }).await?)
}

/// Deletes only the branch the run kept; the daemon enforces that.
#[tauri::command]
async fn discard_result(state: State<'_, SharedDaemon>, id: u64) -> Result<Run, String> {
    expect_run(request(state, Command::DiscardResult { id }).await?)
}

/// Kept results of reviewed (accepted or rejected) or task-less runs, oldest first.
#[tauri::command]
async fn list_cleanable_results(state: State<'_, SharedDaemon>) -> Result<Vec<Run>, String> {
    let command = Command::ListCleanableResults {
        limit: CLEANABLE_LIST_LIMIT,
    };
    match request(state, command).await? {
        ResponseBody::Runs { runs } => Ok(runs),
        _ => Err(INVALID_RESPONSE.to_owned()),
    }
}

/// Deletes the kept branches of these runs; the daemon refuses unreviewed results.
#[tauri::command]
async fn clean_results(state: State<'_, SharedDaemon>, ids: Vec<u64>) -> Result<Vec<Run>, String> {
    match request(state, Command::CleanResults { ids }).await? {
        ResponseBody::Runs { runs } => Ok(runs),
        _ => Err(INVALID_RESPONSE.to_owned()),
    }
}

/// The checks Forja runs on every kept result of this project's tasks (FOR-43).
#[tauri::command]
async fn get_project_checks(
    state: State<'_, SharedDaemon>,
    project_id: u64,
) -> Result<Vec<CheckSpec>, String> {
    expect_checks(request(state, Command::GetProjectChecks { project_id }).await?)
}

/// Replaces the project's checks; only the human calls this. An empty list turns them off.
#[tauri::command]
async fn set_project_checks(
    state: State<'_, SharedDaemon>,
    project_id: u64,
    checks: Vec<CheckSpec>,
) -> Result<Vec<CheckSpec>, String> {
    expect_checks(request(state, Command::SetProjectChecks { project_id, checks }).await?)
}

/// Suggestions from files in the repository. Nothing is stored or run until the human confirms
/// them with `set_project_checks`.
#[tauri::command]
async fn detect_project_checks(
    state: State<'_, SharedDaemon>,
    project_id: u64,
) -> Result<Vec<CheckSpec>, String> {
    match request(state, Command::DetectProjectChecks { project_id }).await? {
        ResponseBody::SuggestedChecks { checks, .. } => Ok(checks),
        _ => Err(INVALID_RESPONSE.to_owned()),
    }
}

fn expect_checks(body: ResponseBody) -> Result<Vec<CheckSpec>, String> {
    match body {
        ResponseBody::ProjectChecks { checks, .. } => Ok(checks),
        _ => Err(INVALID_RESPONSE.to_owned()),
    }
}

/// What Forja checked on a task run's kept result.
#[tauri::command]
async fn get_evidence(state: State<'_, SharedDaemon>, run_id: u64) -> Result<Evidence, String> {
    match request(state, Command::GetEvidence { run_id }).await? {
        ResponseBody::Evidence(evidence) => Ok(evidence),
        _ => Err(INVALID_RESPONSE.to_owned()),
    }
}

/// Per-file changes and a bounded unified diff of a kept result against its base commit.
#[tauri::command]
async fn get_result_diff(
    state: State<'_, SharedDaemon>,
    run_id: u64,
) -> Result<ResultDiff, String> {
    match request(state, Command::GetResultDiff { run_id }).await? {
        ResponseBody::ResultDiff(diff) => Ok(diff),
        _ => Err(INVALID_RESPONSE.to_owned()),
    }
}

fn expect_run(body: ResponseBody) -> Result<Run, String> {
    match body {
        ResponseBody::Run(run) => Ok(run),
        _ => Err(INVALID_RESPONSE.to_owned()),
    }
}

const INVALID_RESPONSE: &str = "daemon returned an unexpected response";

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(SharedDaemon(Mutex::new(DaemonManager::new())))
        .invoke_handler(tauri::generate_handler![
            get_setup_status,
            open_opencode_login,
            open_download_page,
            pick_project_folder,
            init_repository,
            get_diagnostics,
            list_runs,
            run_output,
            start_run,
            opencode_model,
            cancel_run,
            get_run,
            discard_result,
            list_cleanable_results,
            clean_results,
            list_pending_permissions,
            answer_permission,
            add_project,
            list_projects,
            remove_project,
            hire_employee,
            list_employees,
            remove_employee,
            create_work_item,
            get_work_item,
            list_work_items,
            start_work_item,
            accept_work_item,
            reject_work_item,
            delete_work_item,
            add_memory_note,
            edit_memory_note,
            delete_memory_note,
            list_memory_notes,
            get_project_checks,
            set_project_checks,
            detect_project_checks,
            get_evidence,
            get_result_diff
        ])
        .run(tauri::generate_context!())
        .expect("error while running Forja desktop");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_fixed_download_pages_open_and_only_opencode_runs_the_login() {
        for tool in ["", "Git", "https://evil.example", "git ", "../git"] {
            assert_eq!(
                open_download_page(tool.to_owned()),
                Err("unknown tool".to_owned())
            );
        }
        assert!(
            DOWNLOAD_PAGES
                .iter()
                .all(|(_, url)| url.starts_with("https://"))
        );
        let windows = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap());
        assert!(!is_opencode_exe(&windows.join("explorer.exe")));
        assert!(!is_opencode_exe(std::path::Path::new("opencode.exe")));
        assert!(!is_opencode_exe(&windows.join("opencode.exe")));
    }

    #[test]
    fn project_responses_are_checked() {
        let project = Project {
            id: 1,
            name: "repo".to_owned(),
            path: "C:\\repo".to_owned(),
            created_at: 1,
        };
        assert_eq!(
            expect_project(ResponseBody::Project(project.clone())),
            Ok(project)
        );
        assert_eq!(
            expect_project(ResponseBody::ShutdownAccepted),
            Err(INVALID_RESPONSE.to_owned())
        );
    }
}
