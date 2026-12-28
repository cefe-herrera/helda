//! HELDA: copying and moving files and folders for the explorer, on this
//! computer or on another machine (one trip there). Nothing is ever written
//! over: a copy beside its namesake gets a new name, a move onto one refuses.

use super::remote;
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Copy,
    Move,
}

/// Puts `source` (a file or a folder with all inside) into the folder `into`.
pub fn put(machine: Option<&str>, op: Op, source: &Path, into: &Path) -> Result<(), String> {
    match machine {
        Some(machine) => put_there(machine, op, &remote::path_text(Some(machine), source), &remote::path_text(Some(machine), into)),
        None => put_here(op, source, into),
    }
}

/// There is something with this name, even a link that leads nowhere.
fn exists(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
}

fn put_here(op: Op, source: &Path, into: &Path) -> Result<(), String> {
    let name = source.file_name().ok_or("this has no name")?.to_string_lossy().into_owned();
    if !exists(source) {
        return Err(format!("{name} is not there anymore"));
    }
    if into.starts_with(source) {
        return Err(format!("{name} can't go inside itself"));
    }
    let target = into.join(&name);
    match op {
        Op::Move => {
            if target == source {
                return Ok(());
            }
            if exists(&target) {
                return Err(format!("{name} is already there"));
            }
            // Another disk can't take a rename: copied there, then removed here.
            std::fs::rename(source, &target).or_else(|_| {
                copy_all(source, &target)?;
                if source.is_dir() && !source.is_symlink() { std::fs::remove_dir_all(source) } else { std::fs::remove_file(source) }
            })
        }
        Op::Copy => {
            let dir = source.is_dir();
            let target = if exists(&target) { into.join(free_name(&name, dir, |n| exists(&into.join(n)))) } else { target };
            copy_all(source, &target)
        }
    }
    .map_err(|e| format!("{name}: {e}"))
}

/// A file, or a folder with all inside; links are copied as what they lead to.
fn copy_all(source: &Path, target: &Path) -> std::io::Result<()> {
    if !std::fs::metadata(source)?.is_dir() {
        return std::fs::copy(source, target).map(|_| ());
    }
    std::fs::create_dir(target)?;
    for entry in std::fs::read_dir(source)? {
        let entry = entry?;
        copy_all(&entry.path(), &target.join(entry.file_name()))?;
    }
    Ok(())
}

/// The name a copy takes beside its namesake: `a copy.txt`, then `a copy 2.txt`.
fn free_name(name: &str, dir: bool, taken: impl Fn(&str) -> bool) -> String {
    let (stem, ext) = match name.rsplit_once('.') {
        Some((stem, ext)) if !dir && !stem.is_empty() => (stem, format!(".{ext}")),
        _ => (name, String::new()),
    };
    let first = format!("{stem} copy{ext}");
    if !taken(&first) {
        return first;
    }
    (2..).map(|n| format!("{stem} copy {n}{ext}")).find(|n| !taken(n)).unwrap_or(first)
}

/// The same rules as `put_here`, as a script on the machine: `$1` cp or mv, `$2` source, `$3` folder.
fn put_there(machine: &str, op: Op, source: &str, into: &str) -> Result<(), String> {
    const SCRIPT: &str = r#"op=$1; s=${2%/}; d=${3%/}
n=${s##*/}; t="$d/$n"
there() { [ -e "$1" ] || [ -L "$1" ]; }
there "$s" || { echo "$n is not there anymore" >&2; exit 1; }
case "$d/" in "$s"/*) echo "$n can't go inside itself" >&2; exit 1;; esac
if [ "$op" = mv ]; then
  [ "$s" = "$t" ] && exit 0
  if there "$t"; then echo "$n is already there" >&2; exit 1; fi
  mv -- "$s" "$t"
else
  if there "$t"; then
    b=$n; e=
    if [ ! -d "$s" ]; then case "$n" in ?*.*) b=${n%.*}; e=.${n##*.};; esac; fi
    i=1; t="$d/$b copy$e"
    while there "$t"; do i=$((i+1)); t="$d/$b copy $i$e"; done
  fi
  cp -R -- "$s" "$t"
fi"#;
    let word = if op == Op::Move { "mv" } else { "cp" };
    let out = remote::sh(machine, SCRIPT, &[word.to_owned(), source.to_owned(), into.to_owned()], None, remote::NETWORK)?;
    if out.ok { Ok(()) } else { Err(if out.stderr.is_empty() { format!("cannot {word} {source} on {machine}") } else { out.stderr }) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("helda-fileops-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src/deep")).unwrap();
        std::fs::create_dir_all(dir.join("docs")).unwrap();
        std::fs::write(dir.join("src/a.txt"), "a").unwrap();
        std::fs::write(dir.join("src/deep/b.txt"), "b").unwrap();
        dir
    }

    #[test]
    fn a_copy_beside_its_namesake_takes_a_new_name() {
        let dir = scratch("copy");
        let file = dir.join("src/a.txt");
        put(None, Op::Copy, &file, &dir.join("docs")).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("docs/a.txt")).unwrap(), "a");
        put(None, Op::Copy, &file, &dir.join("src")).unwrap();
        put(None, Op::Copy, &file, &dir.join("src")).unwrap();
        assert!(dir.join("src/a copy.txt").exists() && dir.join("src/a copy 2.txt").exists());
        // A folder goes with all inside, and keeps its dots.
        put(None, Op::Copy, &dir.join("src"), &dir.join("docs")).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("docs/src/deep/b.txt")).unwrap(), "b");
        put(None, Op::Copy, &dir.join("src"), &dir).unwrap();
        assert!(dir.join("src copy/deep/b.txt").exists());
        assert!(file.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_move_never_writes_over_and_a_folder_stays_out_of_itself() {
        let dir = scratch("move");
        put(None, Op::Move, &dir.join("src/a.txt"), &dir.join("docs")).unwrap();
        assert!(!dir.join("src/a.txt").exists() && dir.join("docs/a.txt").exists());
        // Where it already is: nothing happens.
        put(None, Op::Move, &dir.join("docs/a.txt"), &dir.join("docs")).unwrap();
        std::fs::write(dir.join("a.txt"), "other").unwrap();
        assert_eq!(put(None, Op::Move, &dir.join("docs/a.txt"), &dir).unwrap_err(), "a.txt is already there");
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "other");
        for op in [Op::Move, Op::Copy] {
            assert_eq!(put(None, op, &dir.join("src"), &dir.join("src/deep")).unwrap_err(), "src can't go inside itself");
            assert_eq!(put(None, op, &dir.join("src"), &dir.join("src")).unwrap_err(), "src can't go inside itself");
        }
        put(None, Op::Move, &dir.join("src"), &dir.join("docs")).unwrap();
        assert!(dir.join("docs/src/deep/b.txt").exists() && !dir.join("src").exists());
        assert_eq!(put(None, Op::Copy, &dir.join("gone"), &dir).unwrap_err(), "gone is not there anymore");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn copies_are_numbered_and_only_files_keep_an_ending() {
        assert_eq!(free_name("a.tar.gz", false, |_| false), "a.tar copy.gz");
        assert_eq!(free_name("src.old", true, |_| false), "src.old copy");
        assert_eq!(free_name(".env", false, |n| n == ".env copy"), ".env copy 2");
        assert_eq!(free_name("Makefile", false, |n| n == "Makefile copy" || n == "Makefile copy 2"), "Makefile copy 3");
    }
}
