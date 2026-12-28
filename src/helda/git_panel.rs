//! HELDA: the app's own git panel for the shown space's repository: what
//! changed (staging, discarding, committing, stashing), the refs, and the
//! history as a graph. `git.rs` reads and writes; this draws and asks.

use super::git::{self, Change, Lanes, RefKind, Snapshot};
use super::remote::Loc;
use super::{run, transfer};
use crate::settings;
use gpui::prelude::*;
use gpui::{Bounds, Context, Entity, EventEmitter, Hsla, MouseButton, PathBuilder, Pixels, Point, SharedString, Subscription, Task, UniformListScrollHandle, Window, canvas, div, point, px, rgb, size, svg, uniform_list};
use gpui_base::input::{Input, InputEvent, InputState};
use std::time::Duration;

const BRANCH: &[u8] = include_bytes!("../../defaults/mods/workspace-chrome/git-branch.svg");
const PLUS: &[u8] = include_bytes!("../../defaults/mods/workspace-chrome/plus.svg");
const MINUS: &[u8] = include_bytes!("../../defaults/mods/workspace-chrome/minus.svg");
const CROSS: &[u8] = include_bytes!("../../defaults/mods/workspace-chrome/x.svg");
const FILE: &[u8] = include_bytes!("../../defaults/mods/files/file.svg");

/// How long after one reading the next starts.
const POLL: Duration = Duration::from_secs(3);
/// The same for a repository on another machine: each reading is a few trips there.
const POLL_REMOTE: Duration = Duration::from_secs(6);
/// The graph draws this many columns; a wider history is cut on the right.
const COLUMNS: usize = 10;
/// What arms "discard everything", where a file's path arms its own.
const ALL: &str = "\0all";

#[derive(Clone, Copy, PartialEq)]
enum View {
    Changes,
    Refs,
    History,
}

#[derive(Clone, Copy, PartialEq)]
enum Section {
    Staged,
    Unstaged,
    Plain,
}

#[derive(Clone)]
enum Line {
    Heading { title: &'static str, count: usize, section: Section },
    Change { change: Change, staged: bool },
    Ref(usize),
    Commit(usize),
    Note(SharedString),
}

pub enum GitEvent {
    /// Open the file in the editor.
    Open(Loc),
    /// Show what changed in a file.
    Diff { root: Loc, path: String, staged: bool, untracked: bool },
    /// Show what a commit changed.
    Commit { root: Loc, sha: String },
    /// Show the space of another checkout (`git worktree`), opening one when none shows it.
    Worktree(Loc),
}

pub struct GitPane {
    folder: Option<Loc>,
    /// Why there is nothing to read (no space).
    empty: SharedString,
    snapshot: Option<Snapshot>,
    /// Why the last reading or action failed.
    error: Option<SharedString>,
    view: View,
    lines: Vec<Line>,
    /// How many columns this history's graph takes.
    columns: usize,
    message: Entity<InputState>,
    has_message: bool,
    branch: Entity<InputState>,
    has_branch: bool,
    scroll: UniformListScrollHandle,
    /// An action is running: its buttons wait.
    busy: bool,
    /// An action went through: empty its field at the next draw (that needs the window).
    clear_message: bool,
    clear_branch: bool,
    /// A discard asked once: the same button again does it.
    armed: Option<String>,
    /// Bumped by each folder change, so an old reading is dropped.
    generation: u64,
    /// The repositories inside a folder that is in none, to pick from, each
    /// with how many files changed.
    repos: Vec<(Loc, usize)>,
    /// The repository picked in each such folder, while the app runs.
    picked: std::collections::HashMap<Loc, Loc>,
    /// The project's other side (`transfer.rs`): on another machine, or for a
    /// repository there, on this computer. Read with each repository shown.
    twin: Option<Loc>,
    twin_of: Option<Loc>,
    /// The form that says where the other side is, open.
    linking: bool,
    /// The other machines, for that form.
    machines: Vec<String>,
    machine: Option<String>,
    place: Entity<InputState>,
    clear_place: bool,
    /// What the last send or bring did.
    said: Option<SharedString>,
    _poll: Task<()>,
    _inputs: [Subscription; 3],
}

impl EventEmitter<GitEvent> for GitPane {}

pub fn status_color(code: char) -> Hsla {
    rgb(match code {
        'A' | '?' => 0x7fc77f,
        'D' => 0xe5593a,
        'U' => 0xe6b450,
        'R' | 'C' => 0x4f9de6,
        _ => 0xd9b44a,
    })
    .into()
}

fn lane_color(column: usize) -> Hsla {
    const COLORS: [u32; 8] = [0x4f9de6, 0x7fc77f, 0xe6b450, 0xc792ea, 0xe5593a, 0x62c4c9, 0xf78c6c, 0xd9b44a];
    rgb(COLORS[column % COLORS.len()]).into()
}

fn stroke(window: &mut Window, from: Point<Pixels>, to: Point<Pixels>, color: Hsla) {
    let mut path = PathBuilder::stroke(px(1.6));
    path.move_to(from);
    if from.x == to.x {
        path.line_to(to);
    } else {
        // Leave and arrive vertically, so lines of neighbouring rows join smoothly.
        let middle = from.y + (to.y - from.y) * 0.5;
        path.cubic_bezier_to(to, point(from.x, middle), point(to.x, middle));
    }
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

/// One row of the commit graph: the lines through it and the commit's dot.
fn graph(lanes: Lanes, columns: usize) -> impl IntoElement {
    let lane = settings::z(12.0);
    let radius = settings::z(3.5);
    canvas(|_, _, _| {}, move |bounds, _, window, _| {
        let x = |column: usize| bounds.origin.x + lane * (column as f32 + 0.5);
        let (top, bottom) = (bounds.origin.y, bounds.origin.y + bounds.size.height);
        let middle = top + bounds.size.height * 0.5;
        let shown = |column: &&usize| **column < columns;
        for &column in lanes.pass.iter().filter(shown) {
            stroke(window, point(x(column), top), point(x(column), bottom), lane_color(column));
        }
        if lanes.col >= columns {
            return;
        }
        let dot = point(x(lanes.col), middle);
        for &column in lanes.into.iter().filter(shown) {
            stroke(window, point(x(column), top), dot, lane_color(column));
        }
        for &column in lanes.out.iter().filter(shown) {
            stroke(window, dot, point(x(column), bottom), lane_color(column));
        }
        let circle = Bounds::new(point(dot.x - radius, dot.y - radius), size(radius * 2.0, radius * 2.0));
        window.paint_quad(gpui::fill(circle, lane_color(lanes.col)).corner_radii(radius));
    })
    .flex_none()
    .w(lane * columns as f32)
    .h_full()
}

impl GitPane {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let message = cx.new(|cx| InputState::new(window, cx).placeholder("Commit message"));
        let on_message = cx.subscribe(&message, |this, input, event: &InputEvent, cx| match event {
            InputEvent::Change => {
                let has = !input.read(cx).value().trim().is_empty();
                if has != this.has_message {
                    this.has_message = has;
                    cx.notify();
                }
            }
            // Ctrl+Enter commits, as in most git panels.
            InputEvent::PressEnter { secondary: true, .. } => this.commit(cx),
            _ => {}
        });
        let branch = cx.new(|cx| InputState::new(window, cx).placeholder("New branch from here"));
        let on_branch = cx.subscribe(&branch, |this, input, event: &InputEvent, cx| match event {
            InputEvent::Change => {
                let has = !input.read(cx).value().trim().is_empty();
                if has != this.has_branch {
                    this.has_branch = has;
                    cx.notify();
                }
            }
            InputEvent::PressEnter { .. } => this.create_branch(cx),
            _ => {}
        });
        let place = cx.new(|cx| InputState::new(window, cx).placeholder("Folder on the other side"));
        let on_place = cx.subscribe(&place, |this, _, event: &InputEvent, cx| {
            if let InputEvent::PressEnter { .. } = event {
                this.save_link(cx);
            }
        });
        // Read again a little after each reading ends, off the window's thread: a
        // slow `git status` in a huge repository only delays the next one.
        let poll = cx.spawn(async move |this, cx| {
            loop {
                let Ok(asked) = this.update(cx, |this, _| this.folder.clone().map(|folder| (this.picked.get(&folder).cloned(), folder, this.generation))) else { return };
                let mut wait = POLL;
                if let Some((picked, folder, generation)) = asked {
                    if folder.machine.is_some() {
                        wait = POLL_REMOTE;
                    }
                    let read = cx.background_executor().spawn(async move { git::read(&folder, picked.as_ref()) }).await;
                    let Ok(()) = this.update(cx, |this, cx| this.take(generation, read, cx)) else { return };
                }
                cx.background_executor().timer(wait).await;
            }
        });
        Self {
            folder: None,
            empty: "No space open.".into(),
            snapshot: None,
            error: None,
            view: View::Changes,
            lines: Vec::new(),
            columns: 1,
            message,
            has_message: false,
            branch,
            has_branch: false,
            scroll: UniformListScrollHandle::new(),
            busy: false,
            clear_message: false,
            clear_branch: false,
            armed: None,
            generation: 0,
            repos: Vec::new(),
            picked: std::collections::HashMap::new(),
            twin: None,
            twin_of: None,
            linking: false,
            machines: Vec::new(),
            machine: None,
            place,
            clear_place: false,
            said: None,
            _poll: poll,
            _inputs: [on_message, on_branch, on_place],
        }
    }

    /// The folder whose repository is shown, or none with the reason why.
    pub fn set_root(&mut self, root: Result<Loc, &'static str>, cx: &mut Context<Self>) {
        let (folder, empty) = match root {
            Ok(folder) => (Some(folder), self.empty.clone()),
            Err(why) => (None, why.into()),
        };
        if folder == self.folder && empty == self.empty {
            return;
        }
        self.empty = empty;
        if folder != self.folder {
            self.folder = folder;
            self.generation += 1;
            self.snapshot = None;
            self.repos.clear();
            self.error = None;
            self.armed = None;
            self.rebuild();
            self.refresh(cx);
        }
        cx.notify();
    }

    fn take(&mut self, generation: u64, read: git::Reading, cx: &mut Context<Self>) {
        if generation != self.generation {
            return;
        }
        if self.repos != read.repos {
            self.repos = read.repos;
            cx.notify();
        }
        match read.snapshot {
            Ok(snapshot) => {
                if self.twin_of.as_ref() != Some(&snapshot.root) {
                    self.twin = transfer::twin(&snapshot.root);
                    self.twin_of = Some(snapshot.root.clone());
                    (self.linking, self.said) = (false, None);
                    cx.notify();
                }
                if self.snapshot.as_ref() == Some(&snapshot) {
                    return;
                }
                // It reads again: what was wrong was the reading.
                if self.snapshot.is_none() {
                    self.error = None;
                }
                self.snapshot = Some(snapshot);
            }
            Err(error) => {
                if self.snapshot.is_none() && self.error.as_ref().is_some_and(|e| e.as_ref() == error) {
                    return;
                }
                self.snapshot = None;
                self.error = Some(error.into());
            }
        }
        self.rebuild();
        cx.notify();
    }

    /// Reads now, without waiting for the next poll.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        let Some(folder) = self.folder.clone() else { return };
        let (generation, picked) = (self.generation, self.picked.get(&folder).cloned());
        cx.spawn(async move |this, cx| {
            let read = cx.background_executor().spawn(async move { git::read(&folder, picked.as_ref()) }).await;
            let _ = this.update(cx, |this, cx| this.take(generation, read, cx));
        })
        .detach();
    }

    /// Shows another of the repositories inside the folder.
    fn pick(&mut self, repo: Loc, cx: &mut Context<Self>) {
        let Some(folder) = self.folder.clone() else { return };
        if self.snapshot.as_ref().is_some_and(|s| s.root == repo) {
            return;
        }
        self.picked.insert(folder, repo);
        // What is being read of the other one is dropped.
        self.generation += 1;
        (self.error, self.armed, self.said) = (None, None, None);
        self.refresh(cx);
        cx.notify();
    }

    /// Goes to the repository a file is in, when the folder holds several (the editor's file got the focus).
    pub fn follow(&mut self, file: &Loc, cx: &mut Context<Self>) {
        let inside = self.repos.iter().map(|(repo, _)| repo).filter(|repo| repo.machine == file.machine && file.path.starts_with(&repo.path)).max_by_key(|repo| repo.path.as_os_str().len()).cloned();
        if let Some(repo) = inside {
            self.pick(repo, cx);
        }
    }

    /// Runs a git action off the window's thread, then reads the repository again.
    fn act(&mut self, cx: &mut Context<Self>, action: impl FnOnce(Loc) -> Result<(), String> + Send + 'static, done: impl FnOnce(&mut Self, &mut Context<Self>) + 'static) {
        let Some(root) = self.snapshot.as_ref().map(|s| s.root.clone()) else { return };
        if self.busy {
            return;
        }
        self.busy = true;
        self.armed = None;
        self.error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx.background_executor().spawn(async move { action(root) }).await;
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                match result {
                    Ok(()) => done(this, cx),
                    Err(error) => this.error = Some(error.into()),
                }
                this.refresh(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn set_staged(&mut self, paths: Vec<String>, staged: bool, cx: &mut Context<Self>) {
        if paths.is_empty() {
            return;
        }
        self.act(cx, move |root| if staged { git::stage(&root, &paths) } else { git::unstage(&root, &paths) }, |_, _| {});
    }

    /// Throwing work away asks twice: the first press arms the button, the second does it.
    fn discard(&mut self, key: &str, changes: Vec<Change>, cx: &mut Context<Self>) {
        if changes.is_empty() || self.busy {
            return;
        }
        if self.armed.as_deref() != Some(key) {
            self.armed = Some(key.to_owned());
            cx.notify();
            return;
        }
        self.act(cx, move |root| git::discard(&root, &changes), |_, _| {});
    }

    fn commit(&mut self, cx: &mut Context<Self>) {
        let message = self.message.read(cx).value().trim().to_owned();
        let nothing = self.snapshot.as_ref().is_none_or(|s| s.status.staged.is_empty());
        if message.is_empty() || nothing {
            return;
        }
        self.act(cx, move |root| git::commit(&root, &message), |this, _| {
            this.has_message = false;
            this.clear_message = true;
        });
    }

    fn create_branch(&mut self, cx: &mut Context<Self>) {
        let name = self.branch.read(cx).value().trim().to_owned();
        if name.is_empty() {
            return;
        }
        self.act(cx, move |root| git::create_branch(&root, &name), |this, _| {
            this.has_branch = false;
            this.clear_branch = true;
        });
    }

    fn rebuild(&mut self) {
        let mut lines = Vec::new();
        if let Some(snapshot) = &self.snapshot {
            match self.view {
                View::Changes => {
                    let status = &snapshot.status;
                    lines.push(Line::Heading { title: "Staged", count: status.staged.len(), section: Section::Staged });
                    lines.extend(status.staged.iter().cloned().map(|change| Line::Change { change, staged: true }));
                    lines.push(Line::Heading { title: "Changes", count: status.unstaged.len(), section: Section::Unstaged });
                    lines.extend(status.unstaged.iter().cloned().map(|change| Line::Change { change, staged: false }));
                    if status.staged.is_empty() && status.unstaged.is_empty() {
                        lines.push(Line::Note("Nothing changed since the last commit.".into()));
                    }
                }
                View::Refs => {
                    for (kind, title) in [(RefKind::Local, "Branches"), (RefKind::Remote, "Remote branches"), (RefKind::Tag, "Tags")] {
                        let of_kind: Vec<usize> = snapshot.refs.iter().enumerate().filter(|(_, r)| r.kind == kind).map(|(i, _)| i).collect();
                        if !of_kind.is_empty() {
                            lines.push(Line::Heading { title, count: of_kind.len(), section: Section::Plain });
                            lines.extend(of_kind.into_iter().map(Line::Ref));
                        }
                    }
                }
                View::History => {
                    lines.extend((0..snapshot.log.len()).map(Line::Commit));
                    if snapshot.log.is_empty() {
                        lines.push(Line::Note("No commits yet.".into()));
                    }
                }
            }
            self.columns = snapshot.log.iter().map(|commit| commit.lanes.width()).max().unwrap_or(1).min(COLUMNS);
        }
        self.lines = lines;
    }

    /// Shows the view called `name`; false when there is none.
    pub fn show_named(&mut self, name: &str, cx: &mut Context<Self>) -> bool {
        let view = match name {
            "changes" => View::Changes,
            "refs" => View::Refs,
            "history" => View::History,
            _ => return false,
        };
        self.show(view, cx);
        true
    }

    fn show(&mut self, view: View, cx: &mut Context<Self>) {
        if self.view != view {
            self.view = view;
            self.armed = None;
            self.rebuild();
            self.scroll.scroll_to_item(0, gpui::ScrollStrategy::Top);
            cx.notify();
        }
    }

    /// Opens or closes the form that says where the project's other side is.
    fn toggle_link(&mut self, cx: &mut Context<Self>) {
        self.linking = !self.linking;
        self.clear_place = true;
        cx.notify();
        let here = self.snapshot.as_ref().is_some_and(|s| s.root.machine.is_none());
        if self.linking && here {
            cx.spawn(async move |this, cx| {
                let machines = cx.background_executor().spawn(async move { run::machines() }).await;
                let _ = this.update(cx, |this, cx| {
                    this.machines = machines;
                    cx.notify();
                });
            })
            .detach();
        }
    }

    /// The machine the form has picked: the one pressed, else the twin's, else the first.
    fn picked(&self) -> Option<String> {
        let known = |m: &String| self.machines.contains(m);
        self.machine.clone().filter(known).or_else(|| self.twin.as_ref().and_then(|t| t.machine.clone()).filter(known)).or_else(|| self.machines.first().cloned())
    }

    /// Remembers the other side the form describes.
    fn save_link(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.snapshot.as_ref().map(|s| s.root.clone()) else { return };
        // A repository here has its twin on a machine; one there has it here.
        let machine = if root.machine.is_none() { self.picked() } else { None };
        if root.machine.is_none() && machine.is_none() {
            self.error = Some("Add a machine first (Settings, Machines): the other side is on one.".into());
            return cx.notify();
        }
        let typed = self.place.read(cx).value().trim().to_owned();
        let Some(folder) = Some(typed).filter(|t| !t.is_empty()).or_else(|| transfer::default_twin(&root, machine.as_deref())) else { return };
        let other = Loc::new(machine, folder);
        match transfer::link(&root, &other) {
            Ok(()) => (self.twin, self.linking, self.error) = (Some(other), false, None),
            Err(error) => self.error = Some(error.into()),
        }
        cx.notify();
    }

    /// Sends this repository's branch and work to its other side, or brings them from there.
    fn transfer(&mut self, send: bool, cx: &mut Context<Self>) {
        let Some(root) = self.snapshot.as_ref().map(|s| s.root.clone()) else { return };
        let Some(other) = self.twin.clone() else { return self.toggle_link(cx) };
        if self.busy {
            return;
        }
        self.busy = true;
        (self.armed, self.error, self.said, self.linking) = (None, None, None, false);
        cx.notify();
        let generation = self.generation;
        cx.spawn(async move |this, cx| {
            let result = cx.background_executor().spawn(async move {
                let (from, to) = if send { (root, other) } else { (other, root) };
                let done = transfer::sync(&from, &to)?;
                // The paths in full, so each side finds the other; and what the project runs goes with it.
                transfer::link(&done.from, &done.to)?;
                run::share(&done.from, &done.to);
                Ok::<_, String>(done)
            }).await;
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                match result {
                    Ok(done) => {
                        if generation == this.generation {
                            this.twin = Some(if send { done.to.clone() } else { done.from.clone() });
                            this.said = Some(done.summary.into());
                        }
                        // It arrived there for the first time: its space is shown.
                        if done.first {
                            cx.emit(GitEvent::Worktree(done.to));
                        }
                    }
                    Err(error) => this.error = Some(error.into()),
                }
                this.refresh(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn icon_button(&self, id: impl Into<gpui::ElementId>, icon: &'static [u8], cx: &mut Context<Self>, run: impl Fn(&mut Self, &mut Context<Self>) + 'static) -> gpui::AnyElement {
        div()
            .id(id)
            .flex_none()
            .p(settings::z(3.0))
            .rounded(settings::z(4.0))
            .cursor_pointer()
            .text_color(settings::color_or_literal("dim"))
            .hover(|d| d.bg(settings::color_or_literal("border")).text_color(settings::color_or_literal("foreground")))
            .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                run(this, cx);
            }))
            // An icon takes its own color: it does not inherit the button's.
            .child(svg().data(icon).size(settings::z(13.0)).text_color(settings::color_or_literal("muted")))
            .into_any_element()
    }

    /// A small button with words; `strong` is one that needs a second look.
    fn text_button(&self, id: impl Into<gpui::ElementId>, label: impl Into<SharedString>, enabled: bool, strong: bool, cx: &mut Context<Self>, run: impl Fn(&mut Self, &mut Context<Self>) + 'static) -> gpui::AnyElement {
        let color = settings::color_or_literal;
        div()
            .id(id)
            .flex_none()
            .h(settings::z(22.0))
            .px(settings::z(7.0))
            .flex()
            .items_center()
            .rounded(settings::z(5.0))
            .whitespace_nowrap()
            .text_size(settings::z(11.5))
            .map(|d| {
                if !enabled {
                    d.text_color(color("dim")).opacity(0.5)
                } else {
                    d.text_color(color(if strong { "blocked" } else { "muted" }))
                        .cursor_pointer()
                        .hover(|d| d.bg(settings::color_or_literal("border")).text_color(settings::color_or_literal("foreground")))
                        .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            run(this, cx);
                        }))
                }
            })
            .child(label.into())
            .into_any_element()
    }

    /// Send and Bring: Helda's green, so they are found.
    fn twin_button(&self, id: &'static str, label: &'static str, enabled: bool, cx: &mut Context<Self>, run: impl Fn(&mut Self, &mut Context<Self>) + 'static) -> gpui::AnyElement {
        let green: Hsla = rgb(0x00f84b).into();
        div()
            .id(id)
            .flex_none()
            .h(settings::z(26.0))
            .px(settings::z(10.0))
            .flex()
            .items_center()
            .rounded(settings::z(6.0))
            .whitespace_nowrap()
            .text_size(settings::z(12.0))
            .font_weight(gpui::FontWeight::MEDIUM)
            .border_1()
            .border_color(green.opacity(0.45))
            .text_color(green)
            .map(|d| {
                if !enabled {
                    d.opacity(0.4)
                } else {
                    d.cursor_pointer().hover(move |d| d.bg(green.opacity(0.15))).on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        run(this, cx);
                    }))
                }
            })
            .child(label)
            .into_any_element()
    }

    /// The cross that discards, or the words that ask again once it is armed.
    fn discard_button(&self, index: usize, key: String, changes: Vec<Change>, cx: &mut Context<Self>) -> gpui::AnyElement {
        if self.armed.as_deref() == Some(key.as_str()) {
            self.text_button(("sure", index), "discard?", true, true, cx, move |this, cx| this.discard(&key, changes.clone(), cx))
        } else {
            self.icon_button(("discard", index), CROSS, cx, move |this, cx| this.discard(&key, changes.clone(), cx))
        }
    }

    fn line(&self, line: &Line, index: usize, cx: &mut Context<Self>) -> gpui::AnyElement {
        let color = settings::color_or_literal;
        let height = if self.view == View::History { 40.0 } else { 26.0 };
        let row = div().id(index).h(settings::z(height)).w_full().flex().flex_row().items_center().gap(settings::z(6.0)).px(settings::z(10.0));
        let Some(snapshot) = &self.snapshot else { return row.into_any_element() };
        match line {
            Line::Note(text) => row.text_color(color("dim")).child(text.clone()).into_any_element(),
            Line::Heading { title, count, section } => {
                let row = row
                    .text_size(settings::z(11.5))
                    .text_color(color("muted"))
                    .child(div().flex_none().font_weight(gpui::FontWeight::SEMIBOLD).child(title.to_uppercase()))
                    .child(div().flex_1().text_color(color("dim")).child(count.to_string()));
                match section {
                    Section::Staged if *count > 0 => row
                        .child(self.icon_button(("all", index), MINUS, cx, |this, cx| {
                            let paths = this.snapshot.iter().flat_map(|s| &s.status.staged).map(|c| c.path.clone()).collect();
                            this.set_staged(paths, false, cx);
                        }))
                        .into_any_element(),
                    Section::Unstaged if *count > 0 => row
                        .child(self.discard_button(index, ALL.to_owned(), snapshot.status.unstaged.clone(), cx))
                        .child(self.icon_button(("all", index), PLUS, cx, |this, cx| {
                            let paths = this.snapshot.iter().flat_map(|s| &s.status.unstaged).map(|c| c.path.clone()).collect();
                            this.set_staged(paths, true, cx);
                        }))
                        .into_any_element(),
                    _ => row.into_any_element(),
                }
            }
            Line::Change { change, staged } => {
                let (folder, name) = change.path.rsplit_once('/').unwrap_or(("", change.path.as_str()));
                let (staged, gone) = (*staged, change.code == 'D');
                let file = snapshot.root.join(&change.path);
                let (root, path, untracked) = (snapshot.root.clone(), change.path.clone(), change.code == '?');
                let toggled = change.path.clone();
                row.cursor_pointer()
                    .rounded(settings::z(4.0))
                    .text_color(color("muted"))
                    .hover(|d| d.bg(settings::color_or_literal("raised")))
                    .on_mouse_down(MouseButton::Left, cx.listener(move |_, _, _, cx| {
                        cx.emit(GitEvent::Diff { root: root.clone(), path: path.clone(), staged, untracked });
                    }))
                    .child(div().flex_none().w(settings::z(12.0)).font_weight(gpui::FontWeight::SEMIBOLD).text_color(status_color(change.code)).child(if change.code == '?' { "U".to_owned() } else { change.code.to_string() }))
                    .child(div().flex_none().whitespace_nowrap().when(gone, |d| d.line_through()).child(name.to_owned()))
                    .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_size(settings::z(12.0)).text_color(color("dim")).child(folder.to_owned()))
                    // A deleted file has nothing to open.
                    .when(!gone, |d| d.child(self.icon_button(("open", index), FILE, cx, move |_, cx| cx.emit(GitEvent::Open(file.clone())))))
                    .when(!staged, |d| d.child(self.discard_button(index, change.path.clone(), vec![change.clone()], cx)))
                    .child(self.icon_button(("one", index), if staged { MINUS } else { PLUS }, cx, move |this, cx| this.set_staged(vec![toggled.clone()], !staged, cx)))
                    .into_any_element()
            }
            Line::Ref(at) => {
                let Some(r) = snapshot.refs.get(*at) else { return row.into_any_element() };
                let name = r.name.clone();
                // A branch checked out in another worktree can't be switched to here: go there instead.
                let elsewhere = r.worktree.as_ref().map(|path| Loc::new(snapshot.root.machine.clone(), path));
                let can_switch = r.kind == RefKind::Local && !r.current && elsewhere.is_none() && !self.busy;
                row.text_color(color(if r.current { "foreground" } else { "muted" }))
                    .child(div().flex_none().w(settings::z(12.0)).text_color(color("accent")).child(if r.current { "●" } else { "" }))
                    .child(div().flex_none().whitespace_nowrap().child(r.name.clone()))
                    .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_size(settings::z(12.0)).text_color(color("dim")).child(format!("{}  {}", r.sha, r.subject)))
                    .when_some(elsewhere, |d, there| {
                        let folder = there.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| there.text());
                        d.child(div().flex_none().max_w(settings::z(120.0)).overflow_hidden().whitespace_nowrap().text_size(settings::z(11.5)).text_color(color("dim")).child(format!("in {folder}")))
                            .child(self.text_button(("worktree", index), "open", true, false, cx, move |_, cx| cx.emit(GitEvent::Worktree(there.clone()))))
                    })
                    .when(can_switch, |d| {
                        d.child(self.text_button(("switch", index), "switch", true, false, cx, move |this, cx| {
                            let branch = name.clone();
                            this.act(cx, move |root| git::checkout(&root, &branch), |_, _| {});
                        }))
                    })
                    .into_any_element()
            }
            Line::Commit(at) => {
                let Some(commit) = snapshot.log.get(*at) else { return row.into_any_element() };
                let refs = commit.refs.split(", ").filter(|r| !r.is_empty()).map(|r| r.trim_start_matches("HEAD -> ").to_owned());
                let (root, sha) = (snapshot.root.clone(), commit.sha.clone());
                // The subject has the row's width to itself; who and when go below it.
                let subject = div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(settings::z(5.0))
                    .overflow_hidden()
                    .children(refs.map(|name| div().flex_none().px(settings::z(5.0)).rounded(settings::z(4.0)).bg(color("raised")).text_size(settings::z(11.0)).text_color(color("accent")).whitespace_nowrap().child(name)))
                    .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_color(color("foreground")).child(commit.subject.clone()));
                let about = div().overflow_hidden().whitespace_nowrap().text_size(settings::z(11.5)).text_color(color("dim")).child(format!("{} · {} · {}", commit.short(), commit.author, commit.when));
                row.cursor_pointer()
                    .rounded(settings::z(4.0))
                    .hover(|d| d.bg(settings::color_or_literal("raised")))
                    .on_mouse_down(MouseButton::Left, cx.listener(move |_, _, _, cx| cx.emit(GitEvent::Commit { root: root.clone(), sha: sha.clone() })))
                    .child(graph(commit.lanes.clone(), self.columns))
                    .child(div().flex_1().min_w_0().flex().flex_col().justify_center().gap(settings::z(1.0)).child(subject).child(about))
                    .into_any_element()
            }
        }
    }

    fn tab(&self, id: &'static str, label: String, view: View, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let color = settings::color_or_literal;
        let on = self.view == view;
        div()
            .id(id)
            .flex_none()
            .px(settings::z(9.0))
            .h(settings::z(24.0))
            .flex()
            .items_center()
            .rounded(settings::z(6.0))
            .cursor_pointer()
            .text_size(settings::z(12.0))
            .text_color(color(if on { "foreground" } else { "muted" }))
            .when(on, |d| d.bg(color("raised")))
            .hover(|d| d.bg(settings::color_or_literal("raised")))
            .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| this.show(view, cx)))
            .child(label)
    }

    /// A field with a button beside it that acts on what was typed.
    fn field(&self, input: &Entity<InputState>, button: gpui::AnyElement) -> gpui::Div {
        div()
            .flex()
            .flex_row()
            .items_center()
            .flex_none()
            .gap(settings::z(6.0))
            .mx(settings::z(10.0))
            .mb(settings::z(6.0))
            .child(div().flex_1().min_w_0().h(settings::z(28.0)).px(settings::z(8.0)).flex().items_center().rounded(settings::z(6.0)).bg(settings::color_or_literal("surface")).child(div().flex_1().min_w_0().child(Input::new(input))))
            .child(button)
    }

    fn main_button(&self, id: &'static str, label: &'static str, enabled: bool, cx: &mut Context<Self>, run: impl Fn(&mut Self, &mut Context<Self>) + 'static) -> gpui::AnyElement {
        let color = settings::color_or_literal;
        div()
            .id(id)
            .flex_none()
            .h(settings::z(28.0))
            .px(settings::z(10.0))
            .flex()
            .items_center()
            .rounded(settings::z(6.0))
            .text_size(settings::z(12.0))
            .map(|d| {
                if enabled {
                    d.bg(color("accent")).text_color(color("background")).cursor_pointer().hover(|d| d.opacity(0.85)).on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| run(this, cx)))
                } else {
                    d.bg(color("raised")).text_color(color("dim"))
                }
            })
            .child(label)
            .into_any_element()
    }
}

impl Render for GitPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::mem::take(&mut self.clear_message) {
            self.message.update(cx, |input, cx| input.set_value("", window, cx));
        }
        if std::mem::take(&mut self.clear_branch) {
            self.branch.update(cx, |input, cx| input.set_value("", window, cx));
        }
        if std::mem::take(&mut self.clear_place) {
            // The form starts from where the other side is now.
            let now = self.twin.as_ref().map(Loc::text).unwrap_or_default();
            self.place.update(cx, |input, cx| input.set_value(now, window, cx));
        }
        let color = settings::color_or_literal;
        let branch: SharedString = self.snapshot.as_ref().map(|s| s.status.branch.clone()).unwrap_or_default().into();
        let header = div()
            .flex()
            .flex_row()
            .items_center()
            .flex_none()
            .h(settings::z(40.0))
            .px(settings::z(16.0))
            .gap(settings::z(8.0))
            .child(div().flex_1().text_size(settings::z(14.0)).font_weight(gpui::FontWeight::SEMIBOLD).text_color(color("foreground")).child("Git"))
            .when(!branch.is_empty(), |d| {
                d.child(svg().data(BRANCH).flex_none().size(settings::z(13.0)).text_color(color("dim")))
                    .child(div().flex_none().max_w(settings::z(200.0)).overflow_hidden().whitespace_nowrap().text_size(settings::z(12.0)).text_color(color("muted")).child(branch))
            });

        // A folder in no repository, with several inside: which one is shown.
        let shown = self.snapshot.as_ref().map(|s| s.root.clone()).or_else(|| self.folder.as_ref().and_then(|f| self.picked.get(f).cloned()));
        let repos = (!self.repos.is_empty()).then(|| {
            let folder = self.folder.clone().unwrap_or_default();
            let chips: Vec<gpui::AnyElement> = self.repos.iter().enumerate().map(|(index, (repo, changed))| {
                let on = shown.as_ref() == Some(repo);
                let name = repo.path.strip_prefix(&folder.path).unwrap_or(&repo.path).to_string_lossy().replace('\\', "/");
                let pick = repo.clone();
                div()
                    .id(("repo", index))
                    .flex_none()
                    .h(settings::z(24.0))
                    .px(settings::z(9.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(settings::z(5.0))
                    .rounded(settings::z(6.0))
                    .cursor_pointer()
                    .text_size(settings::z(12.0))
                    .text_color(color(if on { "foreground" } else { "muted" }))
                    .when(on, |d| d.bg(color("raised")))
                    .hover(|d| d.bg(settings::color_or_literal("raised")))
                    .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| this.pick(pick.clone(), cx)))
                    .child(name)
                    .when(*changed > 0, |d| d.child(div().text_size(settings::z(11.0)).text_color(status_color('M')).child(changed.to_string())))
                    .into_any_element()
            }).collect();
            div().flex().flex_row().flex_wrap().flex_none().gap(settings::z(2.0)).px(settings::z(10.0)).pb(settings::z(6.0)).children(chips)
        });

        let Some(snapshot) = &self.snapshot else {
            let text = if self.folder.is_none() { self.empty.clone() } else { self.error.clone().unwrap_or_else(|| "Reading the repository…".into()) };
            return div().size_full().flex().flex_col().bg(color("background")).text_size(settings::z(13.0)).child(header).children(repos).child(div().flex_1().p(settings::z(16.0)).text_color(color("dim")).child(text));
        };
        let status = &snapshot.status;
        let idle = !self.busy;

        let changed = status.staged.len() + status.unstaged.len();
        let tabs = div()
            .flex()
            .flex_row()
            .flex_none()
            .gap(settings::z(4.0))
            .px(settings::z(10.0))
            .pb(settings::z(4.0))
            .child(self.tab("changes", if changed > 0 { format!("Changes {changed}") } else { "Changes".into() }, View::Changes, cx))
            .child(self.tab("refs", "Refs".into(), View::Refs, cx))
            .child(self.tab("history", "History".into(), View::History, cx));

        // Talking to the remote, and putting work away: the same in every view.
        let has_upstream = status.upstream.is_some();
        let count = |label: &str, n: u32, arrow: &str| if n > 0 { format!("{label} {arrow}{n}") } else { label.to_owned() };
        let tools = div()
            .flex()
            .flex_row()
            .items_center()
            .flex_none()
            .gap(settings::z(2.0))
            .px(settings::z(10.0))
            .pb(settings::z(6.0))
            .child(self.text_button("fetch", "Fetch", idle, false, cx, |this, cx| this.act(cx, |root| git::fetch(&root), |_, _| {})))
            .child(self.text_button("pull", count("Pull", status.behind, "↓"), idle && has_upstream, false, cx, |this, cx| this.act(cx, |root| git::pull(&root), |_, _| {})))
            .child(self.text_button("push", count("Push", status.ahead, "↑"), idle, false, cx, move |this, cx| this.act(cx, move |root| git::push(&root, has_upstream), |_, _| {})))
            .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().px(settings::z(6.0)).text_size(settings::z(11.5)).text_color(color("dim")).child(if self.busy { "working…" } else { "" }))
            .child(self.text_button("stash", "Stash", idle && changed > 0, false, cx, |this, cx| this.act(cx, |root| git::stash(&root), |_, _| {})))
            .child(self.text_button("pop", if snapshot.stashes > 0 { format!("Pop {}", snapshot.stashes) } else { "Pop".into() }, idle && snapshot.stashes > 0, false, cx, |this, cx| this.act(cx, |root| git::stash_pop(&root), |_, _| {})));

        // The same project on another machine: its branch and work go there, or come from there.
        let twin = self.twin.clone();
        let other: SharedString = match &twin {
            Some(twin) => transfer::place(twin).into(),
            None if snapshot.root.machine.is_none() => "choose a machine…".into(),
            None => "choose a folder…".into(),
        };
        let twins_title = div().flex_none().px(settings::z(12.0)).pb(settings::z(4.0)).text_size(settings::z(11.0)).text_color(color("dim")).child(if snapshot.root.machine.is_none() { "This project on another machine" } else { "This project on this computer" });
        let twins = div()
            .flex()
            .flex_row()
            .items_center()
            .flex_none()
            .gap(settings::z(6.0))
            .px(settings::z(10.0))
            .pb(settings::z(6.0))
            .child(self.twin_button("send", "Send →", idle, cx, |this, cx| this.transfer(true, cx)))
            .child(self.twin_button("bring", "← Bring", idle && twin.is_some(), cx, |this, cx| this.transfer(false, cx)))
            .child(
                div()
                    .id("twin")
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .px(settings::z(6.0))
                    .text_size(settings::z(11.5))
                    .text_color(color("dim"))
                    .cursor_pointer()
                    .hover(|d| d.text_color(settings::color_or_literal("foreground")))
                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.toggle_link(cx)))
                    .child(other),
            );
        let link = self.linking.then(|| {
            let here = snapshot.root.machine.is_none();
            let picked = self.picked();
            let machines: Vec<gpui::AnyElement> = self.machines.iter().enumerate().map(|(index, name)| {
                let (on, pick) = (picked.as_ref() == Some(name), name.clone());
                self.text_button(("twin-machine", index), if on { format!("● {name}") } else { name.clone() }, true, false, cx, move |this, cx| {
                    this.machine = Some(pick.clone());
                    cx.notify();
                })
            }).collect();
            let hint = if !here {
                "The folder on this computer (empty: one of the same name in your home)."
            } else if machines.is_empty() {
                "No other machine yet: add one in Settings, Machines."
            } else {
                "The machine, and the folder there (empty: one of the same name in its home)."
            };
            div()
                .flex()
                .flex_col()
                .flex_none()
                .child(div().px(settings::z(12.0)).pb(settings::z(4.0)).text_size(settings::z(11.5)).text_color(color("dim")).child(hint))
                .when(here && !machines.is_empty(), |d| d.child(div().flex().flex_row().flex_wrap().gap(settings::z(2.0)).px(settings::z(10.0)).pb(settings::z(4.0)).children(machines)))
                .child(self.field(&self.place, self.main_button("twin-set", "Set", true, cx, |this, cx| this.save_link(cx))))
        });
        let said = self.said.clone().map(|said| {
            div().flex_none().mx(settings::z(10.0)).mb(settings::z(6.0)).px(settings::z(8.0)).py(settings::z(4.0)).rounded(settings::z(6.0)).bg(color("raised")).text_size(settings::z(12.0)).text_color(color("muted")).child(said)
        });

        let field = match self.view {
            View::Changes => {
                let can = self.has_message && !status.staged.is_empty() && idle;
                Some(self.field(&self.message, self.main_button("commit", "Commit", can, cx, |this, cx| this.commit(cx))))
            }
            View::Refs => Some(self.field(&self.branch, self.main_button("create", "Create", self.has_branch && idle, cx, |this, cx| this.create_branch(cx)))),
            View::History => None,
        };

        let error = self.error.clone().map(|error| {
            div().flex_none().mx(settings::z(10.0)).mb(settings::z(6.0)).px(settings::z(8.0)).py(settings::z(4.0)).rounded(settings::z(6.0)).bg(color("raised")).text_size(settings::z(12.0)).text_color(color("blocked")).child(error)
        });

        let list = uniform_list("helda-git", self.lines.len(), cx.processor(|this, range: std::ops::Range<usize>, _window, cx| {
            let shown: Vec<Line> = range.clone().filter_map(|index| this.lines.get(index).cloned()).collect();
            shown.iter().zip(range).map(|(line, index)| this.line(line, index, cx)).collect::<Vec<_>>()
        }))
        .track_scroll(&self.scroll)
        .flex_1()
        .min_h_0()
        .px(settings::z(6.0));

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(color("background"))
            .text_size(settings::z(13.0))
            .child(header)
            .children(repos)
            .child(tabs)
            .child(tools)
            .child(twins_title)
            .child(twins)
            .children(link)
            .children(field)
            .children(said)
            .children(error)
            .child(list)
    }
}
