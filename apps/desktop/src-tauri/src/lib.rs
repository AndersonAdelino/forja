use serde::Serialize;

#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct Bootstrap {
    version: &'static str,
}

#[tauri::command]
fn get_bootstrap() -> Bootstrap {
    Bootstrap {
        version: env!("CARGO_PKG_VERSION"),
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![get_bootstrap])
        .run(tauri::generate_context!())
        .expect("error while running Forja desktop");
}

#[cfg(test)]
mod tests {
    use super::get_bootstrap;

    #[test]
    fn bootstrap_reports_the_genesis_version() {
        assert_eq!(get_bootstrap().version, "0.0.1");
    }
}
