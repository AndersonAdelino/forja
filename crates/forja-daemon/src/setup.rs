//! First-run setup (FOR-47): is Git there, is OpenCode there, is OpenCode logged in, and
//! turning a plain folder into a repository on the human's request.
//!
//! The login check runs `opencode auth list` and reads only whether anything is listed: the
//! two totals OpenCode 1 prints ("N credentials", "N environment variables"), or the length of
//! the JSON list OpenCode 2 prints with `--format json`. It never opens OpenCode's credential
//! store, makes no model call, and never logs or keeps the output.

use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use forja_protocol::{SetupReason, SetupStatus, ToolCheck};

use crate::acp::resolve_opencode;
use crate::git::{self, GitError};

/// Long enough to cover a cold OpenCode start (2 to 4 s measured), short enough to stay a check.
const CHECK_TIMEOUT: Duration = Duration::from_secs(20);
const CACHE_FOR: Duration = Duration::from_secs(15);
const MAX_CHECK_OUTPUT: usize = 64 * 1024;
const MAX_VERSION_CHARS: usize = 64;

static CACHE: Mutex<Option<(Instant, SetupStatus)>> = Mutex::new(None);
/// One repository creation at a time: two clicks must not both pass the checks.
static INIT: Mutex<()> = Mutex::new(());

/// Waits for a repository being created right now.
pub(crate) fn finish_init() {
    drop(INIT.lock());
}

/// Blocking: call from `spawn_blocking`. Served from a short cache unless `refresh`.
pub(crate) fn status(refresh: bool) -> SetupStatus {
    if !refresh {
        let cache = CACHE.lock().unwrap_or_else(|poison| poison.into_inner());
        if let Some((at, status)) = cache.as_ref()
            && at.elapsed() < CACHE_FOR
        {
            return status.clone();
        }
    }
    let status = check();
    *CACHE.lock().unwrap_or_else(|poison| poison.into_inner()) =
        Some((Instant::now(), status.clone()));
    status
}

fn check() -> SetupStatus {
    // The three probes are independent; OpenCode's two take seconds each, so run them together.
    let opencode = resolve_opencode();
    std::thread::scope(|scope| {
        let git = scope.spawn(check_git);
        let (opencode, opencode_login) = match &opencode {
            Err(_) => (
                tool(SetupReason::NotInstalled, None, None),
                SetupReason::Unknown,
            ),
            Ok(exe) => {
                // The version decides how to ask about the login, so these two run in turn.
                let version = run_opencode(exe, &["--version"]);
                let v2 = version
                    .as_deref()
                    .ok()
                    .and_then(parse_version)
                    .is_some_and(|version| !version.starts_with("1."));
                // OpenCode 2 would otherwise start its shared background server and leave it
                // running (measured: 240 MB); `--standalone` keeps the check self-contained.
                // OpenCode 1 refuses that flag.
                let login = if v2 {
                    run_opencode(exe, &["auth", "list", "--standalone", "--format", "json"])
                } else {
                    run_opencode(exe, &["auth", "list"])
                };
                opencode_status(exe, version, login)
            }
        };
        SetupStatus {
            git: git
                .join()
                .unwrap_or_else(|_| tool(SetupReason::NotWorking, None, None)),
            opencode,
            opencode_login,
        }
    })
}

fn tool(reason: SetupReason, path: Option<&Path>, version: Option<String>) -> ToolCheck {
    ToolCheck {
        reason,
        path: path.map(|path| path.to_string_lossy().into_owned()),
        version,
    }
}

fn check_git() -> ToolCheck {
    let path = find_on_path("git.exe");
    match git::version() {
        Ok(out) => match parse_version(out.strip_prefix("git version ").unwrap_or(&out)) {
            Some(version) => tool(SetupReason::Ready, path.as_deref(), Some(version)),
            None => tool(SetupReason::NotWorking, path.as_deref(), None),
        },
        Err(GitError::NotInstalled) => tool(SetupReason::NotInstalled, None, None),
        Err(_) => tool(SetupReason::NotWorking, path.as_deref(), None),
    }
}

fn find_on_path(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

fn run_opencode(exe: &Path, args: &[&str]) -> Result<String, GitError> {
    let args: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
    git::exec(
        exe.as_os_str(),
        None,
        &args,
        CHECK_TIMEOUT,
        MAX_CHECK_OUTPUT,
        &[("NO_COLOR", OsStr::new("1"))],
    )
}

fn opencode_status(
    exe: &Path,
    version: Result<String, GitError>,
    login: Result<String, GitError>,
) -> (ToolCheck, SetupReason) {
    let Some(version) = version.ok().and_then(|out| parse_version(&out)) else {
        return (
            tool(SetupReason::NotWorking, Some(exe), None),
            SetupReason::Unknown,
        );
    };
    let login = match login.ok().and_then(|out| parse_auth_list(&out)) {
        Some(true) => SetupReason::Ready,
        Some(false) => SetupReason::NotLoggedIn,
        None => SetupReason::Unknown,
    };
    (tool(SetupReason::Ready, Some(exe), Some(version)), login)
}

/// The first line, when it looks like a version (digits, letters, `.`, `-`, `+`). OpenCode 2
/// prints `opencode v2.5.1`; that prefix is dropped.
fn parse_version(out: &str) -> Option<String> {
    let line = out.lines().next()?.trim();
    let line = line.strip_prefix("opencode v").unwrap_or(line);
    let plausible = !line.is_empty()
        && line.chars().count() <= MAX_VERSION_CHARS
        && line.starts_with(|c: char| c.is_ascii_digit())
        && line
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'));
    plausible.then(|| line.to_owned())
}

/// `Some(true)` when `opencode auth list` reports at least one stored credential or provider
/// environment variable, `Some(false)` when it reports none, `None` when the format is not
/// known (do not guess). OpenCode 1: reads only the totals, never provider lines. OpenCode 2
/// (`--format json`): a list with one entry per provider; only its length is used.
fn parse_auth_list(out: &str) -> Option<bool> {
    if let Ok(serde_json::Value::Array(providers)) = serde_json::from_str(out.trim()) {
        return Some(!providers.is_empty());
    }
    let mut credentials = None;
    let mut variables = 0_u64;
    for line in strip_ansi(out).lines() {
        let line = line.trim_start_matches(|c: char| !c.is_ascii_alphanumeric());
        let mut words = line.split_whitespace();
        let (Some(count), Some(what)) = (words.next(), words.next()) else {
            continue;
        };
        let Ok(count) = count.parse::<u64>() else {
            continue;
        };
        if what.starts_with("credential") {
            credentials = Some(count);
        } else if what == "environment" {
            variables = count;
        }
    }
    credentials.map(|credentials| credentials + variables > 0)
}

/// Drops terminal colour sequences (`ESC [ ... letter`).
fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Blocking. Checks the folder, then `git init` plus a first commit. Returns the canonical
/// path. Refusals are `InvalidInput` whose message starts with a stable code.
pub(crate) fn init_repository(path: &str) -> io::Result<String> {
    let invalid = |message: String| io::Error::new(io::ErrorKind::InvalidInput, message);
    if path.trim().is_empty() || path.contains('\0') || path.len() > 32 * 1024 {
        return Err(invalid(
            "invalid_path: path is empty or malformed".to_owned(),
        ));
    }
    let _one_at_a_time = INIT.lock().unwrap_or_else(|poison| poison.into_inner());
    let target = forja_core::paths::init_target(Path::new(path))
        .map_err(|refusal| invalid(refusal.to_string()))?;
    match git::init_repository(&target) {
        Ok(()) => {}
        Err(GitError::NotInstalled) => {
            return Err(invalid(
                "git_not_installed: Git is not installed".to_owned(),
            ));
        }
        Err(GitError::Refused(_)) => {
            return Err(invalid(
                "already_repository: the folder is already a Git repository".to_owned(),
            ));
        }
        Err(GitError::Timeout) => {
            return Err(invalid(
                "git_timed_out: adding the files took too long; the folder was left as it was"
                    .to_owned(),
            ));
        }
        Err(error) => return Err(io::Error::other(error.to_string())),
    }
    // The cached status does not depend on folders; nothing to invalidate.
    target
        .to_str()
        .map(str::to_owned)
        .ok_or_else(|| invalid("invalid_path: path is not valid UTF-8".to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `opencode auth list` of opencode 1.19.6, logged in, colours on. Provider names and
    /// variable names only; the real output holds no secret either.
    const LOGGED_IN: &str = "\u{1b}[90m\u{250c}\u{1b}[39m  Credentials \u{1b}[90m~\\.local\\share\\opencode\\auth.json\n\u{1b}[90m\u{2502}\u{1b}[39m\n\u{1b}[34m\u{25cf}\u{1b}[39m  OpenCode Go \u{1b}[90mapi\n\u{1b}[90m\u{2502}\u{1b}[39m\n\u{1b}[90m\u{2514}\u{1b}[39m  1 credentials\n\n\u{1b}[90m\u{250c}\u{1b}[39m  Environment\n\u{1b}[90m\u{2502}\u{1b}[39m\n\u{1b}[34m\u{25cf}\u{1b}[39m  OpenRouter \u{1b}[90mOPENROUTER_API_KEY\n\u{1b}[90m\u{2502}\u{1b}[39m\n\u{1b}[90m\u{2514}\u{1b}[39m  1 environment variables\n";
    /// Same version with an empty data folder and `NO_COLOR=1`.
    const LOGGED_OUT: &str = "\u{250c}  Credentials \u{1b}[90m~\\x\\opencode\\auth.json\n\u{2502}\n\u{2514}  0 credentials\n\n";
    /// `opencode auth list --standalone --format json` of opencode 2.5.1, empty data folder,
    /// one provider variable set (its name is listed, never its value).
    const V2_ENV_ONLY: &str = "[\r\n  {\r\n    \"id\": \"nvidia\",\r\n    \"name\": \"Nvidia\",\r\n    \"connections\": [\r\n      {\r\n        \"type\": \"env\",\r\n        \"name\": \"NVIDIA_API_KEY\"\r\n      }\r\n    ]\r\n  }\r\n]\r\n";
    /// The same, nothing configured.
    const V2_LOGGED_OUT: &str = "[]\r\n";

    #[test]
    fn auth_list_totals_decide_the_login() {
        assert_eq!(parse_auth_list(LOGGED_IN), Some(true));
        assert_eq!(parse_auth_list(LOGGED_OUT), Some(false));
        // Only provider variables, no stored credential: still configured.
        let env_only = "\u{2514}  0 credentials\n\u{2514}  2 environment variables\n";
        assert_eq!(parse_auth_list(env_only), Some(true));
        assert_eq!(parse_auth_list("\u{2514}  1 credential\n"), Some(true));
        assert_eq!(parse_auth_list(V2_ENV_ONLY), Some(true));
        assert_eq!(parse_auth_list(V2_LOGGED_OUT), Some(false));
        // Unknown formats are not guessed.
        for odd in [
            "",
            "error: something",
            "Credentials\n",
            "\u{2514}  x credentials\n",
            // OpenCode 2's text format (without `--format json`) has no totals.
            "No authenticated integrations\r\n",
            "Nvidia   NVIDIA_API_KEY   environment\r\n",
            "{}",
        ] {
            assert_eq!(parse_auth_list(odd), None, "{odd:?}");
        }
    }

    #[test]
    fn versions_must_look_like_versions() {
        assert_eq!(parse_version("1.19.6\n").as_deref(), Some("1.19.6"));
        assert_eq!(
            parse_version("opencode v2.5.1\r\n").as_deref(),
            Some("2.5.1")
        );
        assert_eq!(
            parse_version("2.54.0.windows.1").as_deref(),
            Some("2.54.0.windows.1")
        );
        for odd in [
            "",
            "\n",
            "error: no",
            "v1.0",
            "1.0 extra",
            "opencode v",
            &"1".repeat(65),
        ] {
            assert_eq!(parse_version(odd), None, "{odd:?}");
        }
    }

    #[test]
    fn opencode_results_map_to_reasons() {
        let exe = Path::new(r"C:\bin\opencode.exe");
        let ok = |s: &str| Ok(s.to_owned());
        let (tool, login) = opencode_status(exe, ok("1.19.6\n"), ok(LOGGED_OUT));
        assert_eq!(tool.reason, SetupReason::Ready);
        assert_eq!(tool.path.as_deref(), Some(r"C:\bin\opencode.exe"));
        assert_eq!(login, SetupReason::NotLoggedIn);
        let (_, login) = opencode_status(exe, ok("1.19.6"), ok(LOGGED_IN));
        assert_eq!(login, SetupReason::Ready);
        let (tool, login) = opencode_status(exe, ok("opencode v2.5.1\r\n"), ok(V2_LOGGED_OUT));
        assert_eq!(
            (tool.version.as_deref(), login),
            (Some("2.5.1"), SetupReason::NotLoggedIn)
        );
        let (_, login) = opencode_status(exe, ok("1.19.6"), Err(GitError::Timeout));
        assert_eq!(login, SetupReason::Unknown);
        let (tool, login) = opencode_status(exe, Err(GitError::Timeout), ok(LOGGED_IN));
        assert_eq!(
            (tool.reason, tool.version, login),
            (SetupReason::NotWorking, None, SetupReason::Unknown)
        );
    }

    #[test]
    fn init_validates_before_touching_anything() {
        for bad in ["", "   ", "a\0b", "relative\\dir", r"C:\"] {
            let error = init_repository(bad).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{bad:?}");
        }
        let error = init_repository(r"C:\").unwrap_err();
        assert!(error.to_string().starts_with("drive_root: "), "{error}");
        let error = init_repository(&"x".repeat(40_000)).unwrap_err();
        assert!(error.to_string().starts_with("invalid_path: "), "{error}");
    }

    #[test]
    fn git_is_found_on_this_machine() {
        let git = check_git();
        assert_eq!(git.reason, SetupReason::Ready, "{git:?}");
        assert!(git.version.is_some());
    }

    /// Real opencode, no model call: `opencode --version` and `opencode auth list`. Run:
    /// `cargo test -p forja-daemon real_opencode_setup -- --ignored --nocapture`
    #[test]
    #[ignore = "needs opencode installed"]
    fn real_opencode_setup_status() {
        let started = Instant::now();
        let status = status(true);
        // Prints reasons and versions only.
        println!(
            "git={:?} {:?} opencode={:?} {:?} login={:?} in {:?}",
            status.git.reason,
            status.git.version,
            status.opencode.reason,
            status.opencode.version,
            status.opencode_login,
            started.elapsed()
        );
        assert_eq!(status.opencode.reason, SetupReason::Ready);
        assert_ne!(status.opencode_login, SetupReason::Unknown);
        let cached = Instant::now();
        assert_eq!(super::status(false), status);
        assert!(cached.elapsed() < Duration::from_millis(50));
    }
}
