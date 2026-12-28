//! HELDA: tasks for agents. A task is work given to one agent or to a team,
//! each member with a role, on this computer or another machine, and in its
//! own git checkout (`git worktree`) when the folder is a repository.
//!
//! What can run (agents), who does what (roles) and how people work together
//! (teams) are files in the app's home that people and agents edit:
//! `agents.json`, `roles/*.md`, `teams/*.json`. Started tasks are kept in
//! `tasks.json`.

use super::git;
use super::remote::{self, Loc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Where checkouts go when settings.json says nothing (as the worktree mod).
const WORKTREES: &str = "~/.herdr/worktrees";

/// How an agent is given its task.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mode {
    /// As its last argument: `claude "…"`.
    Arg,
    /// Typed into its terminal once it runs.
    Send,
    /// In place of `{task}` in its command.
    Inline,
}

/// A program that can work on a task.
#[derive(Clone, Debug, PartialEq)]
pub struct AgentDef {
    pub argv: Vec<String>,
    pub mode: Mode,
}

impl AgentDef {
    /// The command to start, and the text to type once it runs (Send).
    pub fn command(&self, prompt: &str) -> (Vec<String>, Option<String>) {
        match self.mode {
            Mode::Arg => (self.argv.iter().cloned().chain([prompt.to_owned()]).collect(), None),
            Mode::Inline => (self.argv.iter().map(|a| a.replace("{task}", prompt)).collect(), None),
            Mode::Send => (self.argv.clone(), Some(prompt.to_owned())),
        }
    }
}

#[derive(Deserialize)]
struct AgentFile {
    argv: Vec<String>,
    #[serde(default)]
    task: Option<String>,
}

/// Every agent: the ones Helda knows how to start (`programs`), then
/// `agents.json`'s, which add to them and win.
pub fn agents(known: &[(String, Vec<String>)]) -> BTreeMap<String, AgentDef> {
    let mut all: BTreeMap<String, AgentDef> = known
        .iter()
        .filter(|(_, run)| !run.is_empty())
        .map(|(key, run)| (key.clone(), AgentDef { argv: run.clone(), mode: Mode::Arg }))
        .collect();
    if let Some(mine) = read_json::<BTreeMap<String, AgentFile>>(&home().join("agents.json")) {
        for (key, file) in mine {
            if file.argv.is_empty() {
                continue;
            }
            let mode = if file.argv.iter().any(|a| a.contains("{task}")) {
                Mode::Inline
            } else if file.task.as_deref() == Some("send") {
                Mode::Send
            } else {
                Mode::Arg
            };
            all.insert(key, AgentDef { argv: file.argv, mode });
        }
    }
    all
}

/// A responsibility: what a member is told besides the task, and who does it
/// by default.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Role {
    pub name: String,
    pub agent: Option<String>,
    pub machine: Option<String>,
    pub text: String,
}

/// A role file: optional `---` lines with `agent:` and `machine:`, then the text.
pub fn parse_role(name: &str, file: &str) -> Role {
    let mut role = Role { name: name.to_owned(), ..Role::default() };
    let file = file.replace("\r\n", "\n");
    let body = match file.strip_prefix("---\n").and_then(|rest| rest.split_once("\n---")) {
        Some((head, body)) => {
            for line in head.lines() {
                let Some((key, value)) = line.split_once(':') else { continue };
                let value = value.trim().trim_matches('"').to_owned();
                match key.trim() {
                    "agent" if !value.is_empty() => role.agent = Some(value),
                    "machine" => role.machine = Some(value),
                    _ => {}
                }
            }
            body.trim_start_matches('-').to_owned()
        }
        None => file,
    };
    role.text = body.trim().to_owned();
    role
}

pub fn roles() -> BTreeMap<String, Role> {
    files(&home().join("roles"), "md").into_iter().map(|(name, text)| (name.clone(), parse_role(&name, &text))).collect()
}

/// One place in a team.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Seat {
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// "" for this computer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
    /// Roles that finish before this one starts (it starts from their work).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub after: Vec<String>,
    /// It leads: it asks Helda for helpers (`.helda/requests/`) and follows them (`.helda/team.md`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub lead: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct Team {
    #[serde(default)]
    pub members: Vec<Seat>,
}

pub fn teams() -> BTreeMap<String, Team> {
    files(&home().join("teams"), "json")
        .into_iter()
        .filter_map(|(name, text)| Some((name, serde_json::from_str::<Team>(&text).ok().filter(|t| !t.members.is_empty())?)))
        .collect()
}

const ROLES: &[(&str, &str)] = &[
    ("implementer", "---\n# agent: claude\n# machine: vps\n---\nYou implement the task: change the code, keep it building, and run the tests that cover what you touched.\nCommit your work on your branch with clear messages. When you finish, write what you changed and why in your notes file.\n"),
    ("frontend", "---\n# agent: claude\n---\nYou own the user interface: screens, components, styles and their tests. Leave the server and the data layer to the backend member; if you need something from them, write it in your notes file.\nCommit your work on your branch.\n"),
    ("backend", "---\n# agent: codex\n---\nYou own the server side: APIs, data, background jobs and their tests. Leave the interface to the frontend member; describe every API you add or change in your notes file.\nCommit your work on your branch.\n"),
    ("tester", "---\n# agent: codex\n---\nYou write the tests for the task: what it should do, its edge cases and its failures. Don't change the code under test; when a test shows a bug, write it down in your notes file.\nCommit your tests on your branch.\n"),
    ("director", "---\n# agent: claude\n---\nYou lead this task. Read the code, split the work into parts that can be done apart, and ask Helda for a helper for each (see \"You lead\" below). Follow them in .helda/team.md, read their notes, merge their branches into yours when they finish, check the result builds and passes its tests, and fix what is left yourself.\n"),
    ("reviewer", "---\n# agent: claude\n---\nYou review the repository for the task: read the code it touches, look for bugs, missing cases and risky changes. Don't rewrite; list each finding with its file and line in your notes file.\n"),
];

const TEAMS: &[(&str, &str)] = &[
    ("fullstack", "{\n  \"members\": [\n    { \"role\": \"frontend\" },\n    { \"role\": \"backend\" },\n    { \"role\": \"tester\" }\n  ]\n}\n"),
    ("build-and-test", "{\n  \"members\": [\n    { \"role\": \"implementer\" },\n    { \"role\": \"tester\" }\n  ]\n}\n"),
    ("directed", "{\n  \"members\": [\n    { \"role\": \"director\", \"lead\": true }\n  ]\n}\n"),
    ("build-then-review", "{\n  \"members\": [\n    { \"role\": \"implementer\" },\n    { \"role\": \"reviewer\", \"after\": [\"implementer\"] }\n  ]\n}\n"),
];

/// Writes example roles and teams the first time (a folder that exists is the
/// person's, and is never touched).
pub fn install_examples() {
    for (folder, files, ext) in [("roles", ROLES, "md"), ("teams", TEAMS, "json")] {
        let dir = home().join(folder);
        if dir.exists() || std::fs::create_dir_all(&dir).is_err() {
            continue;
        }
        for (name, text) in files {
            let _ = std::fs::write(dir.join(format!("{name}.{ext}")), text);
        }
    }
}

/// One member of a started task.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Member {
    pub role: String,
    pub agent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
    /// The folder its checkout is made from, on its machine.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub from: String,
    /// Where it works (its checkout), as its machine writes it; empty while it is made.
    #[serde(default)]
    pub folder: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// The branch its checkout started from (what its changes are compared with).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// The repository its checkout belongs to (its main checkout), on its machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    /// Its notes file, relative to its folder.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub notes: String,
    /// Roles it waits for.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub after: Vec<String>,
    /// It leads the task (asks for helpers).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub lead: bool,
    /// Its own part, when a lead asked for it (the task is the whole).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<String>,
    /// The branch its checkout starts from (a lead's helpers start from the lead's).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<String>,
    /// Its terminal's address, once started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal: Option<String>,
    /// The space its tab is in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub space: Option<String>,
    /// It was seen working (so idle afterwards means finished).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub worked: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Its checkout is being made (it waited for others).
    #[serde(skip)]
    pub starting: bool,
    /// When its terminal was started here (core reports it a moment later).
    #[serde(skip)]
    pub started: Option<std::time::Instant>,
}

impl Member {
    /// It hasn't started yet: it waits for others, or for room on its machine.
    pub fn pending(&self) -> bool {
        self.terminal.is_none() && self.error.is_none() && !self.starting
    }
}

/// Whether a member is through with its part: its agent said done, ended, or
/// went idle after working.
pub fn finished(status: &str, worked: bool) -> bool {
    matches!(status, "done" | "ended") || (status == "idle" && worked)
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Task {
    pub id: String,
    pub title: String,
    pub text: String,
    /// The folder it was started from, and its machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
    pub folder: String,
    /// The team's name, or none for one agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<String>,
    /// ms since the epoch.
    pub created: u64,
    pub members: Vec<Member>,
    /// The space it opened, on its machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub space: Option<String>,
    /// Checkouts are being made.
    #[serde(default)]
    pub preparing: bool,
    /// What the last action said (a merge, a pull request, an error).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// A merge, pull request or discard is running.
    #[serde(skip)]
    pub busy: bool,
}

#[derive(Default, Serialize, Deserialize)]
struct Store {
    #[serde(default)]
    tasks: Vec<Task>,
}

pub fn load() -> Vec<Task> {
    read_json::<Store>(&home().join("tasks.json")).map(|s| s.tasks).unwrap_or_default()
}

pub fn save(tasks: &[Task]) {
    let store = Store { tasks: tasks.to_vec() };
    if let Ok(text) = serde_json::to_string_pretty(&store) {
        let path = home().join("tasks.json");
        let temp = path.with_extension("json.tmp");
        if std::fs::write(&temp, text).is_ok() {
            let _ = std::fs::rename(&temp, &path);
        }
    }
}

/// A short name for branches and folders: lowercase words joined by dashes.
pub fn slug(text: &str) -> String {
    let mut out = String::new();
    for word in text.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()) {
        if out.len() >= 32 {
            break;
        }
        if !out.is_empty() {
            out.push('-');
        }
        out.extend(word.chars().filter(char::is_ascii_alphanumeric).map(|c| c.to_ascii_lowercase()));
    }
    let out = out.trim_matches('-').to_owned();
    if out.is_empty() { "task".into() } else { out }
}

/// A title from the task's first line.
pub fn title_of(text: &str) -> String {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("task");
    let mut title: String = line.chars().take(60).collect();
    if line.chars().count() > 60 {
        title.push('…');
    }
    title
}

/// A member that finished before another starts: its role, branch and notes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Before {
    pub role: String,
    pub branch: Option<String>,
    pub notes: String,
}

/// What a member reads first: its role, the team, the task, and the work of
/// those it waited for.
pub fn brief(task: &Task, member: &Member, role: Option<&Role>, notes: &str, before: &[Before], start: Option<&str>, lead: &str) -> String {
    let mut out = format!("# Task: {}\n\n", task.title);
    if let Some(role) = role.filter(|r| !r.text.is_empty()) {
        out += &format!("## Your role: {}\n\n{}\n\n", member.role, role.text);
    }
    if task.members.len() > 1 {
        out += "## Your team\n\nEach member works in its own checkout and branch; Helda shows them side by side.\n\n";
        for other in &task.members {
            let you = if other.role == member.role { " (you)" } else { "" };
            let branch = other.branch.as_deref().map(|b| format!(", branch `{b}`")).unwrap_or_default();
            out += &format!("- {}{you}: {}{branch}\n", other.role, other.agent);
        }
        out += "\n";
    }
    match &member.job {
        Some(job) => out += &format!("## Your part\n\n{}\n\n## The whole task (your lead's)\n\n{}\n\n", job.trim(), task.text.trim()),
        None => out += &format!("## The task\n\n{}\n\n", task.text.trim()),
    }
    if !lead.is_empty() {
        out += lead;
    }
    if !before.is_empty() {
        out += "## Before you\n\n";
        if let Some(start) = start {
            out += &format!("Your checkout starts from `{start}`, with that work in it.");
            let others: Vec<String> = before.iter().filter_map(|b| b.branch.clone()).filter(|b| b != start).collect();
            if !others.is_empty() {
                out += &format!(" Merge the others' work first: `git merge {}`.", others.join(" "));
            }
            out += "\n\n";
        }
        for b in before {
            let branch = b.branch.as_deref().map(|b| format!(" (branch `{b}`)")).unwrap_or_default();
            let notes = if b.notes.trim().is_empty() { "(no notes)".to_owned() } else { b.notes.trim().to_owned() };
            out += &format!("### {}{branch}\n\n{notes}\n\n", b.role);
        }
    }
    out += &format!("## Notes\n\nWrite what you did, what is left and anything the others need in `{notes}`.\n");
    out
}

/// The prompt an agent is started with: short, so it fits any command line.
pub fn prompt(brief_file: &str) -> String {
    format!("Read {brief_file}: it has your task and your role. Do the task.")
}

/// Where a member works, once made.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Prepared {
    pub folder: String,
    pub branch: Option<String>,
    pub base: Option<String>,
    pub repo: Option<String>,
    /// Its brief and notes files, relative to the folder.
    pub brief: String,
    pub notes: String,
}

/// Makes a member's place to work and writes its brief: a new checkout on a
/// branch of its own when `folder` is in a repository (from `start`, else what
/// is checked out there), else `folder` itself. Blocks: run it off the
/// window's thread.
pub fn prepare(from: &Loc, task: &Task, member: &Member, role: Option<&Role>, worktrees: &str, start: Option<&str>, before: &[Before], lead: &str) -> Result<Prepared, String> {
    let slug = slug(&task.title);
    let role_slug = slug_or(&member.role, "agent");
    let (folder, branch, base, repo) = match git::root_of(from) {
        Ok(root) => {
            let repo = root.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "repo".into());
            let dir = expand(worktrees, from.machine.as_deref())?;
            let path = format!("{}/{repo}/{slug}-{role_slug}-{}", dir.trim_end_matches('/'), &task.id[task.id.len().saturating_sub(4)..]);
            let base = start.map(str::to_owned).or_else(|| git::current_branch(&root));
            let branch = git::add_worktree(&root, &format!("task/{slug}/{role_slug}"), &path, start)?;
            let checkout = Loc::new(from.machine.clone(), &path);
            if let Some(exclude) = git::exclude_file(&checkout) {
                ignore_notes(from.machine.as_deref(), &exclude);
            }
            (path, Some(branch), base, Some(root.text()))
        }
        Err(e) if e.contains("not in a git repository") => (from.text(), None, None, None),
        Err(e) => return Err(e),
    };
    // In a shared folder each member has its own brief and notes.
    let (brief_file, notes) = if branch.is_some() {
        (".helda/task.md".to_owned(), ".helda/notes.md".to_owned())
    } else {
        (format!(".helda/{slug}-{role_slug}.md"), format!(".helda/{slug}-{role_slug}-notes.md"))
    };
    let mut task = task.clone();
    if let Some(me) = task.members.iter_mut().find(|m| m.role == member.role) {
        me.branch = branch.clone();
    }
    let text = brief(&task, member, role, &notes, before, start, lead);
    write(from.machine.as_deref(), &format!("{}/{brief_file}", folder.trim_end_matches(['/', '\\'])), text.as_bytes())?;
    Ok(Prepared { folder, branch, base, repo, brief: brief_file, notes })
}

/// What a lead is told about asking for helpers, with who can help.
pub fn lead_brief(agents: &[String], roles: &[String]) -> String {
    let mut out = String::from("## You lead\n\n");
    out += "Ask Helda for a helper by writing a JSON file in `.helda/requests/` (any name ending in `.json`, one per helper):\n\n";
    out += "```json\n{ \"role\": \"backend\", \"task\": \"What this helper does, with everything it needs to know\", \"agent\": \"codex\", \"after\": [\"other-role\"] }\n```\n\n";
    out += "Only `task` is needed. `role` names the helper (and gives it that role's instructions when one exists); `agent` picks who does it (default: the same as you); `machine` where (default: here); `after` makes it wait for other helpers.\n";
    out += "Each helper gets its own checkout and branch, starting from your branch as it is when it starts: commit what they need first. Helda picks requests up within seconds and renames each to `.json.taken`.\n\n";
    out += "`.helda/team.md` is kept up to date by Helda: every member's status (working, needs you, done, ended, failed), branch, folder and notes file. Read it to follow them. Their branches are in this repository: merge one with `git merge <branch>` when it is done.\n\n";
    if !agents.is_empty() {
        out += &format!("Agents: {}.\n", agents.join(", "));
    }
    if !roles.is_empty() {
        out += &format!("Roles with instructions: {}.\n", roles.join(", "));
    }
    out += "\n";
    out
}

/// A helper a lead asked for (`.helda/requests/*.json`).
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct Request {
    pub task: String,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub machine: Option<String>,
    #[serde(default)]
    pub after: Vec<String>,
}

/// Takes the requests a lead left in its folder (renaming each to `.taken`):
/// (file name, its text). Blocks.
pub fn take_requests(machine: Option<&str>, folder: &str) -> Vec<(String, String)> {
    let dir = format!("{}/.helda/requests", folder.trim_end_matches(['/', '\\']));
    match machine {
        Some(m) => {
            const SCRIPT: &str = r#"cd "$1" 2>/dev/null || exit 0
for f in *.json; do [ -f "$f" ] || continue; printf '%s\001' "$f"; cat -- "$f"; printf '\002'; mv -f -- "$f" "$f.taken"; done"#;
            let Ok(out) = remote::sh(m, SCRIPT, &[dir], None, remote::READ) else { return Vec::new() };
            String::from_utf8_lossy(&out.stdout)
                .split('\u{2}')
                .filter_map(|item| item.split_once('\u{1}').map(|(name, text)| (name.to_owned(), text.to_owned())))
                .collect()
        }
        None => {
            let Ok(entries) = std::fs::read_dir(&dir) else { return Vec::new() };
            let mut out = Vec::new();
            for path in entries.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "json")) {
                let Ok(text) = std::fs::read_to_string(&path) else { continue };
                let mut taken = path.clone().into_os_string();
                taken.push(".taken");
                let _ = std::fs::rename(&path, taken);
                out.push((path.file_name().unwrap_or_default().to_string_lossy().into_owned(), text));
            }
            out.sort();
            out
        }
    }
}

/// `.helda/team.md` for a lead: who is doing what.
pub fn team_page(task: &Task, statuses: &[&str]) -> String {
    let mut out = format!("# Team for: {}\n\nWritten by Helda; it changes as members do.\n\n", task.title);
    for (m, status) in task.members.iter().zip(statuses) {
        let status = match *status {
            "blocked" => "needs you",
            s => s,
        };
        out += &format!("## {}{}\n\n- status: {status}\n- agent: {}\n", m.role, if m.lead { " (lead)" } else { "" }, m.agent);
        if let Some(b) = &m.branch {
            out += &format!("- branch: `{b}`\n");
        }
        if !m.folder.is_empty() {
            out += &format!("- folder: `{}`\n", m.folder);
        }
        if !m.notes.is_empty() && !m.folder.is_empty() {
            out += &format!("- notes: `{}/{}`\n", m.folder.trim_end_matches(['/', '\\']), m.notes);
        }
        if !m.after.is_empty() {
            out += &format!("- after: {}\n", m.after.join(", "));
        }
        if let Some(job) = &m.job {
            out += &format!("- part: {}\n", job.lines().next().unwrap_or_default());
        }
        if let Some(e) = &m.error {
            out += &format!("- error: {e}\n");
        }
        out += "\n";
    }
    out
}

/// Writes a file in a member's folder (relative path). Blocks.
pub fn write_in(machine: Option<&str>, folder: &str, file: &str, text: &str) -> Result<(), String> {
    write(machine, &format!("{}/{file}", folder.trim_end_matches(['/', '\\'])), text.as_bytes())
}

/// How many task members may run at once on each machine (settings.json's
/// `tasks.max_running`: machine names, `local` for this computer, `*` for the
/// rest); None: no limit.
pub fn max_running() -> BTreeMap<String, usize> {
    read_json::<serde_json::Value>(&crate::settings::path())
        .and_then(|v| v.get("tasks")?.get("max_running")?.as_object().cloned())
        .map(|o| o.into_iter().filter_map(|(k, v)| Some((k, v.as_u64()? as usize))).collect())
        .unwrap_or_default()
}

/// The limit for one machine (None: this computer).
pub fn limit_for(limits: &BTreeMap<String, usize>, machine: Option<&str>) -> Option<usize> {
    limits.get(machine.unwrap_or("local")).or_else(|| limits.get("*")).copied()
}

/// A member's notes, as it left them ("" when it wrote none). Blocks.
pub fn read_notes(machine: Option<&str>, folder: &str, notes: &str) -> String {
    let path = format!("{}/{notes}", folder.trim_end_matches(['/', '\\']));
    let bytes = match machine {
        Some(m) => match remote::read(m, &path, 256 * 1024) {
            Ok(remote::Read::Text(bytes)) => bytes,
            _ => return String::new(),
        },
        None => std::fs::read(&path).unwrap_or_default(),
    };
    String::from_utf8_lossy(&bytes).into_owned()
}

fn slug_or(text: &str, empty: &str) -> String {
    let s = slug(text);
    if s == "task" && !text.eq_ignore_ascii_case("task") { empty.into() } else { s }
}

/// Whether a path names a drive (`C:/…`): a Windows path.
fn drive(path: &str) -> bool {
    let b = path.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'/' || b[2] == b'\\')
}

/// The worktrees folder on that machine, absolute: `~/x` in its home. A
/// Windows path means nothing on another machine: the default goes there.
fn expand(path: &str, machine: Option<&str>) -> Result<String, String> {
    let mut path = path.replace('\\', "/");
    if machine.is_some() && drive(&path) {
        path = WORKTREES.into();
    }
    let Some(rest) = path.strip_prefix("~/").or_else(|| (path == "~").then_some("")) else {
        return if path.starts_with('/') || (machine.is_none() && drive(&path)) {
            Ok(path)
        } else {
            Err(format!("worktrees.directory must be an absolute path or start with ~/, not {path:?}"))
        };
    };
    let home = match machine {
        Some(m) => {
            let out = remote::sh(m, r#"printf %s "$HOME""#, &[], None, remote::READ)?;
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        }
        None => crate::mods::home().to_string_lossy().replace('\\', "/"),
    };
    if home.is_empty() {
        return Err("couldn't tell the home folder".into());
    }
    Ok(format!("{}/{rest}", home.trim_end_matches('/')))
}

/// Keeps `.helda/` (briefs and notes) out of git's changes, for every checkout.
fn ignore_notes(machine: Option<&str>, exclude: &str) {
    match machine {
        Some(m) => {
            const SCRIPT: &str = r#"mkdir -p "$(dirname "$1")" && { grep -qxF '.helda/' "$1" 2>/dev/null || printf '\n.helda/\n' >> "$1"; }"#;
            let _ = remote::sh(m, SCRIPT, &[exclude.to_owned()], None, remote::READ);
        }
        None => {
            let path = Path::new(exclude);
            let now = std::fs::read_to_string(path).unwrap_or_default();
            if !now.lines().any(|l| l.trim() == ".helda/") {
                if let Some(dir) = path.parent() {
                    let _ = std::fs::create_dir_all(dir);
                }
                let _ = std::fs::write(path, format!("{now}{}.helda/\n", if now.is_empty() || now.ends_with('\n') { "" } else { "\n" }));
            }
        }
    }
}

fn write(machine: Option<&str>, path: &str, bytes: &[u8]) -> Result<(), String> {
    match machine {
        Some(m) => {
            const SCRIPT: &str = r#"mkdir -p "$(dirname "$1")" && cat > "$1""#;
            let out = remote::sh(m, SCRIPT, &[path.to_owned()], Some(bytes.to_vec()), remote::READ)?;
            if out.ok { Ok(()) } else { Err(format!("couldn't write {path}: {}", out.stderr)) }
        }
        None => {
            let path = PathBuf::from(path);
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            }
            std::fs::write(&path, bytes).map_err(|e| format!("{}: {e}", path.display()))
        }
    }
}

/// Whether a terminal's foreground command is an interactive shell waiting
/// for a person (what an agent's terminal shows once the agent ended), not a
/// program a shell runs (`sh -c …`, `bash job.sh`).
pub fn at_shell(argv: &[String]) -> bool {
    let Some(first) = argv.first() else { return false };
    let name = first.rsplit(['/', '\\']).next().unwrap_or(first).trim_start_matches('-').to_ascii_lowercase();
    let name = name.strip_suffix(".exe").unwrap_or(&name);
    match name {
        // The wrapper Windows agents start in: while the agent runs it is the foreground.
        "powershell" | "pwsh" | "cmd" => true,
        "sh" | "bash" | "zsh" | "fish" | "dash" | "ksh" => argv[1..].iter().all(|a| a.starts_with('-') && a != "-c"),
        _ => false,
    }
}

/// Where new checkouts go: settings.json's `worktrees.directory`.
pub fn worktrees_dir() -> String {
    read_json::<serde_json::Value>(&crate::settings::path())
        .and_then(|v| v.get("worktrees")?.get("directory")?.as_str().map(str::to_owned))
        .filter(|d| !d.trim().is_empty())
        .unwrap_or_else(|| WORKTREES.into())
}

fn home() -> PathBuf {
    crate::mods::app_dir()
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()
}

/// Each `*.ext` file in a folder: (name without the extension, text).
fn files(dir: &Path, ext: &str) -> Vec<(String, String)> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut out: Vec<(String, String)> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == ext))
        .filter_map(|p| Some((p.file_stem()?.to_string_lossy().into_owned(), std::fs::read_to_string(&p).ok()?)))
        .collect();
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_role_file_says_who_does_it_and_what_they_are_told() {
        let role = parse_role("backend", "---\nagent: codex\nmachine: vps\n---\nYou own the API.\n");
        assert_eq!(role, Role { name: "backend".into(), agent: Some("codex".into()), machine: Some("vps".into()), text: "You own the API.".into() });
        let plain = parse_role("x", "Just text.\r\n");
        assert_eq!((plain.agent, plain.text.as_str()), (None, "Just text."));
        // The examples only hint: whoever the panel picks does the work.
        for (name, text) in ROLES {
            let role = parse_role(name, text);
            assert!(role.agent.is_none() && !role.text.is_empty() && !role.text.starts_with('#'), "{name}");
        }
        for (name, text) in TEAMS {
            assert!(!serde_json::from_str::<Team>(text).unwrap().members.is_empty(), "{name}");
        }
    }

    #[test]
    fn agents_get_their_task_as_they_take_it() {
        let arg = AgentDef { argv: vec!["claude".into()], mode: Mode::Arg };
        assert_eq!(arg.command("go"), (vec!["claude".into(), "go".into()], None));
        let inline = AgentDef { argv: vec!["aider".into(), "--message".into(), "{task}".into()], mode: Mode::Inline };
        assert_eq!(inline.command("go").0, ["aider", "--message", "go"]);
        let send = AgentDef { argv: vec!["./run.sh".into()], mode: Mode::Send };
        assert_eq!(send.command("go"), (vec!["./run.sh".into()], Some("go".into())));
    }

    #[test]
    fn who_comes_after_starts_from_the_work_before_it() {
        let task = Task { title: "Login".into(), text: "Add login".into(), members: vec![Member { role: "reviewer".into(), agent: "claude".into(), ..Member::default() }], ..Task::default() };
        let before = [
            Before { role: "frontend".into(), branch: Some("task/login/frontend".into()), notes: "Added the button.\n".into() },
            Before { role: "backend".into(), branch: Some("task/login/backend".into()), notes: String::new() },
        ];
        let text = brief(&task, &task.members[0], None, ".helda/notes.md", &before, Some("task/login/frontend"), "");
        assert!(text.contains("starts from `task/login/frontend`"));
        assert!(text.contains("`git merge task/login/backend`"));
        assert!(text.contains("### frontend (branch `task/login/frontend`)\n\nAdded the button."));
        assert!(text.contains("### backend (branch `task/login/backend`)\n\n(no notes)"));
        assert!(finished("done", false) && finished("ended", false) && finished("idle", true));
        assert!(!finished("idle", false) && !finished("working", true) && !finished("running", true));
        let team: Team = serde_json::from_str(TEAMS.iter().find(|(n, _)| *n == "build-then-review").unwrap().1).unwrap();
        assert_eq!(team.members[1].after, ["implementer"]);
    }

    #[test]
    fn an_agent_ended_once_its_terminal_is_back_at_the_shell() {
        let v = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert!(at_shell(&v(&["bash", "-li"])));
        assert!(at_shell(&v(&["-zsh"])));
        assert!(at_shell(&v(&["/usr/bin/fish", "-l", "-i"])));
        assert!(at_shell(&v(&["C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe", "-NoExit"])));
        assert!(!at_shell(&v(&["sh", "-c", "sleep 5"])));
        assert!(!at_shell(&v(&["bash", "job.sh"])));
        assert!(!at_shell(&v(&["claude", "go"])));
        assert!(!at_shell(&[]));
    }

    #[test]
    fn a_lead_asks_for_helpers_and_reads_how_they_do() {
        let lead = lead_brief(&["claude".into(), "codex".into()], &["backend".into()]);
        assert!(lead.contains(".helda/requests/") && lead.contains(".helda/team.md") && lead.contains("Agents: claude, codex."));
        let helper = Member { role: "backend".into(), agent: "codex".into(), job: Some("Write the API".into()), ..Member::default() };
        let task = Task { title: "Login".into(), text: "Add login".into(), members: vec![helper.clone()], ..Task::default() };
        let text = brief(&task, &helper, None, ".helda/notes.md", &[], None, "");
        assert!(text.contains("## Your part\n\nWrite the API") && text.contains("## The whole task (your lead's)\n\nAdd login"));
        let r: Request = serde_json::from_str(r#"{"task": "Write the API", "role": "backend", "after": ["db"]}"#).unwrap();
        assert_eq!((r.role.as_deref(), r.after.as_slice(), r.agent), (Some("backend"), &["db".to_owned()][..], None));
        let mut team = Task { title: "Login".into(), members: vec![Member { role: "director".into(), agent: "claude".into(), lead: true, branch: Some("task/login/director".into()), ..Member::default() }, helper], ..Task::default() };
        team.members[1].folder = "/w/backend".into();
        team.members[1].notes = ".helda/notes.md".into();
        let page = team_page(&team, &["working", "blocked"]);
        assert!(page.contains("## director (lead)\n\n- status: working"));
        assert!(page.contains("## backend\n\n- status: needs you") && page.contains("- notes: `/w/backend/.helda/notes.md`"));
        let limits: BTreeMap<String, usize> = [("local".to_owned(), 2), ("*".to_owned(), 5), ("vps".to_owned(), 8)].into();
        assert_eq!((limit_for(&limits, None), limit_for(&limits, Some("vps")), limit_for(&limits, Some("other"))), (Some(2), Some(8), Some(5)));
        assert_eq!(limit_for(&BTreeMap::new(), None), None);
    }

    #[test]
    fn checkouts_go_to_an_absolute_folder_on_their_machine() {
        assert_eq!(expand("/srv/wt", Some("vps")).unwrap(), "/srv/wt");
        assert_eq!(expand("C:\\Users\\me\\wt", None).unwrap(), "C:/Users/me/wt");
        assert!(expand("wt", None).is_err());
        assert!(expand("wt", Some("vps")).is_err());
        assert!(drive("C:/x") && drive("d:\\x") && !drive("/x") && !drive("~/x"));
    }

    #[test]
    fn names_for_branches_and_folders() {
        assert_eq!(slug("Login con Google (OAuth)!"), "login-con-google-oauth");
        assert_eq!(slug("¿?"), "task");
        assert_eq!(slug_or("", "agent"), "agent");
        assert_eq!(title_of("\n  Fix the pager\nmore details"), "Fix the pager");
    }

    #[test]
    fn a_brief_names_the_role_the_team_and_the_task() {
        let task = Task {
            id: "t1234".into(),
            title: "Login".into(),
            text: "Add Google login".into(),
            members: vec![
                Member { role: "frontend".into(), agent: "claude".into(), branch: Some("task/login/frontend".into()), ..Member::default() },
                Member { role: "backend".into(), agent: "codex".into(), ..Member::default() },
            ],
            ..Task::default()
        };
        let role = Role { name: "frontend".into(), text: "You own the UI.".into(), ..Role::default() };
        let text = brief(&task, &task.members[0], Some(&role), ".helda/notes.md", &[], None, "");
        assert!(text.contains("## Your role: frontend\n\nYou own the UI."));
        assert!(text.contains("- frontend (you): claude, branch `task/login/frontend`"));
        assert!(text.contains("- backend: codex"));
        assert!(text.contains("Add Google login"));
        assert!(text.contains("`.helda/notes.md`"));
    }
}
