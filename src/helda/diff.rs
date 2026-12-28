//! HELDA: a pane that shows what changed: one file (staged or not), or one
//! commit. It reads again by itself, so it follows the file as it is edited.

use super::git::{self, DiffKind, DiffLine, DiffOf};
use super::remote::Loc;
use crate::settings;
use gpui::prelude::*;
use gpui::{Context, Hsla, SharedString, Task, UniformListScrollHandle, Window, div, rgb, rgba, uniform_list};
use serde_json::{Value, json};
use std::time::Duration;

/// How long after one reading the next starts.
const POLL: Duration = Duration::from_secs(3);
/// The same for a repository on another machine.
const POLL_REMOTE: Duration = Duration::from_secs(6);

pub struct DiffPane {
    lines: Vec<DiffLine>,
    /// Nothing read yet, or why it could not be.
    note: Option<SharedString>,
    scroll: UniformListScrollHandle,
    _poll: Task<()>,
}

/// The props of a diff block for a file's changes.
pub fn file_props(root: &Loc, path: &str, staged: bool, untracked: bool) -> Value {
    let name = path.rsplit('/').next().unwrap_or(path);
    let title = format!("{name} ({})", if staged { "staged" } else { "changes" });
    with_machine(json!({ "root": root.text(), "path": path, "staged": staged, "untracked": untracked, "file": root.join(path).text(), "title": title }), root)
}

/// The props of a diff block for a commit.
pub fn commit_props(root: &Loc, sha: &str) -> Value {
    with_machine(json!({ "root": root.text(), "commit": sha, "title": format!("commit {}", sha.get(..7).unwrap_or(sha)) }), root)
}

/// The props of a diff block for all a checkout changed since it left `base`.
pub fn since_props(root: &Loc, base: &str, title: &str) -> Value {
    with_machine(json!({ "root": root.text(), "since": base, "title": title }), root)
}

/// A repository on another machine says which; one here stays as before.
fn with_machine(mut props: Value, root: &Loc) -> Value {
    if let Some(machine) = &root.machine {
        props["machine"] = json!(machine);
    }
    props
}

impl DiffPane {
    pub fn new(props: &Value, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        let text = |key: &str| props.get(key).and_then(Value::as_str).map(str::to_owned);
        let flag = |key: &str| props.get(key).and_then(Value::as_bool).unwrap_or(false);
        let root = text("root").map(|root| Loc::new(text("machine"), root));
        let of = match (text("commit"), text("path"), text("since")) {
            (Some(sha), _, _) => Some(DiffOf::Commit(sha)),
            (None, Some(path), _) => Some(DiffOf::File { path, staged: flag("staged"), untracked: flag("untracked") }),
            (None, None, Some(base)) => Some(DiffOf::Since(base)),
            (None, None, None) => None,
        };
        let poll = cx.spawn(async move |this, cx| {
            let (Some(root), Some(of)) = (root, of) else {
                let _ = this.update(cx, |this, cx| {
                    this.note = Some("This diff does not say what to compare.".into());
                    cx.notify();
                });
                return;
            };
            loop {
                let (root, of) = (root.clone(), of.clone());
                let wait = if root.machine.is_some() { POLL_REMOTE } else { POLL };
                // A commit never changes: read it once.
                let once = matches!(of, DiffOf::Commit(_));
                let read = cx.background_executor().spawn(async move { git::diff(&root, &of) }).await;
                let Ok(()) = this.update(cx, |this, cx| this.take(read, cx)) else { return };
                if once {
                    return;
                }
                cx.background_executor().timer(wait).await;
            }
        });
        Self { lines: Vec::new(), note: Some("Reading…".into()), scroll: UniformListScrollHandle::new(), _poll: poll }
    }

    fn take(&mut self, read: Result<Vec<DiffLine>, String>, cx: &mut Context<Self>) {
        let (lines, note) = match read {
            Ok(lines) if lines.is_empty() => (lines, Some("No changes.".into())),
            Ok(lines) => (lines, None),
            Err(error) => (Vec::new(), Some(error.into())),
        };
        if lines != self.lines || note != self.note {
            (self.lines, self.note) = (lines, note);
            cx.notify();
        }
    }

    fn line(line: &DiffLine, index: usize) -> gpui::AnyElement {
        let color = settings::color_or_literal;
        let (added, removed): (Hsla, Hsla) = (rgb(0x7fc77f).into(), rgb(0xe5593a).into());
        let number = |n: Option<u32>| div().flex_none().w(settings::z(44.0)).pr(settings::z(8.0)).flex().justify_end().text_color(color("dim")).child(n.map(|n| n.to_string()).unwrap_or_default());
        let row = div().id(index).h(settings::z(20.0)).w_full().flex().flex_row().items_center().whitespace_nowrap().overflow_hidden();
        match line.kind {
            DiffKind::File => row.px(settings::z(12.0)).bg(color("raised")).text_color(color("foreground")).font_weight(gpui::FontWeight::SEMIBOLD).child(line.text.clone()).into_any_element(),
            DiffKind::Hunk => row.px(settings::z(12.0)).text_color(color("accent")).child(line.text.clone()).into_any_element(),
            DiffKind::Note => row.px(settings::z(12.0)).text_color(color("dim")).child(line.text.clone()).into_any_element(),
            kind => {
                let (sign, tint, back) = match kind {
                    DiffKind::Added => ("+", Some(added), Some(rgba(0x7fc77f1f))),
                    DiffKind::Removed => ("-", Some(removed), Some(rgba(0xe5593a1f))),
                    _ => (" ", None, None),
                };
                row.when_some(back, |d, back| d.bg(back))
                    .child(number(line.old))
                    .child(number(line.new))
                    .child(div().flex_none().w(settings::z(16.0)).text_color(tint.unwrap_or_else(|| color("dim"))).child(sign))
                    .child(div().flex_1().min_w_0().overflow_hidden().text_color(color(if tint.is_some() { "foreground" } else { "muted" })).child(line.text.clone()))
                    .into_any_element()
            }
        }
    }
}

impl Render for DiffPane {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let color = settings::color_or_literal;
        let person = settings::get();
        let page = div().size_full().flex().flex_col().bg(color("background")).font_family(person.font_family.clone()).text_size(settings::z(12.5));
        if let Some(note) = self.note.clone() {
            return page.child(div().p(settings::z(16.0)).text_color(color("dim")).child(note));
        }
        page.child(
            uniform_list("helda-diff", self.lines.len(), cx.processor(|this, range: std::ops::Range<usize>, _window, _cx| {
                range.filter_map(|index| this.lines.get(index).map(|line| Self::line(line, index))).collect::<Vec<_>>()
            }))
            .track_scroll(&self.scroll)
            .flex_1()
            .min_h_0(),
        )
    }
}
