//! HELDA: a project here and its twin on another machine, kept the same by
//! git over ssh, with no server between: sending pushes the branch that is
//! checked out straight into the other checkout, bringing fetches it from
//! there. Work not committed travels too, as a commit of its own
//! (`refs/helda/transfer`) laid over the other side's files, never on its
//! branch. Nothing is merged: when both sides have commits the other lacks,
//! it stops and says so. This computer runs the ssh; the other machine never
//! needs to reach back. `transfer.json` remembers each project's twin.

use super::git::run_env;
use super::remote::{self, Loc};
use super::run;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// The work not committed, as a commit on top of the branch.
const WIP: &str = "refs/helda/transfer";
/// What bringing fetched, before the branch moves to it.
const INCOMING: &str = "refs/helda/incoming";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Link {
    /// The folder on this computer.
    local: String,
    machine: String,
    /// The folder on that machine.
    folder: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct File {
    #[serde(default)]
    links: Vec<Link>,
}

fn path() -> PathBuf {
    crate::mods::app_dir().join("transfer.json")
}

fn load() -> File {
    std::fs::read_to_string(path()).ok().and_then(|text| serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()).unwrap_or_default()
}

/// A folder as links compare it: `/` between parts, none at the end; this
/// computer's Windows paths without regard to case.
fn norm(local: bool, folder: &str) -> String {
    let text = folder.replace('\\', "/");
    let text = text.trim_end_matches('/');
    if local && cfg!(windows) { text.to_lowercase() } else { text.to_owned() }
}

fn twin_in(file: &File, root: &Loc) -> Option<Loc> {
    match &root.machine {
        None => file.links.iter().find(|l| norm(true, &l.local) == norm(true, &root.text())).map(|l| Loc::new(Some(l.machine.clone()), &l.folder)),
        Some(machine) => file.links.iter().find(|l| &l.machine == machine && norm(false, &l.folder) == norm(false, &root.text())).map(|l| Loc::new(None, &l.local)),
    }
}

/// The other side of a project: its folder on another machine, or, for one there, on this computer.
pub fn twin(root: &Loc) -> Option<Loc> {
    twin_in(&load(), root)
}

fn link_in(file: &mut File, a: &Loc, b: &Loc) -> Result<(), String> {
    let (local, there) = match (&a.machine, &b.machine) {
        (None, Some(_)) => (a, b),
        (Some(_), None) => (b, a),
        _ => return Err("one side is this computer and the other another machine".into()),
    };
    let machine = there.machine.clone().unwrap_or_default();
    // Each folder has one twin.
    file.links.retain(|l| norm(true, &l.local) != norm(true, &local.text()) && !(l.machine == machine && norm(false, &l.folder) == norm(false, &there.text())));
    file.links.push(Link { local: local.text(), machine, folder: there.text() });
    Ok(())
}

/// Remembers that two folders are the same project: one here, one on another machine.
pub fn link(a: &Loc, b: &Loc) -> Result<(), String> {
    let mut file = load();
    link_in(&mut file, a, b)?;
    let text = serde_json::to_string_pretty(&file).map_err(|e| e.to_string())?;
    std::fs::write(path(), text + "\n").map_err(|e| format!("cannot write transfer.json: {e}"))
}

/// A side, for messages.
pub fn place(at: &Loc) -> String {
    match &at.machine {
        Some(machine) => format!("{machine}:{}", at.text()),
        None => format!("this computer ({})", at.text()),
    }
}

/// Where a project's twin goes when nobody said: a folder of the same name in the home there.
pub fn default_twin(root: &Loc, machine: Option<&str>) -> Option<String> {
    let name = root.path.file_name()?.to_string_lossy().into_owned();
    match machine {
        Some(_) => Some(format!("~/{name}")),
        None => Some(crate::mods::home().join(name).to_string_lossy().into_owned()),
    }
}

/// git at a side: what it printed, or what it said went wrong.
fn git_env(at: &Loc, args: &[&str], env: &[(&str, &str)]) -> Result<String, String> {
    let (ok, out, error) = run_env(at, args, env, remote::NETWORK)?;
    if ok {
        Ok(out.trim().to_owned())
    } else {
        Err(if error.is_empty() { format!("git {} failed on {}", args.first().copied().unwrap_or_default(), place(at)) } else { error })
    }
}

fn git(at: &Loc, args: &[&str]) -> Result<String, String> {
    git_env(at, args, &[])
}

fn has(at: &Loc, rev: &str) -> bool {
    git(at, &["rev-parse", "-q", "--verify", rev]).is_ok()
}

fn branch(at: &Loc) -> Option<String> {
    git(at, &["symbolic-ref", "--short", "-q", "HEAD"]).ok().filter(|b| !b.is_empty())
}

/// The tree of the files as they are now (those git ignores left out), made
/// in an index of its own: the checkout's index and branch are not touched.
fn work_tree(at: &Loc) -> Result<String, String> {
    let dir = git(at, &["rev-parse", "--git-dir"])?;
    let index = format!("{}/helda-transfer-index", dir.replace('\\', "/"));
    let env = [("GIT_INDEX_FILE", index.as_str())];
    git_env(at, &["read-tree", "HEAD"], &env)?;
    git_env(at, &["add", "-A"], &env)?;
    git_env(at, &["write-tree"], &env)
}

/// The work not committed, as a commit on top of the branch, kept at `WIP`. None: there is none.
fn snapshot(at: &Loc) -> Result<Option<String>, String> {
    let tree = work_tree(at)?;
    if tree == git(at, &["rev-parse", "HEAD^{tree}"])? {
        return Ok(None);
    }
    // Its author is nobody's: the commit never lands on a branch.
    let commit = git(at, &["-c", "user.name=Helda", "-c", "user.email=helda@localhost", "commit-tree", &tree, "-p", "HEAD", "-m", "helda: work in progress"])?;
    git(at, &["update-ref", WIP, &commit])?;
    Ok(Some(commit))
}

/// Makes the receiving side ready: nothing uncommitted there, except work
/// that already travelled (it is exactly what `WIP` holds there, so the other
/// side has it and went on from it), which is taken off.
fn settle(at: &Loc) -> Result<(), String> {
    let tree = work_tree(at)?;
    if tree == git(at, &["rev-parse", "HEAD^{tree}"])? {
        return Ok(());
    }
    if git(at, &["rev-parse", "-q", "--verify", &format!("{WIP}^{{tree}}")]).ok().as_deref() != Some(tree.as_str()) {
        return Err(format!("{} has changes that are not committed: commit or stash them there first", place(at)));
    }
    git(at, &["reset", "-q", "--hard", "HEAD"])?;
    git(at, &["clean", "-fdq"])?;
    Ok(())
}

/// A folder on another machine, ready: its full path, and whether nothing is
/// committed there yet. `make` (it receives): made when missing, a repository
/// when empty, and it lets a push update its files.
fn there(machine: &str, folder: &str, make: bool) -> Result<(String, bool), String> {
    const SCRIPT: &str = r#"case "$1" in "~") d=$HOME;; "~/"*) d="$HOME/${1#\~/}";; *) d=$1;; esac
if [ "$2" = make ]; then mkdir -p -- "$d" || exit 1; fi
cd -- "$d" 2>/dev/null || { echo "there is no folder $1" >&2; exit 1; }
command -v git >/dev/null 2>&1 || { echo "git is not installed" >&2; exit 1; }
if ! git rev-parse --git-dir >/dev/null 2>&1; then
  [ "$2" = make ] || { echo "$1 is not a git repository" >&2; exit 1; }
  [ -z "$(ls -A)" ] || { echo "$1 has files and is not a git repository" >&2; exit 1; }
  git init -q || exit 1
fi
if [ "$2" = make ]; then git config receive.denyCurrentBranch updateInstead || exit 1; fi
pwd -P
if git rev-parse -q --verify HEAD >/dev/null 2>&1; then echo old; else echo new; fi"#;
    let out = remote::sh(machine, SCRIPT, &[folder.to_owned(), if make { "make" } else { "keep" }.to_owned()], None, remote::READ)?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let mut lines = text.lines();
    match (out.ok, lines.next(), lines.next()) {
        (true, Some(path), Some(age)) if path.starts_with('/') => Ok((path.to_owned(), age == "new")),
        _ => Err(if out.stderr.is_empty() { format!("cannot prepare {folder} on {machine}") } else { format!("{machine}: {}", out.stderr) }),
    }
}

/// The receiving folder on this computer, ready: whether nothing is committed there yet.
fn here(folder: &Path) -> Result<bool, String> {
    std::fs::create_dir_all(folder).map_err(|e| format!("cannot make {}: {e}", folder.display()))?;
    let at = Loc::new(None, folder);
    if git(&at, &["rev-parse", "--git-dir"]).is_err() {
        if std::fs::read_dir(folder).map_err(|e| e.to_string())?.next().is_some() {
            return Err(format!("{} has files and is not a git repository", folder.display()));
        }
        git(&at, &["init", "-q"])?;
    }
    Ok(!has(&at, "HEAD"))
}

/// What a transfer did.
#[derive(Clone, Debug, PartialEq)]
pub struct Done {
    pub summary: String,
    /// Both sides, their paths in full.
    pub from: Loc,
    pub to: Loc,
    /// It had nothing before: the project arrived there for the first time.
    pub first: bool,
}

/// Makes `to` what `from` is: its checked out branch with its commits, and
/// its work not committed over the files. One of them is on this computer.
pub fn sync(from: &Loc, to: &Loc) -> Result<Done, String> {
    let (sending, machine) = match (&from.machine, &to.machine) {
        (None, Some(machine)) => (true, machine.clone()),
        (Some(machine), None) => (false, machine.clone()),
        _ => return Err("one side is this computer and the other another machine".into()),
    };
    let target = run::target(&machine)?;
    let (from, to, first) = if sending {
        let (folder, first) = there(&machine, &to.text(), true)?;
        (from.clone(), Loc::new(Some(machine.clone()), folder), first)
    } else {
        let (folder, empty) = there(&machine, &from.text(), false)?;
        if empty {
            return Err(format!("{machine}:{folder} has nothing committed yet"));
        }
        (Loc::new(Some(machine.clone()), folder), to.clone(), here(&to.path)?)
    };
    if !has(&from, "HEAD") {
        return Err(format!("{} has nothing committed yet", place(&from)));
    }
    let Some(branch) = branch(&from) else {
        return Err(format!("{} is on no branch (a detached HEAD): check a branch out first", place(&from)));
    };
    let wip = snapshot(&from)?;
    if !first {
        settle(&to)?;
    }
    let url = format!("{target}:{}", if sending { to.text() } else { from.text() });
    let behind = || format!("{} has commits that {} doesn't: bring them the other way first", place(&to), place(&from));
    if sending {
        let head = format!("HEAD:refs/heads/{branch}");
        let work = wip.as_ref().map(|commit| format!("+{commit}:{WIP}"));
        let mut args = vec!["push", "-q", url.as_str(), head.as_str()];
        args.extend(work.as_deref());
        git(&from, &args).map_err(|error| if error.contains("rejected") || error.contains("fast-forward") { behind() } else { error })?;
        // A new repository has nothing checked out; an old one may be on another branch.
        if first {
            git(&to, &["checkout", "-q", "-f", &branch])?;
        } else if self::branch(&to).as_deref() != Some(branch.as_str()) {
            git(&to, &["checkout", "-q", &branch])?;
        }
    } else {
        let head = format!("+refs/heads/{branch}:{INCOMING}");
        let work = wip.as_ref().map(|_| format!("+{WIP}:{WIP}"));
        let mut args = vec!["fetch", "-q", url.as_str(), head.as_str()];
        args.extend(work.as_deref());
        git(&to, &args)?;
        if first {
            git(&to, &["checkout", "-q", "-f", "-B", &branch, INCOMING])?;
        } else {
            if self::branch(&to).as_deref() != Some(branch.as_str()) {
                if has(&to, &format!("refs/heads/{branch}")) { git(&to, &["checkout", "-q", &branch])? } else { git(&to, &["checkout", "-q", "-b", &branch, INCOMING])? };
            }
            git(&to, &["merge", "-q", "--ff-only", INCOMING]).map_err(|_| behind())?;
        }
    }
    if wip.is_some() {
        // Over the files only: there too it is work not committed.
        git(&to, &["restore", &format!("--source={WIP}"), "--worktree", "--", "."])?;
    }
    let summary = format!("{branch} is now in {}{}", place(&to), if wip.is_some() { ", with the changes not committed" } else { "" });
    Ok(Done { summary, from, to, first })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_has_one_twin_found_from_either_side() {
        let mut file = File::default();
        let (here, there) = (Loc::new(None, "/work/app"), Loc::new(Some("vps".into()), "/srv/app"));
        link_in(&mut file, &there, &here).unwrap();
        assert_eq!(twin_in(&file, &here), Some(there.clone()));
        assert_eq!(twin_in(&file, &Loc::new(Some("vps".into()), "/srv/app/")), Some(here.clone()));
        assert_eq!(twin_in(&file, &Loc::new(Some("other".into()), "/srv/app")), None);
        // A new twin takes the old one's place.
        let moved = Loc::new(Some("vps".into()), "/home/dev/app");
        link_in(&mut file, &here, &moved).unwrap();
        assert_eq!((file.links.len(), twin_in(&file, &here)), (1, Some(moved)));
        assert_eq!(twin_in(&file, &there), None);
        assert!(link_in(&mut file, &here, &Loc::new(None, "/work/other")).is_err());
        assert!(sync(&here, &Loc::new(None, "/work/other")).is_err());
    }

    fn repo(name: &str) -> Loc {
        let dir = std::env::temp_dir().join(format!("helda-transfer-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let at = Loc::new(None, &dir);
        git(&at, &["init", "-q"]).unwrap();
        // Whatever this computer's git does to line ends, the files here stay as written.
        git(&at, &["config", "core.autocrlf", "false"]).unwrap();
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();
        std::fs::write(dir.join("gone.txt"), "x\n").unwrap();
        git(&at, &["add", "-A"]).unwrap();
        git(&at, &["-c", "user.name=T", "-c", "user.email=t@t", "commit", "-q", "-m", "first"]).unwrap();
        at
    }

    #[test]
    fn work_not_committed_becomes_a_commit_and_the_checkout_stays_as_it_was() {
        let at = repo("snapshot");
        assert_eq!(snapshot(&at).unwrap(), None);
        std::fs::write(at.path.join("a.txt"), "two\n").unwrap();
        std::fs::write(at.path.join("new.txt"), "n\n").unwrap();
        std::fs::remove_file(at.path.join("gone.txt")).unwrap();
        let before = git(&at, &["status", "--porcelain"]).unwrap();
        let commit = snapshot(&at).unwrap().unwrap();
        assert_eq!(git(&at, &["rev-parse", WIP]).unwrap(), commit);
        assert_eq!(git(&at, &["rev-parse", &format!("{commit}^")]).unwrap(), git(&at, &["rev-parse", "HEAD"]).unwrap());
        // Changed, added and removed files are all in it; the index and branch did not move.
        assert_eq!(git(&at, &["ls-tree", "--name-only", &commit]).unwrap().lines().collect::<Vec<_>>(), ["a.txt", "new.txt"]);
        assert_eq!(git(&at, &["status", "--porcelain"]).unwrap(), before);

        // A side that only has what travelled is cleaned; one with other work refuses.
        settle(&at).unwrap();
        assert_eq!(git(&at, &["status", "--porcelain"]).unwrap(), "");
        assert!(at.path.join("gone.txt").exists() && !at.path.join("new.txt").exists());
        std::fs::write(at.path.join("a.txt"), "three\n").unwrap();
        assert!(settle(&at).unwrap_err().contains("not committed"));
        assert_eq!(std::fs::read_to_string(at.path.join("a.txt")).unwrap(), "three\n");

        // Laid over a clean checkout, it is work not committed again.
        git(&at, &["reset", "-q", "--hard", "HEAD"]).unwrap();
        git(&at, &["restore", &format!("--source={WIP}"), "--worktree", "--", "."]).unwrap();
        assert_eq!(std::fs::read_to_string(at.path.join("a.txt")).unwrap(), "two\n");
        assert!(at.path.join("new.txt").exists() && !at.path.join("gone.txt").exists());
        assert_eq!(git(&at, &["rev-list", "--count", "HEAD"]).unwrap(), "1");
        std::fs::remove_dir_all(&at.path).unwrap();
    }
}
