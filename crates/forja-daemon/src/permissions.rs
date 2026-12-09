//! Permission policy for ACP `session/request_permission` (FOR-32).
//!
//! Three modes per run; the only safe default is `supervised`. Every ambiguity is a denial:
//! a request that cannot be parsed, a path that cannot be proven inside the run's worktree,
//! an option that is missing, an error anywhere. Nothing here allows because something
//! failed. A worktree and a Job Object are NOT a sandbox (docs/SECURITY.md): even
//! `auto_edits` only decides which requests wait for a human, it does not confine the agent.

use std::io;
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use forja_core::paths::ensure_inside;
use forja_protocol::{PendingPermission, PermissionOption};
use serde_json::{Value, json};

/// Requests that may wait for a human at once; more are denied (and the list fits one frame).
pub(crate) const MAX_PENDING: usize = 8;
const MAX_TITLE_BYTES: usize = 256;
const MAX_SHOWN_PATHS: usize = 4;
const MAX_SHOWN_PATH_BYTES: usize = 256;
/// Paths examined for the "inside the worktree" proof; more than this proves nothing.
const MAX_PROOF_PATHS: usize = 64;
const MAX_PROOF_PATH_BYTES: usize = 1024;
const MAX_OPTIONS: usize = 6;
const MAX_OPTION_ID_BYTES: usize = 128;
const MAX_KIND_BYTES: usize = 32;
/// Object keys of a tool call's `rawInput` that name a file system location.
const PATH_KEYS: [&str; 9] = [
    "path", "file", "dir", "target", "dest", "source", "uri", "from", "to",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    /// Every permission request waits for a human. The default.
    Supervised,
    /// Edits whose paths are provably inside the worktree are allowed; the rest waits.
    AutoEdits,
    /// Everything is allowed. Explicit opt-in, and every decision is journaled.
    FullAccess,
}

impl Mode {
    pub(crate) fn parse(text: Option<&str>) -> io::Result<Self> {
        match text {
            None | Some("supervised") => Ok(Self::Supervised),
            Some("auto_edits") => Ok(Self::AutoEdits),
            Some("full_access") => Ok(Self::FullAccess),
            Some(_) => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "unknown permission_mode (use \"supervised\", \"auto_edits\" or \"full_access\")",
            )),
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Supervised => "supervised",
            Self::AutoEdits => "auto_edits",
            Self::FullAccess => "full_access",
        }
    }
}

/// A permission request, reduced to what the policy and the human need.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Ask {
    pub(crate) title: String,
    pub(crate) kind: String,
    /// Shown to the human and journaled: few, short, as the agent wrote them.
    pub(crate) paths: Vec<String>,
    pub(crate) options: Vec<PermissionOption>,
    /// Every path the tool call names, for the proof.
    proof: Vec<String>,
    /// More paths than [`MAX_PROOF_PATHS`], or a path too long: nothing can be proven.
    unprovable: bool,
}

impl Ask {
    pub(crate) fn parse(params: &Value) -> Self {
        let call = &params["toolCall"];
        let mut proof = Vec::new();
        let mut unprovable = false;
        if let Some(locations) = call["locations"].as_array() {
            for location in locations {
                match location["path"].as_str() {
                    Some(path) => proof.push(path.to_owned()),
                    None => unprovable = true,
                }
            }
        }
        collect_paths(&call["rawInput"], 0, false, &mut proof, &mut unprovable);
        // The same path usually appears in `locations` and `rawInput`.
        let mut seen = std::collections::HashSet::new();
        proof.retain(|path| seen.insert(path.clone()));
        if proof.len() > MAX_PROOF_PATHS || proof.iter().any(|p| p.len() > MAX_PROOF_PATH_BYTES) {
            unprovable = true;
        }
        let options = params["options"]
            .as_array()
            .map_or(&[][..], Vec::as_slice)
            .iter()
            .filter_map(|option| {
                let (id, kind) = (option["optionId"].as_str()?, option["kind"].as_str()?);
                (id.len() <= MAX_OPTION_ID_BYTES).then(|| PermissionOption {
                    id: id.to_owned(),
                    kind: cut(kind, MAX_KIND_BYTES),
                })
            })
            .take(MAX_OPTIONS)
            .collect();
        Self {
            title: shown(
                call["title"].as_str().unwrap_or("tool call"),
                MAX_TITLE_BYTES,
            ),
            kind: shown(call["kind"].as_str().unwrap_or("other"), MAX_KIND_BYTES),
            paths: proof
                .iter()
                .take(MAX_SHOWN_PATHS)
                .map(|path| shown(path, MAX_SHOWN_PATH_BYTES))
                .collect(),
            options,
            proof,
            unprovable,
        }
    }
}

/// Strings under path-like keys, at any depth up to 4. A non-string path value is unprovable.
fn collect_paths(value: &Value, depth: u8, named: bool, out: &mut Vec<String>, bad: &mut bool) {
    // Whatever is left unexamined proves nothing, even if deduplication later shrinks `out`.
    if depth > 4 || out.len() > MAX_PROOF_PATHS {
        *bad = true;
        return;
    }
    match value {
        Value::String(text) if named => out.push(text.clone()),
        Value::Object(map) => {
            for (key, inner) in map {
                let key = key.to_ascii_lowercase();
                let named = named || PATH_KEYS.iter().any(|name| key.contains(name));
                collect_paths(inner, depth + 1, named, out, bad);
            }
        }
        Value::Array(items) => {
            for inner in items {
                collect_paths(inner, depth + 1, named, out, bad);
            }
        }
        Value::Null | Value::String(_) => {}
        // A number or boolean under a path key cannot be a path we understand.
        _ if named => *bad = true,
        _ => {}
    }
}

fn cut(text: &str, max: usize) -> String {
    let mut end = max.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

fn shown(text: &str, max: usize) -> String {
    cut(&crate::output::redact(&cut(text, max)), max)
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// Allowed without a human; the source names the rule, for the journal.
    Allow(&'static str),
    Ask,
}

/// The decision table. Pure apart from the file system lookups the path proof needs.
pub(crate) fn decide(mode: Mode, worktree: &Path, ask: &Ask) -> Verdict {
    match mode {
        Mode::FullAccess => Verdict::Allow("mode:full_access"),
        Mode::Supervised => Verdict::Ask,
        Mode::AutoEdits => {
            // `edit` is the point of the mode; read and search kinds are harmless once their
            // paths are inside. delete, move, execute, fetch, other and unknown kinds ask.
            let kind_ok = matches!(ask.kind.as_str(), "edit" | "read" | "search");
            let proven = !ask.unprovable
                && !ask.proof.is_empty()
                && ask.proof.iter().all(|path| inside(worktree, path));
            if kind_ok && proven {
                Verdict::Allow("mode:auto_edits")
            } else {
                Verdict::Ask
            }
        }
    }
}

/// True only when `raw` provably names something strictly inside `worktree`. Relative paths
/// are taken relative to it. `..`, other drives, UNC and device paths, alternate streams,
/// reserved names and anything that resolves (through a symlink or junction) outside are all
/// false, as is anything that cannot be inspected.
pub(crate) fn inside(worktree: &Path, raw: &str) -> bool {
    if raw.is_empty() || raw.len() > MAX_PROOF_PATH_BYTES || raw.contains('\0') {
        return false;
    }
    let path = Path::new(raw);
    for component in path.components() {
        let fine = match component {
            Component::ParentDir => false,
            Component::Prefix(prefix) => {
                matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
            }
            Component::Normal(name) => plain_name(&name.to_string_lossy()),
            Component::RootDir | Component::CurDir => true,
        };
        if !fine {
            return false;
        }
    }
    let Ok(base) = canonical(worktree) else {
        return false;
    };
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else if path.has_root() || matches!(path.components().next(), Some(Component::Prefix(_))) {
        // `\x` or `C:x`: relative to a drive or root we do not control.
        return false;
    } else {
        base.join(path)
    };
    // `.git` is the worktree's link to the user's repository, not the agent's work: rewriting
    // it points later git commands at the user's checkout. Checked after resolution, so an 8.3
    // alias of an existing `.git` is caught too.
    resolve(&absolute).is_ok_and(|resolved| {
        ensure_inside(&base, &resolved).is_ok()
            && !resolved
                .components()
                .skip(base.components().count())
                .any(|part| part.as_os_str().eq_ignore_ascii_case(".git"))
    })
}

fn plain_name(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && matches!(stem.as_bytes()[3], b'1'..=b'9'));
    !(name.contains(':') || name.ends_with('.') || name.ends_with(' ') || device)
}

/// The existing path with symlinks and junctions followed, in plain `C:\` form.
fn canonical(path: &Path) -> io::Result<PathBuf> {
    let canonical = std::fs::canonicalize(path)?;
    let text = canonical.to_string_lossy();
    Ok(match text.strip_prefix(r"\\?\") {
        Some(plain) if plain.as_bytes().get(1) == Some(&b':') => PathBuf::from(plain),
        _ => canonical,
    })
}

/// Canonical form of the deepest existing ancestor (symlinks and junctions followed, plain
/// `C:\` form) plus the not yet existing rest.
fn resolve(path: &Path) -> io::Result<PathBuf> {
    let mut rest = Vec::new();
    let mut current = path.to_path_buf();
    loop {
        match canonical(&current) {
            Ok(mut out) => {
                out.extend(rest.iter().rev());
                return Ok(out);
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let name = current
                    .file_name()
                    .ok_or_else(|| io::Error::other("no existing ancestor"))?
                    .to_owned();
                rest.push(name);
                current.pop();
            }
            Err(error) => return Err(error),
        }
    }
}

/// What the human (or a rule) wants done with a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Want {
    Allow {
        once: bool,
    },
    Deny,
    /// The run is over or cancelled: ACP's `cancelled` outcome.
    Cancelled,
}

/// The reply to the agent and whether it allows. Options are found by `kind`, never by id.
/// `allow_always` is only chosen when the human asked for "not once"; a missing allow option
/// turns an allow into a denial.
pub(crate) fn reply(options: &[PermissionOption], want: Want) -> (Value, bool) {
    let pick = |kinds: &[&str]| {
        kinds.iter().find_map(|kind| {
            options
                .iter()
                .find(|option| option.kind == *kind)
                .map(|option| option.id.as_str())
        })
    };
    let selected = |id: &str| json!({"outcome": {"outcome": "selected", "optionId": id}});
    match want {
        Want::Allow { once } => {
            let kinds: &[&str] = if once {
                &["allow_once"]
            } else {
                &["allow_always", "allow_once"]
            };
            if let Some(id) = pick(kinds) {
                return (selected(id), true);
            }
            reply(options, Want::Deny)
        }
        Want::Deny => match pick(&["reject_once", "reject_always"]) {
            Some(id) => (selected(id), false),
            None => (json!({"outcome": {"outcome": "cancelled"}}), false),
        },
        Want::Cancelled => (json!({"outcome": {"outcome": "cancelled"}}), false),
    }
}

/// A human's answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Answer {
    Allow { once: bool },
    Deny,
}

impl From<Answer> for Want {
    fn from(answer: Answer) -> Self {
        match answer {
            Answer::Allow { once } => Self::Allow { once },
            Answer::Deny => Self::Deny,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum AnswerError {
    /// Unknown, already resolved, expired or the run is over.
    NotFound,
    Answered,
}

impl From<AnswerError> for io::Error {
    fn from(error: AnswerError) -> Self {
        match error {
            AnswerError::NotFound => io::Error::new(
                io::ErrorKind::NotFound,
                "permission request not found (unknown, expired or already resolved)",
            ),
            AnswerError::Answered => io::Error::new(
                io::ErrorKind::AlreadyExists,
                "permission request was already answered",
            ),
        }
    }
}

pub(crate) struct Entry {
    pub(crate) id: String,
    /// The agent's JSON-RPC id, echoed in the reply.
    pub(crate) rpc_id: Value,
    pub(crate) ask: Ask,
    deadline: Instant,
    answer: Option<Answer>,
}

impl Entry {
    /// A request decided on the spot, which never sits in a [`Book`].
    pub(crate) fn detached(rpc_id: Value, ask: Ask) -> Self {
        Self {
            id: "auto".to_owned(),
            rpc_id,
            ask,
            deadline: Instant::now(),
            answer: None,
        }
    }
}

pub(crate) enum Resolution {
    Answered(Answer),
    TimedOut,
}

#[derive(Default)]
struct BookInner {
    next: u64,
    entries: Vec<Entry>,
    closed: bool,
}

/// The pending permission requests of one run. The driver thread adds and settles them;
/// IPC handlers list and answer. A request leaves the book exactly once.
#[derive(Default)]
pub(crate) struct Book(Mutex<BookInner>);

impl Book {
    fn with<T>(&self, work: impl FnOnce(&mut BookInner) -> T) -> Option<T> {
        // A poisoned lock means a driver panic: callers treat None as "nothing there".
        self.0.lock().ok().map(|mut inner| work(&mut inner))
    }

    /// The request id, or `None` when the book is full or closed (the caller denies).
    pub(crate) fn add(&self, rpc_id: Value, ask: Ask, timeout: Duration) -> Option<String> {
        self.with(|inner| {
            if inner.closed || inner.entries.len() >= MAX_PENDING {
                return None;
            }
            inner.next += 1;
            let id = format!("p{}", inner.next);
            inner.entries.push(Entry {
                id: id.clone(),
                rpc_id,
                ask,
                deadline: Instant::now() + timeout,
                answer: None,
            });
            Some(id)
        })
        .flatten()
    }

    pub(crate) fn is_waiting(&self) -> bool {
        self.with(|inner| !inner.entries.is_empty())
            .unwrap_or(false)
    }

    pub(crate) fn list(&self) -> Vec<PendingPermission> {
        let now = Instant::now();
        self.with(|inner| {
            inner
                .entries
                .iter()
                .filter(|entry| entry.answer.is_none() && entry.deadline > now)
                .map(|entry| PendingPermission {
                    request_id: entry.id.clone(),
                    title: entry.ask.title.clone(),
                    kind: entry.ask.kind.clone(),
                    paths: entry.ask.paths.clone(),
                    options: entry.ask.options.clone(),
                    expires_in_ms: entry.deadline.saturating_duration_since(now).as_millis() as u64,
                })
                .collect()
        })
        .unwrap_or_default()
    }

    pub(crate) fn answer(&self, id: &str, answer: Answer) -> Result<(), AnswerError> {
        let now = Instant::now();
        self.with(|inner| {
            // Past its deadline the request is as good as denied, even before the sweep.
            let entry = inner
                .entries
                .iter_mut()
                .find(|entry| entry.id == id && entry.deadline > now)
                .ok_or(AnswerError::NotFound)?;
            if entry.answer.is_some() {
                return Err(AnswerError::Answered);
            }
            entry.answer = Some(answer);
            Ok(())
        })
        .unwrap_or(Err(AnswerError::NotFound))
    }

    /// Removes and returns what is answered or expired.
    pub(crate) fn settle(&self) -> Vec<(Entry, Resolution)> {
        let now = Instant::now();
        self.with(|inner| {
            let mut done = Vec::new();
            let mut index = 0;
            while index < inner.entries.len() {
                let entry = &inner.entries[index];
                let how = match entry.answer {
                    Some(answer) => Some(Resolution::Answered(answer)),
                    None if entry.deadline <= now => Some(Resolution::TimedOut),
                    None => None,
                };
                match how {
                    Some(how) => done.push((inner.entries.remove(index), how)),
                    None => index += 1,
                }
            }
            done
        })
        .unwrap_or_default()
    }

    /// Removes everything; `close` also refuses new requests (the run is over).
    pub(crate) fn drain(&self, close: bool) -> Vec<Entry> {
        self.with(|inner| {
            inner.closed |= close;
            std::mem::take(&mut inner.entries)
        })
        .unwrap_or_default()
    }
}

#[cfg(all(test, windows))]
mod tests {
    use std::fs;
    use std::process::Command;
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    static COUNTER: AtomicU32 = AtomicU32::new(0);

    /// A canonical temp directory with `wt` (the worktree) and `outside` inside it.
    struct Tmp(PathBuf);
    impl Tmp {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!(
                "forja-perm-{}-{}",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(dir.join("wt").join("src")).unwrap();
            fs::create_dir_all(dir.join("outside")).unwrap();
            fs::write(dir.join("wt").join("src").join("a.txt"), "a").unwrap();
            Self(dir)
        }
        fn wt(&self) -> PathBuf {
            self.0.join("wt")
        }
    }
    impl Drop for Tmp {
        fn drop(&mut self) {
            // Junctions first: remove_dir_all must not follow them.
            let _ = fs::remove_dir(self.0.join("wt").join("link"));
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn edit(paths: &[&str]) -> Value {
        let locations: Vec<Value> = paths.iter().map(|p| json!({"path": p})).collect();
        json!({"toolCall": {"title": "Write", "kind": "edit", "locations": locations},
               "options": [
                   {"optionId": "once", "kind": "allow_once"},
                   {"optionId": "always", "kind": "allow_always"},
                   {"optionId": "reject", "kind": "reject_once"}]})
    }

    fn verdict(mode: Mode, wt: &Path, params: &Value) -> Verdict {
        decide(mode, wt, &Ask::parse(params))
    }

    #[test]
    fn modes_parse_and_default_to_supervised() {
        assert_eq!(Mode::parse(None).unwrap(), Mode::Supervised);
        assert_eq!(Mode::parse(Some("auto_edits")).unwrap(), Mode::AutoEdits);
        assert_eq!(Mode::parse(Some("full_access")).unwrap(), Mode::FullAccess);
        for bad in ["", "Supervised", "full-access", "yolo"] {
            assert_eq!(
                Mode::parse(Some(bad)).unwrap_err().kind(),
                io::ErrorKind::InvalidInput
            );
        }
    }

    #[test]
    fn supervised_asks_everything_and_full_access_allows_everything() {
        let t = Tmp::new();
        let inside_edit = edit(&["src\\a.txt"]);
        let outside = json!({"toolCall": {"title": "rm", "kind": "execute"}, "options": []});
        for params in [&inside_edit, &outside] {
            assert_eq!(verdict(Mode::Supervised, &t.wt(), params), Verdict::Ask);
            assert_eq!(
                verdict(Mode::FullAccess, &t.wt(), params),
                Verdict::Allow("mode:full_access")
            );
        }
    }

    #[test]
    fn auto_edits_allows_only_provably_inside_edits() {
        let t = Tmp::new();
        let wt = t.wt();
        let abs = |rel: &str| wt.join(rel).to_string_lossy().into_owned();
        let allowed = [
            "src\\a.txt".to_owned(),
            "src/a.txt".to_owned(),
            "src\\new\\deep\\file.rs".to_owned(),
            "new.txt".to_owned(),
            abs("src\\a.txt"),
            abs("src\\not-yet.txt"),
            abs("src\\a.txt").to_uppercase(),
            abs("src\\a.txt").to_lowercase(),
            abs("src/a.txt").replace('\\', "/"),
        ];
        for path in &allowed {
            assert_eq!(
                verdict(Mode::AutoEdits, &wt, &edit(&[path])),
                Verdict::Allow("mode:auto_edits"),
                "{path}"
            );
        }
        let asked = [
            "..\\outside\\x.txt".to_owned(),
            "src\\..\\..\\outside\\x.txt".to_owned(),
            "src\\..\\a.txt".to_owned(), // `..` is never provable, even when it stays inside
            wt.parent()
                .unwrap()
                .join("outside\\x.txt")
                .to_string_lossy()
                .into_owned(),
            wt.to_string_lossy().into_owned(), // the root itself
            "\\Windows\\x.txt".to_owned(),
            "C:x.txt".to_owned(),
            "D:\\x.txt".to_owned(),
            "z:\\forja\\x.txt".to_owned(),
            "\\\\server\\share\\x.txt".to_owned(),
            "\\\\?\\UNC\\server\\share\\x.txt".to_owned(),
            "\\\\.\\C:\\x.txt".to_owned(),
            "src\\a.txt:stream".to_owned(),
            "src\\nul".to_owned(),
            "src\\trailing.".to_owned(),
            "file:///C:/x.txt".to_owned(),
            String::new(),
        ];
        for path in &asked {
            assert_eq!(
                verdict(Mode::AutoEdits, &wt, &edit(&[path])),
                Verdict::Ask,
                "{path:?}"
            );
        }
        // One bad path among good ones asks; no path at all asks.
        assert_eq!(
            verdict(
                Mode::AutoEdits,
                &wt,
                &edit(&["src\\a.txt", "..\\outside\\x"])
            ),
            Verdict::Ask
        );
        assert_eq!(verdict(Mode::AutoEdits, &wt, &edit(&[])), Verdict::Ask);
    }

    #[test]
    fn auto_edits_asks_for_other_kinds_and_paths_hidden_in_raw_input() {
        let t = Tmp::new();
        let wt = t.wt();
        let with_kind = |kind: &str| {
            let mut params = edit(&["src\\a.txt"]);
            params["toolCall"]["kind"] = json!(kind);
            params
        };
        for kind in [
            "delete", "move", "execute", "fetch", "other", "think", "weird",
        ] {
            assert_eq!(
                verdict(Mode::AutoEdits, &wt, &with_kind(kind)),
                Verdict::Ask,
                "{kind}"
            );
        }
        for kind in ["read", "search"] {
            assert_eq!(
                verdict(Mode::AutoEdits, &wt, &with_kind(kind)),
                Verdict::Allow("mode:auto_edits")
            );
        }
        // A second location, or an outside path in rawInput (any nesting), makes it ask.
        let mut hidden = edit(&["src\\a.txt"]);
        hidden["toolCall"]["rawInput"] = json!({"filepath": "..\\outside\\x.txt"});
        assert_eq!(verdict(Mode::AutoEdits, &wt, &hidden), Verdict::Ask);
        hidden["toolCall"]["rawInput"] = json!({"edits": [{"filePath": "D:\\x"}]});
        assert_eq!(verdict(Mode::AutoEdits, &wt, &hidden), Verdict::Ask);
        hidden["toolCall"]["rawInput"] = json!({"path": 7});
        assert_eq!(verdict(Mode::AutoEdits, &wt, &hidden), Verdict::Ask);
        // An inside rawInput path plus plain content text stays allowed.
        hidden["toolCall"]["rawInput"] = json!({"filepath": "src\\a.txt", "content": "..\\x"});
        assert_eq!(
            verdict(Mode::AutoEdits, &wt, &hidden),
            Verdict::Allow("mode:auto_edits")
        );
        // Unparseable requests ask.
        assert_eq!(
            verdict(Mode::AutoEdits, &wt, &json!({"toolCall": 5, "options": 7})),
            Verdict::Ask
        );
        // Too many paths prove nothing.
        let many: Vec<String> = (0..70).map(|n| format!("f{n}.txt")).collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        assert_eq!(verdict(Mode::AutoEdits, &wt, &edit(&many)), Verdict::Ask);
        // Repeated inside paths must not hide an outside one that was never examined.
        let mut padded = edit(&["src\\a.txt"; MAX_PROOF_PATHS + 1]);
        padded["toolCall"]["rawInput"] = json!({"path": "..\\outside\\x.txt"});
        assert_eq!(verdict(Mode::AutoEdits, &wt, &padded), Verdict::Ask);
    }

    #[test]
    fn a_junction_out_of_the_worktree_is_never_inside() {
        let t = Tmp::new();
        let link = t.0.join("wt").join("link");
        let made = Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(&link)
            .arg(t.0.join("outside"))
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        let wt = t.wt();
        for path in ["link\\x.txt", "link", "src\\..\\link\\x.txt"] {
            assert!(!inside(&wt, path), "{path}");
        }
        assert!(!inside(&wt, &link.join("x.txt").to_string_lossy()));
        assert!(inside(&wt, "src\\a.txt"));
    }

    #[test]
    fn the_worktrees_git_link_is_never_an_auto_edit() {
        let t = Tmp::new();
        let wt = t.wt();
        fs::write(wt.join(".git"), "gitdir: elsewhere\n").unwrap();
        for path in [".git", ".GIT", "src\\.git", ".git\\hooks\\pre-commit"] {
            assert!(!inside(&wt, path), "{path}");
        }
        let absolute = wt.join(".git").to_string_lossy().into_owned();
        assert!(!inside(&wt, &absolute));
        assert!(inside(&wt, ".github\\workflows\\ci.yml"));
        assert!(inside(&wt, ".gitignore"));
    }

    #[test]
    fn a_missing_worktree_proves_nothing() {
        let t = Tmp::new();
        assert!(!inside(&t.0.join("gone"), "a.txt"));
    }

    #[test]
    fn replies_pick_options_by_kind_and_never_allow_by_accident() {
        let options = |kinds: &[&str]| -> Vec<PermissionOption> {
            kinds
                .iter()
                .enumerate()
                .map(|(n, kind)| PermissionOption {
                    id: format!("id{n}"),
                    kind: (*kind).to_owned(),
                })
                .collect()
        };
        let full = options(&["allow_once", "allow_always", "reject_once"]);
        let picked = |(value, allowed): (Value, bool)| {
            (
                value["outcome"]["optionId"].as_str().map(str::to_owned),
                value["outcome"]["outcome"].as_str().unwrap().to_owned(),
                allowed,
            )
        };
        assert_eq!(
            picked(reply(&full, Want::Allow { once: true })),
            (Some("id0".into()), "selected".into(), true)
        );
        assert_eq!(
            picked(reply(&full, Want::Allow { once: false })),
            (Some("id1".into()), "selected".into(), true)
        );
        assert_eq!(
            picked(reply(&full, Want::Deny)),
            (Some("id2".into()), "selected".into(), false)
        );
        // No allow option: an allow becomes a denial.
        let reject_only = options(&["reject_always"]);
        assert_eq!(
            picked(reply(&reject_only, Want::Allow { once: true })),
            (Some("id0".into()), "selected".into(), false)
        );
        // allow_always alone is not used for a "once" answer.
        let always_only = options(&["allow_always"]);
        assert_eq!(
            picked(reply(&always_only, Want::Allow { once: true })),
            (None, "cancelled".into(), false)
        );
        assert_eq!(
            picked(reply(&[], Want::Deny)),
            (None, "cancelled".into(), false)
        );
        assert_eq!(
            picked(reply(&full, Want::Cancelled)),
            (None, "cancelled".into(), false)
        );
    }

    #[test]
    fn the_book_answers_once_expires_and_is_bounded() {
        let ask = Ask::parse(&edit(&["a.txt"]));
        let book = Book::default();
        let id = book
            .add(json!(0), ask.clone(), Duration::from_secs(60))
            .unwrap();
        assert_eq!(id, "p1");
        assert_eq!(book.list().len(), 1);
        assert_eq!(
            book.answer("nope", Answer::Deny),
            Err(AnswerError::NotFound)
        );
        assert_eq!(book.answer(&id, Answer::Allow { once: true }), Ok(()));
        assert_eq!(book.answer(&id, Answer::Deny), Err(AnswerError::Answered));
        assert!(book.list().is_empty(), "an answered request is not pending");
        let settled = book.settle();
        assert_eq!(settled.len(), 1);
        assert!(matches!(
            settled[0].1,
            Resolution::Answered(Answer::Allow { once: true })
        ));
        assert_eq!(book.answer(&id, Answer::Deny), Err(AnswerError::NotFound));

        // Expired requests settle as timed out and can no longer be answered.
        let late = book.add(json!(1), ask.clone(), Duration::ZERO).unwrap();
        assert_eq!(
            book.answer(&late, Answer::Allow { once: true }),
            Err(AnswerError::NotFound)
        );
        let settled = book.settle();
        assert!(matches!(settled[0].1, Resolution::TimedOut));

        // Bounded, and closing refuses more.
        for _ in 0..MAX_PENDING {
            assert!(
                book.add(json!(2), ask.clone(), Duration::from_secs(60))
                    .is_some()
            );
        }
        assert!(
            book.add(json!(3), ask.clone(), Duration::from_secs(60))
                .is_none()
        );
        assert_eq!(book.drain(true).len(), MAX_PENDING);
        assert!(book.add(json!(4), ask, Duration::from_secs(60)).is_none());
    }

    #[test]
    fn requests_are_bounded_and_redacted() {
        let long = "x".repeat(5000);
        let params = json!({"toolCall": {
            "title": format!("Write token=abc123 {long}"),
            "kind": "edit",
            "locations": [{"path": "a"}, {"path": "b"}, {"path": "c"}, {"path": "d"}, {"path": "e"}]},
            "options": (0..20).map(|n| json!({"optionId": format!("o{n}"), "kind": "allow_once"})).collect::<Vec<_>>()});
        let ask = Ask::parse(&params);
        assert!(ask.title.len() <= MAX_TITLE_BYTES);
        assert!(!ask.title.contains("abc123"), "{}", ask.title);
        assert_eq!(ask.paths.len(), MAX_SHOWN_PATHS);
        assert_eq!(ask.options.len(), MAX_OPTIONS);
    }
}
