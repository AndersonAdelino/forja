mod daemon;

use daemon::{DaemonManager, DiagnosticsSnapshot};
use forja_core::{AppPaths, sanitize_log_message};
use tauri::State;
use tokio::sync::Mutex;

struct SharedDaemon(Mutex<DaemonManager>);

#[tauri::command]
async fn get_diagnostics(state: State<'_, SharedDaemon>) -> Result<DiagnosticsSnapshot, String> {
    let paths = AppPaths::discover().map_err(|error| {
        sanitize_log_message(&format!(
            "could not resolve the Forja data directory: {error}"
        ))
    })?;
    let mut manager = state.0.lock().await;
    manager.snapshot(&paths).await
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .manage(SharedDaemon(Mutex::new(DaemonManager::new())))
        .invoke_handler(tauri::generate_handler![get_diagnostics])
        .run(tauri::generate_context!())
        .expect("error while running Forja desktop");
}
