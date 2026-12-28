//! HELDA: the run panel: the services of the project the shown space is in
//! (`run.rs` keeps them), each with whether it answers, a word to start it in
//! a terminal on its machine, and, for another machine, its tunnel to this
//! computer. The window starts and ends terminals; tunnels are `run.rs`'s.

use super::remote::Loc;
use super::run::{self, Service, TunnelState};
use crate::settings;
use gpui::prelude::*;
use gpui::{Context, Entity, EventEmitter, MouseButton, SharedString, Subscription, Task, Window, div};
use gpui_base::input::{Input, InputEvent, InputState};
use std::collections::HashMap;
use std::time::Duration;

/// How often ports, tunnels and terminals are looked at again.
const POLL: Duration = Duration::from_secs(3);
/// The same for another machine, where each look is a trip there.
const POLL_REMOTE: Duration = Duration::from_secs(6);

pub enum RunEvent {
    /// Run a service's line in a terminal, in its project's folder.
    Start { project: Loc, name: String, line: String },
    /// Show a service's terminal.
    Show(String),
    /// End a service's terminal.
    Stop(String),
    /// Time to say again which terminals run something.
    Tick,
}

pub struct RunPane {
    /// The shown space's folder.
    root: Option<Loc>,
    /// Why there is nothing to show (no space).
    empty: SharedString,
    /// The project that folder is in.
    project: Option<Loc>,
    services: Vec<Service>,
    /// The services' ports something listens on, on the project's machine.
    listening: Vec<u16>,
    /// Why what listens there is not known.
    unknown: Option<String>,
    /// By this computer's port.
    tunnels: HashMap<u16, TunnelState>,
    /// The terminal each service was started in, by its name.
    terminals: HashMap<String, String>,
    /// The terminals still there, and whether each runs something (not back at its shell).
    alive: HashMap<String, bool>,
    /// The action pressed once that asks again ("stop:<name>", "remove:<name>").
    armed: Option<String>,
    notice: Option<SharedString>,
    name: Entity<InputState>,
    line: Entity<InputState>,
    port: Entity<InputState>,
    clear: bool,
    checking: bool,
    _poll: Task<()>,
    _inputs: Vec<Subscription>,
}

impl EventEmitter<RunEvent> for RunPane {}

/// What one look found.
struct Seen {
    project: Loc,
    services: Vec<Service>,
    listening: Result<Vec<u16>, String>,
    tunnels: HashMap<u16, TunnelState>,
    terminals: HashMap<String, String>,
}

fn look(root: &Loc) -> Seen {
    let (project, services) = run::project(root);
    let ports: Vec<u16> = services.iter().filter_map(|s| s.port).collect();
    let listening = run::listening(project.machine.as_deref(), &ports);
    // Only another machine's services are reached through a tunnel.
    let tunnels = if project.machine.is_some() { services.iter().filter_map(Service::local_port).map(|port| (port, run::tunnel_state(port))).collect() } else { HashMap::new() };
    let terminals = services.iter().filter_map(|s| Some((s.name.clone(), run::terminal(&project, &s.name)?))).collect();
    Seen { project, services, listening, tunnels, terminals }
}

/// A service's word and tint: `up` once its port answers, else whether its terminal runs something.
fn status(port: Option<u16>, listening: &[u16], running: Option<bool>) -> (&'static str, &'static str) {
    if port.is_some_and(|port| listening.contains(&port)) {
        ("up", "done")
    } else if running == Some(true) {
        (if port.is_some() { "starting" } else { "running" }, "working")
    } else {
        ("stopped", "muted")
    }
}

impl RunPane {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let poll = cx.spawn(async move |this, cx| {
            loop {
                let Ok(remote) = this.update(cx, |this, cx| {
                    this.check(cx);
                    this.root.as_ref().is_some_and(|root| root.machine.is_some())
                }) else { return };
                cx.background_executor().timer(if remote { POLL_REMOTE } else { POLL }).await;
            }
        });
        // Tunnels are this app's programs: they end with it.
        cx.on_app_quit(|_, _| {
            run::tunnels_down();
            async {}
        })
        .detach();
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("Name"));
        let line = cx.new(|cx| InputState::new(window, cx).placeholder("Command (npm run dev)"));
        let port = cx.new(|cx| InputState::new(window, cx).placeholder("Port"));
        let inputs = [&name, &line, &port]
            .into_iter()
            .map(|input| {
                cx.subscribe(input, |this, _, event: &InputEvent, cx| {
                    if let InputEvent::PressEnter { .. } = event {
                        this.add(cx);
                    }
                })
            })
            .collect();
        Self {
            root: None,
            empty: "No space open.".into(),
            project: None,
            services: Vec::new(),
            listening: Vec::new(),
            unknown: None,
            tunnels: HashMap::new(),
            terminals: HashMap::new(),
            alive: HashMap::new(),
            armed: None,
            notice: None,
            name,
            line,
            port,
            clear: false,
            checking: false,
            _poll: poll,
            _inputs: inputs,
        }
    }

    /// The folder whose project is shown: the focused space's, or none with the reason why.
    pub fn set_root(&mut self, root: Result<Loc, &'static str>, cx: &mut Context<Self>) {
        let (root, empty) = match root {
            Ok(root) => (Some(root), self.empty.clone()),
            Err(why) => (None, why.into()),
        };
        if root == self.root && empty == self.empty {
            return;
        }
        self.empty = empty;
        if root != self.root {
            self.root = root;
            self.project = None;
            self.services.clear();
            self.listening.clear();
            self.unknown = None;
            self.tunnels.clear();
            self.terminals.clear();
            self.notice = None;
            self.armed = None;
            self.check(cx);
        }
        cx.notify();
    }

    /// The terminals services were started in, for the window to say which still run.
    pub fn terminals(&self) -> Vec<String> {
        self.terminals.values().cloned().collect()
    }

    pub fn set_alive(&mut self, alive: HashMap<String, bool>, cx: &mut Context<Self>) {
        if alive != self.alive {
            self.alive = alive;
            cx.notify();
        }
    }

    /// Looks again at the project's services, ports, tunnels and terminals, off the window's thread.
    pub fn check(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else { return };
        if std::mem::replace(&mut self.checking, true) {
            return;
        }
        cx.spawn(async move |this, cx| {
            let asked = root.clone();
            let seen = cx.background_executor().spawn(async move { look(&asked) }).await;
            let _ = this.update(cx, |this, cx| {
                this.checking = false;
                if this.root.as_ref() != Some(&root) {
                    // Another folder was shown meanwhile: it is looked at now.
                    return this.check(cx);
                }
                this.project = Some(seen.project);
                this.services = seen.services;
                match seen.listening {
                    Ok(ports) => (this.listening, this.unknown) = (ports, None),
                    Err(why) => (this.listening, this.unknown) = (Vec::new(), Some(why)),
                }
                this.tunnels = seen.tunnels;
                this.terminals = seen.terminals;
                cx.emit(RunEvent::Tick);
                cx.notify();
            });
        })
        .detach();
    }

    /// Whether a service's terminal runs something; None: it has no terminal anymore.
    fn running(&self, service: &Service) -> Option<bool> {
        self.terminals.get(&service.name).and_then(|terminal| self.alive.get(terminal)).copied()
    }

    /// Adds the service the form describes to the project.
    fn add(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.project.clone().or_else(|| self.root.clone()) else { return };
        let text = |input: &Entity<InputState>| input.read(cx).value().trim().to_owned();
        let (name, line, port) = (text(&self.name), text(&self.line), text(&self.port));
        let port = match port.as_str() {
            "" => None,
            text => match text.parse::<u16>() {
                Ok(port) if port > 0 => Some(port),
                _ => {
                    self.notice = Some(format!("{text} is not a port (1 to 65535)").into());
                    return cx.notify();
                }
            },
        };
        match run::add(&root, Service { name, run: line, port, local: None }) {
            Ok(()) => {
                self.notice = None;
                self.clear = true;
                self.check(cx);
            }
            Err(why) => self.notice = Some(why.into()),
        }
        cx.notify();
    }

    fn remove(&mut self, name: &str, cx: &mut Context<Self>) {
        let Some(project) = self.project.clone() else { return };
        if let Err(why) = run::remove(&project, name) {
            self.notice = Some(why.into());
        }
        self.services.retain(|s| s.name != name);
        self.check(cx);
    }

    /// Starts a service's tunnel, or ends it.
    fn tunnel(&mut self, service: &Service, up: bool, cx: &mut Context<Self>) {
        let Some(machine) = self.project.as_ref().and_then(|p| p.machine.clone()) else { return };
        let (Some(remote), Some(local)) = (service.port, service.local_port()) else { return };
        self.notice = None;
        if !up {
            run::tunnel_down(local);
            self.tunnels.insert(local, TunnelState::Down);
            return self.check(cx);
        }
        self.tunnels.insert(local, TunnelState::Connecting);
        cx.spawn(async move |this, cx| {
            // Asking the core how ssh reaches the machine takes a moment.
            let started = cx.background_executor().spawn(async move { run::target(&machine).and_then(|target| run::tunnel_up(&target, local, remote)) }).await;
            let _ = this.update(cx, |this, cx| {
                if let Err(why) = started {
                    this.tunnels.insert(local, TunnelState::Failed(why));
                    cx.notify();
                } else {
                    this.check(cx);
                }
            });
        })
        .detach();
    }

    /// A small word that acts; with a `key` it asks again first.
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

    fn service(&self, index: usize, service: &Service, cx: &mut Context<Self>) -> gpui::AnyElement {
        let color = settings::color_or_literal;
        let Some(project) = self.project.clone() else { return div().into_any_element() };
        let remote = project.machine.is_some();
        let running = self.running(service);
        let (word, tint) = status(service.port, &self.listening, running);
        let up = word == "up";
        let terminal = self.terminals.get(&service.name).filter(|t| self.alive.contains_key(*t)).cloned();
        let tunnel = service.local_port().filter(|_| remote).map(|local| (local, self.tunnels.get(&local).cloned().unwrap_or(TunnelState::Down)));
        let name = service.name.clone();
        let mut tools: Vec<gpui::AnyElement> = Vec::new();
        if !up && running != Some(true) {
            let (project, name, line) = (project.clone(), name.clone(), service.run.clone());
            tools.push(self.action(format!("start-{index}").into(), "start", None, cx, move |_, cx| {
                cx.emit(RunEvent::Start { project: project.clone(), name: name.clone(), line: line.clone() })
            }));
        }
        if let Some(terminal) = &terminal {
            let (show, stop) = (terminal.clone(), terminal.clone());
            tools.push(self.action(format!("show-{index}").into(), "show", None, cx, move |_, cx| cx.emit(RunEvent::Show(show.clone()))));
            if up || running == Some(true) {
                tools.push(self.action(format!("stop-{index}").into(), "stop", Some(format!("stop:{name}")), cx, move |_, cx| cx.emit(RunEvent::Stop(stop.clone()))));
            }
        }
        if let Some((_, state)) = &tunnel {
            let ours = matches!(state, TunnelState::Up | TunnelState::Connecting);
            if ours || !matches!(state, TunnelState::Foreign) {
                let service = service.clone();
                tools.push(self.action(format!("tunnel-{index}").into(), if ours { "close tunnel" } else { "tunnel" }, None, cx, move |this, cx| this.tunnel(&service, !ours, cx)));
            }
        }
        // Reachable from this computer: here and up, or through a port that answers.
        let reach = match &tunnel {
            Some((local, TunnelState::Up | TunnelState::Foreign)) => Some(*local),
            None if !remote && up => service.port,
            _ => None,
        };
        if let Some(port) = reach {
            tools.push(self.action(format!("open-{index}").into(), "open", None, cx, move |_, cx| cx.open_url(&format!("http://localhost:{port}"))));
        }
        {
            let name = name.clone();
            tools.push(self.action(format!("remove-{index}").into(), "×", Some(format!("remove:{name}")), cx, move |this, cx| this.remove(&name, cx)));
        }
        let about = match service.port {
            Some(port) => format!("{} · :{port}", service.run),
            None => service.run.clone(),
        };
        let through = tunnel.as_ref().and_then(|(local, state)| {
            let there = format!("localhost:{local} → {}:{}", project.machine.clone().unwrap_or_default(), service.port.unwrap_or(*local));
            let (text, tint) = match state {
                TunnelState::Down => return None,
                TunnelState::Connecting => (format!("{there} · connecting…"), "dim"),
                TunnelState::Up => (format!("{there} · tunnel up"), "done"),
                TunnelState::Failed(why) => (format!("tunnel failed: {why}"), "blocked"),
                TunnelState::Foreign => (format!("localhost:{local} already answers (not a tunnel from here)"), "dim"),
            };
            Some(div().pl(settings::z(18.0)).text_size(settings::z(11.5)).text_color(color(tint)).child(text))
        });
        div()
            .flex()
            .flex_col()
            .px(settings::z(10.0))
            .py(settings::z(4.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(settings::z(6.0))
                    .child(div().flex_none().text_color(color(tint)).child(if word == "stopped" { "○" } else { "●" }))
                    .child(div().flex_none().text_color(color("foreground")).child(name))
                    .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_size(settings::z(12.0)).text_color(color("dim")).child(about))
                    .child(div().flex_none().text_size(settings::z(12.0)).text_color(color(if tint == "muted" { "dim" } else { tint })).child(word)),
            )
            .children(through)
            .child(div().flex().flex_row().flex_wrap().items_center().justify_end().gap(settings::z(2.0)).children(tools))
            .into_any_element()
    }
}

impl Render for RunPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::mem::take(&mut self.clear) {
            for input in [&self.name, &self.line, &self.port] {
                input.update(cx, |input, cx| input.set_value("", window, cx));
            }
        }
        let color = settings::color_or_literal;
        let shown = self.project.as_ref().or(self.root.as_ref());
        let place: SharedString = shown
            .map(|loc| {
                let folder = loc.path.file_name().map_or_else(|| loc.text(), |n| n.to_string_lossy().into_owned());
                match &loc.machine {
                    Some(machine) => format!("{folder} · {machine}"),
                    None => folder,
                }
            })
            .unwrap_or_default()
            .into();
        let header = div()
            .flex()
            .flex_row()
            .items_center()
            .flex_none()
            .h(settings::z(40.0))
            .px(settings::z(16.0))
            .gap(settings::z(8.0))
            .child(div().flex_1().text_size(settings::z(14.0)).font_weight(gpui::FontWeight::SEMIBOLD).text_color(color("foreground")).child("Run"))
            .child(div().flex_none().max_w(settings::z(200.0)).overflow_hidden().whitespace_nowrap().text_size(settings::z(12.0)).text_color(color("dim")).child(place));
        if self.root.is_none() {
            return div().size_full().flex().flex_col().bg(color("background")).text_size(settings::z(13.0)).child(header).child(div().p(settings::z(16.0)).text_color(color("dim")).child(self.empty.clone()));
        }
        let field = |input: &Entity<InputState>| div().h(settings::z(28.0)).px(settings::z(8.0)).flex().items_center().rounded(settings::z(6.0)).bg(color("surface")).child(div().flex_1().min_w_0().child(Input::new(input)));
        let add = div()
            .id("run-add")
            .flex_none()
            .h(settings::z(28.0))
            .px(settings::z(12.0))
            .flex()
            .items_center()
            .rounded(settings::z(6.0))
            .text_size(settings::z(12.0))
            .bg(color("raised"))
            .text_color(color("foreground"))
            .cursor_pointer()
            .hover(|d| d.opacity(0.85))
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.add(cx)))
            .child("Add");
        let form = div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(settings::z(6.0))
            .px(settings::z(10.0))
            .pb(settings::z(8.0))
            .border_b_1()
            .border_color(color("border"))
            .child(field(&self.line))
            .child(div().flex().flex_row().items_center().gap(settings::z(6.0)).child(field(&self.name).flex_1().min_w_0()).child(field(&self.port).flex_none().w(settings::z(72.0))).child(add));
        let mut list = div().id("run-services").flex_1().min_h_0().overflow_y_scroll().flex().flex_col().gap(settings::z(4.0)).px(settings::z(6.0)).py(settings::z(8.0));
        if self.services.is_empty() {
            list = list.child(div().px(settings::z(10.0)).text_color(color("dim")).child(
                "No services here yet. Add what this project runs: a command, and the port it answers on. Start runs it in a terminal on the project's machine; for another machine, Tunnel brings that port to this computer. They are kept in run.json in Helda's home.",
            ));
        }
        let services = self.services.clone();
        for (index, service) in services.iter().enumerate() {
            list = list.child(self.service(index, service, cx));
        }
        let warn = |text: SharedString| div().flex_none().px(settings::z(16.0)).py(settings::z(4.0)).text_size(settings::z(12.0)).text_color(color("blocked")).child(text);
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(color("background"))
            .text_size(settings::z(13.0))
            .child(header)
            .child(form)
            .children(self.notice.clone().map(warn))
            .children(self.unknown.clone().map(|why| warn(format!("ports unknown: {why}").into())))
            .child(list)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_service_is_up_once_its_port_answers_whoever_started_it() {
        assert_eq!(status(Some(3000), &[3000], None), ("up", "done"));
        assert_eq!(status(Some(3000), &[], Some(true)), ("starting", "working"));
        assert_eq!(status(None, &[], Some(true)), ("running", "working"));
        // Back at its shell, or its terminal gone.
        assert_eq!(status(Some(3000), &[], Some(false)), ("stopped", "muted"));
        assert_eq!(status(None, &[3000], None), ("stopped", "muted"));
    }
}
