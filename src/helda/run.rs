//! HELDA: a project's services, for the run panel. `run.json` in Helda's home
//! says, per project folder, what to start there (a shell line, in a terminal
//! on the project's machine) and the port each answers on. A service on
//! another machine is reached through a tunnel: an `ssh -N -L` this app
//! starts, watches and ends. Whether something answers is asked of the port
//! itself, so it is right whoever started it.

use super::remote::{self, Loc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::Read as _;
use std::path::PathBuf;
use std::process::{Child, Stdio};
use std::sync::Mutex;
use std::time::Duration;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Service {
    pub name: String,
    /// A shell line, run in the project's folder.
    pub run: String,
    /// The port it answers on, on its machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    /// The port of this computer a tunnel to it listens on (default: the same).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local: Option<u16>,
}

impl Service {
    pub fn local_port(&self) -> Option<u16> {
        self.local.or(self.port)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Project {
    /// Empty: this computer.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    machine: String,
    folder: String,
    #[serde(default)]
    services: Vec<Service>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct File {
    #[serde(default)]
    projects: Vec<Project>,
    /// The terminal each service was last started in: "machine|folder|name" → address.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    terminals: HashMap<String, String>,
}

fn path() -> PathBuf {
    crate::mods::app_dir().join("run.json")
}

fn load() -> File {
    std::fs::read_to_string(path()).ok().and_then(|text| serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()).unwrap_or_default()
}

fn save(file: &File) -> Result<(), String> {
    let text = serde_json::to_string_pretty(file).map_err(|e| e.to_string())?;
    std::fs::write(path(), text + "\n").map_err(|e| format!("cannot write run.json: {e}"))
}

/// A folder as its project is written: `/` between parts, none at the end;
/// this computer's Windows paths without regard to case.
fn norm(machine: &str, folder: &str) -> String {
    let text = folder.replace('\\', "/");
    let text = text.trim_end_matches('/');
    if machine.is_empty() && cfg!(windows) { text.to_lowercase() } else { text.to_owned() }
}

/// The project `root` is in: the one whose folder is `root` or the nearest above it.
fn find(file: &File, root: &Loc) -> Option<usize> {
    let machine = root.machine.clone().unwrap_or_default();
    let here = norm(&machine, &root.text());
    file.projects
        .iter()
        .enumerate()
        .filter(|(_, p)| p.machine == machine)
        .filter(|(_, p)| {
            let folder = norm(&machine, &p.folder);
            here == folder || here.strip_prefix(&folder).is_some_and(|rest| rest.starts_with('/'))
        })
        .max_by_key(|(_, p)| p.folder.len())
        .map(|(at, _)| at)
}

/// The project a folder is in and its services; none yet: the folder itself, with none.
pub fn project(root: &Loc) -> (Loc, Vec<Service>) {
    let file = load();
    match find(&file, root) {
        Some(at) => (Loc::new(root.machine.clone(), &file.projects[at].folder), file.projects[at].services.clone()),
        None => (root.clone(), Vec::new()),
    }
}

/// Adds a service to the project `root` is in (a new project of that folder when in none).
pub fn add(root: &Loc, service: Service) -> Result<(), String> {
    if service.name.trim().is_empty() || service.run.trim().is_empty() {
        return Err("a service needs a name and a command".into());
    }
    let mut file = load();
    let at = find(&file, root).unwrap_or_else(|| {
        file.projects.push(Project { machine: root.machine.clone().unwrap_or_default(), folder: root.text(), services: Vec::new() });
        file.projects.len() - 1
    });
    let services = &mut file.projects[at].services;
    if services.iter().any(|s| s.name == service.name) {
        return Err(format!("this project already has a service called {}", service.name));
    }
    services.push(service);
    save(&file)
}

/// Takes a service off its project; what it started keeps running.
pub fn remove(root: &Loc, name: &str) -> Result<(), String> {
    let mut file = load();
    let Some(at) = find(&file, root) else { return Ok(()) };
    file.projects[at].services.retain(|s| s.name != name);
    if file.projects[at].services.is_empty() {
        file.projects.remove(at);
    }
    file.terminals.remove(&key(root, name));
    save(&file)
}

fn key(project: &Loc, name: &str) -> String {
    let machine = project.machine.clone().unwrap_or_default();
    format!("{machine}|{}|{name}", norm(&machine, &project.text()))
}

/// The terminal a service of `project` was last started in.
pub fn terminal(project: &Loc, name: &str) -> Option<String> {
    load().terminals.get(&key(project, name)).cloned()
}

pub fn set_terminal(project: &Loc, name: &str, address: Option<&str>) {
    let mut file = load();
    let key = key(project, name);
    match address {
        Some(address) => file.terminals.insert(key, address.to_owned()),
        None => file.terminals.remove(&key),
    };
    let _ = save(&file);
}

/// The command a service's terminal runs: its line, by that machine's shell
/// (`windows`: this computer's cmd).
pub fn argv(line: &str, windows: bool) -> Vec<String> {
    if windows { vec!["cmd".into(), "/c".into(), line.to_owned()] } else { vec!["sh".into(), "-c".into(), line.to_owned()] }
}

/// Whether something answers on a port of this computer.
pub fn answers_here(port: u16) -> bool {
    let address = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    std::net::TcpStream::connect_timeout(&address, Duration::from_millis(300)).is_ok()
}

/// Which of `ports` something listens on, on `machine` (one trip there) or here.
pub fn listening(machine: Option<&str>, ports: &[u16]) -> Result<Vec<u16>, String> {
    if ports.is_empty() {
        return Ok(Vec::new());
    }
    let Some(machine) = machine else {
        return Ok(ports.iter().copied().filter(|port| answers_here(*port)).collect());
    };
    // ss on Linux, netstat elsewhere: the local address is the fourth word, its port after the last `:` or `.`.
    const SCRIPT: &str = r#"l=$( { ss -ltn 2>/dev/null || netstat -an 2>/dev/null | grep -i listen; } | awk '{ n = split($4, a, /[:.]/); print a[n] }')
[ -n "$l" ] || { echo "neither ss nor netstat says what listens" >&2; exit 1; }
for p in "$@"; do printf '%s\n' "$l" | grep -qx "$p" && echo "$p"; done
exit 0"#;
    let args: Vec<String> = ports.iter().map(u16::to_string).collect();
    let out = remote::sh(machine, SCRIPT, &args, None, remote::READ)?;
    if !out.ok {
        return Err(if out.stderr.is_empty() { format!("cannot see what listens on {machine}") } else { out.stderr });
    }
    Ok(String::from_utf8_lossy(&out.stdout).lines().filter_map(|line| line.trim().parse().ok()).collect())
}

/// What `hc machine ls --json` prints.
fn machine_listing() -> Result<String, String> {
    let args: Vec<String> = ["machine", "ls", "--json"].map(str::to_owned).into();
    let (code, out, err) = crate::mods::run_blocking_with_input("hc", &args, None, Duration::from_secs(15), None)?;
    if code == 0 { Ok(out) } else { Err(format!("hc machine ls: {}", err.trim())) }
}

/// How ssh reaches a machine: its `target` in `hc machine ls`.
pub fn target(machine: &str) -> Result<String, String> {
    target_in(&machine_listing()?, machine).ok_or_else(|| format!("hc machine ls has no machine called {machine}"))
}

/// The other machines' names, those added for a moment left out.
pub fn machines() -> Vec<String> {
    let listed: serde_json::Value = machine_listing().ok().and_then(|text| serde_json::from_str(text.trim()).ok()).unwrap_or_default();
    listed["machines"].as_array().into_iter().flatten().filter(|m| m["temporary"] != true).filter_map(|m| m["name"].as_str().map(str::to_owned)).collect()
}

/// Gives the project `to` the services of the project `from` is, when it has none yet
/// (a project sent to another machine runs there as it did).
pub fn share(from: &Loc, to: &Loc) {
    let mut file = load();
    let (Some(source), None) = (find(&file, from), find(&file, to)) else { return };
    let services = file.projects[source].services.clone();
    file.projects.push(Project { machine: to.machine.clone().unwrap_or_default(), folder: to.text(), services });
    let _ = save(&file);
}

fn target_in(listing: &str, machine: &str) -> Option<String> {
    let listed: serde_json::Value = serde_json::from_str(listing.trim()).ok()?;
    let found = listed.get("machines")?.as_array()?.iter().find(|m| m["name"] == machine)?;
    Some(found["target"].as_str().filter(|t| !t.is_empty()).unwrap_or(machine).to_owned())
}

/// A tunnel this app started: its ssh.
struct Tunnel {
    child: Child,
    /// Why its ssh ended, once it did.
    failed: Option<String>,
}

/// By the port of this computer each listens on.
static TUNNELS: Mutex<Option<HashMap<u16, Tunnel>>> = Mutex::new(None);

#[derive(Clone, Debug, PartialEq)]
pub enum TunnelState {
    Down,
    /// Its ssh runs and the port does not answer yet.
    Connecting,
    Up,
    /// Its ssh ended: what it said.
    Failed(String),
    /// The port answers, and not through a tunnel started here.
    Foreign,
}

/// What ssh is told for a tunnel from this computer's `local` port to `remote` on the machine.
fn tunnel_args(target: &str, local: u16, remote: u16) -> Vec<String> {
    let mut args: Vec<String> = ["-N", "-o", "BatchMode=yes", "-o", "ExitOnForwardFailure=yes", "-o", "ServerAliveInterval=30", "-o", "ServerAliveCountMax=3", "-L"].map(str::to_owned).into();
    args.push(format!("127.0.0.1:{local}:127.0.0.1:{remote}"));
    // After `--`, a target is never read as an option.
    args.extend(["--".to_owned(), target.to_owned()]);
    args
}

/// Starts a tunnel: this computer's `local` port leads to `remote` on the machine ssh reaches as `target`.
pub fn tunnel_up(target: &str, local: u16, remote: u16) -> Result<(), String> {
    let mut tunnels = TUNNELS.lock().map_err(|_| "tunnels are unavailable")?;
    let tunnels = tunnels.get_or_insert_with(HashMap::new);
    if let Some(old) = tunnels.get_mut(&local) {
        if old.failed.is_none() && matches!(old.child.try_wait(), Ok(None)) {
            return Ok(());
        }
        tunnels.remove(&local);
    }
    if answers_here(local) {
        return Err(format!("port {local} of this computer is already taken"));
    }
    let child = crate::spawn::command("ssh")
        .args(tunnel_args(target, local, remote))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run ssh: {e}"))?;
    tunnels.insert(local, Tunnel { child, failed: None });
    Ok(())
}

pub fn tunnel_down(local: u16) {
    if let Ok(mut tunnels) = TUNNELS.lock() && let Some(mut tunnel) = tunnels.as_mut().and_then(|t| t.remove(&local)) {
        let _ = tunnel.child.kill();
        let _ = tunnel.child.wait();
    }
}

/// Ends every tunnel: they do not outlive the app.
pub fn tunnels_down() {
    if let Ok(mut tunnels) = TUNNELS.lock() {
        for (_, mut tunnel) in tunnels.take().unwrap_or_default() {
            let _ = tunnel.child.kill();
            let _ = tunnel.child.wait();
        }
    }
}

pub fn tunnel_state(local: u16) -> TunnelState {
    let Ok(mut tunnels) = TUNNELS.lock() else { return TunnelState::Down };
    let Some(tunnel) = tunnels.as_mut().and_then(|t| t.get_mut(&local)) else {
        drop(tunnels);
        return if answers_here(local) { TunnelState::Foreign } else { TunnelState::Down };
    };
    if let Some(why) = &tunnel.failed {
        return TunnelState::Failed(why.clone());
    }
    match tunnel.child.try_wait() {
        Ok(None) => {
            drop(tunnels);
            if answers_here(local) { TunnelState::Up } else { TunnelState::Connecting }
        }
        ended => {
            let mut said = String::new();
            if let Some(mut stderr) = tunnel.child.stderr.take() {
                let _ = stderr.read_to_string(&mut said);
            }
            let why = match (said.trim(), ended) {
                ("", Ok(Some(status))) => format!("ssh ended ({status})"),
                ("", _) => "ssh ended".to_owned(),
                (said, _) => said.lines().last().unwrap_or(said).trim().to_owned(),
            };
            tunnel.failed = Some(why.clone());
            TunnelState::Failed(why)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file() -> File {
        let service = |name: &str| Service { name: name.into(), run: "npm run dev".into(), port: Some(3000), local: None };
        File {
            projects: vec![
                Project { machine: "vps".into(), folder: "/srv/app".into(), services: vec![service("web")] },
                Project { machine: "vps".into(), folder: "/srv/app/api/".into(), services: vec![service("api")] },
                Project { machine: String::new(), folder: "/srv/app".into(), services: vec![service("here")] },
            ],
            terminals: HashMap::new(),
        }
    }

    #[test]
    fn a_folder_is_in_the_nearest_project_above_it_on_its_machine() {
        let file = file();
        let on = |machine: Option<&str>, folder: &str| find(&file, &Loc::new(machine.map(str::to_owned), folder)).map(|at| file.projects[at].services[0].name.clone());
        assert_eq!(on(Some("vps"), "/srv/app").as_deref(), Some("web"));
        assert_eq!(on(Some("vps"), "/srv/app/src/pages").as_deref(), Some("web"));
        assert_eq!(on(Some("vps"), "/srv/app/api/routes").as_deref(), Some("api"));
        assert_eq!(on(None, "/srv/app/").as_deref(), Some("here"));
        // A name that only starts the same is another folder.
        assert_eq!(on(Some("vps"), "/srv/app-old"), None);
        assert_eq!(on(Some("other"), "/srv/app"), None);
    }

    #[test]
    fn run_json_reads_as_written_by_hand() {
        let text = r#"{"projects": [{"machine": "vps", "folder": "/srv/app", "services": [{"name": "web", "run": "npm run dev", "port": 3000, "local": 8080}, {"name": "worker", "run": "make work"}]}]}"#;
        let file: File = serde_json::from_str(text).unwrap();
        let services = &file.projects[0].services;
        assert_eq!((services[0].port, services[0].local_port()), (Some(3000), Some(8080)));
        assert_eq!((services[1].port, services[1].local_port()), (None, None));
        assert_eq!(key(&Loc::new(Some("vps".into()), "/srv/app/"), "web"), "vps|/srv/app|web");
    }

    #[test]
    fn a_tunnel_listens_here_only_and_never_asks() {
        let args = tunnel_args("dev@box", 8080, 3000);
        assert!(args.windows(2).any(|w| w == ["-L", "127.0.0.1:8080:127.0.0.1:3000"]));
        assert!(args.contains(&"BatchMode=yes".to_owned()) && args.contains(&"ExitOnForwardFailure=yes".to_owned()));
        assert_eq!(args[args.len() - 2..], ["--", "dev@box"]);
    }

    #[test]
    fn a_machines_target_is_how_ssh_reaches_it() {
        let listing = r#"{"machines": [{"name": "vps", "target": "dev@1.2.3.4"}, {"name": "mini"}]}"#;
        assert_eq!(target_in(listing, "vps").as_deref(), Some("dev@1.2.3.4"));
        assert_eq!(target_in(listing, "mini").as_deref(), Some("mini"));
        assert_eq!(target_in(listing, "none"), None);
    }

    #[test]
    fn a_port_nothing_listens_on_does_not_answer() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        assert!(answers_here(port));
        assert_eq!(listening(None, &[port]).unwrap(), [port]);
        assert_eq!(tunnel_state(port), TunnelState::Foreign);
        drop(listener);
        assert!(!answers_here(port));
        assert_eq!(tunnel_state(port), TunnelState::Down);
    }

    #[test]
    fn services_run_by_their_machines_shell() {
        assert_eq!(argv("npm run dev", false), ["sh", "-c", "npm run dev"]);
        assert_eq!(argv("npm run dev", true), ["cmd", "/c", "npm run dev"]);
    }
}
