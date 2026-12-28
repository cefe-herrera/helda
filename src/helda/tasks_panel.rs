//! HELDA: the tasks panel. At the top, a task to start: what to do, who does
//! it (one agent, or a team whose members have roles) and where. Below, each
//! started task with its members and how they are doing; a click on a member
//! shows its terminal. `tasks.rs` keeps the files; the window starts things.

use crate::settings;
use gpui::prelude::*;
use gpui::{Context, Entity, EventEmitter, MouseButton, SharedString, Subscription, Window, div};
use gpui_base::input::{Input, InputEvent, InputState, Textarea, TextareaState};

/// How often members' status is looked at again.
const TICK: std::time::Duration = std::time::Duration::from_secs(2);

/// One member as the panel shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct MemberRow {
    pub role: String,
    pub agent: String,
    /// "" for this computer.
    pub machine: String,
    /// working, blocked, done, idle, running, ended, starting, waiting, queued, failed.
    pub status: &'static str,
    pub terminal: Option<String>,
    pub branch: Option<String>,
    /// Roles it waits for.
    pub after: Vec<String>,
    /// It leads the task (asks for helpers).
    pub lead: bool,
    /// It has a branch and where it started, so its changes can be shown.
    pub can_diff: bool,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TaskRow {
    pub id: String,
    pub title: String,
    /// "solo" or the team's name.
    pub kind: String,
    /// What the last action said.
    pub note: Option<String>,
    /// Being prepared, merged, proposed or discarded.
    pub busy: bool,
    /// Some member works on a branch (merge and pull requests make sense).
    pub in_git: bool,
    pub members: Vec<MemberRow>,
}

/// What can be picked to start a task.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Choices {
    pub agents: Vec<String>,
    pub teams: Vec<String>,
    /// Other machines; this computer is always there.
    pub machines: Vec<String>,
    /// The agents each machine has ("" for this computer), once it said.
    pub installed: std::collections::HashMap<String, Vec<String>>,
    /// The shown space's machine ("" for this computer).
    pub here: String,
}

pub enum TasksEvent {
    Start { text: String, agent: String, team: Option<String>, machine: String },
    /// Show a member's terminal.
    Show(String),
    /// Take a task off the list (its checkouts and terminals stay).
    Forget(String),
    /// Show what a member changed.
    Diff { task: String, role: String },
    /// Type a message into a member's agent.
    Send { task: String, role: String, text: String },
    Merge(String),
    PullRequest(String),
    /// Close its spaces, delete its checkouts and branches, forget it.
    Discard(String),
    /// Time to tell the panel again how members are doing (a program ending
    /// changes nothing else the window watches).
    Tick,
}

pub struct TasksPane {
    input: Entity<TextareaState>,
    has_text: bool,
    clear: bool,
    choices: Choices,
    rows: Vec<TaskRow>,
    agent: Option<String>,
    /// None: one agent.
    team: Option<String>,
    /// None: the shown space's machine.
    machine: Option<String>,
    /// The action pressed once that asks again ("forget:<id>", "discard:<id>", "merge:<id>").
    armed: Option<String>,
    /// The member a message is being written to: (task, role).
    messaging: Option<(String, String)>,
    message: Entity<InputState>,
    clear_message: bool,
    _input: Subscription,
    _message: Subscription,
    _tick: gpui::Task<()>,
}

impl EventEmitter<TasksEvent> for TasksPane {}

impl TasksPane {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| TextareaState::new(window, cx).auto_grow(3, 10).placeholder("What should be done? (Ctrl+Enter starts)"));
        let sub = cx.subscribe(&input, |this, input, event: &InputEvent, cx| match event {
            InputEvent::Change => {
                let has = !input.read(cx).value().trim().is_empty();
                if has != this.has_text {
                    this.has_text = has;
                    cx.notify();
                }
            }
            InputEvent::PressEnter { secondary: true, .. } => this.start(cx),
            _ => {}
        });
        let message = cx.new(|cx| InputState::new(window, cx).placeholder("Message (Enter sends)"));
        let on_message = cx.subscribe(&message, |this, input, event: &InputEvent, cx| match event {
            InputEvent::PressEnter { .. } => {
                let text = input.read(cx).value().trim().to_owned();
                if let Some((task, role)) = this.messaging.clone().filter(|_| !text.is_empty()) {
                    cx.emit(TasksEvent::Send { task, role, text });
                    this.clear_message = true;
                    cx.notify();
                }
            }
            _ => {}
        });
        let tick = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                if this.update(cx, |_, cx| cx.emit(TasksEvent::Tick)).is_err() {
                    return;
                }
            }
        });
        Self { input, has_text: false, clear: false, choices: Choices::default(), rows: Vec::new(), agent: None, team: None, machine: None, armed: None, messaging: None, message, clear_message: false, _input: sub, _message: on_message, _tick: tick }
    }

    pub fn set(&mut self, choices: Choices, rows: Vec<TaskRow>, cx: &mut Context<Self>) {
        if choices == self.choices && rows == self.rows {
            return;
        }
        self.choices = choices;
        self.rows = rows;
        cx.notify();
    }

    /// The agents offered where the task would run: those that machine has, once known.
    fn agents(&self) -> Vec<String> {
        match self.choices.installed.get(&self.machine()) {
            Some(there) => self.choices.agents.iter().filter(|a| there.contains(a)).cloned().collect(),
            None => self.choices.agents.clone(),
        }
    }

    fn agent(&self) -> Option<String> {
        let offered = self.agents();
        self.agent.clone().filter(|a| offered.contains(a)).or_else(|| offered.first().cloned())
    }

    fn machine(&self) -> String {
        self.machine.clone().filter(|m| m.is_empty() || self.choices.machines.contains(m)).unwrap_or_else(|| self.choices.here.clone())
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value().trim().to_owned();
        let Some(agent) = self.agent() else { return };
        if text.is_empty() {
            return;
        }
        cx.emit(TasksEvent::Start { text, agent, team: self.team.clone().filter(|t| self.choices.teams.contains(t)), machine: self.machine() });
        self.clear = true;
        self.has_text = false;
        cx.notify();
    }

    fn chip(&self, id: SharedString, label: String, on: bool, cx: &mut Context<Self>, pick: impl Fn(&mut Self) + 'static) -> gpui::AnyElement {
        let color = settings::color_or_literal;
        div()
            .id(id)
            .flex_none()
            .h(settings::z(22.0))
            .px(settings::z(8.0))
            .flex()
            .items_center()
            .rounded(settings::z(5.0))
            .text_size(settings::z(11.5))
            .cursor_pointer()
            .text_color(color(if on { "foreground" } else { "muted" }))
            .when(on, |d| d.bg(color("raised")))
            .hover(|d| d.bg(settings::color_or_literal("raised")))
            .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                pick(this);
                cx.notify();
            }))
            .child(label)
            .into_any_element()
    }

    fn choice_row(&self, label: &'static str, chips: Vec<gpui::AnyElement>) -> gpui::Div {
        let color = settings::color_or_literal;
        div()
            .flex()
            .flex_row()
            .items_start()
            .gap(settings::z(6.0))
            .px(settings::z(12.0))
            .pb(settings::z(4.0))
            .child(div().flex_none().w(settings::z(44.0)).pt(settings::z(4.0)).text_size(settings::z(11.0)).text_color(color("dim")).child(label))
            .child(div().flex_1().min_w_0().flex().flex_row().flex_wrap().gap(settings::z(2.0)).children(chips))
    }

    /// A small word that acts; `ask` makes it ask again first.
    fn action(&self, id: SharedString, label: &'static str, key: Option<String>, cx: &mut Context<Self>, run: impl Fn(&mut Self, &mut Context<Self>) + 'static) -> gpui::AnyElement {
        let color = settings::color_or_literal;
        let armed = key.is_some() && self.armed == key;
        div()
            .id(id)
            .flex_none()
            .px(settings::z(6.0))
            .h(settings::z(20.0))
            .flex()
            .items_center()
            .rounded(settings::z(5.0))
            .cursor_pointer()
            .text_size(settings::z(11.5))
            .text_color(color(if armed { "blocked" } else { "muted" }))
            .hover(|d| d.bg(settings::color_or_literal("raised")).text_color(settings::color_or_literal("foreground")))
            .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                match &key {
                    Some(k) if this.armed.as_ref() != Some(k) => this.armed = Some(k.clone()),
                    _ => {
                        this.armed = None;
                        run(this, cx);
                    }
                }
                cx.notify();
            }))
            .child(if armed { "sure?" } else { label })
            .into_any_element()
    }

    fn member(&self, task: &TaskRow, t: usize, index: usize, m: &MemberRow, cx: &mut Context<Self>) -> gpui::AnyElement {
        let color = settings::color_or_literal;
        let (dot, tint) = match m.status {
            "working" | "running" => ("●", "working"),
            "blocked" | "failed" => ("●", "blocked"),
            "done" => ("●", "done"),
            "starting" | "waiting" | "queued" => ("○", "dim"),
            _ => ("○", "muted"),
        };
        let word = match m.status {
            "blocked" => "needs you".to_owned(),
            "waiting" => format!("after {}", m.after.join(", ")),
            "queued" => "queued: machine full".to_owned(),
            other => other.to_owned(),
        };
        let place = if m.machine.is_empty() { String::new() } else { format!(" · {}", m.machine) };
        let place = if m.lead { format!("{place} · lead") } else { place };
        let terminal = m.terminal.clone();
        let about = m.error.clone().or_else(|| m.branch.clone()).unwrap_or_default();
        let key = (task.id.clone(), m.role.clone());
        let writing = self.messaging.as_ref() == Some(&key);
        let mut tools: Vec<gpui::AnyElement> = Vec::new();
        if m.can_diff {
            let (id, role) = key.clone();
            tools.push(self.action(format!("diff-{t}-{index}").into(), "diff", None, cx, move |_, cx| cx.emit(TasksEvent::Diff { task: id.clone(), role: role.clone() })));
        }
        if m.terminal.is_some() {
            let k = key.clone();
            tools.push(self.action(format!("msg-{t}-{index}").into(), if writing { "close" } else { "message" }, None, cx, move |this, _| {
                this.messaging = if this.messaging.as_ref() == Some(&k) { None } else { Some(k.clone()) };
                this.clear_message = true;
            }));
        }
        div()
            .flex()
            .flex_col()
            .ml(settings::z(8.0))
            .child(
                div()
                    .id(SharedString::from(format!("member-{t}-{index}")))
                    .flex()
                    .flex_col()
                    .px(settings::z(10.0))
                    .py(settings::z(4.0))
                    .rounded(settings::z(6.0))
                    .when(terminal.is_some(), |d| {
                        d.cursor_pointer().hover(|d| d.bg(settings::color_or_literal("raised"))).on_mouse_down(MouseButton::Left, cx.listener(move |_, _, _, cx| {
                            if let Some(t) = terminal.clone() {
                                cx.emit(TasksEvent::Show(t));
                            }
                        }))
                    })
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(settings::z(6.0))
                            .child(div().flex_none().text_color(color(tint)).child(dot))
                            .child(div().flex_none().text_color(color("foreground")).child(m.role.clone()))
                            .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_size(settings::z(12.0)).text_color(color("dim")).child(format!("{}{place}", m.agent)))
                            .child(div().flex_none().text_size(settings::z(12.0)).text_color(color(if tint == "muted" { "dim" } else { tint })).child(word)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .pl(settings::z(18.0))
                            .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_size(settings::z(11.5)).text_color(color(if m.error.is_some() { "blocked" } else { "dim" })).child(about))
                            .children(tools),
                    ),
            )
            .when(writing, |d| {
                d.child(div().mx(settings::z(10.0)).mb(settings::z(4.0)).h(settings::z(28.0)).px(settings::z(8.0)).flex().items_center().rounded(settings::z(6.0)).bg(color("surface")).child(div().flex_1().min_w_0().child(Input::new(&self.message))))
            })
            .into_any_element()
    }
}

impl Render for TasksPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::mem::take(&mut self.clear) {
            self.input.update(cx, |input, cx| input.set_value("", window, cx));
        }
        if std::mem::take(&mut self.clear_message) {
            self.message.update(cx, |input, cx| input.set_value("", window, cx));
            if self.messaging.is_some() {
                self.message.update(cx, |input, cx| input.focus(window, cx));
            }
        }
        let color = settings::color_or_literal;
        let header = div()
            .flex()
            .flex_row()
            .items_center()
            .flex_none()
            .h(settings::z(40.0))
            .px(settings::z(16.0))
            .child(div().flex_1().text_size(settings::z(14.0)).font_weight(gpui::FontWeight::SEMIBOLD).text_color(color("foreground")).child("Tasks"));

        let agent = self.agent();
        let offered = self.agents();
        let none_here = offered.is_empty();
        let agents: Vec<gpui::AnyElement> = offered.into_iter().map(|name| {
            let on = agent.as_ref() == Some(&name);
            let pick = name.clone();
            self.chip(format!("agent-{name}").into(), name, on, cx, move |this| this.agent = Some(pick.clone()))
        }).collect();
        let mut teams = vec![self.chip("team-solo".into(), "Solo".into(), self.team.is_none(), cx, |this| this.team = None)];
        teams.extend(self.choices.teams.clone().into_iter().map(|name| {
            let on = self.team.as_ref() == Some(&name);
            let pick = name.clone();
            self.chip(format!("team-{name}").into(), name, on, cx, move |this| this.team = Some(pick.clone()))
        }));
        let machine = self.machine();
        let mut places = vec![self.chip("machine-here".into(), "This computer".into(), machine.is_empty(), cx, |this| this.machine = Some(String::new()))];
        places.extend(self.choices.machines.clone().into_iter().map(|name| {
            let on = machine == name;
            let pick = name.clone();
            self.chip(format!("machine-{name}").into(), name, on, cx, move |this| this.machine = Some(pick.clone()))
        }));
        let can = self.has_text && agent.is_some();
        let start = div()
            .id("start")
            .flex_none()
            .h(settings::z(28.0))
            .px(settings::z(12.0))
            .flex()
            .items_center()
            .rounded(settings::z(6.0))
            .text_size(settings::z(12.0))
            .map(|d| {
                if can {
                    d.bg(color("accent")).text_color(color("background")).cursor_pointer().hover(|d| d.opacity(0.85)).on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.start(cx)))
                } else {
                    d.bg(color("raised")).text_color(color("dim"))
                }
            })
            .child("Start");
        let hint = if none_here {
            "No known agent is installed there: add yours to agents.json."
        } else if self.team.is_some() {
            "Agent: for roles that don't name one."
        } else {
            ""
        };
        let form = div()
            .flex()
            .flex_col()
            .flex_none()
            .pb(settings::z(8.0))
            .border_b_1()
            .border_color(color("border"))
            .child(div().mx(settings::z(10.0)).mb(settings::z(8.0)).px(settings::z(8.0)).py(settings::z(6.0)).rounded(settings::z(6.0)).bg(color("surface")).child(Textarea::new(&self.input)))
            .child(self.choice_row("Agent", agents))
            .child(self.choice_row("Team", teams))
            .child(self.choice_row("Where", places))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .px(settings::z(12.0))
                    .pt(settings::z(4.0))
                    .child(div().flex_1().min_w_0().text_size(settings::z(11.0)).text_color(color("dim")).child(hint))
                    .child(start),
            );

        let mut list = div().id("tasks").flex_1().min_h_0().overflow_y_scroll().flex().flex_col().gap(settings::z(8.0)).px(settings::z(6.0)).py(settings::z(8.0));
        if self.rows.is_empty() {
            list = list.child(div().px(settings::z(10.0)).text_color(color("dim")).child("No tasks yet. Each task runs in its own checkouts; agents, roles and teams are files in Helda's home (agents.json, roles/, teams/)."));
        }
        let rows = self.rows.clone();
        for (t, task) in rows.iter().enumerate() {
            let finished = task.members.iter().filter(|m| matches!(m.status, "done" | "idle" | "ended")).count();
            let summary = format!("{} · {finished}/{}", task.kind, task.members.len());
            let id = task.id.clone();
            let forget = {
                let id = id.clone();
                self.action(format!("forget-{t}").into(), "×", Some(format!("forget:{id}")), cx, move |_, cx| cx.emit(TasksEvent::Forget(id.clone())))
            };
            let head = div()
                .flex()
                .flex_row()
                .items_center()
                .gap(settings::z(6.0))
                .px(settings::z(10.0))
                .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_color(color("foreground")).font_weight(gpui::FontWeight::MEDIUM).child(task.title.clone()))
                .child(div().flex_none().text_size(settings::z(11.5)).text_color(color("dim")).child(summary))
                .child(forget);
            let members: Vec<gpui::AnyElement> = task.members.iter().enumerate().map(|(i, m)| self.member(task, t, i, m, cx)).collect();
            let mut actions: Vec<gpui::AnyElement> = Vec::new();
            if !task.busy {
                if task.in_git {
                    let (a, b) = (id.clone(), id.clone());
                    actions.push(self.action(format!("merge-{t}").into(), "merge", Some(format!("merge:{id}")), cx, move |_, cx| cx.emit(TasksEvent::Merge(a.clone()))));
                    actions.push(self.action(format!("pr-{t}").into(), "pull request", None, cx, move |_, cx| cx.emit(TasksEvent::PullRequest(b.clone()))));
                }
                let c = id.clone();
                actions.push(self.action(format!("discard-{t}").into(), "discard", Some(format!("discard:{id}")), cx, move |_, cx| cx.emit(TasksEvent::Discard(c.clone()))));
            }
            let note = task.note.clone().filter(|n| !n.is_empty()).map(|note| {
                // One line per member's result.
                div().flex().flex_col().pl(settings::z(28.0)).pr(settings::z(10.0)).text_size(settings::z(11.5)).text_color(color("muted"))
                    .children(note.split(" · ").map(|line| div().child(line.to_owned())).collect::<Vec<_>>())
            });
            let foot = div()
                .flex()
                .flex_row()
                .items_center()
                .justify_end()
                .gap(settings::z(2.0))
                .pr(settings::z(4.0))
                .children(actions);
            list = list.child(div().flex().flex_col().gap(settings::z(2.0)).child(head).children(members).children(note).child(foot));
        }

        div().size_full().flex().flex_col().bg(color("background")).text_size(settings::z(13.0)).child(header).child(form).child(list)
    }
}
