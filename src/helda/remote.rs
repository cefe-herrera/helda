//! HELDA: where a folder or file is: on this computer, or on another machine
//! (`hc machine ls`), whose programs run through herdr-core (`hc exec --on`).
//! The explorer, the git panel, diffs and the editor work on both alike.

use std::path::{Path, PathBuf};
use std::time::Duration;

/// How long reading something on another machine may take.
pub const READ: Duration = Duration::from_secs(30);
/// How long a git action that talks to a remote (fetch, pull, push) may take.
pub const NETWORK: Duration = Duration::from_secs(300);

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Loc {
    /// None: this computer.
    pub machine: Option<String>,
    pub path: PathBuf,
}

impl Loc {
    pub fn new(machine: Option<String>, path: impl Into<PathBuf>) -> Self {
        Self { machine: machine.filter(|m| !m.is_empty()), path: path.into() }
    }

    pub fn join(&self, rel: impl AsRef<Path>) -> Self {
        Self { machine: self.machine.clone(), path: self.path.join(rel) }
    }

    /// The path as its machine writes it.
    pub fn text(&self) -> String {
        path_text(self.machine.as_deref(), &self.path)
    }

    /// The machine's name, for messages; empty here.
    pub fn on(&self) -> String {
        self.machine.as_ref().map(|m| format!(" on {m}")).unwrap_or_default()
    }
}

/// A path as `machine` writes it: another machine's (Unix) with `/`, even
/// when Windows joined its parts.
pub fn path_text(machine: Option<&str>, path: &Path) -> String {
    let text = path.to_string_lossy();
    if machine.is_some() { text.replace('\\', "/") } else { text.into_owned() }
}

/// Whether `path` is absolute on `machine`: another machine's are Unix paths.
pub fn is_absolute(machine: Option<&str>, path: &str) -> bool {
    if machine.is_some() { path.starts_with('/') || path.starts_with('~') } else { Path::new(path).is_absolute() }
}

pub struct Output {
    pub ok: bool,
    pub code: i32,
    pub stdout: Vec<u8>,
    pub stderr: String,
}

/// Runs `program` on `machine` in `cwd`, as given (no shell).
pub fn run(machine: &str, program: &str, args: &[String], cwd: Option<String>, env: &[String], input: Option<Vec<u8>>, limit: Duration) -> Result<Output, String> {
    let (code, stdout, stderr) = crate::mods::run_remote_full(machine, program, args, cwd, env, input, limit)?;
    Ok(Output { ok: code == 0, code, stdout, stderr: String::from_utf8_lossy(&stderr).trim().to_owned() })
}

/// Runs a POSIX shell script on `machine`; `args` are its `$1`, `$2`...
pub fn sh(machine: &str, script: &str, args: &[String], input: Option<Vec<u8>>, limit: Duration) -> Result<Output, String> {
    let mut all = vec!["-c".to_owned(), script.to_owned(), "sh".to_owned()];
    all.extend(args.iter().cloned());
    run(machine, "sh", &all, None, &[], input, limit)
}

/// A folder's entries: `(name, is a folder)`, or why it can't be read.
pub type Listing = Result<Vec<(String, bool)>, String>;

/// Lists several folders of `machine` at once (one trip there): for each
/// folder, its entries, links followed like the explorer does here.
pub fn list(machine: &str, dirs: &[String]) -> Result<Vec<Listing>, String> {
    const SCRIPT: &str = r#"for d in "$@"; do
  printf 'D\0'
  ( cd -- "$d" 2>/dev/null || { printf 'Ecannot open this folder\0'; exit 0; }
    for f in * .[!.]* ..?*; do
      if [ -e "$f" ] || [ -L "$f" ]; then
        if [ -d "$f" ]; then printf 'd%s\0' "$f"; else printf 'f%s\0' "$f"; fi
      fi
    done )
done"#;
    let out = sh(machine, SCRIPT, dirs, None, READ)?;
    if !out.ok {
        return Err(if out.stderr.is_empty() { format!("cannot list folders on {machine}") } else { out.stderr });
    }
    Ok(parse_listings(&String::from_utf8_lossy(&out.stdout)))
}

/// What `list`'s script prints: `D` opens each folder, then `d`/`f` + name per entry, or `E` + why.
fn parse_listings(text: &str) -> Vec<Listing> {
    let mut listings: Vec<Listing> = Vec::new();
    for field in text.split('\0') {
        let mut chars = field.chars();
        match (chars.next(), listings.last_mut()) {
            (Some('D'), _) => listings.push(Ok(Vec::new())),
            (Some('E'), Some(last)) => *last = Err(chars.as_str().to_owned()),
            (Some(kind @ ('d' | 'f')), Some(Ok(entries))) => entries.push((chars.as_str().to_owned(), kind == 'd')),
            _ => {}
        }
    }
    listings
}

/// What reading a file found.
pub enum Read {
    Text(Vec<u8>),
    Missing,
    Folder,
    /// Its size in bytes, over the limit asked.
    TooLarge(u64),
}

/// Reads a file of `machine`, up to `max` bytes.
pub fn read(machine: &str, path: &str, max: u64) -> Result<Read, String> {
    const SCRIPT: &str = r#"[ -d "$1" ] && exit 3
[ -e "$1" ] || exit 4
s=$(wc -c < "$1" | tr -d ' ') || exit 1
[ "$s" -gt "$2" ] && { echo "$s"; exit 6; }
exec cat -- "$1""#;
    let out = sh(machine, SCRIPT, &[path.to_owned(), max.to_string()], None, READ)?;
    match out.code {
        0 => Ok(Read::Text(out.stdout)),
        3 => Ok(Read::Folder),
        4 => Ok(Read::Missing),
        6 => Ok(Read::TooLarge(String::from_utf8_lossy(&out.stdout).trim().parse().unwrap_or(max))),
        _ => Err(if out.stderr.is_empty() { format!("cannot read {path} on {machine}") } else { out.stderr }),
    }
}

/// Writes a file of `machine` through a temporary file beside it, keeping
/// the file's permissions (a script stays executable).
pub fn write(machine: &str, path: &str, bytes: Vec<u8>) -> Result<(), String> {
    const SCRIPT: &str = r#"t="$1.helda-$$"
if [ -e "$1" ]; then cp -p -- "$1" "$t" || exit 1; fi
cat > "$t" && mv -f -- "$t" "$1" || { rm -f -- "$t"; exit 1; }"#;
    let out = sh(machine, SCRIPT, &[path.to_owned()], Some(bytes), READ)?;
    if out.ok { Ok(()) } else { Err(if out.stderr.is_empty() { format!("cannot write {path} on {machine}") } else { out.stderr }) }
}

/// Every file under `root` on `machine`, relative to it, with ignored and
/// heavy folders left out (the explorer's search, without git).
pub fn walk(machine: &str, root: &str, max: usize) -> Result<Vec<String>, String> {
    const SCRIPT: &str = r#"cd -- "$1" || exit 1
find . \( -name .git -o -name node_modules -o -name target -o -name .next -o -name dist -o -name build -o -name .venv -o -name __pycache__ \) -prune -o -type f -print"#;
    let out = sh(machine, SCRIPT, &[root.to_owned()], None, READ)?;
    if !out.ok && out.stdout.is_empty() {
        return Err(if out.stderr.is_empty() { format!("cannot read {root} on {machine}") } else { out.stderr });
    }
    Ok(String::from_utf8_lossy(&out.stdout).lines().filter_map(|l| l.strip_prefix("./")).take(max).map(str::to_owned).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listings_split_by_folder_and_keep_errors() {
        let text = "D\0dsrc\0fREADME.md\0D\0Ecannot open this folder\0D\0";
        let listings = parse_listings(text);
        assert_eq!(listings.len(), 3);
        assert_eq!(listings[0].as_ref().unwrap(), &vec![("src".to_owned(), true), ("README.md".to_owned(), false)]);
        assert_eq!(listings[1].as_ref().unwrap_err(), "cannot open this folder");
        assert!(listings[2].as_ref().unwrap().is_empty());
    }

    #[test]
    fn another_machines_paths_use_slashes() {
        let loc = Loc::new(Some("vps".into()), "/home/dev/app").join("src/main.rs");
        assert_eq!(loc.text(), "/home/dev/app/src/main.rs");
        assert_eq!(Loc::new(Some(String::new()), "x").machine, None);
        assert!(is_absolute(Some("vps"), "/srv"));
        assert!(!is_absolute(Some("vps"), "src/a.rs"));
    }
}
