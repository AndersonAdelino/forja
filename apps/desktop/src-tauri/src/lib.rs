mod daemon;

use daemon::{DaemonManager, DiagnosticsSnapshot};
use forja_core::{AppPaths, Event, Run, Scenario, sanitize_log_message};
use forja_protocol::{Command, ResponseBody};
use tauri::State;
use tokio::sync::Mutex;

struct SharedDaemon(Mutex<DaemonManager>);

const RUN_LIST_LIMIT: u32 = 10;
const OUTPUT_PAGE: u32 = 100;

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
async fn start_run(state: State<'_, SharedDaemon>, scenario: Scenario) -> Result<Run, String> {
    expect_run(
        request(
            state,
            Command::StartRun {
                scenario,
                project_id: None,
            },
        )
        .await?,
    )
}

#[tauri::command]
async fn cancel_run(state: State<'_, SharedDaemon>, id: u64) -> Result<Run, String> {
    expect_run(request(state, Command::CancelRun { id }).await?)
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
        .manage(SharedDaemon(Mutex::new(DaemonManager::new())))
        .invoke_handler(tauri::generate_handler![
            get_diagnostics,
            list_runs,
            run_output,
            start_run,
            cancel_run
        ])
        .run(tauri::generate_context!())
        .expect("error while running Forja desktop");
}
