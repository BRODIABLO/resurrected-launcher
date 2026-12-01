//! Preservation rules (#6 step 4): what an operation may do with each file it finds
//! in the live product root.
//!
//! * A shipped default still holding the previous release's published hash (the
//!   baseline) is untouched and is updated; any other content is an edited player
//!   file and stays.
//! * A managed path is replaced only when the previous release owned what is there;
//!   a file the launcher did not put there is an unknown-file conflict.
//! * A file is removed only when its bytes match the release that supplied it.
//! * Everything no manifest lists (saves, optional plugins, other additions) is
//!   never touched; plans only ever name release paths.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;

use super::download::{hash_file, hash_hook, on_hash_in_this_thread};
use super::journal::{io_error, real_dir};
use super::record::{now_ns, settled, stamp, Stamp, Stamps};

use crate::catalog::{Ownership, ReleaseManifest, Setting};
use crate::contract::{ExpectedFile, LauncherError};

/// Size and SHA-256 of a regular file.
pub(crate) type Digest = (u64, [u8; 32]);

/// What is at a path in the live root.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OnDisk {
    Absent,
    File(Digest),
    /// A directory, link or other non-regular entry.
    Other,
}

/// Reads what is at release paths for a plan or a live verification (#300).
#[derive(Debug, Clone, Default)]
pub(crate) struct Files {
    /// A file whose size and modified time match its entry here is taken at the
    /// entry's hash without being read. Empty: every file is hashed.
    pub(crate) trusted: Stamps,
    /// Every file seen, with the stamp it had while it hashed (or matched).
    pub(crate) seen: Stamps,
    /// Stamps [`Self::prefetch`] just read, taken once by [`Self::on_disk`] so a
    /// file is not stat'ed twice in a row.
    stat: BTreeMap<String, Stamp>,
    /// Hashed by [`Self::prefetch`] but modified too recently to record (racy
    /// time): used by this check only, never written to `seen`.
    fresh: Stamps,
}

impl Files {
    pub(crate) fn trusting(trusted: Stamps) -> Self {
        Self {
            trusted,
            ..Self::default()
        }
    }

    /// Hashes, on up to 8 threads, each regular file of `paths` (path, release
    /// path) that `trusted` does not vouch for, and trusts the result while the
    /// file keeps its size and modified time (#300). A file that cannot be read is
    /// left for [`Self::on_disk`] or the caller, which report it as before.
    /// `progress` gets the number of `paths` done so far.
    pub(crate) fn prefetch(
        &mut self,
        paths: &[(PathBuf, String)],
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(u64),
    ) {
        let todo: Vec<(&Path, String, Stamp)> = paths
            .iter()
            .filter_map(|(p, rel)| {
                let meta = fs::symlink_metadata(p).ok().filter(|m| m.is_file())?;
                let s = stamp(&meta)?;
                let key = rel.to_uppercase();
                self.stat.insert(key.clone(), s);
                let known = self.trusted.get(&key).map(|e| e.0);
                (known != Some(s)).then_some((p.as_path(), key, s))
            })
            .collect();
        let mut done = (paths.len() - todo.len()) as u64;
        progress(done);
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
        let workers = cores.min(8).min(todo.len());
        if workers < 2 {
            return;
        }
        let next = AtomicUsize::new(0);
        let hook = hash_hook();
        let (tx, rx) = mpsc::channel();
        std::thread::scope(|scope| {
            for _ in 0..workers {
                let (tx, next, todo, hook) = (tx.clone(), &next, &todo, hook.clone());
                scope.spawn(move || {
                    on_hash_in_this_thread(hook);
                    while let Some((p, key, s)) = todo.get(next.fetch_add(1, Ordering::Relaxed)) {
                        let started = now_ns();
                        let d = hash_file(p, cancel).ok();
                        let after = fs::symlink_metadata(p).ok().and_then(|m| stamp(&m));
                        let d = d.filter(|d| after == Some(*s) && d.0 == s.0);
                        if tx.send((key.clone(), *s, d, started)).is_err() {
                            break;
                        }
                    }
                });
            }
            drop(tx);
            for (key, s, d, started) in rx {
                done += 1;
                progress(done);
                if let Some(d) = d {
                    let to = if settled(s, started) {
                        &mut self.trusted
                    } else {
                        &mut self.fresh
                    };
                    to.insert(key, (s, d.1));
                }
            }
        });
    }

    /// The trusted digest of `path` (release path `rel`), if its stamp matches.
    pub(crate) fn cached(&self, path: &Path, rel: &str) -> Option<Digest> {
        let s = fs::symlink_metadata(path).ok().and_then(|m| stamp(&m))?;
        let key = rel.to_uppercase();
        let (known, h) = self.trusted.get(&key).or_else(|| self.fresh.get(&key))?;
        (*known == s).then_some((s.0, *h))
    }

    /// What is at `path`, the release path `rel` of a root.
    pub(crate) fn on_disk(&mut self, path: &Path, rel: &str) -> Result<OnDisk, LauncherError> {
        let key = rel.to_uppercase();
        let before = match self.stat.remove(&key) {
            Some(s) => Some(s),
            None => match fs::symlink_metadata(path) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(OnDisk::Absent),
                Err(e) => return Err(io_error("reading", path, e)),
                Ok(m) if m.is_file() => stamp(&m),
                Ok(_) => return Ok(OnDisk::Other),
            },
        };
        if let (Some(s), Some((known, h))) = (before, self.trusted.get(&key)) {
            if s == *known {
                let h = *h;
                self.seen.insert(key, (s, h));
                return Ok(OnDisk::File((s.0, h)));
            }
        }
        if let (Some(s), Some((known, h))) = (before, self.fresh.get(&key)) {
            if s == *known {
                return Ok(OnDisk::File((s.0, *h)));
            }
        }
        let started = now_ns();
        let gone =
            || fs::symlink_metadata(path).is_err_and(|e| e.kind() == io::ErrorKind::NotFound);
        let d = match hash_file(path, &AtomicBool::new(false)) {
            Ok(d) => d,
            // Deleted since it was stat'ed: absent, as before the stat was shared.
            Err(_) if gone() => return Ok(OnDisk::Absent),
            Err(e) => return Err(e),
        };
        // Remembered only if the file did not change while it was read, and was
        // not modified just before (racy time).
        let after = fs::symlink_metadata(path).ok().and_then(|m| stamp(&m));
        let ok = |s: &Stamp| after == Some(*s) && s.0 == d.0 && settled(*s, started);
        if let Some(s) = before.filter(ok) {
            self.seen.insert(key, (s, d.1));
        }
        Ok(OnDisk::File(d))
    }
}

pub(crate) fn is(d: &Digest, f: &ExpectedFile) -> bool {
    d.0 == f.size && &d.1 == f.sha256.as_bytes()
}

/// What happens to one file of the new release.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Fate {
    /// Already the new bytes; left in place.
    Keep,
    /// Missing; the new file is moved in.
    Add,
    /// Owned by the previous release; moved to backup and replaced.
    Replace,
    /// An edited shipped default: a player file, kept.
    KeepEdited,
    /// Something the launcher did not put there occupies the path.
    Conflict,
}

/// The fate of new-release file `new` (`ownership` in the new release) given what
/// is on disk and the file at the same path in the baseline release, if any.
pub(crate) fn fate(
    disk: OnDisk,
    new: &ExpectedFile,
    ownership: Ownership,
    baseline: Option<(&ExpectedFile, Ownership)>,
) -> Fate {
    let d = match disk {
        OnDisk::Absent => return Fate::Add,
        OnDisk::Other => return Fate::Conflict,
        OnDisk::File(d) if is(&d, new) => return Fate::Keep,
        OnDisk::File(d) => d,
    };
    let untouched_baseline = baseline.is_some_and(|(f, _)| is(&d, f));
    match ownership {
        Ownership::ShippedDefault if untouched_baseline => Fate::Replace,
        Ownership::ShippedDefault => Fate::KeepEdited,
        // A damaged managed file of the previous release is still the release's.
        _ if matches!(baseline, Some((_, Ownership::Managed))) || untouched_baseline => {
            Fate::Replace
        }
        _ => Fate::Conflict,
    }
}

/// The value of `key` in a settings file, first match, trimmed.
///
/// * A plain key (`default_mod`) is INI-style: the first `key=value` line in any
///   section. Section headers and comment lines never match a key.
/// * A dotted key (`d2rcore.save_format.mode`) is TOML: the enclosing `[table]`
///   plus the line's key must spell it, and a quoted string comes back unquoted.
pub(crate) fn setting_value<'t>(text: &'t str, key: &str) -> Option<&'t str> {
    // Editors such as Notepad may save a UTF-8 BOM, which would hide the first line.
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    if !key.contains('.') {
        return text
            .lines()
            .filter_map(|l| l.split_once('='))
            .find(|(k, _)| k.trim() == key)
            .map(|(_, v)| v.trim());
    }
    // shortcut: no quoted keys, multi-line strings or escapes; PD2R's d2rloader.toml
    // uses none. Swap in a TOML parser if a release needs them.
    let dotted = |s: &str| s.split('.').map(str::trim).collect::<Vec<_>>().join(".");
    let mut table = String::new();
    for line in text.lines().map(str::trim) {
        if let Some(header) = line.strip_prefix('[') {
            table = dotted(header.split(']').next().unwrap_or_default());
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let k = dotted(k);
        let full = if table.is_empty() {
            k
        } else {
            format!("{table}.{k}")
        };
        if full == key {
            let v = v.trim();
            return Some(match v.chars().next() {
                Some(q @ ('"' | '\'')) => v[1..].split(q).next().unwrap_or_default(),
                _ => v.split('#').next().unwrap_or_default().trim(),
            });
        }
    }
    None
}

/// Settings the release needs: required settings and the loader save format.
pub(crate) fn mandatory_settings(m: &ReleaseManifest) -> impl Iterator<Item = &Setting> {
    m.compatibility
        .required_settings
        .iter()
        .chain(&m.saves.loader_save_format)
}

/// Every regular file under `dir` as (`/`-separated relative path, size). Links,
/// junctions and other reparse points are not followed or listed. Only a file
/// `sized` accepts is stat'ed for its size; the others list size 0 (#300).
pub(crate) fn walk(
    dir: &Path,
    sized: &dyn Fn(&str) -> bool,
) -> Result<Vec<(String, u64)>, LauncherError> {
    fn go(
        dir: &Path,
        prefix: &str,
        sized: &dyn Fn(&str) -> bool,
        out: &mut Vec<(String, u64)>,
    ) -> Result<(), LauncherError> {
        for entry in fs::read_dir(dir).map_err(|e| io_error("reading", dir, e))? {
            let entry = entry.map_err(|e| io_error("reading", dir, e))?;
            let Ok(name) = entry.file_name().into_string() else {
                continue; // shortcut: non-Unicode names are left out of reports; they are never touched.
            };
            let rel = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            let path = entry.path();
            let reading = |e| io_error("reading", &path, e);
            // Directory-entry data (no link followed) decides file or directory; a
            // size comes from a real stat, as NTFS can leave the entry's size stale
            // (a hard link written through another name).
            let meta = entry.metadata().map_err(reading)?;
            if real_dir(&meta) {
                go(&path, &rel, sized, out)?;
            } else if meta.is_file() {
                let size = if sized(&rel) {
                    fs::symlink_metadata(&path).map_err(reading)?.len()
                } else {
                    0
                };
                out.push((rel, size));
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    go(dir, "", sized, &mut out)?;
    out.sort();
    Ok(out)
}

/// `base` joined with a `/`-separated relative path.
pub(crate) fn at(base: &Path, rel: &str) -> PathBuf {
    rel.split('/').fold(base.to_path_buf(), |p, c| p.join(c))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::{RelativePath, Sha256Digest};

    /// #300 review: git's racy-time rule. A file modified within the window
    /// before its hash is read but not recorded; once settled, it is.
    #[test]
    fn a_file_modified_just_before_its_hash_is_not_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let paths: Vec<_> = ["a", "b"]
            .map(|n| {
                let p = dir.path().join(n);
                fs::write(&p, n).unwrap();
                (p, n.to_owned())
            })
            .into();
        let no = AtomicBool::new(false);
        let mut files = Files::default();
        files.prefetch(&paths, &no, &mut |_| {});
        for (p, rel) in &paths {
            assert!(matches!(files.on_disk(p, rel).unwrap(), OnDisk::File(_)));
        }
        assert!(files.seen.is_empty(), "{:?}", files.seen);
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(10);
        for (p, _) in &paths {
            fs::File::options()
                .write(true)
                .open(p)
                .unwrap()
                .set_modified(old)
                .unwrap();
        }
        let mut files = Files::default();
        files.prefetch(&paths, &no, &mut |_| {});
        files.on_disk(&paths[0].0, "a").unwrap();
        let mut one = Files::default();
        one.on_disk(&paths[1].0, "b").unwrap();
        assert_eq!(files.seen.len() + one.seen.len(), 2);
    }

    /// #300 review: a file deleted after the shared stat and before its hash is
    /// absent, as before the stat was shared, not an error.
    #[test]
    fn a_file_deleted_between_stat_and_hash_is_absent() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a");
        fs::write(&p, "a").unwrap();
        let mut files = Files::default();
        files.prefetch(
            &[(p.clone(), "a".into())],
            &AtomicBool::new(false),
            &mut |_| {},
        );
        fs::remove_file(&p).unwrap();
        assert_eq!(files.on_disk(&p, "a").unwrap(), OnDisk::Absent);
    }

    fn file(bytes: &[u8]) -> (ExpectedFile, Digest) {
        use sha2::{Digest as _, Sha256};
        let h: [u8; 32] = Sha256::digest(bytes).into();
        let f = ExpectedFile {
            path: RelativePath::new("a.ini").unwrap(),
            size: bytes.len() as u64,
            sha256: Sha256Digest::from_bytes(h).unwrap(),
        };
        (f, (bytes.len() as u64, h))
    }

    #[test]
    fn shipped_default_updates_only_while_it_has_the_previous_published_hash() {
        let (old, old_d) = file(b"old default");
        let (new, _) = file(b"new default");
        let (_, edited) = file(b"edited");
        let base = Some((&old, Ownership::ShippedDefault));
        let sd = Ownership::ShippedDefault;
        assert_eq!(fate(OnDisk::File(old_d), &new, sd, base), Fate::Replace);
        assert_eq!(fate(OnDisk::File(edited), &new, sd, base), Fate::KeepEdited);
        assert_eq!(fate(OnDisk::File(edited), &new, sd, None), Fate::KeepEdited);
        assert_eq!(fate(OnDisk::Absent, &new, sd, base), Fate::Add);
    }

    #[test]
    fn managed_path_holding_an_unknown_file_is_a_conflict() {
        let (old, old_d) = file(b"old");
        let (new, new_d) = file(b"new");
        let (_, other) = file(b"player's own");
        let m = Ownership::Managed;
        assert_eq!(fate(OnDisk::File(new_d), &new, m, None), Fate::Keep);
        assert_eq!(fate(OnDisk::File(other), &new, m, None), Fate::Conflict);
        assert_eq!(
            fate(OnDisk::Other, &new, m, Some((&old, m))),
            Fate::Conflict
        );
        // Damaged managed file of the previous release: replaced.
        assert_eq!(
            fate(OnDisk::File(other), &new, m, Some((&old, m))),
            Fate::Replace
        );
        // An edited former shipped default is the player's, even if now managed.
        let sd = Ownership::ShippedDefault;
        assert_eq!(
            fate(OnDisk::File(other), &new, m, Some((&old, sd))),
            Fate::Conflict
        );
        assert_eq!(
            fate(OnDisk::File(old_d), &new, m, Some((&old, sd))),
            Fate::Replace
        );
    }

    #[test]
    fn setting_value_reads_ini_keys_not_comments_or_sections() {
        let text = "[loader]\n; default_mod=commented\n default_mod = PD2R \nsave_format=pd2r\n";
        assert_eq!(setting_value(text, "default_mod"), Some("PD2R"));
        assert_eq!(setting_value(text, "save_format"), Some("pd2r"));
        assert_eq!(setting_value(text, "loader"), None);
        assert_eq!(setting_value(text, "missing"), None);
    }

    #[test]
    fn setting_value_reads_dotted_keys_as_toml_table_plus_key() {
        let text = "# d2rcore.save_format.mode = \"commented\"\nmode = \"top\"\n\
                    [d2rcore.items]\nmode = \"items\"\n\
                    [ d2rcore . save_format ]\nmode = \"extended\" # the loader's\n\
                    [d2rcore]\nother.deep = 'single'\nbare = 42 # comment\n";
        assert_eq!(
            setting_value(text, "d2rcore.save_format.mode"),
            Some("extended")
        );
        assert_eq!(setting_value(text, "d2rcore.items.mode"), Some("items"));
        assert_eq!(setting_value(text, "d2rcore.other.deep"), Some("single"));
        assert_eq!(setting_value(text, "d2rcore.bare"), Some("42"));
        assert_eq!(setting_value(text, "d2rcore.mode"), None);
        assert_eq!(setting_value(text, "save_format.mode"), None);
        // A plain key keeps the INI rule: first match in any section, value as written.
        assert_eq!(setting_value(text, "mode"), Some("\"top\""));

        let real = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../fixtures/products/pd2r-real-layout-1/payload/d2rloader/config/d2rloader.toml"
        ))
        .unwrap();
        assert_eq!(
            setting_value(&real, "d2rcore.save_format.mode"),
            Some("extended")
        );
    }

    #[test]
    fn setting_value_ignores_a_utf8_bom_on_the_first_line() {
        let toml = "\u{feff}[d2rcore.save_format]\nmode = \"extended\"\n";
        assert_eq!(
            setting_value(toml, "d2rcore.save_format.mode"),
            Some("extended")
        );
        assert_eq!(
            setting_value("\u{feff}default_mod=PD2R\n", "default_mod"),
            Some("PD2R")
        );
    }
}
