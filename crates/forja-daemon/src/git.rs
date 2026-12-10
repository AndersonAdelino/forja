//! Minimal, safe wrapper around the system `git` CLI.
//!
//! No shell is involved: every call is a fixed argument vector, and user-controlled values
//! (branch names, paths) are separate argv items that are validated first. The child runs
//! with a scrubbed environment, no stdin, capped captured output, and a hard timeout.
// Some read-only helpers are only exercised by tests.
#![allow(dead_code)]

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs;
use std::io::{self, Read};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use forja_core::{DiffFile, DiffStatus, ResultDiff, RunResult};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_OUTPUT_BYTES: usize = 1024 * 1024;
const MAX_STDERR_CHARS: usize = 2048;
const MAX_REF_LEN: usize = 200;
const MAX_INDEX_BYTES: usize = 64 * 1024 * 1024;
const MAX_RESULT_FILES: usize = 100;
const MAX_RESULT_PATH_BYTES: usize = 8 * 1024;
/// For commands that write commits or refs in the user's repository: no hooks (`--no-verify`
/// would not stop `reference-transaction` and friends), no fsmonitor program, no signing.
const QUIET: [&str; 6] = [
    "-c",
    "core.hooksPath=/dev/null",
    "-c",
    "core.fsmonitor=false",
    "-c",
    "commit.gpgSign=false",
];
/// Preserved work is authored by Forja, never by the user.
const IDENTITY: [(&str, &str); 4] = [
    ("GIT_AUTHOR_NAME", "Forja"),
    ("GIT_AUTHOR_EMAIL", "forja@localhost"),
    ("GIT_COMMITTER_NAME", "Forja"),
    ("GIT_COMMITTER_EMAIL", "forja@localhost"),
];

#[derive(Debug)]
pub(crate) enum GitError {
    NotInstalled,
    Timeout,
    Failed { code: Option<i32>, stderr: String },
    InvalidArgument(&'static str),
    OutputTooLarge,
    Refused(&'static str),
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
            Self::Refused(why) => write!(f, "{why}"),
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

/// Like [`exec`], but output past `cap` is dropped and reported as `true`, not an error.
fn exec_raw(
    program: &OsStr,
    dir: Option<&Path>,
    args: &[&OsStr],
    timeout: Duration,
    cap: usize,
    envs: &[(&str, &OsStr)],
) -> Result<(String, bool), GitError> {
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
        .envs(envs.iter().copied())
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
    Ok((String::from_utf8_lossy(&out).into_owned(), out_truncated))
}

pub(crate) fn exec(
    program: &OsStr,
    dir: Option<&Path>,
    args: &[&OsStr],
    timeout: Duration,
    cap: usize,
    envs: &[(&str, &OsStr)],
) -> Result<String, GitError> {
    match exec_raw(program, dir, args, timeout, cap, envs)? {
        (_, true) => Err(GitError::OutputTooLarge),
        (out, false) => Ok(out),
    }
}

fn git(dir: Option<&Path>, args: &[&OsStr]) -> Result<String, GitError> {
    exec(
        OsStr::new("git"),
        dir,
        args,
        DEFAULT_TIMEOUT,
        MAX_OUTPUT_BYTES,
        &[],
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
    // No hooks here either (post-checkout, reference-transaction). Checkout filters such as
    // Git LFS's smudge are configuration, not hooks, and still run.
    let mut args: Vec<&OsStr> = QUIET.iter().map(OsStr::new).collect();
    args.extend([
        OsStr::new("worktree"),
        OsStr::new("add"),
        OsStr::new("-b"),
        OsStr::new(new_branch),
        OsStr::new("--"),
        worktree_path.as_os_str(),
        OsStr::new(start_point),
    ]);
    git(Some(repo), &args).map(drop)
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
    // Git itself refuses to delete a branch that any worktree has checked out.
    let mut args = QUIET.to_vec();
    args.extend(["branch", "-D", "--", branch]);
    run(repo, &args).map(drop)
}

/// `git init` plus one commit of every file in `dir` (`.gitignore` respected, empty folders
/// get an empty commit), authored by Forja, with no template, hooks, fsmonitor or signing.
/// The caller checks the folder first (`forja_core::paths::init_target`). When a step after
/// When a step fails, the `.git` folder it created is removed so the folder is as it was.
pub(crate) fn init_repository(dir: &Path) -> Result<(), GitError> {
    // Adding a big folder can take a while; it is still bounded.
    // With `init` that is 270 s at most, under the client's 300 s for `InitRepository`.
    const ADD_TIMEOUT: Duration = Duration::from_secs(120);
    validate_path(dir)?;
    if dir.join(".git").exists() {
        return Err(GitError::Refused("the folder is already a Git repository"));
    }
    let envs: Vec<(&str, &OsStr)> = IDENTITY
        .iter()
        .map(|(key, value)| (*key, OsStr::new(value)))
        .collect();
    let call = |args: &[&str], timeout: Duration| {
        let all: Vec<&OsStr> = QUIET.iter().chain(args).map(OsStr::new).collect();
        exec(
            OsStr::new("git"),
            Some(dir),
            &all,
            timeout,
            MAX_OUTPUT_BYTES,
            &envs,
        )
    };
    // An empty `--template` copies no sample or user-configured hooks into `.git`.
    let result = call(&["init", "--quiet", "--template="], DEFAULT_TIMEOUT)
        .and_then(|_| call(&["add", "--all"], ADD_TIMEOUT))
        .and_then(|_| {
            let message = "Initial commit (Forja)";
            call(
                &["commit", "--quiet", "--allow-empty", "-m", message],
                ADD_TIMEOUT,
            )
        });
    if let Err(error) = result {
        remove_tree(&dir.join(".git"));
        return Err(error);
    }
    Ok(())
}

/// Best-effort removal of a folder git just created (its object files are read-only).
fn remove_tree(path: &Path) {
    fn writable(path: &Path) {
        if let Ok(meta) = fs::symlink_metadata(path) {
            let mut permissions = meta.permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            permissions.set_readonly(false);
            let _ = fs::set_permissions(path, permissions);
            if meta.is_dir() {
                for entry in fs::read_dir(path).into_iter().flatten().flatten() {
                    writable(&entry.path());
                }
            }
        }
    }
    writable(path);
    let _ = fs::remove_dir_all(path);
}

/// The only branch Forja ever creates, keeps or discards for run `id`.
pub(crate) fn run_branch(id: u64) -> String {
    format!("forja/run-{id}")
}

/// Discards a kept result. Refuses any recorded name that is not this run's own branch.
pub(crate) fn discard_run_branch(repo: &Path, id: u64, recorded: &str) -> Result<(), GitError> {
    if recorded != run_branch(id) {
        return Err(GitError::Refused("not this run's branch"));
    }
    branch_delete(repo, recorded)
}

fn validate_commit(commit: &str) -> Result<(), GitError> {
    if matches!(commit.len(), 40 | 64) && commit.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(())
    } else {
        Err(GitError::InvalidArgument("commit id"))
    }
}

/// The commit a local branch points at.
pub(crate) fn branch_commit(repo: &Path, branch: &str) -> Result<String, GitError> {
    validate_path(repo)?;
    validate_ref(branch)?;
    let name = format!("refs/heads/{branch}^{{commit}}");
    match run(repo, &["rev-parse", "--verify", "--quiet", &name]) {
        Ok(commit) => Ok(commit.trim().to_owned()),
        Err(GitError::Failed { code: Some(1), .. }) => {
            Err(GitError::Refused("the result branch no longer exists"))
        }
        Err(error) => Err(error),
    }
}

/// A detached checkout of `commit` at `path`, without hooks: a clean copy of a result for its
/// checks. Detached, so the branch itself stays free to discard.
pub(crate) fn worktree_add_detached(
    repo: &Path,
    worktree_path: &Path,
    commit: &str,
) -> Result<(), GitError> {
    validate_path(repo)?;
    validate_path(worktree_path)?;
    validate_commit(commit)?;
    let mut args: Vec<&OsStr> = QUIET.iter().map(OsStr::new).collect();
    args.extend([
        OsStr::new("worktree"),
        OsStr::new("add"),
        OsStr::new("--detach"),
        OsStr::new("--"),
        worktree_path.as_os_str(),
        OsStr::new(commit),
    ]);
    git(Some(repo), &args).map(drop)
}

/// `git diff` of two commits with no external diff program, text conversion, pager or hook,
/// paths unquoted. Output past `cap` is dropped and reported as `true`.
fn diff(
    repo: &Path,
    base: &str,
    head: &str,
    extra: &[&str],
    cap: usize,
) -> Result<(String, bool), GitError> {
    validate_path(repo)?;
    validate_commit(base)?;
    validate_commit(head)?;
    let mut args: Vec<&str> = vec!["-c", "core.quotePath=false"];
    args.extend(QUIET);
    args.extend([
        "diff",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--no-renames",
    ]);
    args.extend(extra);
    args.extend([base, head, "--"]);
    let args: Vec<&OsStr> = args.into_iter().map(OsStr::new).collect();
    exec_raw(
        OsStr::new("git"),
        Some(repo),
        &args,
        DEFAULT_TIMEOUT,
        cap,
        &[],
    )
}

/// The unified diff `base..head` with `context` lines, cut at `cap` bytes (`true` when cut).
pub(crate) fn patch(
    repo: &Path,
    base: &str,
    head: &str,
    context: u32,
    cap: usize,
) -> Result<(String, bool), GitError> {
    let unified = format!("--unified={context}");
    diff(repo, base, head, &[&unified], cap)
}

/// Per-file status and line counts of `base..head`, plus a unified diff cut at `patch_cap`.
/// The file list is bounded like a kept result's; totals are not.
pub(crate) fn result_diff(
    repo: &Path,
    run_id: u64,
    base: &str,
    head: &str,
    patch_cap: usize,
) -> Result<ResultDiff, GitError> {
    let (status, _) = diff(repo, base, head, &["--name-status", "-z"], MAX_INDEX_BYTES)?;
    let (numstat, _) = diff(repo, base, head, &["--numstat", "-z"], MAX_INDEX_BYTES)?;
    // "<added>\t<deleted>\t<path>\0", "-\t-\t" for a binary file.
    let mut counts = std::collections::HashMap::new();
    for entry in numstat.split('\0').filter(|entry| !entry.is_empty()) {
        let mut parts = entry.splitn(3, '\t');
        if let (Some(added), Some(deleted), Some(path)) = (parts.next(), parts.next(), parts.next())
        {
            counts.insert(
                path,
                (added.parse::<u64>().ok(), deleted.parse::<u64>().ok()),
            );
        }
    }
    let (mut files, mut total_files, mut additions, mut deletions) = (Vec::new(), 0, 0, 0);
    let mut path_bytes = 0;
    let mut fields = status.split('\0');
    while let (Some(letter), Some(path)) = (fields.next(), fields.next()) {
        if letter.is_empty() {
            break;
        }
        let status = match letter {
            "A" => DiffStatus::Added,
            "D" => DiffStatus::Deleted,
            "T" => DiffStatus::TypeChanged,
            _ => DiffStatus::Modified,
        };
        let (added, deleted) = counts.get(path).copied().unwrap_or((None, None));
        total_files += 1;
        additions += added.unwrap_or(0);
        deletions += deleted.unwrap_or(0);
        path_bytes += path.len();
        if files.len() < MAX_RESULT_FILES && path_bytes <= MAX_RESULT_PATH_BYTES {
            files.push(DiffFile {
                path: path.to_owned(),
                status,
                additions: added,
                deletions: deleted,
                binary: added.is_none() && deleted.is_none(),
            });
        }
    }
    let (patch, patch_truncated) = patch(repo, base, head, 3, patch_cap)?;
    Ok(ResultDiff {
        run_id,
        base_commit: base.to_owned(),
        head_commit: head.to_owned(),
        files,
        total_files,
        additions,
        deletions,
        patch,
        patch_truncated,
    })
}

/// The repository's own metadata folder for `worktree`. The `.git` file inside the worktree is
/// never trusted: an agent could repoint it at the user's checkout.
fn admin_dir(repo: &Path, worktree: &Path) -> Result<PathBuf, GitError> {
    // Spawning git costs over 100 ms on some Windows machines: skip it for the usual layout.
    let mut common = repo.join(".git");
    if !common.is_dir() {
        common = repo.join(run(repo, &["rev-parse", "--git-common-dir"])?.trim());
    }
    let wanted = fs::canonicalize(worktree)?;
    for entry in fs::read_dir(common.join("worktrees"))?.flatten() {
        let Ok(link) = fs::read_to_string(entry.path().join("gitdir")) else {
            continue;
        };
        let folder = Path::new(link.trim()).parent();
        if folder.and_then(|f| fs::canonicalize(f).ok()).as_ref() == Some(&wanted) {
            return Ok(entry.path());
        }
    }
    Err(GitError::Refused(
        "the folder is not a registered worktree of the project",
    ))
}

/// Commits whatever the worktree holds (untracked files included, ignored ones not) onto
/// `branch`, without touching HEAD, the worktree's index or any other branch. Commits the agent
/// made elsewhere (detached HEAD, another branch) become parents so they stay reachable.
///
/// Returns `NoChanges` only when the branch would still point at `base`. Idempotent.
pub(crate) fn preserve(
    repo: &Path,
    worktree: &Path,
    branch: &str,
    base: Option<&str>,
) -> Result<RunResult, GitError> {
    validate_path(repo)?;
    validate_path(worktree)?;
    validate_ref(branch)?;
    let admin = admin_dir(repo, worktree)?;
    let wanted = fs::canonicalize(worktree)?;
    let (mut tip, mut head) = (None, None);
    for entry in worktree_list(repo)? {
        let ours = fs::canonicalize(&entry.path).ok().as_ref() == Some(&wanted);
        let on_branch = entry.branch.as_deref() == Some(branch);
        if on_branch && !ours {
            return Err(GitError::Refused(
                "the run's branch is checked out somewhere else",
            ));
        }
        if ours {
            // An unborn branch is listed with an all-zero head.
            head = entry.head.filter(|head| head.bytes().any(|b| b != b'0'));
            tip = head.clone().filter(|_| on_branch);
        }
    }

    // A private copy of the index: a stale index.lock cannot block us, and a failure leaves the
    // worktree exactly as the agent left it.
    let index = admin.join("forja-index");
    let _ = fs::remove_file(&index);
    let _ = fs::remove_file(admin.join("forja-index.lock"));
    let mut envs: Vec<(&str, &OsStr)> = IDENTITY
        .iter()
        .map(|(key, value)| (*key, OsStr::new(value)))
        .collect();
    envs.push(("GIT_INDEX_FILE", index.as_os_str()));
    let mut git_dir = OsString::from("--git-dir=");
    git_dir.push(&admin);
    let mut work_tree = OsString::from("--work-tree=");
    work_tree.push(worktree);
    let call = |args: &[&str], cap: usize| {
        let mut all: Vec<&OsStr> = vec![&git_dir, &work_tree];
        all.extend(QUIET.iter().chain(args).map(OsStr::new));
        let git = OsStr::new("git");
        exec(git, Some(worktree), &all, DEFAULT_TIMEOUT, cap, &envs)
    };
    let git = |args: &[&str]| call(args, MAX_OUTPUT_BYTES).map(|out| out.trim().to_owned());
    let resolve = |name: &str| match git(&["rev-parse", "--verify", "--quiet", name]) {
        Ok(commit) => Ok(Some(commit)),
        Err(GitError::Failed { code: Some(1), .. }) => Ok(None),
        Err(error) => Err(error),
    };
    let ancestor = |old: &str, new: &str| match git(&["merge-base", "--is-ancestor", old, new]) {
        Ok(_) => Ok(true),
        Err(GitError::Failed { code: Some(1), .. }) => Ok(false),
        Err(error) => Err(error),
    };

    let full = format!("refs/heads/{branch}");
    // Usually the worktree is still on the run's branch and the listing already said it all.
    if tip.is_none() {
        tip = resolve(&format!("{full}^{{commit}}"))?;
    }
    let parents: Vec<String> = match (&tip, &head) {
        (Some(tip), Some(head)) if tip == head => vec![tip.clone()],
        (Some(tip), Some(head)) if ancestor(head, tip)? => vec![tip.clone()],
        (Some(tip), Some(head)) if ancestor(tip, head)? => vec![head.clone()],
        (Some(tip), Some(head)) => vec![tip.clone(), head.clone()],
        _ => tip
            .clone()
            .or(head)
            .or_else(|| base.map(str::to_owned))
            .into_iter()
            .collect(),
    };
    let Some(first) = parents.first() else {
        return Err(GitError::Refused("no commit to build the result on"));
    };

    if fs::copy(admin.join("index"), &index).is_err() {
        git(&["read-tree", first])?;
    }
    git(&["add", "-A"])?;
    let tree = git(&["write-tree"])?;
    let from = base.unwrap_or(first);
    // Modes and paths: ":<old> <new> <oid> <oid> <status>\0<path>\0".
    let diff = call(
        &["diff-tree", "-r", "-z", "--no-renames", from, &tree],
        MAX_INDEX_BYTES,
    )?;
    let mut fields = diff.split('\0');
    let mut changed = Vec::new();
    while let (Some(meta), Some(path)) = (fields.next(), fields.next()) {
        changed.push((meta.split(' ').nth(1) == Some("160000"), path));
    }
    // A nested repository is recorded as a bare pointer: its files would be lost with the folder.
    let mut links: Vec<String> = changed
        .iter()
        .filter(|(link, _)| *link)
        .map(|(_, path)| (*path).to_owned())
        .collect();
    if worktree.join(".gitmodules").exists() {
        let all = call(&["ls-files", "-s", "-z"], MAX_INDEX_BYTES)?;
        links.extend(
            all.split('\0')
                .filter(|entry| entry.starts_with("160000 "))
                .filter_map(|entry| entry.split_once('\t'))
                .map(|(_, path)| path.to_owned()),
        );
    }
    if links
        .iter()
        .any(|path| fs::read_dir(worktree.join(path)).is_ok_and(|mut dir| dir.next().is_some()))
    {
        return Err(GitError::Refused(
            "the worktree holds a nested git repository or submodule with files",
        ));
    }

    let unchanged = match parents.as_slice() {
        [only] if only == from => changed.is_empty(),
        [only] => git(&["rev-parse", &format!("{only}^{{tree}}")])? == tree,
        _ => false,
    };
    let commit = if unchanged {
        first.clone()
    } else {
        let mut args = vec!["commit-tree", &tree, "-m", "Forja: preserve run result"];
        for parent in &parents {
            args.extend(["-p", parent]);
        }
        git(&args)?
    };
    if tip.as_deref() != Some(&commit) {
        // The old value makes the update fail if someone else moved the branch meanwhile.
        let old = tip.clone().unwrap_or_else(|| "0".repeat(commit.len()));
        git(&["update-ref", &full, &commit, &old])?;
    }
    let _ = fs::remove_file(&index);
    if base == Some(commit.as_str()) {
        return Ok(RunResult::NoChanges);
    }

    let total_files = changed.len() as u64;
    let mut bytes = 0;
    let files = changed
        .iter()
        .map(|(_, path)| *path)
        .take(MAX_RESULT_FILES)
        .take_while(|path| {
            bytes += path.len();
            bytes <= MAX_RESULT_PATH_BYTES
        })
        .map(str::to_owned)
        .collect();
    Ok(RunResult::Kept { files, total_files })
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
    fn creating_a_worktree_runs_no_hook() {
        let repo = init_repo("wt-hook");
        let marker = repo.join("hook-ran");
        let script = format!(
            "#!/bin/sh\necho x > '{}'\n",
            marker.to_string_lossy().replace('\\', "/")
        );
        fs::write(
            repo.join(".git").join("hooks").join("post-checkout"),
            script,
        )
        .unwrap();
        let root = temp_dir("wt-hook-path");
        let wt = root.join("w");
        worktree_add(&repo, &wt, "forja/run-1", "HEAD").unwrap();
        assert!(wt.is_dir());
        assert!(!marker.exists(), "post-checkout ran");
        // Without Forja's options the same hook does run: the check above is meaningful.
        let control = root.join("c");
        let args = [
            OsStr::new("worktree"),
            OsStr::new("add"),
            control.as_os_str(),
        ];
        git(Some(&repo), &args).unwrap();
        assert!(marker.exists(), "the control hook did not run");
    }

    /// A repository with `.gitignore`, plus a worktree on `forja/run-1` and its base commit.
    fn preserving(tag: &str) -> (TempDir, TempDir, PathBuf, String) {
        let repo = init_repo(tag);
        fs::write(repo.join(".gitignore"), "*.log\n").unwrap();
        commit_all(&repo);
        let root = temp_dir(&format!("{tag}-wt"));
        let wt = root.join("run-1");
        let base = head_commit(&repo).unwrap();
        worktree_add(&repo, &wt, "forja/run-1", &base).unwrap();
        (repo, root, wt, base)
    }

    fn commit_all(dir: &Path) {
        run(dir, &["add", "-A"]).unwrap();
        let mut args = vec!["-c", "user.name=t", "-c", "user.email=t@example.com"];
        args.extend(["commit", "-q", "-m", "work"]);
        run(dir, &args).unwrap();
    }

    fn files(result: RunResult) -> Vec<String> {
        match result {
            RunResult::Kept { files, .. } => files,
            other => panic!("expected kept, got {other:?}"),
        }
    }

    fn rev(dir: &Path, name: &str) -> String {
        run(dir, &["rev-parse", name]).unwrap().trim().to_owned()
    }

    #[test]
    fn result_diff_reports_added_modified_deleted_and_binary_files() {
        let repo = init_repo("diff");
        fs::write(repo.join("modified.txt"), "one\ntwo\n").unwrap();
        fs::write(repo.join("deleted.txt"), "gone\n").unwrap();
        fs::write(repo.join("image.bin"), [0_u8, 1, 2, 0, 255]).unwrap();
        commit_all(&repo);
        let base = rev(&repo, "HEAD");
        run(&repo, &["switch", "-q", "-c", "forja/run-7"]).unwrap();
        fs::write(repo.join("modified.txt"), "one\nTWO\nthree\n").unwrap();
        fs::remove_file(repo.join("deleted.txt")).unwrap();
        fs::write(repo.join("added é.txt"), "new\n").unwrap();
        fs::write(repo.join("image.bin"), [0_u8, 9, 9, 0, 255, 7]).unwrap();
        commit_all(&repo);
        let head = branch_commit(&repo, "forja/run-7").unwrap();
        assert_eq!(head, rev(&repo, "HEAD"));

        let diff = result_diff(&repo, 7, &base, &head, 1 << 20).unwrap();
        let file = |path: &str| diff.files.iter().find(|f| f.path == path).unwrap().clone();
        assert_eq!(diff.total_files, 4);
        assert_eq!(
            file("added é.txt"),
            DiffFile {
                path: "added é.txt".to_owned(),
                status: DiffStatus::Added,
                additions: Some(1),
                deletions: Some(0),
                binary: false
            }
        );
        let modified = file("modified.txt");
        assert_eq!(
            (modified.status, modified.additions, modified.deletions),
            (DiffStatus::Modified, Some(2), Some(1))
        );
        assert_eq!(file("deleted.txt").status, DiffStatus::Deleted);
        let binary = file("image.bin");
        assert!(binary.binary && binary.additions.is_none());
        assert_eq!((diff.additions, diff.deletions), (3, 2));
        assert!(!diff.patch_truncated);
        assert!(diff.patch.contains("+TWO\n") && diff.patch.contains("-gone\n"));
        assert!(diff.patch.contains("Binary files"), "{}", diff.patch);
        assert!(diff.patch.contains("added é.txt"), "paths are not quoted");

        let cut = result_diff(&repo, 7, &base, &head, 16).unwrap();
        assert!(cut.patch_truncated && cut.patch.len() <= 16);
        assert_eq!(cut.total_files, 4);

        assert!(matches!(
            branch_commit(&repo, "forja/run-8"),
            Err(GitError::Refused(_))
        ));
        assert!(matches!(
            result_diff(&repo, 7, "HEAD", &head, 16),
            Err(GitError::InvalidArgument(_))
        ));

        // A detached copy for checks leaves the branch free.
        let copies = temp_dir("diff-copy");
        let copy = copies.join("check-7");
        worktree_add_detached(&repo, &copy, &head).unwrap();
        // The checkout honours the user's autocrlf, as a real checkout would.
        let copied = fs::read_to_string(copy.join("added é.txt")).unwrap();
        assert_eq!(copied.trim_end(), "new");
        run(&repo, &["switch", "-q", "main"]).unwrap();
        branch_delete(&repo, "forja/run-7").unwrap();
        worktree_remove(&repo, &copy).unwrap();
        assert!(!copy.exists());
    }

    #[test]
    fn preserve_commits_changes_without_hooks_or_the_users_identity() {
        let (repo, _root, wt, base) = preserving("keep");
        let marker = repo.join("hook-ran");
        let script = format!(
            "#!/bin/sh\necho x > '{}'\nexit 1\n",
            marker.to_string_lossy().replace('\\', "/")
        );
        for hook in ["pre-commit", "commit-msg", "reference-transaction"] {
            fs::write(repo.join(".git").join("hooks").join(hook), &script).unwrap();
        }
        run(&repo, &["config", "commit.gpgsign", "true"]).unwrap();
        run(&repo, &["config", "gpg.program", "forja-no-such-gpg"]).unwrap();
        fs::write(wt.join(".gitignore"), "*.log\n*.tmp\n").unwrap();
        fs::create_dir_all(wt.join("new")).unwrap();
        fs::write(wt.join("new").join("untracked.txt"), "u").unwrap();
        fs::write(wt.join("ignored.log"), "no").unwrap();

        let result = preserve(&repo, &wt, "forja/run-1", Some(&base)).unwrap();
        assert_eq!(files(result.clone()), [".gitignore", "new/untracked.txt"]);
        assert!(!marker.exists(), "a hook ran");
        let format = "--format=%an <%ae>|%cn <%ce>|%P";
        assert_eq!(
            run(&repo, &["log", "-1", format, "forja/run-1"])
                .unwrap()
                .trim(),
            format!("Forja <forja@localhost>|Forja <forja@localhost>|{base}")
        );
        assert_eq!(head_commit(&repo).unwrap(), base);
        assert_eq!(current_branch(&repo).unwrap().as_deref(), Some("main"));
        // Idempotent: nothing new to commit the second time.
        let tip = rev(&repo, "forja/run-1");
        let again = preserve(&repo, &wt, "forja/run-1", Some(&base)).unwrap();
        assert_eq!(again, result);
        assert_eq!(rev(&repo, "forja/run-1"), tip);
    }

    #[test]
    fn preserve_keeps_agent_commits_even_off_the_run_branch() {
        let (repo, _root, wt, base) = preserving("agent");
        assert_eq!(
            preserve(&repo, &wt, "forja/run-1", Some(&base)).unwrap(),
            RunResult::NoChanges
        );
        fs::write(wt.join("on-branch.txt"), "a").unwrap();
        commit_all(&wt);
        assert_eq!(
            files(preserve(&repo, &wt, "forja/run-1", Some(&base)).unwrap()),
            ["on-branch.txt"]
        );
        // A diverged detached HEAD, a stale index.lock and a repointed `.git` file.
        run(&wt, &["checkout", "-q", "--detach", &base]).unwrap();
        fs::write(wt.join("detached.txt"), "b").unwrap();
        commit_all(&wt);
        let detached = head_commit(&wt).unwrap();
        let admin = admin_dir(&repo, &wt).unwrap();
        fs::write(admin.join("index.lock"), "").unwrap();
        let main_git = format!("gitdir: {}\n", repo.join(".git").display());
        fs::write(wt.join(".git"), main_git).unwrap();
        preserve(&repo, &wt, "forja/run-1", Some(&base)).unwrap();
        assert_eq!(
            run(&repo, &["show", "forja/run-1:detached.txt"]).unwrap(),
            "b"
        );
        let args = ["merge-base", "--is-ancestor", &detached, "forja/run-1"];
        run(&repo, &args).unwrap();
        assert_eq!(head_commit(&repo).unwrap(), base);
    }

    #[test]
    fn preserve_refuses_what_it_cannot_record() {
        let (repo, _root, wt, base) = preserving("nested");
        fs::create_dir_all(wt.join("sub")).unwrap();
        run(&wt.join("sub"), &["init", "-q"]).unwrap();
        fs::write(wt.join("sub").join("f.txt"), "x").unwrap();
        // Without a commit git cannot even record a pointer; with one it only records that.
        assert!(preserve(&repo, &wt, "forja/run-1", Some(&base)).is_err());
        commit_all(&wt.join("sub"));
        assert!(matches!(
            preserve(&repo, &wt, "forja/run-1", Some(&base)),
            Err(GitError::Refused(_))
        ));
        assert_eq!(rev(&repo, "forja/run-1"), base);
        assert!(wt.join("sub").join("f.txt").is_file());
    }

    #[test]
    fn init_repository_commits_existing_files_as_forja_without_hooks() {
        let dir = temp_dir("init");
        fs::write(dir.join(".gitignore"), "*.log\n").unwrap();
        fs::write(dir.join("index.html"), "<p>hi</p>").unwrap();
        fs::write(dir.join("debug.log"), "ignored").unwrap();
        fs::create_dir_all(dir.join("docs")).unwrap();
        fs::write(dir.join("docs").join("a.md"), "a").unwrap();

        init_repository(&dir).unwrap();
        assert!(is_repository(&dir).unwrap());
        assert!(!dir.join(".git").join("hooks").exists(), "template copied");
        let format = "--format=%an <%ae>|%cn <%ce>|%s";
        assert_eq!(
            run(&dir, &["log", "-1", format]).unwrap().trim(),
            "Forja <forja@localhost>|Forja <forja@localhost>|Initial commit (Forja)"
        );
        let files = run(&dir, &["ls-files"]).unwrap();
        assert_eq!(
            files.lines().collect::<Vec<_>>(),
            [".gitignore", "docs/a.md", "index.html"]
        );
        // Nothing in the folder was touched besides the new `.git`.
        assert_eq!(
            fs::read_to_string(dir.join("debug.log")).unwrap(),
            "ignored"
        );
        // A second call is refused, not repeated.
        assert!(matches!(init_repository(&dir), Err(GitError::Refused(_))));
    }

    #[test]
    fn init_repository_of_an_empty_folder_has_a_head() {
        let dir = temp_dir("init-empty");
        init_repository(&dir).unwrap();
        assert_eq!(head_commit(&dir).unwrap().len(), 40);
    }

    #[test]
    fn failed_init_leaves_the_folder_as_it_was() {
        let dir = temp_dir("init-fail");
        fs::write(dir.join("keep.txt"), "k").unwrap();
        // A nested repository without a commit makes `git add` fail.
        fs::create_dir_all(dir.join("sub")).unwrap();
        run(&dir.join("sub"), &["init", "-q"]).unwrap();
        fs::write(dir.join("sub").join("f.txt"), "x").unwrap();
        assert!(init_repository(&dir).is_err());
        assert!(!dir.join(".git").exists(), "the half-made .git stayed");
        assert_eq!(fs::read_to_string(dir.join("keep.txt")).unwrap(), "k");
        assert!(dir.join("sub").join(".git").is_dir());
    }

    #[test]
    fn discard_only_deletes_the_runs_own_branch() {
        let repo = init_repo("discard");
        for branch in ["forja/run-1", "forja/run-2", "other"] {
            run(&repo, &["branch", branch]).unwrap();
        }
        for recorded in ["main", "other", "forja/run-2"] {
            assert!(matches!(
                discard_run_branch(&repo, 1, recorded),
                Err(GitError::Refused(_))
            ));
        }
        // Checked out by the user: git refuses.
        run(&repo, &["checkout", "-q", "forja/run-2"]).unwrap();
        assert!(discard_run_branch(&repo, 2, "forja/run-2").is_err());
        discard_run_branch(&repo, 1, "forja/run-1").unwrap();
        let left = run(&repo, &["branch", "--format=%(refname:short)"]).unwrap();
        assert_eq!(
            left.lines().collect::<Vec<_>>(),
            ["forja/run-2", "main", "other"]
        );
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
            &[],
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
            &[],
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
            &[],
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
