//! Global D2RLoader extensions set aside around an Alpha game (#353, ADR 0005).
//!
//! The loader loads `<game>/d2rloader/plugins/*.dll` and
//! `<game>/d2rloader/patches/*.json` with every mod, so an authorized Alpha Play
//! moves them into `<game>/d2rloader/pd2r-league-held/{plugins,patches}` and puts them
//! back once the game is gone. A journal (`pd2r-league-held/held.json`: name, kind, size,
//! SHA-256) is written and flushed before the first move; every move is a same-drive
//! rename that never replaces a file. Anything unexpected (a link, an odd name, a
//! collision, a locked file, a changed held file) refuses and keeps both files.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use serde::{Deserialize, Serialize};

use super::{io as io_err, loadable, Refusal, PATCHES, PLUGINS};
use crate::game::detect::is_link;
use crate::install::download::hash_file;
use crate::install::journal::{durable_rename, real_dir};
use crate::install::preserve::at;

/// The parking folder, relative to the game root.
pub(crate) const HELD: &str = super::LEAGUE.held;
const JOURNAL: &str = "held.json";
/// Kind (the folder name under [`HELD`]), global folder, the extension it loads.
const KINDS: [(&str, &str, &str); 2] = [("plugins", PLUGINS, "dll"), ("patches", PATCHES, "json")];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Held {
    name: String,
    kind: String,
    size: u64,
    sha256: String,
}

fn refuse<T>(why: String) -> Result<T, Refusal> {
    Err(Refusal::HeldExtensions(why))
}

fn journal_path(d2r: &Path) -> PathBuf {
    at(d2r, HELD).join(JOURNAL)
}

/// Whether a journal (files set aside, or about to be) exists under `d2r`.
pub(crate) fn pending(d2r: &Path) -> bool {
    fs::symlink_metadata(journal_path(d2r)).is_ok()
}

/// `rel` under `d2r` is a real folder (`true`) or absent (`false`); a link,
/// junction or file there refuses.
fn real_or_absent(d2r: &Path, rel: &str) -> Result<bool, Refusal> {
    match fs::symlink_metadata(at(d2r, rel)) {
        Ok(m) if real_dir(&m) => Ok(true),
        Ok(_) => refuse(format!("{rel} is a link or not a folder")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(io_err("reading the loader folders", e)),
    }
}

fn check_folders(d2r: &Path) -> Result<(), Refusal> {
    for rel in ["d2rloader", PLUGINS, PATCHES, HELD] {
        real_or_absent(d2r, rel)?;
    }
    for (kind, ..) in KINDS {
        real_or_absent(d2r, &format!("{HELD}/{kind}"))?;
    }
    Ok(())
}

/// Trailing dots and spaces Windows drops, or a name that is not one plain component.
fn odd(name: &str) -> bool {
    name.ends_with(['.', ' '])
        || Path::new(name).file_name().and_then(|n| n.to_str()) != Some(name)
        || name.contains([':', '/', '\\'])
}

fn loads(name: &str, ext: &str) -> bool {
    Path::new(name.trim_end_matches(['.', ' ']))
        .extension()
        .is_some_and(|x| x.eq_ignore_ascii_case(ext))
}

/// The global plugins and patches the loader would load, as (kind, name). A link,
/// a non-file or an odd name among them refuses.
fn candidates(d2r: &Path) -> Result<Vec<(&'static str, String)>, Refusal> {
    let mut out = Vec::new();
    for (kind, dir, ext) in KINDS {
        if !real_or_absent(d2r, dir)? {
            continue;
        }
        let entries =
            fs::read_dir(at(d2r, dir)).map_err(|e| io_err("reading a loader folder", e))?;
        for entry in entries {
            let entry = entry.map_err(|e| io_err("reading the loader folders", e))?;
            let raw = entry.file_name();
            let Some(name) = raw.to_str() else {
                return refuse(format!("{dir}/{} has an odd name", raw.to_string_lossy()));
            };
            if !loads(name, ext) {
                continue;
            }
            let m = fs::symlink_metadata(entry.path())
                .map_err(|e| io_err("reading a global extension", e))?;
            if real_dir(&m) {
                continue; // the loader loads files only
            }
            if odd(name) {
                return refuse(format!("{dir}/{name} has an odd name"));
            }
            if is_link(&m) || !m.is_file() {
                return refuse(format!("{dir}/{name} is a link or not a file"));
            }
            out.push((kind, name.to_owned()));
        }
    }
    out.sort();
    Ok(out)
}

fn global_of(d2r: &Path, h: &Held) -> PathBuf {
    let dir = KINDS
        .iter()
        .find(|k| k.0 == h.kind)
        .map_or(PLUGINS, |k| k.1);
    at(d2r, dir).join(&h.name)
}

fn held_of(d2r: &Path, h: &Held) -> PathBuf {
    at(d2r, HELD).join(&h.kind).join(&h.name)
}

fn digest(path: &Path) -> Result<(u64, String), Refusal> {
    let (len, sha) = hash_file(path, &AtomicBool::new(false))?;
    Ok((len, sha.iter().map(|b| format!("{b:02x}")).collect()))
}

fn exists(path: &Path) -> Result<bool, Refusal> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(io_err("reading a global extension", e)),
    }
}

/// The journal, `None` when nothing is set aside. A malformed journal or an entry
/// naming anything but a plain plugin or patch refuses.
fn read_journal(d2r: &Path) -> Result<Option<Vec<Held>>, Refusal> {
    let path = journal_path(d2r);
    match fs::symlink_metadata(&path) {
        Ok(m) if m.is_file() && !is_link(&m) => {}
        Ok(_) => return refuse(format!("{HELD}/{JOURNAL} is a link or not a file")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(io_err("reading the held journal", e)),
    }
    let bytes = fs::read(&path).map_err(|e| io_err("reading the held journal", e))?;
    let Ok(held) = serde_json::from_slice::<Vec<Held>>(&bytes) else {
        return refuse(format!("{HELD}/{JOURNAL} is not readable"));
    };
    for h in &held {
        let ok = KINDS
            .iter()
            .any(|(kind, _, ext)| *kind == h.kind && loads(&h.name, ext));
        if !ok || odd(&h.name) {
            return refuse(format!("{HELD}/{JOURNAL} names {:?}", h.name));
        }
    }
    Ok(Some(held))
}

/// Before an Alpha game, under the operation lock with no game running: puts back
/// what an earlier run left set aside, then moves every global plugin and patch into
/// [`HELD`] and requires none left. A failed move puts back what moved; if that fails
/// too the journal stays for the next [`restore`].
pub(crate) fn hold(d2r: &Path) -> Result<(), Refusal> {
    restore(d2r)?;
    check_folders(d2r)?;
    let found = candidates(d2r)?;
    if found.is_empty() {
        return Ok(());
    }
    let mut journal = Vec::new();
    for (kind, name) in found {
        let mut h = Held {
            name,
            kind: kind.to_owned(),
            size: 0,
            sha256: String::new(),
        };
        if exists(&held_of(d2r, &h))? {
            return refuse(format!(
                "{HELD}/{kind}/{} already exists; both files are kept",
                h.name
            ));
        }
        (h.size, h.sha256) = digest(&global_of(d2r, &h))?;
        journal.push(h);
    }
    for (kind, ..) in KINDS {
        fs::create_dir_all(at(d2r, HELD).join(kind))
            .map_err(|e| io_err("creating the held folder", e))?;
    }
    check_folders(d2r)?;
    let text = serde_json::to_vec_pretty(&journal).expect("plain data serializes");
    let write = || -> io::Result<()> {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(journal_path(d2r))?;
        f.write_all(&text)?;
        f.sync_all()
    };
    if let Err(e) = write() {
        let _ = fs::remove_file(journal_path(d2r));
        tidy(d2r);
        return Err(io_err("writing the held journal", e));
    }
    for h in &journal {
        if let Err(e) = durable_rename(&global_of(d2r, h), &held_of(d2r, h), false) {
            let why = format!("could not set aside {}/{}: {e}", h.kind, h.name);
            return Err(match restore(d2r) {
                Ok(()) => Refusal::HeldExtensions(why),
                Err(r) => Refusal::HeldExtensions(format!("{why}; putting back: {r:?}")),
            });
        }
    }
    let left: Vec<_> = KINDS
        .iter()
        .map(|(_, dir, ext)| loadable(&at(d2r, dir), ext))
        .collect::<Result<Vec<_>, _>>()?
        .concat();
    if !left.is_empty() {
        restore(d2r)?;
        return Err(Refusal::GlobalExtensions(left));
    }
    Ok(())
}

/// Puts back everything the journal lists: each held file must have its recorded
/// size and SHA-256 and its global name must be free. Refuses, keeping both files and
/// the journal, otherwise. Nothing set aside is a no-op.
pub(crate) fn restore(d2r: &Path) -> Result<(), Refusal> {
    let Some(journal) = read_journal(d2r)? else {
        return Ok(());
    };
    check_folders(d2r)?;
    let mut back = Vec::new();
    for h in &journal {
        let (held, global) = (held_of(d2r, h), global_of(d2r, h));
        match (exists(&held)?, exists(&global)?) {
            (true, true) => {
                return refuse(format!(
                    "{}/{} exists both in its folder and in {HELD}; both files are kept",
                    h.kind, h.name
                ))
            }
            (true, false) => {
                let m = fs::symlink_metadata(&held).map_err(|e| io_err("reading", e))?;
                if is_link(&m) || !m.is_file() || digest(&held)? != (h.size, h.sha256.clone()) {
                    return refuse(format!("{HELD}/{}/{} changed", h.kind, h.name));
                }
                back.push((held, global));
            }
            // Not moved yet, or already back.
            (false, true) => {}
            (false, false) => {
                return refuse(format!(
                    "{}/{} is missing; if you deleted it on purpose, remove {HELD}/held.json to clear the record",
                    h.kind, h.name
                ))
            }
        }
    }
    for (held, global) in back {
        if let Some(dir) = global.parent() {
            fs::create_dir_all(dir).map_err(|e| io_err("creating a loader folder", e))?;
        }
        durable_rename(&held, &global, false).map_err(|e| {
            Refusal::HeldExtensions(format!("could not put back {}: {e}", global.display()))
        })?;
    }
    fs::remove_file(journal_path(d2r)).map_err(|e| io_err("removing the held journal", e))?;
    tidy(d2r);
    Ok(())
}

/// Removes the held folders if empty; anything else in them stays.
fn tidy(d2r: &Path) {
    for (kind, ..) in KINDS {
        let _ = fs::remove_dir(at(d2r, HELD).join(kind));
    }
    let _ = fs::remove_dir(at(d2r, HELD));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, rel: &str, bytes: &[u8]) {
        let p = at(root, rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, bytes).unwrap();
    }

    fn game() -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "d2rloader/plugins/a.dll", b"plugin a");
        write(d.path(), "d2rloader/plugins/B.DLL", b"plugin b");
        write(d.path(), "d2rloader/plugins/readme.txt", b"stays");
        write(d.path(), "d2rloader/patches/p.json", b"{}");
        write(
            d.path(),
            "mods/PD2Resurrected/d2rloader/plugins/mine.dll",
            b"std",
        );
        d
    }

    fn tree(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
        let mut out = Vec::new();
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            for e in fs::read_dir(dir).unwrap() {
                let p = e.unwrap().path();
                if p.is_dir() {
                    stack.push(p);
                } else {
                    out.push((p.strip_prefix(root).unwrap().into(), fs::read(&p).unwrap()));
                }
            }
        }
        out.sort();
        out
    }

    #[test]
    fn hold_sets_aside_only_global_extensions_and_restore_puts_them_back() {
        let d = game();
        let before = tree(d.path());
        hold(d.path()).unwrap();
        assert!(pending(d.path()));
        assert!(candidates(d.path()).unwrap().is_empty());
        assert_eq!(
            fs::read(at(d.path(), "d2rloader/pd2r-league-held/plugins/a.dll")).unwrap(),
            b"plugin a"
        );
        assert!(at(d.path(), "d2rloader/plugins/readme.txt").exists());
        assert!(at(d.path(), "mods/PD2Resurrected/d2rloader/plugins/mine.dll").exists());
        restore(d.path()).unwrap();
        assert!(!pending(d.path()));
        assert!(!at(d.path(), HELD).exists(), "empty stash removed");
        assert_eq!(tree(d.path()), before, "byte for byte");
        // Nothing to hold or put back writes nothing.
        let empty = tempfile::tempdir().unwrap();
        hold(empty.path()).unwrap();
        restore(empty.path()).unwrap();
        assert!(fs::read_dir(empty.path()).unwrap().next().is_none());
    }

    #[test]
    fn an_interrupted_hold_is_put_back_and_held_again() {
        let d = game();
        let before = tree(d.path());
        hold(d.path()).unwrap();
        // A crash mid-hold: one file back home, the journal still listing it.
        fs::rename(
            at(d.path(), "d2rloader/pd2r-league-held/patches/p.json"),
            at(d.path(), "d2rloader/patches/p.json"),
        )
        .unwrap();
        hold(d.path()).unwrap();
        restore(d.path()).unwrap();
        assert_eq!(tree(d.path()), before);
    }

    #[test]
    fn collisions_refuse_and_keep_both_files() {
        let d = game();
        write(
            d.path(),
            "d2rloader/pd2r-league-held/plugins/a.dll",
            b"stray",
        );
        assert!(matches!(hold(d.path()), Err(Refusal::HeldExtensions(_))));
        assert!(!pending(d.path()));
        assert_eq!(
            fs::read(at(d.path(), "d2rloader/plugins/a.dll")).unwrap(),
            b"plugin a"
        );
        fs::remove_file(at(d.path(), "d2rloader/pd2r-league-held/plugins/a.dll")).unwrap();

        hold(d.path()).unwrap();
        write(d.path(), "d2rloader/plugins/a.dll", b"new copy");
        assert!(matches!(restore(d.path()), Err(Refusal::HeldExtensions(_))));
        assert!(pending(d.path()), "journal kept");
        assert_eq!(
            fs::read(at(d.path(), "d2rloader/plugins/a.dll")).unwrap(),
            b"new copy"
        );
        assert_eq!(
            fs::read(at(d.path(), "d2rloader/pd2r-league-held/plugins/a.dll")).unwrap(),
            b"plugin a"
        );
        // Once the player clears the collision, restore completes.
        fs::remove_file(at(d.path(), "d2rloader/plugins/a.dll")).unwrap();
        restore(d.path()).unwrap();
        assert_eq!(
            fs::read(at(d.path(), "d2rloader/plugins/a.dll")).unwrap(),
            b"plugin a"
        );
    }

    #[test]
    fn a_changed_held_file_or_bad_journal_refuses() {
        let d = game();
        hold(d.path()).unwrap();
        write(
            d.path(),
            "d2rloader/pd2r-league-held/plugins/a.dll",
            b"swapped",
        );
        assert!(restore(d.path()).is_err());
        assert!(pending(d.path()));
        let d = game();
        write(
            d.path(),
            "d2rloader/pd2r-league-held/held.json",
            br#"[{"name":"..\\..\\x.dll","kind":"plugins","size":1,"sha256":""}]"#,
        );
        assert!(matches!(restore(d.path()), Err(Refusal::HeldExtensions(_))));
        assert!(matches!(hold(d.path()), Err(Refusal::HeldExtensions(_))));
    }

    #[cfg(windows)]
    #[test]
    fn a_locked_file_rolls_back_and_refuses() {
        use std::os::windows::fs::OpenOptionsExt;
        let d = game();
        let before = tree(d.path());
        // No FILE_SHARE_DELETE: the rename is refused, as for a loaded plugin.
        let lock = OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(at(d.path(), "d2rloader/plugins/a.dll"))
            .unwrap();
        // Moved in order (p.json, B.DLL, a.dll), so two files are rolled back.
        assert!(matches!(hold(d.path()), Err(Refusal::HeldExtensions(_))));
        drop(lock);
        assert!(!pending(d.path()));
        assert_eq!(tree(d.path()), before);
    }

    #[cfg(windows)]
    #[test]
    fn links_and_junctions_refuse() {
        let d = game();
        let target = tempfile::tempdir().unwrap();
        fs::remove_dir_all(at(d.path(), "d2rloader/patches")).unwrap();
        let st = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(at(d.path(), "d2rloader/patches"))
            .arg(target.path())
            .output()
            .unwrap();
        assert!(st.status.success());
        let before = tree(d.path());
        assert!(matches!(hold(d.path()), Err(Refusal::HeldExtensions(_))));
        assert!(!pending(d.path()));
        assert_eq!(tree(d.path()), before);
    }
}
