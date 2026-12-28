//! HELDA: the window's side of the run panel (`helda/run.rs`): it starts a
//! service's terminal, and says which of those terminals still run something.

use super::*;
use crate::helda::Loc;
use crate::helda::run;
use std::collections::HashMap;

impl AppWindow {
    fn run_panes(&self) -> Vec<Entity<crate::helda::RunPane>> {
        self.natives.values().filter_map(|(_, native, _)| match native {
            crate::helda::NativePane::Run(pane) => Some(pane.clone()),
            _ => None,
        }).collect()
    }

    /// Runs a service's line in a new tab, in its project's folder: in the
    /// shown space when that is on the project's machine, else in any space there.
    pub(super) fn service_start(&mut self, project: &Loc, name: &str, line: &str, window: &mut Window, cx: &mut Context<Self>) {
        let on = |s: &&crate::model::Space| s.machine == project.machine;
        let space = self.model.active_space().filter(on).or_else(|| self.model.spaces.iter().find(on)).map(|s| s.id.clone());
        let Some(space) = space else {
            return self.command_error("Start", &format!("no space{} to run {name} in", project.on()), window, cx);
        };
        // Only this computer's own Windows has no sh: WSL and other machines do.
        let windows = cfg!(windows) && project.machine.is_none() && crate::wsl::active().is_none();
        let reply = self.run_as("tab.new", json!({ "space": space, "name": name, "folder": project.text(), "argv": run::argv(line, windows) }), true, window, cx);
        if let Some(error) = reply.get("error").and_then(Value::as_str) {
            return self.command_error("Start", error, window, cx);
        }
        run::set_terminal(project, name, reply.get("terminal").and_then(Value::as_str));
        for pane in self.run_panes() {
            pane.update(cx, |pane, cx| pane.check(cx));
        }
    }

    /// Tells the run panels which of their services' terminals are still
    /// there, and whether each runs something or is back at its shell.
    pub(super) fn sync_services(&mut self, cx: &mut Context<Self>) {
        for pane in self.run_panes() {
            let alive: HashMap<String, bool> = pane.read(cx).terminals().into_iter().filter_map(|terminal| {
                let rec = self.live.get(&terminal).and_then(Value::as_object)?;
                let argv: Vec<String> = running_argv(rec).and_then(|a| serde_json::from_value(a.clone()).ok()).unwrap_or_default();
                Some((terminal, !crate::helda::tasks::at_shell(&argv)))
            }).collect();
            pane.update(cx, |pane, cx| pane.set_alive(alive, cx));
        }
    }
}
