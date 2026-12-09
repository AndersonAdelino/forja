//! Minimal, safe wrapper around the system `git` CLI.
//!
//! No shell is involved: every call is a fixed argument vector, and user-controlled values
//! (branch names, paths) are separate argv items that are validated first. The child runs
//! with a scrubbed environment, no stdin, capped captured output, and a hard timeout.
// Used by FOR-21 (worktree per run); nothing in the daemon calls it yet.
#![allow(dead_code)]

use std::ffi::OsStr;
use std::fmt;
use std::io::{self, Read};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_OUTPUT_BYTES: usize = 1024 * 1024;
const MAX_STDERR_CHARS: usize = 2048;
const MAX_REF_LEN: usize = 200;

#[derive(Debug)]
pub(crate) enum GitError {
    NotInstalled,
    Timeout,
    Failed { code: Option<i32>, stderr: String },
    InvalidArgument(&'static str),
    OutputTooLarge,
    Io(io::Error),
}

impl fmt::Display for GitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotInstalled => write!(f, "git is not installed or not on PATH"),
            Self::Timeout => write!(f, "git timed out"),
            Self::Failed { code, stderr } => write!(f, "git failed (code {code:?}): {stderr}"),
            Self::InvalidArgument(why) => write!(f, "invalid git argument: {why}"),
            Self::OutputTooLarge => write!(f, "git output exceeded the capture limit"),
            Self::Io(error) => write!(f, "git i/o error: {error}"),
        }
    }
}

impl std::error::Error for GitError {}

impl From<io::Error> for GitError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Worktree {
    pub path: PathBuf,
    pub head: Option<String>,
    /// Short branch name; `None` when detached or bare.
    pub branch: Option<String>,
}

/// Conservative ref name check: `[A-Za-z0-9._/-]`, no leading `-` or `/`, no `..`, `//`,
/// trailing `/` or `.`, no `.lock` suffix.
pub(crate) fn validate_ref(name: &str) -> Result<(), GitError> {
    let bad = name.is_empty()
        || name.len() > MAX_REF_LEN
        || name.starts_with(['-', '/'])
        || name.ends_with(['/', '.'])
        || name.ends_with(".lock")
        || name.contains("..")
        || name.contains("//")
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'/' | b'-'));
    if bad {
        Err(GitError::InvalidArgument("ref name"))
    } else {
        Ok(())
    }
}

fn validate_path(path: &Path) -> Result<(), GitError> {
    let text = path.to_string_lossy();
    if text.is_empty() || text.chars().any(char::is_control) {
        return Err(GitError::InvalidArgument("path"));
    }
    Ok(())
}

fn read_capped(mut pipe: impl Read + Send + 'static, cap: usize) -> JoinHandle<(Vec<u8>, bool)> {
    thread::spawn(move || {
        let (mut data, mut truncated) = (Vec::new(), false);
        let mut chunk = [0_u8; 8192];
        // Keep draining past the cap so git never blocks on a full pipe.
        while let Ok(n) = pipe.read(&mut chunk) {
            if n == 0 {
                break;
            }
            let room = cap.saturating_sub(data.len());
            truncated |= n > room;
            data.extend_from_slice(&chunk[..n.min(room)]);
        }
        (data, truncated)
    })
}

fn exec(
    program: &OsStr,
    dir: Option<&Path>,
    args: &[&OsStr],
    timeout: Duration,
    cap: usize,
) -> Result<String, GitError> {
    let mut command = Command::new(program);
    command.args(args);
    if let Some(dir) = dir {
        command.current_dir(dir);
    }
    for (key, _) in std::env::vars_os() {
        if key
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("GIT_")
        {
            command.env_remove(key);
        }
    }
    command
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW);
    let mut child = command.spawn().map_err(|error| match error.kind() {
        io::ErrorKind::NotFound => GitError::NotInstalled,
        _ => GitError::Io(error),
    })?;
    let stdout = read_capped(child.stdout.take().expect("piped"), cap);
    let stderr = read_capped(child.stderr.take().expect("piped"), cap);
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if start.elapsed() >= timeout {
            // Readers are detached: a grandchild may keep the pipes open a while longer.
            let _ = child.kill();
            let _ = child.wait();
            return Err(GitError::Timeout);
        }
        thread::sleep(Duration::from_millis(5));
    };
    let (out, out_truncated) = stdout.join().unwrap_or_default();
    let (err, _) = stderr.join().unwrap_or_default();
    if !status.success() {
        let text = String::from_utf8_lossy(&err);
        return Err(GitError::Failed {
            code: status.code(),
            stderr: text.trim().chars().take(MAX_STDERR_CHARS).collect(),
        });
    }
    if out_truncated {
        return Err(GitError::OutputTooLarge);
    }
    Ok(String::from_utf8_lossy(&out).into_owned())
}

fn git(dir: Option<&Path>, args: &[&OsStr]) -> Result<String, GitError> {
    exec(
        OsStr::new("git"),
        dir,
        args,
        DEFAULT_TIMEOUT,
        MAX_OUTPUT_BYTES,
    )
}

fn run(dir: &Path, args: &[&str]) -> Result<String, GitError> {
    let args: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
    git(Some(dir), &args)
}

pub(crate) fn version() -> Result<String, GitError> {
    Ok(git(None, &[OsStr::new("--version")])?.trim().to_owned())
}

/// True when `path` is inside a git work tree. A missing git is still an error.
pub(crate) fn is_repository(path: &Path) -> Result<bool, GitError> {
    validate_path(path)?;
    if !path.is_dir() {
        return Ok(false);
    }
    match run(path, &["rev-parse", "--is-inside-work-tree"]) {
        Ok(out) => Ok(out.trim() == "true"),
        Err(GitError::Failed { .. }) => Ok(false),
        Err(error) => Err(error),
    }
}

/// Current branch, or `None` when HEAD is detached.
pub(crate) fn current_branch(repo: &Path) -> Result<Option<String>, GitError> {
    validate_path(repo)?;
    let out = run(repo, &["branch", "--show-current"])?;
    let name = out.trim();
    Ok((!name.is_empty()).then(|| name.to_owned()))
}

pub(crate) fn head_commit(repo: &Path) -> Result<String, GitError> {
    validate_path(repo)?;
    Ok(run(repo, &["rev-parse", "HEAD"])?.trim().to_owned())
}

pub(crate) fn worktree_add(
    repo: &Path,
    worktree_path: &Path,
    new_branch: &str,
    start_point: &str,
) -> Result<(), GitError> {
    validate_path(repo)?;
    validate_path(worktree_path)?;
    validate_ref(new_branch)?;
    validate_ref(start_point)?;
    git(
        Some(repo),
        &[
            OsStr::new("worktree"),
            OsStr::new("add"),
            OsStr::new("-b"),
            OsStr::new(new_branch),
            OsStr::new("--"),
            worktree_path.as_os_str(),
            OsStr::new(start_point),
        ],
    )
    .map(drop)
}

/// Force-removes a worktree. Succeeds when it is already gone.
pub(crate) fn worktree_remove(repo: &Path, worktree_path: &Path) -> Result<(), GitError> {
    validate_path(repo)?;
    validate_path(worktree_path)?;
    let result = git(
        Some(repo),
        &[
            OsStr::new("worktree"),
            OsStr::new("remove"),
            OsStr::new("--force"),
            OsStr::new("--"),
            worktree_path.as_os_str(),
        ],
    );
    match result {
        Err(GitError::Failed { ref stderr, .. })
            if stderr.contains("is not a working tree") || stderr.contains("No such file") =>
        {
            worktree_prune(repo)
        }
        other => other.map(drop),
    }
}

pub(crate) fn worktree_prune(repo: &Path) -> Result<(), GitError> {
    validate_path(repo)?;
    run(repo, &["worktree", "prune"]).map(drop)
}

pub(crate) fn worktree_list(repo: &Path) -> Result<Vec<Worktree>, GitError> {
    validate_path(repo)?;
    let out = run(repo, &["worktree", "list", "--porcelain"])?;
    let mut list: Vec<Worktree> = Vec::new();
    for line in out.lines() {
        if let Some(path) = line.strip_prefix("worktree ") {
            list.push(Worktree {
                path: PathBuf::from(path),
                head: None,
                branch: None,
            });
        } else if let Some(current) = list.last_mut() {
            if let Some(head) = line.strip_prefix("HEAD ") {
                current.head = Some(head.to_owned());
            } else if let Some(branch) = line.strip_prefix("branch ") {
                current.branch = Some(
                    branch
                        .strip_prefix("refs/heads/")
                        .unwrap_or(branch)
                        .to_owned(),
                );
            }
        }
    }
    Ok(list)
}

/// Force-deletes a local branch. Succeeds when it does not exist.
pub(crate) fn branch_delete(repo: &Path, branch: &str) -> Result<(), GitError> {
    validate_path(repo)?;
    validate_ref(branch)?;
    let full = format!("refs/heads/{branch}");
    match run(repo, &["show-ref", "--verify", "--quiet", &full]) {
        Ok(_) => {}
        Err(GitError::Failed { code: Some(1), .. }) => return Ok(()),
        Err(error) => return Err(error),
    }
    run(repo, &["branch", "-D", "--", branch]).map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU32, Ordering};

    static COUNTER: AtomicU32 = AtomicU32::new(0);

    /// A temp directory removed on drop (git object files are read-only on Windows).
    struct TempDir(PathBuf);

    impl std::ops::Deref for TempDir {
        type Target = Path;
        fn deref(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::process::Command::new("cmd")
                .args(["/c", "rmdir", "/s", "/q"])
                .arg(&self.0)
                .output();
        }
    }

    fn temp_dir(tag: &str) -> TempDir {
        let dir = std::env::temp_dir().join(format!(
            "forja-git-{tag}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }

    fn init_repo(tag: &str) -> TempDir {
        let repo = temp_dir(tag);
        run(&repo, &["init", "-q", "-b", "main"]).unwrap();
        run(
            &repo,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.com",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "init",
            ],
        )
        .unwrap();
        repo
    }

    #[test]
    fn repository_basics() {
        assert!(version().unwrap().starts_with("git version"));
        let repo = init_repo("basics");
        assert!(is_repository(&repo).unwrap());
        assert!(!is_repository(&temp_dir("plain")).unwrap());
        assert_eq!(current_branch(&repo).unwrap().as_deref(), Some("main"));
        assert_eq!(head_commit(&repo).unwrap().len(), 40);
    }

    #[test]
    fn worktree_add_list_remove_is_idempotent() {
        let repo = init_repo("wt");
        let wt_root = temp_dir("wt-path");
        let wt = wt_root.join("w1");
        worktree_add(&repo, &wt, "forja/run-1", "HEAD").unwrap();
        assert!(wt.is_dir());
        let list = worktree_list(&repo).unwrap();
        assert_eq!(list.len(), 2);
        let added = list
            .iter()
            .find(|w| w.branch.as_deref() == Some("forja/run-1"))
            .expect("new worktree listed");
        assert_eq!(
            added.head.as_deref(),
            Some(head_commit(&repo).unwrap().as_str())
        );

        worktree_remove(&repo, &wt).unwrap();
        assert!(!wt.exists());
        assert_eq!(worktree_list(&repo).unwrap().len(), 1);
        worktree_remove(&repo, &wt).unwrap();

        branch_delete(&repo, "forja/run-1").unwrap();
        branch_delete(&repo, "forja/run-1").unwrap();
        worktree_prune(&repo).unwrap();
    }

    #[test]
    fn invalid_arguments_are_rejected() {
        let repo = init_repo("invalid");
        let wt_root = temp_dir("invalid-path");
        let wt = wt_root.join("w");
        for bad in [
            "", "-x", "a..b", "a b", "a;b", "a\nb", "/abs", "x/", "x.lock", "a$b",
        ] {
            assert!(matches!(
                worktree_add(&repo, &wt, bad, "HEAD"),
                Err(GitError::InvalidArgument(_))
            ));
            assert!(matches!(
                branch_delete(&repo, bad),
                Err(GitError::InvalidArgument(_))
            ));
        }
        assert!(matches!(
            worktree_add(&repo, &wt, &"a".repeat(MAX_REF_LEN + 1), "HEAD"),
            Err(GitError::InvalidArgument(_))
        ));
        assert!(!wt.exists());
    }

    #[test]
    fn timeout_kills_slow_command() {
        let started = Instant::now();
        let result = exec(
            OsStr::new("git"),
            None,
            &[
                OsStr::new("-c"),
                OsStr::new("alias.slow=!sleep 10"),
                OsStr::new("slow"),
            ],
            Duration::from_millis(200),
            MAX_OUTPUT_BYTES,
        );
        assert!(matches!(result, Err(GitError::Timeout)));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn output_cap_is_enforced() {
        let result = exec(
            OsStr::new("git"),
            None,
            &[
                OsStr::new("-c"),
                OsStr::new("alias.big=!seq 1 100000"),
                OsStr::new("big"),
            ],
            DEFAULT_TIMEOUT,
            1000,
        );
        assert!(matches!(result, Err(GitError::OutputTooLarge)));
    }

    #[test]
    fn missing_git_is_detected() {
        // Rust's Windows lookup also searches system locations, so an emptied PATH does not
        // reliably hide a real git; a program name that cannot exist exercises the same path.
        let result = exec(
            OsStr::new("forja-no-such-git-binary"),
            None,
            &[OsStr::new("--version")],
            DEFAULT_TIMEOUT,
            MAX_OUTPUT_BYTES,
        );
        assert!(matches!(result, Err(GitError::NotInstalled)));
    }

    #[test]
    fn failure_carries_code_and_stderr() {
        let repo = init_repo("fail");
        match run(&repo, &["rev-parse", "--verify", "nope"]) {
            Err(GitError::Failed { code, stderr }) => {
                assert_eq!(code, Some(128));
                assert!(!stderr.is_empty());
            }
            other => panic!("unexpected {other:?}"),
        }
    }
}
