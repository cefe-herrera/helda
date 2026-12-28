//! HELDA: what the git panel knows about a repository, read by running
//! `git` (here, or on the repository's machine) and parsing what it prints.
//! Nothing here draws.

use super::remote::{self, Loc};
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

/// The history shows this many commits at most.
const LOG: usize = 300;
/// A diff shows this many lines at most.
const DIFF: usize = 20_000;

#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    /// Relative to the repository's root, with `/`.
    pub path: String,
    /// git's letter: M, A, D, R, C, T, U; `?` for an untracked file.
    pub code: char,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Status {
    /// The branch, or how git names a detached HEAD.
    pub branch: String,
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    pub staged: Vec<Change>,
    /// Changed but not staged, untracked files last.
    pub unstaged: Vec<Change>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RefKind {
    Local,
    Remote,
    Tag,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Ref {
    pub kind: RefKind,
    pub name: String,
    pub sha: String,
    pub current: bool,
    /// The other checkout (`git worktree`) it is checked out in, as git
    /// writes the path; None when it is not, or is checked out here.
    pub worktree: Option<String>,
    /// Its last commit's subject.
    pub subject: String,
}

/// Where a commit's row draws the graph: columns, counted from the left.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Lanes {
    /// The commit's own dot.
    pub col: usize,
    /// Lines that cross the row without touching the commit.
    pub pass: Vec<usize>,
    /// Lines that come from above and end in the commit.
    pub into: Vec<usize>,
    /// Lines that leave the commit downwards, one per parent.
    pub out: Vec<usize>,
}

impl Lanes {
    /// How many columns the row needs.
    pub fn width(&self) -> usize {
        self.pass.iter().chain(&self.into).chain(&self.out).copied().max().unwrap_or(0).max(self.col) + 1
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Commit {
    pub sha: String,
    pub parents: Vec<String>,
    pub refs: String,
    pub subject: String,
    pub author: String,
    pub when: String,
    pub lanes: Lanes,
}

impl Commit {
    pub fn short(&self) -> &str {
        self.sha.get(..7).unwrap_or(&self.sha)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    pub root: Loc,
    pub status: Status,
    pub refs: Vec<Ref>,
    pub log: Vec<Commit>,
    pub stashes: usize,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DiffKind {
    /// A file's name, or a commit's heading.
    File,
    Hunk,
    Context,
    Added,
    Removed,
    Note,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DiffLine {
    pub kind: DiffKind,
    pub old: Option<u32>,
    pub new: Option<u32>,
    pub text: String,
}

/// What a diff pane shows.
#[derive(Clone, Debug, PartialEq)]
pub enum DiffOf {
    /// A file's changes: staged (index against HEAD) or not (work tree against index).
    File { path: String, staged: bool, untracked: bool },
    Commit(String),
    /// Everything a checkout changed since it left `base` (a branch): its
    /// commits and what isn't committed yet, files git doesn't follow left out.
    Since(String),
}

/// What git printed, whether or not it called that a success. On another
/// machine it may take `limit`; here it takes what it takes.
fn run_for(at: &Loc, args: &[&str], limit: Duration) -> Result<(bool, String, String), String> {
    run_env(at, args, &[], limit)
}

/// `run_for`, with variables set for git (a transfer's own index file).
pub(super) fn run_env(at: &Loc, args: &[&str], env: &[(&str, &str)], limit: Duration) -> Result<(bool, String, String), String> {
    if let Some(machine) = &at.machine {
        let mut all: Vec<String> = ["--no-optional-locks", "-c", "core.quotepath=false"].map(str::to_owned).to_vec();
        all.extend(args.iter().map(|a| (*a).to_owned()));
        let vars: Vec<String> = std::iter::once("GIT_TERMINAL_PROMPT=0".to_owned()).chain(env.iter().map(|(k, v)| format!("{k}={v}"))).collect();
        let out = remote::run(machine, "git", &all, Some(at.text()), &vars, None, limit)?;
        if out.code == 127 {
            return Err(format!("git is not installed on {machine}"));
        }
        return Ok((out.ok, String::from_utf8_lossy(&out.stdout).into_owned(), out.stderr));
    }
    let out = crate::spawn::command("git")
        .current_dir(&at.path)
        // Reading never takes the index lock from a commit running in a terminal.
        .arg("--no-optional-locks")
        .args(["-c", "core.quotepath=false"])
        .args(args)
        // A remote that wants a password fails instead of waiting for one nobody can type.
        .env("GIT_TERMINAL_PROMPT", "0")
        .envs(env.iter().copied())
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    Ok((out.status.success(), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).trim().to_owned()))
}

fn run(at: &Loc, args: &[&str]) -> Result<(bool, String, String), String> {
    run_for(at, args, remote::READ)
}

fn git(at: &Loc, args: &[&str]) -> Result<String, String> {
    git_for(at, args, remote::READ)
}

/// `git`, for what talks to a remote and may take a while.
fn git_for(at: &Loc, args: &[&str], limit: Duration) -> Result<String, String> {
    let (ok, out, error) = run_for(at, args, limit)?;
    if ok {
        Ok(out)
    } else {
        Err(if error.is_empty() { format!("git {} failed", args.first().copied().unwrap_or_default()) } else { error })
    }
}

/// `git status --porcelain=v1 -z --branch`.
pub fn parse_status(text: &str) -> Status {
    let mut status = Status::default();
    let mut fields = text.split('\0');
    let mut untracked = Vec::new();
    while let Some(entry) = fields.next() {
        if let Some(head) = entry.strip_prefix("## ") {
            let (names, counts) = match head.split_once(" [") {
                Some((names, counts)) => (names, counts.trim_end_matches(']')),
                None => (head, ""),
            };
            match names.split_once("...") {
                Some((branch, upstream)) => {
                    status.branch = branch.to_owned();
                    status.upstream = Some(upstream.to_owned());
                }
                None => status.branch = names.strip_prefix("No commits yet on ").unwrap_or(names).to_owned(),
            }
            for part in counts.split(", ") {
                if let Some(n) = part.strip_prefix("ahead ") {
                    status.ahead = n.parse().unwrap_or(0);
                } else if let Some(n) = part.strip_prefix("behind ") {
                    status.behind = n.parse().unwrap_or(0);
                }
            }
            continue;
        }
        if entry.len() < 4 {
            continue;
        }
        let mut codes = entry.chars();
        let (index, tree) = (codes.next().unwrap_or(' '), codes.next().unwrap_or(' '));
        let path = entry[3..].to_owned();
        // A rename or copy is followed by the path it came from.
        if matches!(index, 'R' | 'C') || matches!(tree, 'R' | 'C') {
            fields.next();
        }
        if index == '?' {
            untracked.push(Change { path, code: '?' });
            continue;
        }
        if index == '!' {
            continue;
        }
        // Both sides of a conflict show once, under the changes.
        let conflict = index == 'U' || tree == 'U' || (index == 'A' && tree == 'A') || (index == 'D' && tree == 'D');
        if conflict {
            status.unstaged.push(Change { path, code: 'U' });
            continue;
        }
        if index != ' ' {
            status.staged.push(Change { path: path.clone(), code: index });
        }
        if tree != ' ' {
            status.unstaged.push(Change { path, code: tree });
        }
    }
    status.unstaged.extend(untracked);
    status
}

/// `git for-each-ref` with the format `snapshot` asks for.
pub fn parse_refs(text: &str) -> Vec<Ref> {
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split('\u{1f}');
            let (full, sha, head, worktree) = (fields.next()?, fields.next()?, fields.next()?, fields.next().unwrap_or_default());
            let subject = fields.next().unwrap_or_default();
            let (kind, name) = if let Some(name) = full.strip_prefix("refs/heads/") {
                (RefKind::Local, name)
            } else if let Some(name) = full.strip_prefix("refs/remotes/") {
                (RefKind::Remote, name)
            } else {
                (RefKind::Tag, full.strip_prefix("refs/tags/")?)
            };
            // `origin/HEAD` only says which remote branch is the default.
            if kind == RefKind::Remote && name.ends_with("/HEAD") {
                return None;
            }
            let current = head == "*";
            let worktree = (kind == RefKind::Local && !current && !worktree.is_empty()).then(|| worktree.to_owned());
            Some(Ref { kind, name: name.to_owned(), sha: sha.to_owned(), current, worktree, subject: subject.to_owned() })
        })
        .collect()
}

/// `git log` with the format `snapshot` asks for, laid out as a graph.
pub fn parse_log(text: &str) -> Vec<Commit> {
    let mut commits: Vec<Commit> = text
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| {
            let mut fields = line.split('\u{1f}');
            let mut next = || fields.next().unwrap_or_default().to_owned();
            let (sha, parents) = (next(), next());
            Commit { sha, parents: parents.split_whitespace().map(str::to_owned).collect(), refs: next(), subject: next(), author: next(), when: next(), lanes: Lanes::default() }
        })
        .collect();
    lay_out(&mut commits);
    commits
}

/// Gives each commit its column and the lines of its row. A column is a
/// line waiting for one commit; children share their parent's line when
/// they can, so a straight history is one straight line.
pub fn lay_out(commits: &mut [Commit]) {
    let mut waiting: Vec<Option<String>> = Vec::new();
    let free = |waiting: &mut Vec<Option<String>>| match waiting.iter().position(Option::is_none) {
        Some(at) => at,
        None => {
            waiting.push(None);
            waiting.len() - 1
        }
    };
    for commit in commits {
        let into: Vec<usize> = waiting.iter().enumerate().filter(|(_, w)| w.as_deref() == Some(commit.sha.as_str())).map(|(i, _)| i).collect();
        let pass: Vec<usize> = waiting.iter().enumerate().filter(|(_, w)| w.as_deref().is_some_and(|w| w != commit.sha)).map(|(i, _)| i).collect();
        // A branch tip nobody waited for starts a new line.
        let col = into.first().copied().unwrap_or_else(|| free(&mut waiting));
        for &i in &into {
            waiting[i] = None;
        }
        let mut out = Vec::new();
        for (nth, parent) in commit.parents.iter().enumerate() {
            let at = match waiting.iter().position(|w| w.as_deref() == Some(parent.as_str())) {
                Some(at) => at,
                None => {
                    // The first parent continues the commit's own line.
                    let at = if nth == 0 && waiting.get(col).is_some_and(Option::is_none) { col } else { free(&mut waiting) };
                    waiting[at] = Some(parent.clone());
                    at
                }
            };
            out.push(at);
        }
        while waiting.last().is_some_and(Option::is_none) {
            waiting.pop();
        }
        commit.lanes = Lanes { col, pass, into, out };
    }
}

/// `git diff` or `git show` as lines with their numbers on each side.
pub fn parse_diff(text: &str) -> Vec<DiffLine> {
    let mut lines = Vec::new();
    let (mut old, mut new) = (0u32, 0u32);
    // Before the first file: a commit's heading. After a file's name: its header, until the first hunk.
    let (mut heading, mut header) = (true, false);
    let line = |kind, old, new, text: &str| DiffLine { kind, old, new, text: text.replace('\t', "    ") };
    for raw in text.lines() {
        if lines.len() >= DIFF {
            lines.push(line(DiffKind::Note, None, None, "The diff is longer than this; the rest is not shown."));
            break;
        }
        if let Some(names) = raw.strip_prefix("diff --git ") {
            let name = names.split_once(" b/").map_or(names, |(_, b)| b);
            lines.push(line(DiffKind::File, None, None, name));
            (heading, header) = (false, true);
        } else if raw.starts_with("@@") {
            let mut parts = raw.split(' ');
            let start = |part: Option<&str>| part.and_then(|p| p.get(1..)).and_then(|p| p.split(',').next()).and_then(|n| n.parse().ok()).unwrap_or(1);
            parts.next();
            (old, new) = (start(parts.next()), start(parts.next()));
            (heading, header) = (false, false);
            lines.push(line(DiffKind::Hunk, None, None, raw));
        } else if heading {
            if !raw.is_empty() {
                lines.push(line(DiffKind::File, None, None, raw));
            }
        } else if header {
            // Index lines and `---`/`+++` repeat the name; the rest says something (a binary file, a rename, a mode).
            if !(raw.starts_with("index ") || raw.starts_with("--- ") || raw.starts_with("+++ ")) {
                lines.push(line(DiffKind::Note, None, None, raw));
            }
        } else if let Some(text) = raw.strip_prefix('+') {
            lines.push(line(DiffKind::Added, None, Some(new), text));
            new += 1;
        } else if let Some(text) = raw.strip_prefix('-') {
            lines.push(line(DiffKind::Removed, Some(old), None, text));
            old += 1;
        } else if raw.starts_with('\\') {
            lines.push(line(DiffKind::Note, None, None, raw.trim_start_matches("\\ ")));
        } else {
            lines.push(line(DiffKind::Context, Some(old), Some(new), raw.strip_prefix(' ').unwrap_or(raw)));
            old += 1;
            new += 1;
        }
    }
    lines
}

pub fn diff(root: &Loc, of: &DiffOf) -> Result<Vec<DiffLine>, String> {
    let text = match of {
        DiffOf::Commit(sha) => git(root, &["show", "--no-color", "--no-ext-diff", "--date=relative", "--format=%h  %s%n%an, %ad", sha])?,
        // A file git does not follow yet is all new: compare it with nothing.
        // That comparison "fails" by design: it reports a difference.
        DiffOf::File { path, untracked: true, .. } => run(root, &["diff", "--no-color", "--no-ext-diff", "--no-index", "--", "/dev/null", path])?.1,
        DiffOf::File { path, staged: true, .. } => git(root, &["diff", "--no-color", "--no-ext-diff", "--cached", "--", path])?,
        DiffOf::File { path, .. } => git(root, &["diff", "--no-color", "--no-ext-diff", "--", path])?,
        DiffOf::Since(base) => {
            let from = git(root, &["merge-base", base, "HEAD"])?;
            git(root, &["diff", "--no-color", "--no-ext-diff", from.trim()])?
        }
    };
    Ok(parse_diff(&text))
}

/// What `root_of` says of a folder in no repository.
const OUTSIDE: &str = "This folder is not in a git repository.";
/// A folder shows this many repositories inside it at most.
const INSIDE: usize = 12;

pub fn root_of(dir: &Loc) -> Result<Loc, String> {
    let root = git(dir, &["rev-parse", "--show-toplevel"]).map_err(|error| {
        if error.contains("not a git repository") { OUTSIDE.to_owned() } else { error }
    })?;
    Ok(Loc::new(dir.machine.clone(), PathBuf::from(root.trim())))
}

fn status(root: &Loc) -> Result<Status, String> {
    Ok(parse_status(&git(root, &["status", "--porcelain=v1", "-z", "--branch", "--untracked-files=all"])?))
}

/// Everything the panel shows, for the repository `dir` is in.
pub fn snapshot(dir: &Loc) -> Result<Snapshot, String> {
    let root = root_of(dir)?;
    let status = status(&root)?;
    let refs = |format: &str| git(&root, &["for-each-ref", "--sort=-committerdate", format, "refs/heads", "refs/remotes", "refs/tags"]);
    // %(worktreepath) needs git 2.23; an older one lists the refs without it.
    let refs = parse_refs(&refs("--format=%(refname)%1f%(objectname:short)%1f%(HEAD)%1f%(worktreepath)%1f%(subject)")
        .or_else(|_| refs("--format=%(refname)%1f%(objectname:short)%1f%(HEAD)%1f%1f%(subject)"))?);
    // A repository without commits has no history yet.
    let log = git(&root, &["log", "--all", "--topo-order", "--date=relative", &format!("-n{LOG}"), "--format=%H%x1f%P%x1f%D%x1f%s%x1f%an%x1f%ad"])
        .map(|text| parse_log(&text))
        .unwrap_or_default();
    let stashes = git(&root, &["stash", "list", "--format=%H"]).map(|text| text.lines().count()).unwrap_or(0);
    Ok(Snapshot { root, status, refs, log, stashes })
}

/// What the panel reads of a folder: its repository, or, for a folder in
/// none (a front and a back side by side), one of the repositories inside it.
pub struct Reading {
    pub snapshot: Result<Snapshot, String>,
    /// The repositories inside a folder that is in none, each with how many
    /// files changed there. Empty for a folder in a repository.
    pub repos: Vec<(Loc, usize)>,
}

/// Reads `dir` for the panel; of the repositories inside it, `picked` when it is one, else the first.
pub fn read(dir: &Loc, picked: Option<&Loc>) -> Reading {
    let outside = match snapshot(dir) {
        Err(error) if error == OUTSIDE => error,
        snapshot => return Reading { snapshot, repos: Vec::new() },
    };
    let repos = repos_under(dir);
    let Some(shown) = picked.filter(|p| repos.contains(p)).or(repos.first()).cloned() else {
        return Reading { snapshot: Err(outside), repos: Vec::new() };
    };
    let snapshot = snapshot(&shown);
    let repos = repos
        .into_iter()
        .map(|repo| {
            let changed = match &snapshot {
                Ok(s) if repo == shown => s.status.staged.len() + s.status.unstaged.len(),
                _ => changed(&repo),
            };
            (repo, changed)
        })
        .collect();
    Reading { snapshot, repos }
}

/// How many files changed in a repository.
fn changed(root: &Loc) -> usize {
    status(root).map(|s| s.staged.len() + s.unstaged.len()).unwrap_or(0)
}

/// Folders that hold other people's code or what a build made: no project's repository is looked for in them.
fn heavy(name: &str) -> bool {
    name.starts_with('.') || matches!(name, "node_modules" | "target" | "dist" | "build" | "vendor" | "__pycache__")
}

/// The repositories inside a folder, one or two folders down, by name.
pub fn repos_under(dir: &Loc) -> Vec<Loc> {
    let mut names = match &dir.machine {
        None => repos_here(&dir.path),
        Some(machine) => {
            const SCRIPT: &str = r#"cd -- "$1" 2>/dev/null || exit 0
for d in */; do
  d=${d%/}; [ -d "$d" ] || continue
  case "$d" in node_modules|target|dist|build|vendor|__pycache__) continue;; esac
  if [ -e "$d/.git" ]; then echo "$d"; continue; fi
  for e in "$d"/*/; do
    e=${e%/}
    case "${e##*/}" in node_modules|target|dist|build|vendor|__pycache__) continue;; esac
    [ -e "$e/.git" ] && echo "$e"
  done
done"#;
            remote::sh(machine, SCRIPT, &[dir.text()], None, remote::READ).map(|out| String::from_utf8_lossy(&out.stdout).lines().map(str::to_owned).collect()).unwrap_or_default()
        }
    };
    names.sort_by_key(|name| name.to_lowercase());
    names.truncate(INSIDE);
    names.into_iter().map(|name| dir.join(name)).collect()
}

/// `repos_under` on this computer: each as its path from `dir`, with `/`.
fn repos_here(dir: &std::path::Path) -> Vec<String> {
    let folders = |dir: &std::path::Path| -> Vec<(String, PathBuf)> {
        let Ok(read) = std::fs::read_dir(dir) else { return Vec::new() };
        // A folder with hundreds of others is not a project's: only so many are looked at.
        read.flatten().filter(|e| e.path().is_dir()).map(|e| (e.file_name().to_string_lossy().into_owned(), e.path())).filter(|(name, _)| !heavy(name)).take(200).collect()
    };
    let mut found = Vec::new();
    for (name, path) in folders(dir) {
        if path.join(".git").exists() {
            found.push(name);
            continue;
        }
        found.extend(folders(&path).into_iter().filter(|(_, inner)| inner.join(".git").exists()).map(|(inner, _)| format!("{name}/{inner}")));
    }
    found
}

/// For the explorer: each changed file's letter by its full path, and `/`
/// for every folder with a change inside. A folder in no repository shows
/// those of the repositories inside it. Empty with none.
pub fn marks(dir: &Loc) -> HashMap<PathBuf, char> {
    let mut marks = HashMap::new();
    let roots = match root_of(dir) {
        Ok(root) => vec![root],
        Err(error) if error == OUTSIDE => repos_under(dir),
        Err(_) => Vec::new(),
    };
    for root in roots {
        let Ok(status) = status(&root) else { continue };
        // What is not staged yet says more about a file than what is.
        for change in status.staged.iter().chain(&status.unstaged) {
            let path = root.path.join(&change.path);
            for folder in path.ancestors().skip(1).take_while(|folder| folder.starts_with(&dir.path)) {
                marks.insert(folder.to_owned(), '/');
            }
            marks.insert(path, change.code);
        }
    }
    marks
}

/// Every file git tracks or would track under `root`, relative to it; None outside a repository.
pub fn files(root: &Loc) -> Option<Vec<String>> {
    let text = git(root, &["ls-files", "-z", "--cached", "--others", "--exclude-standard"]).ok()?;
    Some(text.split('\0').filter(|p| !p.is_empty()).map(str::to_owned).collect())
}

fn with_paths<'a>(args: &[&'a str], paths: &'a [String]) -> Vec<&'a str> {
    args.iter().copied().chain(["--"]).chain(paths.iter().map(String::as_str)).collect()
}

pub fn stage(root: &Loc, paths: &[String]) -> Result<(), String> {
    git(root, &with_paths(&["add", "-A"], paths)).map(drop)
}

pub fn unstage(root: &Loc, paths: &[String]) -> Result<(), String> {
    // Before the first commit there is no HEAD to reset to.
    git(root, &with_paths(&["reset", "-q"], paths)).or_else(|_| git(root, &with_paths(&["rm", "--cached", "-q", "-r"], paths))).map(drop)
}

/// Throws away what is not staged: a followed file goes back to the index's
/// version, a new file is deleted.
pub fn discard(root: &Loc, changes: &[Change]) -> Result<(), String> {
    let (new, followed): (Vec<&Change>, Vec<&Change>) = changes.iter().partition(|change| change.code == '?');
    let paths = |changes: &[&Change]| changes.iter().map(|change| change.path.clone()).collect::<Vec<_>>();
    if !followed.is_empty() {
        git(root, &with_paths(&["restore", "--worktree"], &paths(&followed)))?;
    }
    if !new.is_empty() {
        git(root, &with_paths(&["clean", "-f", "-q"], &paths(&new)))?;
    }
    Ok(())
}

pub fn commit(root: &Loc, message: &str) -> Result<(), String> {
    git(root, &["commit", "-q", "-m", message]).map(drop)
}

pub fn checkout(root: &Loc, branch: &str) -> Result<(), String> {
    git(root, &["switch", "-q", branch]).map(drop)
}

/// A new branch from where HEAD is, switched to.
pub fn create_branch(root: &Loc, name: &str) -> Result<(), String> {
    git(root, &["switch", "-q", "-c", name]).map(drop)
}

pub fn fetch(root: &Loc) -> Result<(), String> {
    git_for(root, &["fetch", "--all", "--prune", "-q"], remote::NETWORK).map(drop)
}

pub fn pull(root: &Loc) -> Result<(), String> {
    // Never open an editor for a merge message: nobody could close it.
    git_for(root, &["pull", "--no-edit", "-q"], remote::NETWORK).map(drop)
}

/// Pushes the branch; one that no remote knows yet goes to `origin` and follows it.
pub fn push(root: &Loc, has_upstream: bool) -> Result<(), String> {
    if has_upstream { git_for(root, &["push", "-q"], remote::NETWORK) } else { git_for(root, &["push", "-q", "-u", "origin", "HEAD"], remote::NETWORK) }.map(drop)
}

/// Puts every change away, new files too.
/// A new branch from what `root` has checked out, in a new checkout at `path`
/// (`git worktree add`, which makes the folders on the way). The branch gets
/// `-2`, `-3`… when its name is taken; the name it got comes back.
pub fn add_worktree(root: &Loc, branch: &str, path: &str, start: Option<&str>) -> Result<String, String> {
    let mut name = branch.to_owned();
    for n in 2..50 {
        if !run(root, &["show-ref", "--verify", "--quiet", &format!("refs/heads/{name}")])?.0 {
            break;
        }
        name = format!("{branch}-{n}");
    }
    let mut args = vec!["worktree", "add", "-b", name.as_str(), path];
    args.extend(start);
    git_for(root, &args, remote::NETWORK)?;
    Ok(name)
}

/// The branch checked out, None when HEAD is detached.
pub fn current_branch(root: &Loc) -> Option<String> {
    let name = git(root, &["rev-parse", "--abbrev-ref", "HEAD"]).ok()?;
    Some(name.trim().to_owned()).filter(|n| !n.is_empty() && n != "HEAD")
}

/// Whether a checkout has changes not committed (files git doesn't follow too).
pub fn dirty(root: &Loc) -> Result<bool, String> {
    Ok(!git(root, &["status", "--porcelain"])?.trim().is_empty())
}

/// How many commits `branch` has that `base` hasn't.
pub fn ahead(root: &Loc, base: &str, branch: &str) -> Result<u32, String> {
    Ok(git(root, &["rev-list", "--count", &format!("{base}..{branch}")])?.trim().parse().unwrap_or(0))
}

/// Merges a branch into what `root` has checked out (always a merge commit);
/// a conflict is undone and reported.
pub fn merge(root: &Loc, branch: &str) -> Result<(), String> {
    let (ok, out, error) = run_for(root, &["merge", "--no-ff", "--no-edit", branch], remote::NETWORK)?;
    if ok {
        return Ok(());
    }
    let _ = run(root, &["merge", "--abort"]);
    // git's own reason ("error: …", "CONFLICT …") over its closing line.
    let text = format!("{error}\n{out}");
    let why = text.lines().map(str::trim).find(|l| l.starts_with("error:") || l.starts_with("CONFLICT")).or_else(|| text.lines().map(str::trim).find(|l| !l.is_empty())).unwrap_or("");
    Err(format!("merging {branch} failed (undone): {}", why.trim_start_matches("error: ")))
}

/// Takes a checkout away (`git worktree remove`), with what it had.
pub fn remove_worktree(root: &Loc, path: &str) -> Result<(), String> {
    git(root, &["worktree", "remove", "--force", path]).map(|_| ())
}

pub fn delete_branch(root: &Loc, branch: &str) -> Result<(), String> {
    git(root, &["branch", "-D", branch]).map(|_| ())
}

/// Sends a branch to the `origin` remote and follows it there.
pub fn push_branch(root: &Loc, branch: &str) -> Result<(), String> {
    git_for(root, &["push", "-u", "origin", branch], remote::NETWORK).map(|_| ())
}

/// Where a checkout's own ignore list is (`info/exclude`, shared by its worktrees).
pub fn exclude_file(dir: &Loc) -> Option<String> {
    let out = git(dir, &["rev-parse", "--path-format=absolute", "--git-path", "info/exclude"]).ok()?;
    Some(out.trim().to_owned()).filter(|p| !p.is_empty())
}

pub fn stash(root: &Loc) -> Result<(), String> {
    git(root, &["stash", "push", "-u", "-q"]).map(drop)
}

pub fn stash_pop(root: &Loc) -> Result<(), String> {
    git(root, &["stash", "pop", "-q"]).map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_splits_staged_unstaged_untracked_and_reads_the_branch() {
        let text = "## main...origin/main [ahead 2, behind 1]\0M  staged.rs\0 M unstaged.rs\0MM both.rs\0R  new name.rs\0old name.rs\0?? fresh.txt\0UU clash.rs\0!! ignored.log\0";
        let status = parse_status(text);
        assert_eq!((status.branch.as_str(), status.upstream.as_deref(), status.ahead, status.behind), ("main", Some("origin/main"), 2, 1));
        let names = |changes: &[Change]| changes.iter().map(|c| format!("{}{}", c.code, c.path)).collect::<Vec<_>>();
        assert_eq!(names(&status.staged), ["Mstaged.rs", "Mboth.rs", "Rnew name.rs"]);
        assert_eq!(names(&status.unstaged), ["Munstaged.rs", "Mboth.rs", "Uclash.rs", "?fresh.txt"]);
    }

    #[test]
    fn status_names_a_branch_without_upstream_or_commits() {
        assert_eq!(parse_status("## feature/x\0").branch, "feature/x");
        assert_eq!(parse_status("## No commits yet on main\0").branch, "main");
        assert_eq!(parse_status("## HEAD (no branch)\0").branch, "HEAD (no branch)");
    }

    #[test]
    fn refs_are_sorted_into_kinds_and_the_remote_head_is_left_out() {
        let text = "refs/heads/main\u{1f}abc1234\u{1f}*\u{1f}/repo\u{1f}first\nrefs/heads/feat/x\u{1f}def5678\u{1f} \u{1f}/wt/x\u{1f}second\nrefs/heads/old\u{1f}bbb1111\u{1f} \u{1f}\u{1f}third\nrefs/remotes/origin/HEAD\u{1f}abc1234\u{1f} \u{1f}\u{1f}first\nrefs/remotes/origin/main\u{1f}abc1234\u{1f} \u{1f}\u{1f}first\nrefs/tags/v1.0\u{1f}aaa0000\u{1f} \u{1f}\u{1f}release\n";
        let refs = parse_refs(text);
        let seen: Vec<(RefKind, &str, bool, Option<&str>)> = refs.iter().map(|r| (r.kind, r.name.as_str(), r.current, r.worktree.as_deref())).collect();
        assert_eq!(seen, [
            (RefKind::Local, "main", true, None),
            (RefKind::Local, "feat/x", false, Some("/wt/x")),
            (RefKind::Local, "old", false, None),
            (RefKind::Remote, "origin/main", false, None),
            (RefKind::Tag, "v1.0", false, None),
        ]);
        assert_eq!(refs[1].subject, "second");
    }

    #[test]
    fn the_graph_branches_and_merges_in_columns() {
        // m merges b into the main line: m - a - root, with b beside a.
        let text = "m\u{1f}a b\u{1f}HEAD -> main\u{1f}merge\u{1f}Ana\u{1f}now\na\u{1f}root\u{1f}\u{1f}on main\u{1f}Ana\u{1f}1h\nb\u{1f}root\u{1f}\u{1f}on side\u{1f}Luis\u{1f}2h\nroot\u{1f}\u{1f}\u{1f}first\u{1f}Ana\u{1f}1d\n";
        let log = parse_log(text);
        let lanes = |at: usize| (log[at].lanes.col, log[at].lanes.pass.clone(), log[at].lanes.into.clone(), log[at].lanes.out.clone());
        assert_eq!((log[0].parents.len(), log[0].refs.as_str(), log[0].subject.as_str()), (2, "HEAD -> main", "merge"));
        assert_eq!(lanes(0), (0, vec![], vec![], vec![0, 1]));
        assert_eq!(lanes(1), (0, vec![1], vec![0], vec![0]));
        assert_eq!(lanes(2), (1, vec![0], vec![1], vec![0]));
        assert_eq!(lanes(3), (0, vec![], vec![0], vec![]));
        assert_eq!(log[2].lanes.width(), 2);
    }

    #[test]
    fn a_second_branch_tip_gets_its_own_column() {
        let text = "x\u{1f}root\u{1f}\u{1f}x\u{1f}A\u{1f}1h\ny\u{1f}root\u{1f}\u{1f}y\u{1f}A\u{1f}2h\nroot\u{1f}\u{1f}\u{1f}r\u{1f}A\u{1f}1d\n";
        let log = parse_log(text);
        assert_eq!((log[1].lanes.col, log[1].lanes.pass.clone(), log[1].lanes.out.clone()), (1, vec![0], vec![0]));
        assert_eq!((log[2].lanes.col, log[2].lanes.into.clone()), (0, vec![0]));
    }

    #[test]
    fn a_diff_numbers_both_sides() {
        let text = "diff --git a/src/a.rs b/src/a.rs\nindex 111..222 100644\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -3,3 +3,4 @@ fn main() {\n keep\n-old\n+new\n+more\n \tlast\n\\ No newline at end of file\n";
        let lines = parse_diff(text);
        let seen: Vec<(DiffKind, Option<u32>, Option<u32>, &str)> = lines.iter().map(|l| (l.kind, l.old, l.new, l.text.as_str())).collect();
        assert_eq!(seen, [
            (DiffKind::File, None, None, "src/a.rs"),
            (DiffKind::Hunk, None, None, "@@ -3,3 +3,4 @@ fn main() {"),
            (DiffKind::Context, Some(3), Some(3), "keep"),
            (DiffKind::Removed, Some(4), None, "old"),
            (DiffKind::Added, None, Some(4), "new"),
            (DiffKind::Added, None, Some(5), "more"),
            (DiffKind::Context, Some(5), Some(6), "    last"),
            (DiffKind::Note, None, None, "No newline at end of file"),
        ]);
        // A commit's heading comes before its first file.
        let shown = parse_diff("abc1234  fix it\nAna, 2 days ago\n\ndiff --git a/x b/x\nnew file mode 100644\nindex 000..111\n--- /dev/null\n+++ b/x\n@@ -0,0 +1 @@\n+hi\n");
        assert_eq!(shown.iter().map(|l| l.kind).collect::<Vec<_>>(), [DiffKind::File, DiffKind::File, DiffKind::File, DiffKind::Note, DiffKind::Hunk, DiffKind::Added]);
    }

    #[test]
    fn a_real_repository_stages_diffs_discards_and_commits() {
        let path = std::env::temp_dir().join(format!("helda-git-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(path.join("sub")).unwrap();
        let dir = Loc::new(None, &path);
        if git(&dir, &["init", "-q", "-b", "main"]).is_err() {
            return; // No git on this machine.
        }
        for (key, value) in [("user.name", "Helda Test"), ("user.email", "test@example.invalid"), ("commit.gpgsign", "false"), ("core.autocrlf", "false")] {
            git(&dir, &["config", key, value]).unwrap();
        }
        std::fs::write(path.join("a.txt"), "one\n").unwrap();
        let seen = snapshot(&dir).unwrap();
        let root = seen.root.clone();
        assert_eq!(seen.status.branch, "main");
        assert_eq!(seen.status.unstaged, [Change { path: "a.txt".into(), code: '?' }]);
        assert!(seen.log.is_empty());
        let new = diff(&root, &DiffOf::File { path: "a.txt".into(), staged: false, untracked: true }).unwrap();
        assert!(new.iter().any(|l| l.kind == DiffKind::Added && l.text == "one"));

        stage(&root, &["a.txt".into()]).unwrap();
        assert_eq!(snapshot(&dir).unwrap().status.staged, [Change { path: "a.txt".into(), code: 'A' }]);
        unstage(&root, &["a.txt".into()]).unwrap();
        assert!(snapshot(&dir).unwrap().status.staged.is_empty());

        stage(&root, &["a.txt".into()]).unwrap();
        commit(&root, "first").unwrap();
        let after = snapshot(&dir).unwrap();
        assert!(after.status.staged.is_empty() && after.status.unstaged.is_empty());
        assert_eq!(after.log[0].subject, "first");
        assert!(after.refs.iter().any(|r| r.kind == RefKind::Local && r.name == "main" && r.current));
        let shown = diff(&root, &DiffOf::Commit(after.log[0].sha.clone())).unwrap();
        assert!(shown.iter().any(|l| l.kind == DiffKind::Added && l.text == "one"));

        // A change and a new file: both show, both are marked, both can be thrown away.
        std::fs::write(path.join("a.txt"), "two\n").unwrap();
        std::fs::write(path.join("sub").join("b.txt"), "new\n").unwrap();
        let changed = diff(&root, &DiffOf::File { path: "a.txt".into(), staged: false, untracked: false }).unwrap();
        assert!(changed.iter().any(|l| l.kind == DiffKind::Removed && l.text == "one") && changed.iter().any(|l| l.kind == DiffKind::Added && l.text == "two"));
        let marked = marks(&dir);
        assert_eq!((marked.get(&root.path.join("a.txt")), marked.get(&root.path.join("sub/b.txt")), marked.get(&root.path.join("sub"))), (Some(&'M'), Some(&'?'), Some(&'/')));

        stash(&root).unwrap();
        let put_away = snapshot(&dir).unwrap();
        assert!(put_away.status.unstaged.is_empty() && put_away.stashes == 1);
        stash_pop(&root).unwrap();
        let unstaged = snapshot(&dir).unwrap().status.unstaged;
        assert_eq!(unstaged.len(), 2);
        discard(&root, &unstaged).unwrap();
        assert!(snapshot(&dir).unwrap().status.unstaged.is_empty());
        assert_eq!(std::fs::read_to_string(path.join("a.txt")).unwrap(), "one\n");
        assert!(!path.join("sub").join("b.txt").exists());

        create_branch(&root, "side").unwrap();
        assert_eq!(snapshot(&dir).unwrap().status.branch, "side");
        checkout(&root, "main").unwrap();
        assert_eq!(snapshot(&dir).unwrap().status.branch, "main");
        assert!(snapshot(&Loc::new(None, std::env::temp_dir().join("helda-surely-not-a-repo-dir-xyz"))).is_err());
        std::fs::remove_dir_all(&path).unwrap();
    }

    #[test]
    fn a_folder_in_no_repository_offers_those_inside_it() {
        let dir = std::env::temp_dir().join(format!("helda-git-inside-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for repo in ["front", "Back", "apps/api", "node_modules/dep", ".cache/x", "front/packages/inner"] {
            std::fs::create_dir_all(dir.join(repo).join(".git")).unwrap();
        }
        std::fs::create_dir_all(dir.join("docs/notes")).unwrap();
        let found: Vec<String> = repos_under(&Loc::new(None, &dir)).iter().map(|r| r.path.strip_prefix(&dir).unwrap().to_string_lossy().replace('\\', "/")).collect();
        // By name; what is inside a repository, hidden or others' code is not a project of this folder.
        assert_eq!(found, ["apps/api", "Back", "front"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
