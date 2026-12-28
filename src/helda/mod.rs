//! HELDA: panels the app draws itself, in Rust, as panes in tabs
//! (`Content::Native`). Herdr's own panels are mods; these are not.

mod diff;
mod editor;
mod fileops;
mod files;
pub mod git;
mod git_panel;
mod remote;
pub mod run;
mod run_panel;
pub mod tasks;
mod transfer;
mod tasks_panel;

pub use diff::{DiffPane, commit_props as commit_diff_props, file_props as file_diff_props, since_props as since_diff_props};
pub use editor::EditorPane;
pub use files::{FilesEvent, FilesPane};
pub use git_panel::{GitEvent, GitPane};
pub use remote::{Loc, is_absolute};
pub use run_panel::{RunEvent, RunPane};
pub use tasks_panel::{Choices as TaskChoices, MemberRow, TaskRow, TasksEvent, TasksPane};

use gpui::{AnyElement, App, AppContext as _, Entity, FocusHandle, IntoElement as _, ParentElement as _, Window};
use serde_json::Value;

/// One native pane, alive as long as its block is in a tab.
pub enum NativePane {
    Editor(Entity<EditorPane>),
    Files(Entity<FilesPane>),
    Git(Entity<GitPane>),
    Diff(Entity<DiffPane>),
    Tasks(Entity<TasksPane>),
    Run(Entity<RunPane>),
    /// A kind this build does not know (a layout from a newer one).
    Unknown(String),
}

impl NativePane {
    pub fn open(kind: &str, props: &Value, window: &mut Window, cx: &mut App) -> Self {
        match kind {
            "editor" => {
                Self::Editor(cx.new(|cx| EditorPane::new(editor_file(props), window, cx)))
            }
            "files" => Self::Files(cx.new(|cx| FilesPane::new(window, cx))),
            "git" => Self::Git(cx.new(|cx| GitPane::new(window, cx))),
            "diff" => Self::Diff(cx.new(|cx| DiffPane::new(props, window, cx))),
            "tasks" => Self::Tasks(cx.new(|cx| TasksPane::new(window, cx))),
            "run" => Self::Run(cx.new(|cx| RunPane::new(window, cx))),
            other => Self::Unknown(other.to_owned()),
        }
    }

    pub fn element(&self) -> AnyElement {
        match self {
            Self::Editor(view) => view.clone().into_any_element(),
            Self::Files(view) => view.clone().into_any_element(),
            Self::Git(view) => view.clone().into_any_element(),
            Self::Diff(view) => view.clone().into_any_element(),
            Self::Tasks(view) => view.clone().into_any_element(),
            Self::Run(view) => view.clone().into_any_element(),
            Self::Unknown(kind) => gpui::div().child(format!("This Helda has no {kind:?} panel.")).into_any_element(),
        }
    }

    pub fn focus_handle(&self, cx: &App) -> Option<FocusHandle> {
        match self {
            Self::Editor(view) => Some(view.read(cx).focus_handle(cx)),
            Self::Files(_) | Self::Git(_) | Self::Diff(_) | Self::Tasks(_) | Self::Run(_) | Self::Unknown(_) => None,
        }
    }

    pub fn editor(&self) -> Option<&Entity<EditorPane>> {
        match self {
            Self::Editor(view) => Some(view),
            Self::Files(_) | Self::Git(_) | Self::Diff(_) | Self::Tasks(_) | Self::Run(_) | Self::Unknown(_) => None,
        }
    }

    /// False once for a pane with unsaved work: it says so, and the next close goes through.
    pub fn allow_close(&self, cx: &mut App) -> bool {
        match self {
            Self::Editor(view) => view.update(cx, |pane, cx| pane.allow_close(cx)),
            Self::Files(_) | Self::Git(_) | Self::Diff(_) | Self::Tasks(_) | Self::Run(_) | Self::Unknown(_) => true,
        }
    }
}

/// Runs a program in a folder of another machine: (succeeded, stdout, stderr). Blocks.
pub fn remote_run(machine: &str, program: &str, args: &[String], cwd: &str) -> Result<(bool, String, String), String> {
    let out = remote::run(machine, program, args, Some(cwd.to_owned()), &[], None, remote::NETWORK)?;
    Ok((out.ok, String::from_utf8_lossy(&out.stdout).into_owned(), out.stderr))
}

/// The props of an editor block for a file; one on another machine says which.
pub fn editor_props(file: &Loc) -> Value {
    let mut props = serde_json::json!({ "file": file.text() });
    if let Some(machine) = &file.machine {
        props["machine"] = machine.clone().into();
    }
    props
}

/// The file an editor block shows, and where.
pub fn editor_file(props: &Value) -> Loc {
    let text = |key: &str| props.get(key).and_then(Value::as_str).map(str::to_owned);
    Loc::new(text("machine"), text("file").unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use crate::layout::Content;

    #[test]
    fn a_native_block_keeps_its_kind_and_props_in_a_layout() {
        let text = r#"{"native":"editor","props":{"file":"/work/a.rs"}}"#;
        let content: Content = serde_json::from_str(text).unwrap();
        assert_eq!(content, Content::Native { native: "editor".into(), props: super::editor_props(&super::Loc::new(None, "/work/a.rs")) });
        // A file on another machine keeps the machine, and the path as that machine writes it.
        let there = super::editor_props(&super::Loc::new(Some("vps".into()), "/srv/app").join("src/main.rs"));
        assert_eq!(there, serde_json::json!({ "file": "/srv/app/src/main.rs", "machine": "vps" }));
        assert_eq!(super::editor_file(&there), super::Loc::new(Some("vps".into()), "/srv/app/src/main.rs"));
        assert_eq!(serde_json::to_string(&content).unwrap(), text);
        // Blocks from before still read as what they were.
        assert!(matches!(serde_json::from_str::<Content>(r#"{"mod":"files"}"#).unwrap(), Content::Mod { .. }));
        assert!(matches!(serde_json::from_str::<Content>(r#"{"terminal":"t1"}"#).unwrap(), Content::Terminal { .. }));
    }
}
