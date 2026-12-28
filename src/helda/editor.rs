//! HELDA: a file open in the app's own code editor: syntax colors, line
//! numbers, folding, indentation and soft wrap from `gpui_base`'s editor;
//! reading, saving and noticing changes on disk here. The file may be on
//! another machine: it is read and written there.

use super::remote::{self, Loc};
use crate::settings;
use gpui::prelude::*;
use gpui::{App, Context, Entity, FocusHandle, Focusable as _, KeyDownEvent, MouseButton, Subscription, Window, div};
use gpui_base::input::{Editor, EditorState, InputBase, InputEvent, TabSize};
use std::path::Path;

/// Larger files are not opened: the highlighter reparses the whole text on every edit.
const MAX_BYTES: u64 = 8 * 1024 * 1024;
/// On another machine the file comes back encoded, inside what a program may print.
const MAX_REMOTE_BYTES: u64 = 4 * 1024 * 1024;

enum Notice {
    Error(String),
    /// The file changed on disk since it was read, and there are edits here.
    Conflict,
    /// A close was asked with unsaved edits.
    Unsaved,
}

pub struct EditorPane {
    file: Loc,
    /// Being read on another machine: nothing to edit yet.
    loading: bool,
    state: Entity<EditorState>,
    /// The file as it was last read or written (None: not there yet).
    disk: Option<String>,
    /// The editor's text matching `disk`.
    clean: String,
    dirty: bool,
    /// Written back with `\r\n` line ends.
    crlf: bool,
    /// The file can't be edited (unreadable, too large, not text).
    locked: bool,
    wrap: bool,
    /// A Markdown file shown as the page it describes, not as its text.
    preview: bool,
    notice: Option<Notice>,
    close_armed: bool,
    _sub: Subscription,
}

fn too_large(shown: &str, len: u64, max: u64) -> String {
    format!("{shown} is too large to edit here ({} MB; the limit is {} MB)", len / (1024 * 1024), max / (1024 * 1024))
}

/// The file's text, or None when there is no such file yet.
fn read(file: &Loc) -> Result<Option<String>, String> {
    let Some(machine) = &file.machine else { return read_here(&file.path) };
    let shown = format!("{}{}", file.text(), file.on());
    let bytes = match remote::read(machine, &file.text(), MAX_REMOTE_BYTES)? {
        remote::Read::Missing => return Ok(None),
        remote::Read::Folder => return Err(format!("{shown} is a folder")),
        remote::Read::TooLarge(len) => return Err(too_large(&shown, len, MAX_REMOTE_BYTES)),
        remote::Read::Text(bytes) => bytes,
    };
    String::from_utf8(bytes).map(Some).map_err(|_| format!("{shown} is not UTF-8 text"))
}

fn write(file: &Loc, text: &str) -> Result<(), String> {
    match &file.machine {
        None => crate::persist::write_atomic(&file.path, text).map_err(|e| format!("cannot save {}: {e}", file.path.display())),
        Some(machine) => remote::write(machine, &file.text(), text.as_bytes().to_vec()).map_err(|e| format!("cannot save {}{}: {e}", file.text(), file.on())),
    }
}

fn read_here(path: &Path) -> Result<Option<String>, String> {
    match std::fs::metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
        Ok(meta) if meta.is_dir() => return Err(format!("{} is a folder", path.display())),
        Ok(meta) if meta.len() > MAX_BYTES => return Err(too_large(&path.display().to_string(), meta.len(), MAX_BYTES)),
        Ok(_) => {}
    }
    let bytes = std::fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    String::from_utf8(bytes).map(Some).map_err(|_| format!("{} is not UTF-8 text", path.display()))
}

/// The highlighter's name for a file: by extension, with the nearest grammar
/// for the ones it lacks. Empty: plain text.
fn language_of(path: &Path) -> String {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_ascii_lowercase();
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or_default().to_ascii_lowercase();
    let by_name = match name.as_str() {
        "makefile" | "gnumakefile" | "justfile" => "makefile",
        "containerfile" => "dockerfile",
        "cargo.lock" | "uv.lock" | "poetry.lock" => "toml",
        ".gitmodules" | ".editorconfig" | ".npmrc" | ".gitconfig" => "ini",
        ".gitattributes" => "gitignore",
        // `.env`, `.env.local`, `prod.env`: a dot file has no extension to go by.
        _ if name == ".env" || name.starts_with(".env.") || name.ends_with(".env") => "env",
        _ if name == "dockerfile" || name.starts_with("dockerfile.") => "dockerfile",
        _ if name.starts_with('.') && name.ends_with("ignore") => "gitignore",
        _ => "",
    };
    let wanted = match ext.as_str() {
        _ if !by_name.is_empty() => by_name,
        "ts" | "tsx" | "mts" | "cts" | "jsx" | "mjs" | "cjs" => "js",
        "markdown" | "mdx" => "md",
        "yml" | "lock" => "yaml",
        "cfg" | "conf" | "properties" => "ini",
        "jsonc" | "json5" => "json",
        "svelte" | "vue" => "html",
        "ps1" | "psm1" => "sh",
        "h" | "hpp" | "cc" | "hh" => "cpp",
        "zig" => "rs",
        other => other,
    };
    if !wanted.is_empty() && herdr_shell::knows_language(wanted) { wanted.to_owned() } else { String::new() }
}

/// How the file indents: tabs, or its smallest step of spaces (default 4).
fn indent_of(text: &str) -> TabSize {
    let (mut tabs, mut spaces, mut step) = (0usize, 0usize, usize::MAX);
    for line in text.lines().take(2000) {
        if line.starts_with('\t') {
            tabs += 1;
        } else {
            let n = line.len() - line.trim_start_matches(' ').len();
            if n >= 2 && n < line.len() {
                spaces += 1;
                step = step.min(n);
            }
        }
    }
    if tabs > spaces {
        TabSize { tab_size: 4, hard_tabs: true }
    } else {
        TabSize { tab_size: if spaces == 0 { 4 } else { step.clamp(2, 8) }, hard_tabs: false }
    }
}

impl EditorPane {
    pub fn new(file: Loc, window: &mut Window, cx: &mut Context<Self>) -> Self {
        // Another machine's file comes later, off the window's thread.
        let loading = file.machine.is_some();
        let (disk, notice) = if loading {
            (None, None)
        } else {
            match read(&file) {
                Ok(text) => (text, None),
                Err(error) => (None, Some(Notice::Error(error))),
            }
        };
        let path = file.path.clone();
        let locked = notice.is_some() || loading;
        let crlf = disk.as_deref().is_some_and(|t| t.contains("\r\n"));
        let clean = disk.as_deref().map(|t| t.replace("\r\n", "\n")).unwrap_or_default();
        let (language, tab) = (language_of(&path), indent_of(&clean));
        let state = cx.new(|cx| {
            let mut state = EditorState::new(window, cx).language(language).line_number(true).folding(true).soft_wrap(false).tab_size(tab);
            herdr_shell::install_builtin_highlighting(&mut state, cx);
            state.set_readonly(locked, cx);
            state
        });
        state.update(cx, |state, cx| state.set_value(clean.clone(), window, cx));
        let _sub = cx.subscribe_in(&state, window, |this, state, event: &InputEvent, window, cx| match event {
            InputEvent::Change => {
                let dirty = state.read(cx).value().as_ref() != this.clean;
                if dirty {
                    this.close_armed = false;
                    if matches!(this.notice, Some(Notice::Unsaved)) {
                        this.notice = None;
                    }
                }
                if dirty != this.dirty {
                    this.dirty = dirty;
                }
                cx.notify();
            }
            // Coming back to a file something else rewrote (an agent, git): show the new text.
            InputEvent::Focus => this.follow_disk(window, cx),
            _ => {}
        });
        if loading {
            let asked = file.clone();
            cx.spawn_in(window, async move |this, cx| {
                let read = cx.background_executor().spawn(async move { read(&asked) }).await;
                let _ = this.update_in(cx, |this, window, cx| this.loaded(read, window, cx));
            })
            .detach();
        }
        Self { file, loading, state, disk, clean, dirty: false, crlf, locked, wrap: false, preview: false, notice, close_armed: false, _sub }
    }

    /// Another machine's file arrived: it can be edited now, or says why not.
    fn loaded(&mut self, read: Result<Option<String>, String>, window: &mut Window, cx: &mut Context<Self>) {
        self.loading = false;
        match read {
            Ok(text) => {
                self.locked = false;
                let indent = indent_of(&text.as_deref().unwrap_or_default().replace("\r\n", "\n"));
                self.state.update(cx, |state, cx| {
                    state.set_readonly(false, cx);
                    state.set_tab_size(indent, cx);
                });
                self.take(text, window, cx);
            }
            Err(error) => {
                self.notice = Some(Notice::Error(error));
                cx.notify();
            }
        }
    }

    pub fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.state.read(cx).focus_handle(cx)
    }

    /// With no edits here, takes the file's new text; with edits, says there is a conflict.
    fn follow_disk(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.locked {
            return;
        }
        // Another machine's file is read off the window's thread, then compared.
        if self.file.machine.is_some() {
            let asked = self.file.clone();
            cx.spawn_in(window, async move |this, cx| {
                let read = cx.background_executor().spawn(async move { read(&asked) }).await;
                if let Ok(now) = read {
                    let _ = this.update_in(cx, |this, window, cx| this.compare(now, window, cx));
                }
            })
            .detach();
            return;
        }
        let Ok(now) = read(&self.file) else { return };
        self.compare(now, window, cx);
    }

    fn compare(&mut self, now: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        if self.locked || now == self.disk {
            return;
        }
        if self.dirty {
            self.notice = Some(Notice::Conflict);
            cx.notify();
        } else {
            self.take(now, window, cx);
        }
    }

    fn take(&mut self, disk: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        self.crlf = disk.as_deref().is_some_and(|t| t.contains("\r\n"));
        self.clean = disk.as_deref().map(|t| t.replace("\r\n", "\n")).unwrap_or_default();
        self.disk = disk;
        self.dirty = false;
        self.notice = None;
        let text = self.clean.clone();
        self.state.update(cx, |state, cx| state.set_value(text, window, cx));
        cx.notify();
    }

    /// Drops the edits here and shows the file as it is on disk.
    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match read(&self.file) {
            Ok(now) => self.take(now, window, cx),
            Err(error) => {
                self.notice = Some(Notice::Error(error));
                cx.notify();
            }
        }
    }

    /// Writes the file. Not over a change someone else made, unless `force`.
    pub fn save(&mut self, force: bool, cx: &mut Context<Self>) -> Result<(), String> {
        let shown = format!("{}{}", self.file.text(), self.file.on());
        if self.loading {
            return Err(format!("{shown} is still being read"));
        }
        if self.locked {
            return Err(format!("{shown} can't be edited here"));
        }
        if !force && read(&self.file).ok() != Some(self.disk.clone()) {
            self.notice = Some(Notice::Conflict);
            cx.notify();
            return Err(format!("{shown} changed on disk; overwrite or reload it in the editor"));
        }
        let text = self.state.read(cx).value().to_string();
        let out = if self.crlf { text.replace('\n', "\r\n") } else { text.clone() };
        let result = write(&self.file, &out);
        match &result {
            Ok(()) => {
                self.disk = Some(out);
                self.clean = text;
                self.dirty = false;
                self.close_armed = false;
                self.notice = None;
            }
            Err(error) => self.notice = Some(Notice::Error(error.clone())),
        }
        cx.notify();
        result
    }

    pub fn allow_close(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.dirty || self.close_armed {
            return true;
        }
        self.close_armed = true;
        self.notice = Some(Notice::Unsaved);
        cx.notify();
        false
    }

    fn is_markdown(&self) -> bool {
        language_of(&self.file.path) == "md"
    }

    /// Shows a Markdown file as a page (`on`), as text, or the other of the two (None).
    pub fn set_preview(&mut self, on: Option<bool>, cx: &mut Context<Self>) -> Result<bool, String> {
        if !self.is_markdown() {
            return Err(format!("{} is not a Markdown file: only those have a preview", self.file.text()));
        }
        self.preview = on.unwrap_or(!self.preview);
        cx.notify();
        Ok(self.preview)
    }

    fn toggle_wrap(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.wrap = !self.wrap;
        let wrap = self.wrap;
        self.state.update(cx, |state, cx| state.set_soft_wrap(wrap, window, cx));
        cx.notify();
    }

    fn button(&self, id: &'static str, label: &'static str, cx: &mut Context<Self>, run: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static) -> impl IntoElement {
        div()
            .id(id)
            .px(settings::z(8.0))
            .py(settings::z(2.0))
            .rounded(settings::z(4.0))
            .bg(settings::color_or_literal("raised"))
            .text_color(settings::color_or_literal("foreground"))
            .cursor_pointer()
            .hover(|d| d.opacity(0.8))
            .on_click(cx.listener(move |this, _, window, cx| run(this, window, cx)))
            .child(label)
    }
}

impl Render for EditorPane {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let color = settings::color_or_literal;
        let person = settings::get();
        let language = self.state.read(cx).language_name();
        let state = self.state.clone();

        let header = div()
            .flex()
            .flex_row()
            .items_center()
            .flex_none()
            .gap(settings::z(8.0))
            .h(settings::z(22.0))
            .px(settings::z(10.0))
            .text_size(settings::z(12.0))
            .text_color(color("muted"))
            // The pane's own header names the file; this row says what state it is in.
            .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().when(self.dirty, |d| d.text_color(color("blocked")).child("● unsaved")))
            .when(self.loading, |d| d.child(div().flex_none().child("reading…")))
            .when_some(self.file.machine.clone(), |d, machine| d.child(div().flex_none().text_color(color("accent")).child(machine)))
            .when(self.locked && !self.loading, |d| d.child(div().flex_none().child("read only")))
            .when(!language.is_empty(), |d| d.child(div().flex_none().child(language)))
            .child(
                div()
                    .id("wrap")
                    .flex_none()
                    .cursor_pointer()
                    .when(self.wrap, |d| d.text_color(color("foreground")))
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_wrap(window, cx)))
                    .child("wrap"),
            )
            .when(self.is_markdown(), |d| {
                d.child(
                    div()
                        .id("preview")
                        .flex_none()
                        .cursor_pointer()
                        .when(self.preview, |d| d.text_color(color("foreground")))
                        .on_click(cx.listener(|this, _, _, cx| drop(this.set_preview(None, cx))))
                        .child("preview"),
                )
            });
        // The page is drawn from what is in the editor now, saved or not.
        let page = self.preview.then(|| {
            let text = self.state.read(cx).value().to_string();
            div().flex_1().min_h_0().w_full().px(settings::z(28.0)).py(settings::z(12.0)).text_size(settings::z(14.0)).text_color(color("foreground")).child(
                gpui_base::TextView::markdown("helda-markdown", text).scrollable(true).selectable(true),
            )
        });

        let banner = self.notice.as_ref().map(|notice| {
            let row = div()
                .flex()
                .flex_row()
                .items_center()
                .flex_none()
                .gap(settings::z(8.0))
                .px(settings::z(10.0))
                .py(settings::z(4.0))
                .text_size(settings::z(12.0))
                .bg(color("raised"))
                .text_color(color("blocked"));
            match notice {
                Notice::Error(error) => row.child(div().flex_1().min_w_0().child(error.clone())),
                Notice::Conflict => row
                    .child(div().flex_1().min_w_0().child("This file changed on disk since you opened it."))
                    .child(self.button("reload", "Reload", cx, |this, window, cx| this.reload(window, cx)))
                    .child(self.button("overwrite", "Overwrite", cx, |this, _, cx| drop(this.save(true, cx)))),
                Notice::Unsaved => row
                    .child(div().flex_1().min_w_0().child("Unsaved changes. Save them, or close again to discard them."))
                    .child(self.button("save", "Save", cx, |this, _, cx| drop(this.save(false, cx)))),
            }
        });

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(color("background"))
            .key_context("HeldaEditor")
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let key = &event.keystroke;
                if key.modifiers.secondary(cx) && !key.modifiers.alt && key.key == "s" {
                    // Shift: over a change on disk too.
                    drop(this.save(key.modifiers.shift, cx));
                    cx.stop_propagation();
                } else if key.modifiers.alt && !key.modifiers.secondary(cx) && key.key == "z" {
                    this.toggle_wrap(window, cx);
                    cx.stop_propagation();
                }
            }))
            .child(header)
            .children(banner)
            .when_some(page, |d, page| d.child(page))
            .when(!self.preview, |d| d.child(
                div().flex_1().min_h_0().w_full().child(
                    InputBase::new("helda-editor")
                        .flex()
                        .items_start()
                        .w_full()
                        .h_full()
                        .min_h_0()
                        .font_family(person.font_family.clone())
                        .text_size(settings::z(person.font_size))
                        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                            state.update(cx, |state, cx| state.focus(window, cx));
                        })
                        .child(Editor::new(&self.state)),
                ),
            ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indent_follows_the_file() {
        assert!(indent_of("fn a() {\n\tb();\n}\n").hard_tabs);
        assert_eq!(indent_of("a:\n  b:\n    c: 1\n").tab_size, 2);
        assert_eq!(indent_of("def a():\n    return 1\n").tab_size, 4);
        assert_eq!(indent_of("plain\n").tab_size, 4);
    }

    #[test]
    fn languages_fall_back_to_the_nearest_grammar() {
        assert_eq!(language_of(Path::new("a/main.rs")), "rs");
        assert_eq!(language_of(Path::new("a/app.tsx")), "js");
        assert_eq!(language_of(Path::new("Cargo.toml")), "toml");
        for (file, language) in [(".env", "env"), (".env.local", "env"), ("prod.env", "env"), ("docker-compose.yml", "yaml"), ("render.yaml", "yaml"), ("README.md", "md"), ("Dockerfile", "dockerfile"), (".gitignore", "gitignore"), (".dockerignore", "gitignore"), (".editorconfig", "ini")] {
            assert_eq!(language_of(Path::new(file)), language, "{file}");
        }
        assert_eq!(language_of(Path::new("notes.unknownext")), "");
    }

    #[test]
    fn a_missing_file_is_new_and_a_folder_is_refused() {
        let dir = std::env::temp_dir().join(format!("helda-editor-read-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(read_here(&dir.join("new.txt")), Ok(None));
        assert!(read_here(&dir).unwrap_err().contains("is a folder"));
        std::fs::write(dir.join("bad.bin"), [0xff, 0xfe, 0x00]).unwrap();
        assert!(read_here(&dir.join("bad.bin")).unwrap_err().contains("not UTF-8"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
