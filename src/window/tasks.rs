//! HELDA: tasks for agents, from the window's side. `task.new` makes each
//! member's checkout off the window's thread, then opens a space for the task
//! (one per machine) with a tab per member running its agent. A member that
//! comes after others starts once they finished, from their work. The tasks
//! panel follows the members, and the task's work is reviewed, merged, sent as
//! pull requests or thrown away from there.

use super::*;
use crate::helda::Loc;
use crate::helda::git;
use crate::helda::tasks::{self, AgentDef, Before, Member, Prepared, Seat, Task};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::time::Instant;

/// How long the agent and team names are read from their files before again.
const LISTS_FOR: Duration = Duration::from_secs(5);
/// How long a machine's installed agents are trusted before asking again.
const INSTALLED_FOR: Duration = Duration::from_secs(60);
/// How long a started terminal core hasn't listed yet counts as starting.
const JUST_STARTED: Duration = Duration::from_secs(30);
/// How often a lead's requests and team page are looked at.
const LEAD_EVERY: Duration = Duration::from_secs(4);
/// How long after an agent starts the task is typed into it (agents that take it typed).
const SEND_AFTER: Duration = Duration::from_secs(4);

/// What the tasks panel offers, read from files and machines now and then.
#[derive(Default)]
pub(super) struct Lists {
    read: Option<Instant>,
    /// (name, the command it starts), in the panel's order.
    agents: Vec<(String, String)>,
    teams: Vec<String>,
    /// By machine ("" for this computer): the agents it has, and when that was asked.
    installed: HashMap<String, (Instant, Vec<String>)>,
    /// Machines being asked, and leads being tended (`<task>/<role>`).
    asking: HashSet<String>,
    /// settings.json's `tasks.max_running`, and when it was read.
    limits: BTreeMap<String, usize>,
    limits_read: Option<Instant>,
    /// Each lead's last look, and the team page it was given.
    leads: HashMap<String, (Instant, String)>,
}

fn on(machine: &Option<String>) -> String {
    machine.as_deref().map(|m| format!(" on {m}")).unwrap_or_else(|| " on this computer".into())
}

impl AppWindow {
    /// The agents Helda can start from its table, as (name, command).
    fn known_agents() -> Vec<(String, Vec<String>)> {
        crate::programs::startable()
            .into_iter()
            .filter_map(|v| {
                let key = v.get("key")?.as_str()?.to_owned();
                let run: Vec<String> = serde_json::from_value(v.get("run")?.clone()).ok()?;
                Some((key, run))
            })
            .collect()
    }

    /// The folder new tasks start from on a machine: the shown space's when it
    /// is there, else any space's there.
    fn task_folder(&self, machine: Option<&str>) -> Option<String> {
        let active = self.model.active_space().filter(|s| s.machine.as_deref() == machine).map(|s| s.id.clone());
        let any = || self.model.spaces.iter().find(|s| s.machine.as_deref() == machine).map(|s| s.id.clone());
        let space = active.or_else(any)?;
        let folder = self.explorer_roots.get(&space).map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|| self.folder_for(&space));
        Some(folder).filter(|f| !f.is_empty())
    }

    /// A space's folder on `machine` whose last name is `name` (the same
    /// repository, checked out there).
    fn folder_named(&self, machine: Option<&str>, name: &str) -> Option<String> {
        let last = |f: &str| f.replace('\\', "/").trim_end_matches('/').rsplit('/').next().unwrap_or_default().to_owned();
        self.model.spaces.iter().filter(|s| s.machine.as_deref() == machine).map(|s| self.folder_for(&s.id)).find(|f| last(f) == name)
    }

    pub(super) fn task_new(&mut self, a: &Value, window: &mut Window, cx: &mut Context<Self>) -> Result<Value, String> {
        let text = Self::arg(a, "task").map(str::trim).filter(|t| !t.is_empty()).ok_or("task.new needs task: what to do")?.to_owned();
        let title = Self::arg(a, "title").map(str::trim).filter(|t| !t.is_empty()).map(str::to_owned).unwrap_or_else(|| tasks::title_of(&text));
        let machine = match Self::owned(a, "machine") {
            Some(m) => Some(m).filter(|m| !m.is_empty()),
            None => self.model.active_space().and_then(|s| s.machine.clone()),
        };
        self.require_document(machine.as_deref())?;
        let folder = match Self::owned(a, "folder").filter(|f| !f.is_empty()) {
            Some(f) => f,
            None => self.task_folder(machine.as_deref()).ok_or_else(|| format!("task.new needs folder: no space is open{}", on(&machine)))?,
        };
        let agents = tasks::agents(&Self::known_agents());
        let roles = tasks::roles();
        let fallback = Self::owned(a, "agent").filter(|a| !a.is_empty());
        let team = Self::owned(a, "team").filter(|t| !t.is_empty());
        let seats = match &team {
            Some(name) => tasks::teams().remove(name).ok_or_else(|| format!("no team {name:?}: teams are the files in {}", crate::mods::app_dir().join("teams").display()))?.members,
            None => vec![Seat { role: Self::owned(a, "role").unwrap_or_default(), ..Seat::default() }],
        };
        let mut members: Vec<Member> = Vec::new();
        for seat in &seats {
            let role = roles.get(&seat.role);
            if !seat.role.is_empty() && role.is_none() {
                return Err(format!("no role {:?}: roles are the files in {}", seat.role, crate::mods::app_dir().join("roles").display()));
            }
            let agent = seat.agent.clone().or_else(|| role.and_then(|r| r.agent.clone())).or_else(|| fallback.clone())
                .ok_or_else(|| format!("task.new needs agent: {} names none", if seat.role.is_empty() { "the task" } else { &seat.role }))?;
            if !agents.contains_key(&agent) {
                return Err(format!("no agent {agent:?}: Helda's known agents, or agents.json in {}", crate::mods::app_dir().display()));
            }
            let at = match seat.machine.clone().or_else(|| role.and_then(|r| r.machine.clone())) {
                Some(m) => Some(m).filter(|m| !m.is_empty()),
                None => machine.clone(),
            };
            let mut name = if seat.role.is_empty() { agent.clone() } else { seat.role.clone() };
            let base = name.clone();
            for n in 2.. {
                if !members.iter().any(|m| m.role == name) {
                    break;
                }
                name = format!("{base}-{n}");
            }
            members.push(Member { role: name, agent, machine: at, after: seat.after.clone(), lead: seat.lead, ..Member::default() });
        }
        for m in &members {
            if let Some(unknown) = m.after.iter().find(|r| !members.iter().any(|o| &o.role == *r && o.role != m.role)) {
                return Err(format!("{} comes after {unknown:?}, who isn't in the team", m.role));
            }
        }
        if !members.iter().any(|m| m.after.is_empty()) {
            return Err("every member waits for another: one has to start".into());
        }
        // Each member starts from the work on its own machine: the folder there
        // with the same name, for one that isn't where the task was asked.
        let last = folder.replace('\\', "/").trim_end_matches('/').rsplit('/').next().unwrap_or_default().to_owned();
        for m in &mut members {
            if m.machine == machine {
                m.from = folder.clone();
                continue;
            }
            self.require_document(m.machine.as_deref())?;
            m.from = self.folder_named(m.machine.as_deref(), &last)
                .ok_or_else(|| format!("{} works{}, where no space is open in a folder called {last}: open one there first", m.role, on(&m.machine)))?;
        }
        let created = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
        let task = Task { id: format!("k{created:x}"), title, text, machine, folder, team, created, members, ..Task::default() };
        let reply = json!({ "task": task.id, "members": task.members.iter().map(|m| json!({ "role": m.role, "agent": m.agent, "machine": m.machine, "after": m.after, "lead": m.lead })).collect::<Vec<_>>() });
        self.tasks.insert(0, task);
        tasks::save(&self.tasks);
        // Members start from the queue: in order, as their machines have room.
        self.advance_tasks(window, cx);
        self.sync_tasks(cx);
        Ok(reply)
    }

    /// Starts a prepared member in the task's space on its machine (opening
    /// that space for the first member there).
    fn start_member(&mut self, id: &str, index: usize, prepared: Result<Prepared, String>, agents: &BTreeMap<String, AgentDef>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(at) = self.tasks.iter().position(|t| t.id == id) else { return };
        let task = &self.tasks[at];
        let title = task.title.clone();
        let Some(member) = task.members.get(index).cloned() else { return };
        // The space another member on that machine already opened, while it is there.
        let space = task.members.iter().filter(|m| m.machine == member.machine).filter_map(|m| m.space.clone()).find(|s| self.model.space(s).is_some());
        let first = !task.members.iter().any(|m| m.space.is_some());
        let mut m = member;
        m.starting = false;
        match prepared {
            Err(e) => m.error = Some(e),
            Ok(p) => {
                (m.folder, m.branch, m.base, m.repo, m.notes) = (p.folder.clone(), p.branch, p.base, p.repo, p.notes);
                match agents.get(&m.agent) {
                    None => m.error = Some(format!("no agent {:?}", m.agent)),
                    Some(agent) => {
                        let (argv, typed) = agent.command(&tasks::prompt(&p.brief));
                        let started = match &space {
                            Some(space) => self.new_tab(Some(space.clone()), &m.role, Some(p.folder), Some(argv), None, false, window),
                            None => self.new_space(&title, Some(p.folder), Some(&m.role), Some(argv), None, m.machine.clone(), first, window),
                        };
                        match started {
                            Ok(v) => {
                                m.terminal = v["terminal"].as_str().map(str::to_owned);
                                m.started = Some(Instant::now());
                                m.space = v["space"].as_str().map(str::to_owned);
                                if let (Some(t), Some(text)) = (m.terminal.clone(), typed) {
                                    Self::send_later(t, text, SEND_AFTER, cx);
                                }
                            }
                            Err(e) => m.error = Some(e),
                        }
                    }
                }
            }
        }
        let task = &mut self.tasks[at];
        if task.space.is_none() {
            task.space = m.space.clone();
        }
        task.members[index] = m;
    }

    /// Types text into a terminal and presses Enter, after a while.
    fn send_later(terminal: String, text: String, after: Duration, cx: &mut Context<Self>) {
        cx.background_executor().spawn(async move {
            std::thread::sleep(after);
            let _ = crate::mods::run_blocking("hc", &["send".into(), terminal, text], None, Duration::from_secs(15));
        }).detach();
    }

    /// Whether all those a member waits for finished.
    fn turn_came(&self, task: &Task, m: &Member) -> bool {
        m.after.iter().all(|r| task.members.iter().any(|o| &o.role == r && o.terminal.is_some() && tasks::finished(self.member_status(task, o), o.worked)))
    }

    /// Notes who worked, starts members whose turn came while their machine
    /// has room, takes leads' requests for helpers and tells leads how their
    /// team does. Runs often.
    pub(super) fn advance_tasks(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut changed = false;
        for t in 0..self.tasks.len() {
            let statuses: Vec<&'static str> = self.tasks[t].members.iter().map(|m| self.member_status(&self.tasks[t], m)).collect();
            for (m, status) in self.tasks[t].members.iter_mut().zip(&statuses) {
                if matches!(*status, "working" | "running" | "blocked") && !m.worked {
                    m.worked = true;
                    changed = true;
                }
            }
        }
        // Room on each machine: members started and not through yet hold a place.
        if self.task_lists.limits_read.is_none_or(|at| at.elapsed() >= LISTS_FOR) {
            self.task_lists.limits = tasks::max_running();
            self.task_lists.limits_read = Some(Instant::now());
        }
        let mut running: HashMap<Option<String>, usize> = HashMap::new();
        let mut making: HashSet<Option<String>> = HashSet::new();
        for task in &self.tasks {
            for m in &task.members {
                if m.starting {
                    making.insert(m.machine.clone());
                }
                let holds = m.starting || (m.terminal.is_some() && m.error.is_none() && !tasks::finished(self.member_status(task, m), m.worked));
                if holds {
                    *running.entry(m.machine.clone()).or_default() += 1;
                }
            }
        }
        // Oldest tasks first: they were asked first.
        let mut due: Vec<(String, usize)> = Vec::new();
        for task in self.tasks.iter().rev() {
            for (i, m) in task.members.iter().enumerate() {
                if !m.pending() || !self.turn_came(task, m) {
                    continue;
                }
                // One checkout at a time per machine: git locks its repository while making one.
                if making.contains(&m.machine) {
                    continue;
                }
                let held = running.get(&m.machine).copied().unwrap_or(0);
                if tasks::limit_for(&self.task_lists.limits, m.machine.as_deref()).is_some_and(|limit| held >= limit) {
                    continue;
                }
                *running.entry(m.machine.clone()).or_default() += 1;
                making.insert(m.machine.clone());
                due.push((task.id.clone(), i));
            }
        }
        for (id, i) in due {
            self.start_pending(&id, i, window, cx);
            changed = true;
        }
        self.tend_leads(window, cx);
        if changed {
            tasks::save(&self.tasks);
        }
    }

    /// For each lead at work: takes its requests for helpers, and keeps its
    /// `.helda/team.md` current. Each lead is looked at every few seconds.
    fn tend_leads(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for task in &self.tasks {
            let statuses: Vec<&'static str> = task.members.iter().map(|m| self.member_status(task, m)).collect();
            for (lead, status) in task.members.iter().zip(&statuses) {
                if !lead.lead || lead.terminal.is_none() || lead.folder.is_empty() || matches!(*status, "ended" | "failed") {
                    continue;
                }
                let key = format!("{}/{}", task.id, lead.role);
                if self.task_lists.leads.get(&key).is_some_and(|(at, _)| at.elapsed() < LEAD_EVERY) || self.task_lists.asking.contains(&key) {
                    continue;
                }
                let page = tasks::team_page(task, &statuses);
                let write = self.task_lists.leads.get(&key).is_none_or(|(_, last)| *last != page);
                self.task_lists.leads.insert(key.clone(), (Instant::now(), page.clone()));
                self.task_lists.asking.insert(key.clone());
                let (machine, folder, id, role) = (lead.machine.clone(), lead.folder.clone(), task.id.clone(), lead.role.clone());
                cx.spawn_in(window, async move |this, cx| {
                    let taken = cx.background_executor().spawn(async move {
                        if write {
                            let _ = tasks::write_in(machine.as_deref(), &folder, ".helda/team.md", &page);
                        }
                        tasks::take_requests(machine.as_deref(), &folder)
                    }).await;
                    let _ = this.update_in(cx, |this, window, cx| {
                        this.task_lists.asking.remove(&key);
                        if !taken.is_empty() {
                            this.add_helpers(&id, &role, taken);
                            this.advance_tasks(window, cx);
                            this.sync_tasks(cx);
                        }
                    });
                })
                .detach();
            }
        }
    }

    /// Members a lead asked for: they start from its branch, after the
    /// helpers it named. A request that can't be met is a failed member saying why.
    fn add_helpers(&mut self, id: &str, lead_role: &str, requests: Vec<(String, String)>) {
        let agents = tasks::agents(&Self::known_agents());
        let Some(at) = self.tasks.iter().position(|t| t.id == id) else { return };
        let Some(lead) = self.tasks[at].members.iter().find(|m| m.role == lead_role).cloned() else { return };
        for (file, text) in requests {
            let stem = file.trim_end_matches(".json").to_owned();
            let mut m = Member { agent: lead.agent.clone(), machine: lead.machine.clone(), from: lead.from.clone(), ..Member::default() };
            let request = serde_json::from_str::<tasks::Request>(text.trim_start_matches('\u{feff}'));
            let role = request.as_ref().ok().and_then(|r| r.role.clone()).filter(|r| !r.trim().is_empty()).unwrap_or(stem);
            let task = &self.tasks[at];
            let mut name = tasks::slug(&role);
            let base = name.clone();
            for n in 2.. {
                if !task.members.iter().any(|o| o.role == name) {
                    break;
                }
                name = format!("{base}-{n}");
            }
            m.role = name;
            match request {
                Err(e) => m.error = Some(format!("{file}: not a request ({e})")),
                Ok(r) if r.task.trim().is_empty() => m.error = Some(format!("{file}: needs task")),
                Ok(r) => {
                    m.job = Some(r.task);
                    if let Some(agent) = r.agent.filter(|a| !a.is_empty()) {
                        m.agent = agent;
                    }
                    if !agents.contains_key(&m.agent) {
                        m.error = Some(format!("no agent {:?}", m.agent));
                    }
                    if let Some(machine) = r.machine {
                        let machine = Some(machine).filter(|m| !m.is_empty() && m != "local");
                        if machine != lead.machine {
                            let last = lead.from.replace('\\', "/").trim_end_matches('/').rsplit('/').next().unwrap_or_default().to_owned();
                            match self.folder_named(machine.as_deref(), &last) {
                                Some(f) => m.from = f,
                                None => m.error = Some(format!("no space is open{} in a folder called {last}", on(&machine))),
                            }
                            m.machine = machine;
                        }
                    }
                    let task = &self.tasks[at];
                    if let Some(unknown) = r.after.iter().find(|a| !task.members.iter().any(|o| &o.role == *a)) {
                        m.error = Some(format!("after {unknown:?}: no such member"));
                    }
                    m.after = r.after;
                    // Its lead's work is where it starts, on the lead's machine.
                    if m.machine == lead.machine {
                        m.start = lead.branch.clone();
                    }
                }
            }
            self.tasks[at].members.push(m);
        }
        tasks::save(&self.tasks);
    }

    /// A member whose turn came: its checkout from the work before it (or its
    /// lead's), with that work's notes in its brief.
    fn start_pending(&mut self, id: &str, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(task) = self.tasks.iter_mut().find(|t| t.id == id) else { return };
        task.members[index].starting = true;
        let task = task.clone();
        let m = task.members[index].clone();
        let before_members: Vec<Member> = m.after.iter().filter_map(|r| task.members.iter().find(|o| &o.role == r).cloned()).collect();
        // Its checkout starts from the first one's branch on its machine, else where it was told.
        let start = before_members.iter().find(|o| o.machine == m.machine && o.branch.is_some()).and_then(|o| o.branch.clone()).or_else(|| m.start.clone());
        let from = Loc::new(m.machine.clone(), &m.from);
        let roles = tasks::roles();
        let role = roles.get(&m.role).cloned();
        let agents = tasks::agents(&Self::known_agents());
        let lead = if m.lead {
            let here = self.task_lists.installed.get(m.machine.as_deref().unwrap_or("")).map(|(_, a)| a.clone())
                .unwrap_or_else(|| self.task_lists.agents.iter().map(|(n, _)| n.clone()).collect());
            let here: Vec<String> = if here.is_empty() { agents.keys().cloned().collect() } else { here };
            tasks::lead_brief(&here, &roles.keys().cloned().collect::<Vec<_>>())
        } else {
            String::new()
        };
        let worktrees = tasks::worktrees_dir();
        let id = id.to_owned();
        cx.spawn_in(window, async move |this, cx| {
            let prepared = cx.background_executor().spawn(async move {
                let before: Vec<Before> = before_members.iter().map(|o| Before {
                    role: o.role.clone(),
                    branch: o.branch.clone(),
                    notes: tasks::read_notes(o.machine.as_deref(), &o.folder, &o.notes),
                }).collect();
                tasks::prepare(&from, &task, &m, role.as_ref(), &worktrees, start.as_deref(), &before, &lead)
            }).await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.start_member(&id, index, prepared, &agents, window, cx);
                tasks::save(&this.tasks);
                // The next one in the queue may go now.
                this.advance_tasks(window, cx);
                this.sync(window, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn task_at(&self, a: &Value) -> Result<usize, String> {
        let id = Self::arg(a, "id").ok_or("needs id: the task's (task.list)")?;
        self.tasks.iter().position(|t| t.id == id).ok_or_else(|| format!("no task {id:?}"))
    }

    fn member_at(&self, t: usize, a: &Value) -> Result<usize, String> {
        let task = &self.tasks[t];
        match Self::arg(a, "role") {
            Some(role) => task.members.iter().position(|m| m.role == role).ok_or_else(|| format!("task {:?} has no member {role:?}", task.id)),
            None if task.members.len() == 1 => Ok(0),
            None => Err(format!("needs role: one of {}", task.members.iter().map(|m| m.role.as_str()).collect::<Vec<_>>().join(", "))),
        }
    }

    /// `task.diff`: what a member changed since its checkout started.
    pub(super) fn task_diff(&mut self, a: &Value) -> Result<Value, String> {
        let t = self.task_at(a)?;
        let m = &self.tasks[t].members[self.member_at(t, a)?];
        let (Some(_), Some(base)) = (&m.branch, &m.base) else { return Err(format!("{} works outside git: nothing to compare", m.role)) };
        let props = crate::helda::since_diff_props(&Loc::new(m.machine.clone(), &m.folder), base, &format!("{} ({})", m.role, self.tasks[t].title));
        self.open_diff(props)
    }

    /// `task.send`: types a message into a member's agent.
    pub(super) fn task_send(&mut self, a: &Value, cx: &mut Context<Self>) -> Result<Value, String> {
        let t = self.task_at(a)?;
        let m = &self.tasks[t].members[self.member_at(t, a)?];
        let text = Self::arg(a, "text").map(str::trim).filter(|t| !t.is_empty()).ok_or("task.send needs text")?.to_owned();
        let terminal = m.terminal.clone().ok_or_else(|| format!("{} hasn't started", m.role))?;
        Self::send_later(terminal.clone(), text, Duration::ZERO, cx);
        Ok(json!({ "terminal": terminal }))
    }

    /// Runs `job` for a task off the window's thread; what it says becomes the task's note.
    fn task_job(&mut self, t: usize, doing: &str, window: &mut Window, cx: &mut Context<Self>, job: impl FnOnce(Task) -> (String, bool) + Send + 'static) -> Result<Value, String> {
        let task = &mut self.tasks[t];
        if task.busy {
            return Err(format!("task {:?} is busy: {}", task.id, task.note.clone().unwrap_or_default()));
        }
        task.busy = true;
        task.note = Some(format!("{doing}…"));
        let (id, copy) = (task.id.clone(), task.clone());
        cx.spawn_in(window, async move |this, cx| {
            let (note, gone) = cx.background_executor().spawn(async move { job(copy) }).await;
            let _ = this.update_in(cx, |this, window, cx| {
                if gone {
                    this.tasks.retain(|t| t.id != id);
                } else if let Some(task) = this.tasks.iter_mut().find(|t| t.id == id) {
                    task.busy = false;
                    task.note = Some(note);
                }
                tasks::save(&this.tasks);
                this.sync(window, cx);
                cx.notify();
            });
        })
        .detach();
        self.sync_tasks(cx);
        Ok(json!({ "task": self.tasks[t].id, "started": doing }))
    }

    /// `task.merge`: each member's branch into what its repository has checked out, in team order.
    pub(super) fn task_merge(&mut self, a: &Value, window: &mut Window, cx: &mut Context<Self>) -> Result<Value, String> {
        let t = self.task_at(a)?;
        if self.tasks[t].members.iter().all(|m| m.branch.is_none()) {
            return Err("this task's members work outside git: nothing to merge".into());
        }
        self.task_job(t, "merging", window, cx, |task| {
            let mut said: Vec<String> = Vec::new();
            // A repository with work of its own in progress takes no merge.
            let repos: BTreeSet<(Option<String>, String)> = task.members.iter().filter_map(|m| Some((m.machine.clone(), m.repo.clone()?))).collect();
            for (machine, repo) in &repos {
                if git::dirty(&Loc::new(machine.clone(), repo)).unwrap_or(false) {
                    return (format!("{repo}{} has uncommitted changes: commit or stash them, then merge", machine.as_deref().map(|m| format!(" on {m}")).unwrap_or_default()), false);
                }
            }
            for m in task.members.iter().filter(|m| m.branch.is_some()) {
                let (Some(branch), Some(repo), Some(base)) = (&m.branch, &m.repo, &m.base) else { continue };
                let checkout = Loc::new(m.machine.clone(), &m.folder);
                let repo = Loc::new(m.machine.clone(), repo);
                if git::dirty(&checkout).unwrap_or(false) {
                    said.push(format!("{}: has uncommitted changes, not merged", m.role));
                    continue;
                }
                match git::ahead(&repo, base, branch) {
                    Ok(0) => {
                        said.push(format!("{}: nothing to merge", m.role));
                        continue;
                    }
                    Err(e) => {
                        said.push(format!("{}: {e}", m.role));
                        continue;
                    }
                    Ok(_) => {}
                }
                match git::merge(&repo, branch) {
                    Ok(()) => said.push(format!("{}: merged into {}", m.role, git::current_branch(&repo).unwrap_or_else(|| "HEAD".into()))),
                    Err(e) => {
                        said.push(format!("{}: {e}", m.role));
                        break;
                    }
                }
            }
            (said.join(" · "), false)
        })
    }

    /// `task.pr`: pushes each member's branch that has commits and opens a pull request for it (`gh`).
    pub(super) fn task_pr(&mut self, a: &Value, window: &mut Window, cx: &mut Context<Self>) -> Result<Value, String> {
        let t = self.task_at(a)?;
        if self.tasks[t].members.iter().all(|m| m.branch.is_none()) {
            return Err("this task's members work outside git: no branch to propose".into());
        }
        self.task_job(t, "opening pull requests", window, cx, |task| {
            let mut said: Vec<String> = Vec::new();
            for m in &task.members {
                let (Some(branch), Some(repo), Some(base)) = (&m.branch, &m.repo, &m.base) else { continue };
                let repo_at = Loc::new(m.machine.clone(), repo);
                if git::ahead(&repo_at, base, branch).unwrap_or(0) == 0 {
                    said.push(format!("{}: no commits", m.role));
                    continue;
                }
                if let Err(e) = git::push_branch(&repo_at, branch) {
                    said.push(format!("{}: push failed: {e}", m.role));
                    continue;
                }
                let args: Vec<String> = ["pr", "create", "--fill", "--base", base, "--head", branch].map(str::to_owned).to_vec();
                let made = match &m.machine {
                    Some(machine) => crate::helda::remote_run(machine, "gh", &args, &m.folder)
                        .map(|(ok, out, err)| if ok { Ok(out) } else { Err(err) }),
                    None => crate::mods::run_blocking("gh", &args, Some(m.folder.clone()), Duration::from_secs(120))
                        .map(|(code, out, err)| if code == 0 { Ok(out) } else { Err(err) }),
                };
                said.push(match made {
                    Ok(Ok(out)) => format!("{}: {}", m.role, out.trim().lines().last().unwrap_or("pull request opened")),
                    Ok(Err(err)) | Err(err) => format!("{}: {}", m.role, err.trim().lines().last().unwrap_or("gh failed")),
                });
            }
            (said.join(" · "), false)
        })
    }

    /// `task.discard`: closes the task's spaces (ending its terminals), takes its
    /// checkouts away, deletes its branches and forgets it.
    pub(super) fn task_discard(&mut self, a: &Value, window: &mut Window, cx: &mut Context<Self>) -> Result<Value, String> {
        let t = self.task_at(a)?;
        if a.get("confirmed").and_then(Value::as_bool) != Some(true) {
            return Err("task.discard deletes the task's checkouts and branches with their work: pass confirmed: true".into());
        }
        let spaces: Vec<String> = self.tasks[t].members.iter().filter_map(|m| m.space.clone()).collect::<BTreeSet<_>>()
            .into_iter().filter(|s| self.model.space(s).is_some()).collect();
        for space in spaces {
            self.dispatch("space.close", &json!({ "id": space, "confirmed": true }), false, window, cx);
        }
        self.task_job(t, "discarding", window, cx, |task| {
            let mut said: Vec<String> = Vec::new();
            for m in &task.members {
                let (Some(branch), Some(repo)) = (&m.branch, &m.repo) else { continue };
                let repo = Loc::new(m.machine.clone(), repo);
                if let Err(e) = git::remove_worktree(&repo, &m.folder) {
                    said.push(format!("{}: {e}", m.role));
                }
                if let Err(e) = git::delete_branch(&repo, branch) {
                    said.push(format!("{}: {e}", m.role));
                }
            }
            // Gone when everything went; kept, with what failed, otherwise.
            let gone = said.is_empty();
            (said.join(" · "), gone)
        })
    }

    pub(super) fn task_forget(&mut self, id: &str) -> Result<Value, String> {
        let before = self.tasks.len();
        self.tasks.retain(|t| t.id != id);
        if self.tasks.len() == before {
            return Err(format!("no task {id:?}"));
        }
        tasks::save(&self.tasks);
        Ok(json!({ "task": id }))
    }

    pub(super) fn task_list(&self) -> Value {
        let tasks: Vec<Value> = self.tasks.iter().map(|t| {
            let members: Vec<Value> = t.members.iter().map(|m| json!({
                "role": m.role, "agent": m.agent, "machine": m.machine, "folder": m.folder, "branch": m.branch, "base": m.base,
                "after": m.after, "terminal": m.terminal, "status": self.member_status(t, m), "error": m.error,
            })).collect();
            json!({ "id": t.id, "title": t.title, "task": t.text, "team": t.team, "machine": t.machine, "folder": t.folder, "note": t.note, "members": members })
        }).collect();
        json!({ "tasks": tasks })
    }

    /// How a member is doing: its agent's own report, else whether its program still runs.
    fn member_status(&self, task: &Task, m: &Member) -> &'static str {
        if m.error.is_some() {
            return "failed";
        }
        let Some(t) = &m.terminal else {
            return if m.starting || task.preparing {
                "starting"
            } else if !self.turn_came(task, m) {
                "waiting"
            } else {
                // Its turn came: no room on its machine yet.
                "queued"
            };
        };
        if let Some(status) = self.model.status(t) {
            return status;
        }
        let Some(rec) = self.live.get(t).and_then(Value::as_object) else {
            // Core lists a terminal a moment after it starts.
            return if m.started.is_some_and(|at| at.elapsed() < JUST_STARTED) { "starting" } else { "ended" };
        };
        let argv: Vec<String> = running_argv(rec).and_then(|a| serde_json::from_value(a.clone()).ok()).unwrap_or_default();
        // Agents run in a shell that stays: back at that shell, the agent ended.
        if tasks::at_shell(&argv) { "ended" } else { "running" }
    }

    /// The agent and team names, read again every few seconds.
    fn task_lists(&mut self) -> (Vec<String>, Vec<String>) {
        let lists = &self.task_lists;
        if let Some(at) = lists.read
            && at.elapsed() < LISTS_FOR
        {
            return (lists.agents.iter().map(|(name, _)| name.clone()).collect(), lists.teams.clone());
        }
        if lists.read.is_none() {
            tasks::install_examples();
        }
        // The table's order (most picked first), then agents.json's own.
        let known = Self::known_agents();
        let all = tasks::agents(&known);
        let mut names: Vec<String> = known.into_iter().map(|(k, _)| k).filter(|k| all.contains_key(k)).collect();
        names.extend(all.keys().filter(|k| !names.contains(k)).cloned().collect::<Vec<_>>());
        let agents: Vec<(String, String)> = names.iter().filter_map(|n| Some((n.clone(), all.get(n)?.argv.first()?.clone()))).collect();
        let teams: Vec<String> = tasks::teams().into_keys().collect();
        self.task_lists.read = Some(Instant::now());
        self.task_lists.agents = agents;
        self.task_lists.teams = teams.clone();
        (names, teams)
    }

    /// Which agents each machine has, asked again every minute off the
    /// window's thread; a machine not answered yet is left out (all are shown).
    fn task_installed(&mut self, machines: &[String], cx: &mut Context<Self>) -> HashMap<String, Vec<String>> {
        for machine in machines {
            let stale = self.task_lists.installed.get(machine).is_none_or(|(at, _)| at.elapsed() >= INSTALLED_FOR);
            if !stale || !self.task_lists.asking.insert(machine.clone()) {
                continue;
            }
            let agents = self.task_lists.agents.clone();
            let machine = machine.clone();
            cx.spawn(async move |this, cx| {
                let commands: Vec<String> = agents.iter().map(|(_, c)| c.clone()).collect::<BTreeSet<_>>().into_iter().collect();
                let on = Some(machine.clone()).filter(|m| !m.is_empty());
                let found = cx.background_executor().spawn(async move { crate::programs::installed(&commands, on.as_deref()) }).await;
                let _ = this.update(cx, |this, cx| {
                    this.task_lists.asking.remove(&machine);
                    // A machine that couldn't say keeps every agent, and is asked again later.
                    let names = match found {
                        Ok(found) => agents.iter().filter(|(_, c)| found.contains(c)).map(|(n, _)| n.clone()).collect(),
                        Err(_) => agents.iter().map(|(n, _)| n.clone()).collect(),
                    };
                    this.task_lists.installed.insert(machine, (Instant::now(), names));
                    this.sync_tasks(cx);
                });
            })
            .detach();
        }
        self.task_lists.installed.iter().map(|(m, (_, names))| (m.clone(), names.clone())).collect()
    }

    /// Tells the tasks panels what to show.
    pub(super) fn sync_tasks(&mut self, cx: &mut Context<Self>) {
        let panes: Vec<Entity<crate::helda::TasksPane>> = self.natives.values().filter_map(|(_, native, _)| match native {
            crate::helda::NativePane::Tasks(pane) => Some(pane.clone()),
            _ => None,
        }).collect();
        if panes.is_empty() {
            return;
        }
        let (agents, teams) = self.task_lists();
        let machines: Vec<String> = self.documents.keys().filter(|k| !k.is_empty()).cloned().collect();
        let everywhere: Vec<String> = std::iter::once(String::new()).chain(machines.iter().cloned()).collect();
        let installed = self.task_installed(&everywhere, cx);
        let choices = crate::helda::TaskChoices {
            agents,
            teams,
            machines,
            installed,
            here: self.model.active_space().and_then(|s| s.machine.clone()).unwrap_or_default(),
        };
        let rows: Vec<crate::helda::TaskRow> = self.tasks.iter().map(|t| crate::helda::TaskRow {
            id: t.id.clone(),
            title: t.title.clone(),
            kind: t.team.clone().unwrap_or_else(|| "solo".into()),
            note: t.note.clone(),
            busy: t.busy || t.preparing,
            in_git: t.members.iter().any(|m| m.branch.is_some()),
            members: t.members.iter().map(|m| crate::helda::MemberRow {
                role: m.role.clone(),
                agent: m.agent.clone(),
                machine: m.machine.clone().unwrap_or_default(),
                status: self.member_status(t, m),
                terminal: m.terminal.clone(),
                branch: m.branch.clone(),
                after: m.after.clone(),
                lead: m.lead,
                can_diff: m.branch.is_some() && m.base.is_some(),
                error: m.error.clone(),
            }).collect(),
        }).collect();
        for pane in panes {
            pane.update(cx, |pane, cx| pane.set(choices.clone(), rows.clone(), cx));
        }
    }
}
