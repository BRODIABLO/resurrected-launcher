//! The one Alpha save folder (`mods/PD2RLeague` under D2R's saves) and the
//! launcher's private copies. The game only ever sees one profile: switching
//! account, season or build parks the whole folder and swaps another in with a
//! directory rename, never a file-by-file merge.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::alpha::LEAGUE;

use super::wire::{self, check_set, save_mode, synced_name, Files, Mode, SetProblem};

/// The departure marker core-rules writes; never synced.
pub const HINT: &str = LEAGUE.session_file;
/// The service's confirmed challenge track for the game; never synced.
pub const TRACK: &str = LEAGUE.track_file;
/// The season's pinned challenge catalog for the game (#382); never synced.
pub const CATALOG: &str = LEAGUE.catalog_file;

/// Regular files directly in `dir` (links, folders and the hint skipped). A
/// missing folder is empty.
pub fn list(dir: &Path) -> io::Result<BTreeMap<String, PathBuf>> {
    let mut out = BTreeMap::new();
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(out),
        Err(e) => return Err(e),
    };
    for entry in entries {
        let entry = entry?;
        let meta = fs::symlink_metadata(entry.path())?;
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if meta.is_file() && !name.starts_with(HINT) {
            out.insert(name, entry.path());
        }
    }
    Ok(out)
}

/// `mode`'s synced files in `dir`: its stash and every character pair whose save
/// says it is of `mode`. A sidecar without a save counts for both modes, so the
/// set is incomplete in both.
pub fn read_mode(dir: &Path, mode: Mode) -> io::Result<Files> {
    let names = list(dir)?;
    let mut files = Files::new();
    for (name, path) in &names {
        if !synced_name(name, mode) {
            continue;
        }
        let bytes = fs::read(path)?;
        let keep = if let Some(stem) = name.strip_suffix(".d2s") {
            let _ = stem;
            save_mode(&bytes) == Some(mode) || save_mode(&bytes).is_none()
        } else if let Some(stem) = name.strip_suffix(".d2rl") {
            match names.get(&format!("{stem}.d2s")) {
                Some(save) => save_mode(&fs::read(save)?).is_none_or(|m| m == mode),
                None => true,
            }
        } else {
            true
        };
        if keep {
            files.insert(name.clone(), bytes);
        }
    }
    Ok(files)
}

/// Why a settled read failed.
#[derive(Debug)]
pub enum Unsettled {
    Io(io::Error),
    /// The two reads differed: the game is still writing.
    Moving,
    Set(SetProblem),
}

/// Reads `mode`'s set twice, `pause` apart; the reads must match and form one
/// complete profile. A timestamp is never required to change.
pub fn settled(dir: &Path, mode: Mode, pause: Duration) -> Result<Files, Unsettled> {
    let first = read_mode(dir, mode).map_err(Unsettled::Io)?;
    std::thread::sleep(pause);
    let second = read_mode(dir, mode).map_err(Unsettled::Io)?;
    if first != second {
        return Err(Unsettled::Moving);
    }
    check_set(&second, mode).map_err(Unsettled::Set)?;
    Ok(second)
}

/// SHA-256 of every synced file (both modes) in `dir`.
pub fn fingerprint(dir: &Path) -> io::Result<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    for (name, path) in list(dir)? {
        if Mode::BOTH.iter().any(|m| synced_name(&name, *m)) {
            out.insert(name, wire::sha256_hex(&fs::read(path)?));
        }
    }
    Ok(out)
}

/// Copies the regular files directly in `from` into new folder `to`, written to
/// `to` + `.tmp` and renamed, so `to` is complete or absent.
pub fn copy_flat(from: &Path, to: &Path) -> io::Result<()> {
    let tmp = suffixed(to, ".tmp");
    remove_dir(&tmp)?;
    fs::create_dir_all(&tmp)?;
    for (name, path) in list(from)? {
        let bytes = fs::read(&path)?;
        write_synced(&tmp.join(&name), &bytes)?;
    }
    remove_dir(to)?;
    fs::rename(&tmp, to)
}

/// Writes `files` into `dir` (flat), flushed.
pub fn write_files(dir: &Path, files: &Files) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    for (name, bytes) in files {
        write_synced(&dir.join(name), bytes)?;
    }
    Ok(())
}

fn write_synced(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    let mut f = fs::File::create(path)?;
    f.write_all(bytes)?;
    f.sync_all()
}

/// Replaces `dir/name` atomically: `<name>.tmp` written and flushed, then renamed
/// over it, so a reader sees the old or the new file, never a partial one.
pub fn replace_file(dir: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    let tmp = dir.join(format!("{name}.tmp"));
    write_synced(&tmp, bytes)?;
    fs::rename(&tmp, dir.join(name))
}

pub fn remove_dir(dir: &Path) -> io::Result<()> {
    match fs::remove_dir_all(dir) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

pub fn suffixed(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_owned();
    name.push(suffix);
    path.with_file_name(name)
}

/// Replaces the save folder `live` with the complete folder `staged` (a sibling, so
/// both are on one volume): `live` is renamed aside, `staged` renamed in, the old
/// copy removed. A crash leaves `live` old or new, and `live.pd2r-old` to restore.
pub fn swap(live: &Path, staged: &Path) -> io::Result<()> {
    let old = suffixed(live, ".pd2r-old");
    remove_dir(&old)?;
    if live.exists() {
        fs::rename(live, &old)?;
    } else if let Some(parent) = live.parent() {
        fs::create_dir_all(parent)?;
    }
    if let Err(e) = fs::rename(staged, live) {
        let _ = fs::rename(&old, live);
        return Err(e);
    }
    remove_dir(&old)
}

/// After a crash in [`swap`]: puts the old folder back when the new one never
/// arrived, and drops staging leftovers.
pub fn repair_swap(live: &Path) -> io::Result<()> {
    let old = suffixed(live, ".pd2r-old");
    if old.exists() {
        if live.exists() {
            remove_dir(&old)?;
        } else {
            fs::rename(&old, live)?;
        }
    }
    remove_dir(&suffixed(live, ".pd2r-staging"))?;
    remove_dir(&suffixed(&suffixed(live, ".pd2r-staging"), ".tmp"))
}
