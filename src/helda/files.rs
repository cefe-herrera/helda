//! HELDA: the app's own file explorer: the focused space's folder as a
//! tree, read lazily and kept current; a click on a file opens it in the
//! app's editor. The folder may be on another machine: it is read there,
//! off the window's thread.

use super::fileops::{self, Op};
use super::remote::{self, Loc};
use crate::settings;
use gpui::prelude::*;
use gpui::{ClickEvent, ClipboardItem, Context, Entity, EventEmitter, FocusHandle, Hsla, KeyDownEvent, MouseButton, MouseDownEvent, Pixels, Point, ScrollStrategy, SharedString, Subscription, Task, UniformListScrollHandle, Window, anchored, deferred, div, rgb, svg, uniform_list};
use gpui_base::input::{Input, InputEvent, InputState};
use std::sync::{Arc, Mutex};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::time::Duration;

const FOLDER: &[u8] = include_bytes!("../../defaults/mods/files/folder.svg");
const FILE: &[u8] = include_bytes!("../../defaults/mods/files/file.svg");
const CHEVRON_RIGHT: &[u8] = include_bytes!("../../defaults/mods/files/chevron-right.svg");
const CHEVRON_DOWN: &[u8] = include_bytes!("../../defaults/mods/files/chevron-down.svg");
const SEARCH: &[u8] = include_bytes!("../../defaults/mods/workspace-chrome/search.svg");

/// A folder shows this many entries at most; the rest are counted.
const PER_FOLDER: usize = 2000;
/// A search shows this many files at most.
const RESULTS: usize = 300;
/// Without git, a search looks at this many files at most.
const WALK: usize = 50_000;
/// How often open folders are read again.
const POLL: Duration = Duration::from_secs(2);
/// The same on another machine, where each reading is a trip there.
const POLL_REMOTE: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, PartialEq)]
struct Entry {
    name: String,
    dir: bool,
}

#[derive(Clone, Debug, PartialEq)]
struct Listing {
    entries: Vec<Entry>,
    /// Entries left out past `PER_FOLDER`.
    more: usize,
    error: Option<String>,
    /// Being read on another machine.
    loading: bool,
}

impl Listing {
    fn loading() -> Self {
        Self { entries: Vec::new(), more: 0, error: None, loading: true }
    }

    fn failed(error: String) -> Self {
        Self { entries: Vec::new(), more: 0, error: Some(error), loading: false }
    }

    /// Folders first, then by name without regard to case. `.git` is left out.
    fn of(entries: impl IntoIterator<Item = (String, bool)>) -> Self {
        let mut entries: Vec<Entry> = entries.into_iter().filter(|(name, _)| name != ".git").map(|(name, dir)| Entry { name, dir }).collect();
        entries.sort_by(|a, b| b.dir.cmp(&a.dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())).then_with(|| a.name.cmp(&b.name)));
        let more = entries.len().saturating_sub(PER_FOLDER);
        entries.truncate(PER_FOLDER);
        Self { entries, more, error: None, loading: false }
    }
}

#[derive(Clone)]
struct Row {
    path: PathBuf,
    name: SharedString,
    dir: bool,
    depth: usize,
    open: bool,
    /// Not a file: a note under its folder (unreadable, truncated).
    note: bool,
    /// A search result's folder, beside its name.
    detail: SharedString,
}

pub enum FilesEvent {
    Open(Loc),
}

/// What was cut or copied in an explorer, for any explorer to paste.
#[derive(Clone, Debug, PartialEq)]
struct Clip {
    machine: Option<String>,
    path: PathBuf,
    /// Pasting moves it.
    cut: bool,
}

static CLIP: Mutex<Option<Clip>> = Mutex::new(None);

fn clip() -> Option<Clip> {
    CLIP.lock().ok().and_then(|clip| clip.clone())
}

/// The menu a right click opens: on a row, or on the folder shown (None).
struct Menu {
    at: Point<Pixels>,
    on: Option<PathBuf>,
}

/// A row being dragged to another folder.
struct Dragged {
    path: PathBuf,
    name: SharedString,
}

/// What follows the pointer while a row is dragged.
struct DragChip(SharedString);

impl Render for DragChip {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let color = settings::color_or_literal;
        div().h(settings::z(24.0)).px(settings::z(8.0)).flex().items_center().rounded(settings::z(5.0)).bg(color("surface")).text_size(settings::z(12.0)).text_color(color("foreground")).child(self.0.clone())
    }
}

pub struct FilesPane {
    /// The machine the root is on; None: this computer.
    machine: Option<String>,
    root: Option<PathBuf>,
    /// Folders of another machine to read, asked while building the rows.
    wanted: BTreeSet<PathBuf>,
    /// Why there is no tree (no space).
    empty: SharedString,
    open: BTreeSet<PathBuf>,
    listings: HashMap<PathBuf, Listing>,
    rows: Vec<Row>,
    selected: Option<PathBuf>,
    scroll: UniformListScrollHandle,
    search: Entity<InputState>,
    /// What is searched for, in lower case; empty: the tree is shown.
    query: String,
    /// Every file under the root, relative to it with `/`, for the search.
    index: Option<Arc<Vec<String>>>,
    indexing: Option<Task<()>>,
    results: Vec<Row>,
    /// What git says changed: a letter per file, `/` per folder with changes inside.
    marks: HashMap<PathBuf, char>,
    /// The keyboard is here after a click in the tree: Ctrl+C, X and V act on the selected row.
    focus: FocusHandle,
    menu: Option<Menu>,
    /// Why the last cut, copy or paste did not happen.
    notice: Option<SharedString>,
    _poll: Task<()>,
    _search: Subscription,
}

impl EventEmitter<FilesEvent> for FilesPane {}

/// A folder's entries on this computer.
fn list(dir: &Path) -> Listing {
    let read = match std::fs::read_dir(dir) {
        Ok(read) => read,
        Err(error) => return Listing::failed(error.to_string()),
    };
    Listing::of(read.flatten().map(|e| {
        // Follows links, so a link to a folder opens like one; a dangling link is a file.
        let dir = std::fs::metadata(e.path()).map(|m| m.is_dir()).unwrap_or(false);
        (e.file_name().to_string_lossy().into_owned(), dir)
    }))
}

/// Several folders' entries, here or on `machine` (one trip there for all).
fn lists(machine: Option<&str>, dirs: Vec<PathBuf>) -> Vec<(PathBuf, Listing)> {
    let Some(machine) = machine else {
        return dirs.into_iter().map(|dir| { let listing = list(&dir); (dir, listing) }).collect();
    };
    let texts: Vec<String> = dirs.iter().map(|dir| remote::path_text(Some(machine), dir)).collect();
    match remote::list(machine, &texts) {
        Ok(listings) if listings.len() == dirs.len() => {
            dirs.into_iter().zip(listings).map(|(dir, listing)| (dir, listing.map_or_else(Listing::failed, Listing::of))).collect()
        }
        Ok(_) => dirs.into_iter().map(|dir| (dir, Listing::failed(format!("{machine} answered something else")))).collect(),
        Err(error) => dirs.into_iter().map(|dir| (dir, Listing::failed(error.clone()))).collect(),
    }
}

/// Every file under `root`, relative to it with `/`: what git tracks or
/// would track (so ignored folders stay out), else a bounded walk.
fn index(root: &Loc) -> Vec<String> {
    if let Some(files) = super::git::files(root) {
        return files;
    }
    match &root.machine {
        Some(machine) => remote::walk(machine, &root.text(), WALK).unwrap_or_default(),
        None => walk(&root.path),
    }
}

/// A bounded walk of a folder on this computer, heavy folders left out.
fn walk(root: &Path) -> Vec<String> {
    let (mut files, mut pending) = (Vec::new(), vec![root.to_owned()]);
    while let Some(dir) = pending.pop() {
        let Ok(read) = std::fs::read_dir(&dir) else { continue };
        for entry in read.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_dir() {
                if !matches!(name.as_str(), ".git" | "node_modules" | "target" | ".next" | "dist" | "build" | ".venv" | "__pycache__") {
                    pending.push(entry.path());
                }
            } else if let Ok(rel) = entry.path().strip_prefix(root) {
                files.push(rel.to_string_lossy().replace('\\', "/"));
                if files.len() >= WALK {
                    return files;
                }
            }
        }
    }
    files
}

/// The files whose path has every word of `query` (lower case), best first:
/// a word in the file's name before one only in its folders, then shorter paths.
fn search(files: &[String], query: &str) -> Vec<String> {
    let words: Vec<&str> = query.split_whitespace().collect();
    if words.is_empty() {
        return Vec::new();
    }
    let mut hits: Vec<(bool, usize, &String)> = files
        .iter()
        .filter_map(|path| {
            let lower = path.to_lowercase();
            if !words.iter().all(|w| lower.contains(w)) {
                return None;
            }
            let name = lower.rsplit('/').next().unwrap_or(&lower);
            Some((!words.iter().any(|w| name.contains(w)), path.len(), path))
        })
        .collect();
    hits.sort();
    hits.into_iter().take(RESULTS).map(|(_, _, path)| path.clone()).collect()
}

/// The tint of a file's icon, by what kind of file it is.
fn tint(name: &str, dir: bool) -> Hsla {
    let lower = name.to_ascii_lowercase();
    let ext = lower.rsplit_once('.').map_or("", |(_, e)| e);
    let hex = if dir {
        match lower.as_str() {
            "src" | "crates" => 0x7fc77f,
            "tests" | "test" => 0x4fc1b0,
            "docs" | "doc" => 0x5aa9e6,
            "target" | "node_modules" | "dist" | "build" => 0x6b7280,
            "assets" | "api" | "public" => 0xe6b450,
            ".github" | ".vscode" => 0x8b949e,
            _ => 0x90a4ae,
        }
    } else {
        match ext {
            "rs" => 0xde8f5f,
            "js" | "mjs" | "cjs" | "jsx" => 0xe6c84f,
            "ts" | "tsx" | "mts" => 0x4f9de6,
            "json" | "jsonc" | "lock" => 0xd9b44a,
            "toml" | "yaml" | "yml" | "ini" => 0xb48ead,
            "md" | "txt" => 0x7fb6d9,
            "html" | "svelte" | "vue" => 0xe37b5c,
            "css" | "scss" => 0x6aa6f0,
            "py" => 0x6fa8dc,
            "go" | "zig" | "c" | "h" | "cpp" => 0x62c4c9,
            "sh" | "ps1" | "bat" => 0x8fd17a,
            "png" | "jpg" | "jpeg" | "gif" | "svg" | "ico" | "webp" => 0xc792ea,
            _ if lower.starts_with(".git") => 0xe5593a,
            _ => 0x90a4ae,
        }
    };
    rgb(hex).into()
}

impl FilesPane {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        // Open folders are read again off the window's thread, so a slow disk never stalls typing.
        let poll = cx.spawn(async move |this, cx| {
            let mut wait = POLL;
            loop {
                cx.background_executor().timer(wait).await;
                let Ok((dirs, root)) = this.update(cx, |this, _| (this.shown_dirs(), this.root_loc())) else { return };
                wait = if root.as_ref().is_some_and(|r| r.machine.is_some()) { POLL_REMOTE } else { POLL };
                if dirs.is_empty() {
                    continue;
                }
                let machine = root.as_ref().and_then(|r| r.machine.clone());
                let (listed, marks) = cx.background_executor().spawn(async move {
                    let marks = root.as_ref().map(super::git::marks).unwrap_or_default();
                    (lists(machine.as_deref(), dirs), marks)
                }).await;
                let Ok(()) = this.update(cx, |this, cx| {
                    if this.marks != marks {
                        this.marks = marks;
                        cx.notify();
                    }
                    this.take(listed, cx)
                }) else { return };
            }
        });
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search files"));
        let _search = cx.subscribe(&search, |this, input, event: &InputEvent, cx| match event {
            InputEvent::Change => {
                let query = input.read(cx).value().trim().to_lowercase();
                // Each new search reads the file list again: files come and go.
                if this.query.is_empty() && !query.is_empty() {
                    this.start_index(cx);
                }
                this.query = query;
                this.refresh_results();
                cx.notify();
            }
            InputEvent::PressEnter { .. } => {
                if let Some(first) = this.results.first().filter(|row| !row.note) {
                    let path = first.path.clone();
                    this.selected = Some(path.clone());
                    cx.emit(FilesEvent::Open(Loc::new(this.machine.clone(), path)));
                    cx.notify();
                }
            }
            _ => {}
        });
        Self {
            machine: None,
            root: None,
            wanted: BTreeSet::new(),
            empty: "No space open.".into(),
            open: BTreeSet::new(),
            listings: HashMap::new(),
            rows: Vec::new(),
            selected: None,
            scroll: UniformListScrollHandle::new(),
            search,
            query: String::new(),
            index: None,
            indexing: None,
            results: Vec::new(),
            marks: HashMap::new(),
            focus: cx.focus_handle(),
            menu: None,
            notice: None,
            _poll: poll,
            _search,
        }
    }

    /// The folder shown: the focused space's, or none with the reason why.
    pub fn set_root(&mut self, root: Result<Loc, &'static str>, cx: &mut Context<Self>) {
        let (machine, root, empty) = match root {
            Ok(root) => (root.machine, Some(root.path), self.empty.clone()),
            Err(why) => (None, None, why.into()),
        };
        if root == self.root && machine == self.machine && empty == self.empty {
            return;
        }
        self.empty = empty;
        if root != self.root || machine != self.machine {
            self.machine = machine;
            self.root = root;
            self.open.clear();
            self.listings.clear();
            self.wanted.clear();
            self.marks.clear();
            self.selected = None;
            if let Some(root) = self.root.clone() {
                let listing = self.read(&root);
                self.listings.insert(root, listing);
            }
            self.index = None;
            self.indexing = None;
            if !self.query.is_empty() {
                self.start_index(cx);
            }
            self.refresh_results();
        }
        self.rebuild(cx);
        cx.notify();
    }

    /// The shown folder and its machine.
    fn root_loc(&self) -> Option<Loc> {
        self.root.clone().map(|root| Loc::new(self.machine.clone(), root))
    }

    /// A folder's entries: read now here; on another machine, asked for and
    /// shown as being read until they come.
    fn read(&mut self, dir: &Path) -> Listing {
        if self.machine.is_none() {
            return list(dir);
        }
        self.wanted.insert(dir.to_owned());
        Listing::loading()
    }

    /// Reads the folders asked for on another machine, off the window's thread.
    fn fetch(&mut self, cx: &mut Context<Self>) {
        if self.wanted.is_empty() {
            return;
        }
        let dirs: Vec<PathBuf> = std::mem::take(&mut self.wanted).into_iter().collect();
        let machine = self.machine.clone();
        cx.spawn(async move |this, cx| {
            let asked = machine.clone();
            let listed = cx.background_executor().spawn(async move { lists(asked.as_deref(), dirs) }).await;
            let _ = this.update(cx, |this, cx| {
                if this.machine == machine {
                    this.take(listed, cx);
                }
            });
        })
        .detach();
    }

    /// Shows a file in the tree: its folders opened, its row selected and
    /// scrolled into view. A file outside the shown folder changes nothing.
    pub fn reveal(&mut self, file: &Loc, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else { return };
        if file.machine != self.machine {
            return;
        }
        let file = file.path.as_path();
        let Ok(inside) = file.strip_prefix(&root) else { return };
        let mut dir = root;
        if let Some(folders) = inside.parent() {
            for part in folders.components() {
                dir.push(part);
                if self.open.insert(dir.clone()) {
                    let listing = self.read(&dir);
                    self.listings.insert(dir.clone(), listing);
                }
            }
        }
        self.selected = Some(file.to_owned());
        self.rebuild(cx);
        if let Some(index) = self.rows.iter().position(|row| !row.note && row.path == file) {
            self.scroll.scroll_to_item(index, ScrollStrategy::Center);
        }
        cx.notify();
    }

    fn start_index(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.root_loc() else { return };
        self.indexing = Some(cx.spawn(async move |this, cx| {
            let for_root = root.clone();
            let files = cx.background_executor().spawn(async move { index(&for_root) }).await;
            let _ = this.update(cx, |this, cx| {
                if this.root_loc().as_ref() == Some(&root) {
                    this.index = Some(Arc::new(files));
                    this.indexing = None;
                    this.refresh_results();
                    cx.notify();
                }
            });
        }));
    }

    fn refresh_results(&mut self) {
        let (Some(root), Some(index)) = (self.root.as_ref(), self.index.as_ref()) else {
            self.results.clear();
            return;
        };
        self.results = search(index, &self.query)
            .into_iter()
            .map(|rel| {
                let (folder, name) = rel.rsplit_once('/').unwrap_or(("", rel.as_str()));
                Row { path: root.join(&rel), name: name.to_owned().into(), dir: false, depth: 0, open: false, note: false, detail: folder.to_owned().into() }
            })
            .collect();
    }

    /// The root and every open folder under it that is still listed.
    fn shown_dirs(&self) -> Vec<PathBuf> {
        self.root.iter().cloned().chain(self.open.iter().filter(|dir| self.listings.contains_key(*dir)).cloned()).collect()
    }

    fn take(&mut self, listed: Vec<(PathBuf, Listing)>, cx: &mut Context<Self>) {
        let mut changed = false;
        for (dir, listing) in listed {
            // Closed, or another root, while it was being read.
            if Some(&dir) != self.root.as_ref() && !self.open.contains(&dir) {
                continue;
            }
            // A poll that started before a folder was asked for must not hide what it found.
            if listing.loading && self.listings.get(&dir).is_some_and(|l| !l.loading) {
                continue;
            }
            if self.listings.get(&dir) != Some(&listing) {
                self.listings.insert(dir, listing);
                changed = true;
            }
        }
        if changed {
            self.rebuild(cx);
            cx.notify();
        }
    }

    fn toggle(&mut self, dir: &Path, cx: &mut Context<Self>) {
        if !self.open.remove(dir) {
            self.open.insert(dir.to_owned());
            let listing = self.read(dir);
            self.listings.insert(dir.to_owned(), listing);
        } else {
            // What was open inside stays remembered, but is read again when shown.
            self.listings.retain(|listed, _| !listed.starts_with(dir) || listed == dir);
            self.listings.remove(dir);
        }
        self.rebuild(cx);
        cx.notify();
    }

    /// Cuts or copies a row: kept for any explorer to paste, its path on the clipboard.
    fn copy(&mut self, path: &Path, cut: bool, cx: &mut Context<Self>) {
        if let Ok(mut clip) = CLIP.lock() {
            *clip = Some(Clip { machine: self.machine.clone(), path: path.to_owned(), cut });
        }
        cx.write_to_clipboard(ClipboardItem::new_string(remote::path_text(self.machine.as_deref(), path)));
        self.notice = None;
        cx.notify();
    }

    /// The folder something pasted or dropped on `on` goes into: a folder
    /// itself, a file's folder, and the folder shown for no row.
    fn folder_at(&self, on: Option<&Path>) -> Option<PathBuf> {
        let root = self.root.clone()?;
        let Some(on) = on else { return Some(root) };
        if self.rows.iter().any(|row| !row.note && row.dir && row.path == on) {
            return Some(on.to_owned());
        }
        Some(on.parent().map_or(root, Path::to_owned))
    }

    /// Pastes what was cut or copied where `on` says (`folder_at`).
    fn paste(&mut self, on: Option<&Path>, cx: &mut Context<Self>) {
        let Some(clip) = clip() else { return };
        if clip.machine != self.machine {
            self.notice = Some("That was copied on another machine; it is pasted on the machine it is on.".into());
            cx.notify();
            return;
        }
        let Some(into) = self.folder_at(on) else { return };
        self.put(if clip.cut { Op::Move } else { Op::Copy }, clip.path, into, cx);
    }

    /// Copies or moves `source` into the folder `into`, off the window's
    /// thread, then shows that folder with it inside.
    fn put(&mut self, op: Op, source: PathBuf, into: PathBuf, cx: &mut Context<Self>) {
        // On itself: beside itself.
        let into = if into == source { source.parent().map_or(into.clone(), Path::to_owned) } else { into };
        if op == Op::Move && source.parent() == Some(into.as_path()) {
            return;
        }
        let machine = self.machine.clone();
        self.notice = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let (on, from, to) = (machine.clone(), source.clone(), into.clone());
            let result = cx.background_executor().spawn(async move { fileops::put(on.as_deref(), op, &from, &to) }).await;
            let _ = this.update(cx, |this, cx| {
                if this.machine != machine {
                    return;
                }
                match result {
                    Err(error) => this.notice = Some(error.into()),
                    Ok(()) => {
                        if op == Op::Move {
                            // What was cut is pasted once.
                            if let Ok(mut clip) = CLIP.lock() && clip.as_ref().is_some_and(|c| c.cut && c.machine == machine && c.path == source) {
                                *clip = None;
                            }
                            if this.selected.as_ref() == Some(&source) {
                                this.selected = source.file_name().map(|name| into.join(name));
                            }
                            this.open.retain(|dir| !dir.starts_with(&source));
                            this.listings.retain(|dir, _| !dir.starts_with(&source));
                        }
                        if Some(&into) != this.root.as_ref() {
                            this.open.insert(into.clone());
                        }
                        this.index = None;
                        if !this.query.is_empty() {
                            this.start_index(cx);
                        }
                    }
                }
                this.rebuild(cx);
                this.refresh(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Reads every shown folder again now, off the window's thread.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        let (dirs, machine) = (self.shown_dirs(), self.machine.clone());
        cx.spawn(async move |this, cx| {
            let asked = machine.clone();
            let listed = cx.background_executor().spawn(async move { lists(asked.as_deref(), dirs) }).await;
            let _ = this.update(cx, |this, cx| {
                if this.machine == machine {
                    this.take(listed, cx);
                }
            });
        })
        .detach();
    }

    /// The menu's lines: cut and copy for a row, paste when there is something to.
    fn menu_items(&self, menu: &Menu, cx: &mut Context<Self>) -> Vec<gpui::AnyElement> {
        let color = settings::color_or_literal;
        let key = |letter: &str| if cfg!(target_os = "macos") { format!("⌘{letter}") } else { format!("Ctrl+{letter}") };
        let item = |id: &'static str, label: &'static str, hint: String, can: bool, cx: &mut Context<Self>, run: Box<dyn Fn(&mut Self, &mut Context<Self>)>| {
            div()
                .id(id)
                .h(settings::z(26.0))
                .mx(settings::z(4.0))
                .px(settings::z(8.0))
                .flex()
                .flex_row()
                .items_center()
                .rounded(settings::z(4.0))
                .text_color(color(if can { "foreground" } else { "dim" }))
                .when(can, |d| {
                    d.cursor_pointer().hover(|d| d.bg(settings::color_or_literal("raised"))).on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.menu = None;
                        run(this, cx);
                        cx.notify();
                    }))
                })
                .child(div().flex_1().child(label))
                .child(div().flex_none().text_size(settings::z(11.0)).text_color(color("dim")).child(hint))
                .into_any_element()
        };
        let mut items = Vec::new();
        if let Some(path) = &menu.on {
            let (a, b) = (path.clone(), path.clone());
            items.push(item("files-cut", "Cut", key("X"), true, cx, Box::new(move |this, cx| this.copy(&a, true, cx))));
            items.push(item("files-copy", "Copy", key("C"), true, cx, Box::new(move |this, cx| this.copy(&b, false, cx))));
        }
        let on = menu.on.clone();
        let can = clip().is_some_and(|clip| clip.machine == self.machine);
        items.push(item("files-paste", "Paste", key("V"), can, cx, Box::new(move |this, cx| this.paste(on.as_deref(), cx))));
        items
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let mut rows = Vec::new();
        if let Some(root) = self.root.clone() {
            self.push(&root, 0, &mut rows);
        }
        self.rows = rows;
        self.fetch(cx);
    }

    fn push(&mut self, dir: &Path, depth: usize, rows: &mut Vec<Row>) {
        // A folder opened before its parent was closed and shown again.
        if !self.listings.contains_key(dir) {
            let listing = self.read(dir);
            self.listings.insert(dir.to_owned(), listing);
        }
        let listing = self.listings[dir].clone();
        let note = |text: String| Row { path: dir.to_owned(), name: text.into(), dir: false, depth, open: false, note: true, detail: SharedString::default() };
        if listing.loading {
            rows.push(note("Reading…".into()));
        }
        if let Some(error) = &listing.error {
            rows.push(note(format!("cannot read this folder: {error}")));
        }
        for entry in &listing.entries {
            let path = dir.join(&entry.name);
            let open = entry.dir && self.open.contains(&path);
            rows.push(Row { path: path.clone(), name: entry.name.clone().into(), dir: entry.dir, depth, open, note: false, detail: SharedString::default() });
            if open {
                self.push(&path, depth + 1, rows);
            }
        }
        if listing.more > 0 {
            rows.push(note(format!("{} more not shown", listing.more)));
        }
    }

    fn row(&self, row: &Row, index: usize, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let color = settings::color_or_literal;
        let indent = settings::z(10.0 + 14.0 * row.depth as f32);
        let line = div().id(index).h(settings::z(26.0)).w_full().flex().flex_row().items_center().gap(settings::z(6.0)).pl(indent).pr(settings::z(8.0));
        if row.note {
            return line.text_color(color("dim")).child(div().pl(settings::z(20.0)).whitespace_nowrap().child(row.name.clone()));
        }
        let selected = self.selected.as_deref() == Some(row.path.as_path());
        let chevron = div().flex_none().size(settings::z(14.0)).when(row.dir, |d| {
            d.child(svg().data(if row.open { CHEVRON_DOWN } else { CHEVRON_RIGHT }).size(settings::z(14.0)).text_color(color("dim")))
        });
        let icon = svg().data(if row.dir { FOLDER } else { FILE }).flex_none().size(settings::z(15.0)).text_color(tint(&row.name, row.dir));
        let (path, dir) = (row.path.clone(), row.dir);
        let (menu_path, drop_path) = (row.path.clone(), row.path.clone());
        let cut = clip().is_some_and(|clip| clip.cut && clip.machine == self.machine && clip.path == row.path);
        // git's word on the file: its name takes the color, a letter says which change.
        let mark = self.marks.get(&row.path).copied();
        let marked = mark.map(|code| super::git_panel::status_color(if code == '/' { 'M' } else { code }));
        line.cursor_pointer()
            .rounded(settings::z(4.0))
            .text_color(color(if selected { "foreground" } else { "muted" }))
            .when(selected, |d| d.bg(color("raised")))
            .hover(|d| d.bg(settings::color_or_literal("raised")))
            .when(cut, |d| d.opacity(0.5))
            // A click, not a press: a press may start dragging the row elsewhere.
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.selected = Some(path.clone());
                if dir {
                    this.toggle(&path, cx);
                } else {
                    cx.emit(FilesEvent::Open(Loc::new(this.machine.clone(), path.clone())));
                    cx.notify();
                }
            }))
            .on_mouse_down(MouseButton::Right, cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                window.focus(&this.focus, cx);
                this.selected = Some(menu_path.clone());
                this.menu = Some(Menu { at: event.position, on: Some(menu_path.clone()) });
                cx.notify();
            }))
            .on_drag(Dragged { path: row.path.clone(), name: row.name.clone() }, |dragged, _, _, cx| cx.new(|_| DragChip(dragged.name.clone())))
            .drag_over::<Dragged>(|style, _, _, _| style.bg(settings::color_or_literal("raised")))
            .on_drop(cx.listener(move |this, dragged: &Dragged, _, cx| {
                if let Some(into) = this.folder_at(Some(&drop_path)) {
                    this.put(Op::Move, dragged.path.clone(), into, cx);
                }
            }))
            .child(chevron)
            .child(icon)
            .child(div().flex_none().whitespace_nowrap().when_some(marked, |d, tint| d.text_color(tint)).child(row.name.clone()))
            .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_size(settings::z(12.0)).text_color(color("dim")).child(row.detail.clone()))
            .children(mark.zip(marked).map(|(code, tint)| {
                let letter = match code {
                    '/' => "●".to_owned(),
                    '?' => "U".to_owned(),
                    code => code.to_string(),
                };
                div().flex_none().pr(settings::z(4.0)).text_size(settings::z(11.0)).font_weight(gpui::FontWeight::SEMIBOLD).text_color(tint).child(letter)
            }))
    }
}

impl Render for FilesPane {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let color = settings::color_or_literal;
        let folder = self.root.as_ref().map(|r| r.file_name().map_or_else(|| r.to_string_lossy().into_owned(), |n| n.to_string_lossy().into_owned())).unwrap_or_default();
        // A folder on another machine says which.
        let name: SharedString = match &self.machine {
            Some(machine) if self.root.is_some() => format!("{folder} · {machine}"),
            _ => folder,
        }
        .into();
        let header = div()
            .flex()
            .flex_row()
            .items_center()
            .flex_none()
            .h(settings::z(40.0))
            .px(settings::z(16.0))
            .gap(settings::z(8.0))
            .child(div().flex_1().text_size(settings::z(14.0)).font_weight(gpui::FontWeight::SEMIBOLD).text_color(color("foreground")).child("Files"))
            .child(div().flex_none().max_w(settings::z(200.0)).overflow_hidden().whitespace_nowrap().text_size(settings::z(12.0)).text_color(color("dim")).child(name));
        let searching = !self.query.is_empty();
        let field = div()
            .flex_none()
            .mx(settings::z(10.0))
            .mb(settings::z(6.0))
            .px(settings::z(8.0))
            .h(settings::z(28.0))
            .flex()
            .items_center()
            .gap(settings::z(6.0))
            .rounded(settings::z(6.0))
            .bg(color("surface"))
            .child(svg().data(SEARCH).flex_none().size(settings::z(14.0)).text_color(color("dim")))
            .child(div().flex_1().min_w_0().child(Input::new(&self.search)));
        let message = |text: SharedString| div().p(settings::z(16.0)).text_color(color("dim")).child(text).into_any_element();
        let body = if self.root.is_none() {
            message(self.empty.clone())
        } else if searching && self.index.is_none() {
            message("Reading the file list…".into())
        } else if searching && self.results.is_empty() {
            message("No file matches.".into())
        } else {
            let count = if searching { self.results.len() } else { self.rows.len() };
            uniform_list("helda-files", count, cx.processor(|this, range: std::ops::Range<usize>, _window, cx| {
                let rows = if this.query.is_empty() { &this.rows } else { &this.results };
                let shown: Vec<Row> = range.clone().filter_map(|index| rows.get(index).cloned()).collect();
                shown.iter().zip(range).map(|(row, index)| this.row(row, index, cx)).collect::<Vec<_>>()
            }))
            .track_scroll(&self.scroll)
            .flex_1()
            .min_h_0()
            .px(settings::z(6.0))
            .into_any_element()
        };
        // Below the rows too: a click there takes the keyboard, a right click
        // or a drop there means the folder shown.
        let body = div()
            .id("helda-files-body")
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| window.focus(&this.focus, cx)))
            .when(self.root.is_some(), |d| {
                d.on_mouse_down(MouseButton::Right, cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    window.focus(&this.focus, cx);
                    this.menu = Some(Menu { at: event.position, on: None });
                    cx.notify();
                }))
                .on_drop(cx.listener(|this, dragged: &Dragged, _, cx| {
                    if let Some(into) = this.folder_at(None) {
                        this.put(Op::Move, dragged.path.clone(), into, cx);
                    }
                }))
            })
            .child(body);
        let notice = self.notice.clone().map(|text| {
            div()
                .id("helda-files-notice")
                .flex_none()
                .px(settings::z(12.0))
                .py(settings::z(6.0))
                .text_size(settings::z(12.0))
                .text_color(color("blocked"))
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                    this.notice = None;
                    cx.notify();
                }))
                .child(text)
        });
        let menu = self.menu.as_ref().map(|menu| {
            let items = self.menu_items(menu, cx);
            deferred(anchored().position(menu.at).snap_to_window().child(
                div()
                    .id("helda-files-menu")
                    .occlude()
                    .w(settings::z(170.0))
                    .py(settings::z(4.0))
                    .flex()
                    .flex_col()
                    .rounded(settings::z(6.0))
                    .border_1()
                    .border_color(color("border"))
                    .bg(color("surface"))
                    .text_size(settings::z(12.5))
                    .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                        this.menu = None;
                        cx.notify();
                    }))
                    .children(items),
            ))
        });
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(color("background"))
            .text_size(settings::z(13.0))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                // Typing in the search field is not about the rows.
                if !this.focus.is_focused(window) {
                    return;
                }
                let key = &event.keystroke;
                if key.key == "escape" {
                    if this.menu.take().is_some() {
                        cx.notify();
                    }
                    return;
                }
                if !key.modifiers.secondary(cx) || key.modifiers.alt || key.modifiers.shift {
                    return;
                }
                let selected = this.selected.clone();
                match (key.key.as_str(), selected) {
                    ("c", Some(path)) => this.copy(&path, false, cx),
                    ("x", Some(path)) => this.copy(&path, true, cx),
                    ("v", selected) => this.paste(selected.as_deref(), cx),
                    _ => return,
                }
                cx.stop_propagation();
            }))
            .child(header)
            .when(self.root.is_some(), |d| d.child(field))
            .child(body)
            .children(notice)
            .children(menu)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_come_first_then_names_without_case_and_git_is_hidden() {
        let dir = std::env::temp_dir().join(format!("helda-files-list-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for folder in ["src", ".git", "Zeta"] {
            std::fs::create_dir_all(dir.join(folder)).unwrap();
        }
        for file in ["b.txt", "A.md", ".gitignore"] {
            std::fs::write(dir.join(file), "").unwrap();
        }
        let listing = list(&dir);
        let names: Vec<(&str, bool)> = listing.entries.iter().map(|e| (e.name.as_str(), e.dir)).collect();
        assert_eq!(names, [("src", true), ("Zeta", true), (".gitignore", false), ("A.md", false), ("b.txt", false)]);
        assert!(listing.error.is_none());
        assert!(list(&dir.join("missing")).error.is_some());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[gpui::test]
    fn revealing_a_file_opens_its_folders_and_selects_it(cx: &mut gpui::TestAppContext) {
        let dir = std::env::temp_dir().join(format!("helda-files-reveal-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src/components")).unwrap();
        std::fs::create_dir_all(dir.join("docs")).unwrap();
        let file = dir.join("src").join("components").join("Glyph.tsx");
        std::fs::write(&file, "").unwrap();
        cx.update(gpui_base::init);
        let (pane, cx) = cx.add_window_view(|window, cx| FilesPane::new(window, cx));
        pane.update(cx, |pane, cx| {
            pane.set_root(Ok(Loc::new(None, &dir)), cx);
            assert_eq!(pane.rows.len(), 2);
            pane.reveal(&Loc::new(None, &file), cx);
            let names: Vec<&str> = pane.rows.iter().map(|row| row.name.as_ref()).collect();
            assert_eq!(names, ["docs", "src", "components", "Glyph.tsx"]);
            assert_eq!(pane.selected.as_deref(), Some(file.as_path()));
            // Somewhere else: the tree stays as it is.
            pane.reveal(&Loc::new(None, std::env::temp_dir().join("elsewhere.txt")), cx);
            assert_eq!(pane.rows.len(), 4);
            // The same path on another machine is another file.
            pane.reveal(&Loc::new(Some("vps".into()), dir.join("docs").join("a.md")), cx);
            assert_eq!(pane.rows.len(), 4);
        });
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn another_machines_entries_are_sorted_like_these() {
        let listing = Listing::of([("b.txt".to_owned(), false), (".git".to_owned(), true), ("src".to_owned(), true), ("A.md".to_owned(), false)]);
        let names: Vec<(&str, bool)> = listing.entries.iter().map(|e| (e.name.as_str(), e.dir)).collect();
        assert_eq!(names, [("src", true), ("A.md", false), ("b.txt", false)]);
    }

    #[test]
    fn search_wants_every_word_and_prefers_the_file_name() {
        let files: Vec<String> = ["src/components/Glyph.tsx", "src/glyphs/index.ts", "README.md", "src/app/page.tsx"].map(str::to_owned).into();
        assert_eq!(search(&files, "glyph"), ["src/components/Glyph.tsx", "src/glyphs/index.ts"]);
        assert_eq!(search(&files, "src tsx page"), ["src/app/page.tsx"]);
        assert!(search(&files, "nothing").is_empty());
        assert!(search(&files, "  ").is_empty());
    }
}
