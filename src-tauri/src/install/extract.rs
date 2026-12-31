//! Confined extraction with the bundled, pinned 7-Zip console (#6 step 3, #8).
//!
//! There are exactly two fixed invocations, both on the verified archive at
//! [`TransactionPaths::archive`] with its format named explicitly: list
//! (`l -slt`) and extract (`x`) into fresh staging. No caller passes arguments,
//! and nothing here is reachable from the frontend.
//!
//! Every listed entry is checked before anything is written: the path must be a
//! [`RelativePath`] (traversal, absolute, drive, stream, device names, trailing
//! dot/space), no two entries may collide ignoring case, links/reparse points/
//! hard links and anti-items are refused, and the listing must match the
//! [`ExpectedInventory`] under the archive's single top-level `install_root`
//! folder ([`ExpectedInventory::listing_mismatches`]). Extraction strips that
//! folder. After extraction, [`verify_staging`] checks the exact tree against the
//! inventory, so whatever 7-Zip did on disk is checked again.

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use super::download::{hash_file, io_error, verify_file};
use super::paths::{under, TransactionPaths};
use super::preserve::Files;
use crate::catalog::{ArchiveFormat, ReleaseManifest};
use crate::contract::{
    ErrorCode, ExpectedInventory, LauncherError, ListingMismatch, RelativePath, Sha256Digest,
};

/// Pinned 7-Zip Extra console (`x64/7za.exe`), see `docs/third-party.md`.
pub const SEVEN_ZIP_VERSION: &str = "26.04";
const SEVEN_ZIP_SIZE: u64 = 1_335_808;
const SEVEN_ZIP_SHA256: &str = "15d4c788c148e3677e2fc1c4a01f191fb6669eba4f6acf8a465f0f1a6f1e1260";

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

/// The 7-Zip `-t` switch for an archive. Production only knows the manifest's
/// [`ArchiveFormat`]; tests also feed hand-built zip and tar fixtures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    SevenZ,
    #[cfg(test)]
    Zip,
    /// The only fixture format that can express hard links.
    #[cfg(test)]
    Tar,
}

impl Kind {
    fn switch(self) -> &'static str {
        match self {
            Self::SevenZ => "-t7z",
            #[cfg(test)]
            Self::Zip => "-tzip",
            #[cfg(test)]
            Self::Tar => "-ttar",
        }
    }
}

impl From<ArchiveFormat> for Kind {
    fn from(format: ArchiveFormat) -> Self {
        match format {
            ArchiveFormat::SevenZip => Self::SevenZ,
        }
    }
}

fn unsafe_entry(message: impl Into<String>) -> LauncherError {
    LauncherError::new(ErrorCode::UnsafeArchiveEntry, message)
}

fn mismatch(message: impl Into<String>) -> LauncherError {
    LauncherError::new(ErrorCode::InventoryMismatch, message)
}

fn internal(message: impl Into<String>) -> LauncherError {
    LauncherError::new(ErrorCode::Internal, message)
}

/// The bundled 7-Zip. Its size and SHA-256 are checked against the pin when it is
/// located and again before every invocation.
#[derive(Debug)]
pub struct SevenZip {
    exe: PathBuf,
}

impl SevenZip {
    /// `exe` is the bundled `resources/7zip/7za.exe`; refused unless its size and
    /// SHA-256 match the pin.
    pub fn bundled(exe: &Path) -> Result<Self, LauncherError> {
        let seven_zip = Self {
            exe: exe.to_owned(),
        };
        seven_zip.check_pin()?;
        Ok(seven_zip)
    }

    fn check_pin(&self) -> Result<(), LauncherError> {
        let pin: Sha256Digest = SEVEN_ZIP_SHA256.parse().expect("pinned digest is hex");
        if verify_file(&self.exe, SEVEN_ZIP_SIZE, &pin, &AtomicBool::new(false))? {
            Ok(())
        } else {
            Err(internal(format!(
                "bundled 7-Zip at {} does not match the pinned {SEVEN_ZIP_VERSION}",
                self.exe.display()
            )))
        }
    }

    /// The only way a 7-Zip process is built; re-checks the pin first.
    fn command(&self, op: &str, kind: Kind) -> Result<Command, LauncherError> {
        // shortcut: a same-user process could swap the file between this check and the
        // spawn; out of scope for a normal-user launcher, revisit if 7-Zip moves to a
        // writable location.
        self.check_pin()?;
        let mut cmd = Command::new(&self.exe);
        cmd.args([op, kind.switch(), "-sccUTF-8", "-y"])
            .stdin(Stdio::null());
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut cmd, CREATE_NO_WINDOW);
        Ok(cmd)
    }

    fn list(&self, archive: &Path, kind: Kind) -> Result<Vec<Listed>, LauncherError> {
        let out = self
            .command("l", kind)?
            .args(["-slt", "--"])
            .arg(archive)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .map_err(|e| internal(format!("running 7-Zip: {e}")))?;
        if !out.status.success() {
            return Err(internal(format!(
                "7-Zip could not list the archive ({}): {}",
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        let text =
            String::from_utf8(out.stdout).map_err(|_| internal("7-Zip listing is not UTF-8"))?;
        parse_listing(&text)
    }

    /// `progress` gets the percent 7-Zip reports, about every 50 ms.
    fn extract_all(
        &self,
        archive: &Path,
        kind: Kind,
        out: &Path,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(u64),
    ) -> Result<(), LauncherError> {
        let mut out_switch = OsString::from("-o");
        out_switch.push(out);
        // shortcut: only the exit code is reported; capture stderr on a reader
        // thread if diagnostics need 7-Zip's message.
        let mut child = self
            .command("x", kind)?
            .args(["-bso0", "-bsp1"])
            .arg(out_switch)
            .arg("--")
            .arg(archive)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| internal(format!("running 7-Zip: {e}")))?;
        let percent = Arc::new(AtomicU64::new(0));
        if let Some(out) = child.stdout.take() {
            let percent = Arc::clone(&percent);
            // Ends at 7-Zip's exit; also drains the pipe so 7-Zip never blocks on it.
            std::thread::spawn(move || read_percent(out, &percent));
        }
        loop {
            progress(percent.load(Ordering::Relaxed));
            if cancel.load(Ordering::Relaxed) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(LauncherError::new(
                    ErrorCode::Cancelled,
                    "cancelled by the user",
                ));
            }
            match child.try_wait() {
                Ok(Some(status)) if status.success() => {
                    // 7-Zip may exit before printing 100%.
                    progress(100);
                    return Ok(());
                }
                Ok(Some(status)) => {
                    return Err(internal(format!("7-Zip extraction failed ({status})")))
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(50)),
                Err(e) => return Err(internal(format!("waiting for 7-Zip: {e}"))),
            }
        }
    }
}

/// Keeps `percent` at the last `NN%` of 7-Zip's `-bsp1` output, whose updates
/// are separated by carriage returns or backspaces.
fn read_percent(mut out: impl Read, percent: &AtomicU64) {
    let (mut buf, mut line) = ([0u8; 4096], Vec::new());
    while let Ok(n @ 1..) = out.read(&mut buf) {
        for &b in &buf[..n] {
            if matches!(b, 8 | 10 | 13) {
                if let Some(p) = parse_percent(&line) {
                    percent.store(p, Ordering::Relaxed);
                }
                line.clear();
            } else {
                line.push(b);
            }
        }
    }
}

/// `  42% 12 - path` -> 42.
fn parse_percent(line: &[u8]) -> Option<u64> {
    // Only the bytes before `%`: the file name after it may not be UTF-8.
    let n = &line[..line.iter().position(|&b| b == b'%')?];
    let n = std::str::from_utf8(n).ok()?.trim_start();
    n.parse().ok().filter(|p| *p <= 100)
}

/// One `-slt` block: property name to raw value.
type Listed = HashMap<String, String>;

fn prop<'a>(entry: &'a Listed, key: &str) -> &'a str {
    entry.get(key).map_or("", String::as_str)
}

fn parse_listing(text: &str) -> Result<Vec<Listed>, LauncherError> {
    let text = text.replace("\r\n", "\n");
    // Archive-level properties come first; entries follow the dashed line.
    let Some((_, body)) = text.split_once("\n----------\n") else {
        return Ok(Vec::new());
    };
    let mut entries = Vec::new();
    let mut current = Listed::new();
    for line in body.lines() {
        if line.is_empty() {
            if !current.is_empty() {
                entries.push(std::mem::take(&mut current));
            }
            continue;
        }
        let (key, value) = line
            .split_once(" = ")
            .ok_or_else(|| unsafe_entry(format!("unreadable listing line {line:?}")))?;
        if current.is_empty() && key != "Path" {
            return Err(unsafe_entry(format!("listing entry starts with {key:?}")));
        }
        // A repeated property means a name smuggled listing lines in.
        if current.insert(key.to_owned(), value.to_owned()).is_some() {
            return Err(unsafe_entry(format!("listing repeats {key:?}")));
        }
    }
    if !current.is_empty() {
        entries.push(current);
    }
    Ok(entries)
}

/// A POSIX mode string such as `-rw-r--r--` or `lrwxrwxrwx`.
fn is_posix_mode(s: &str) -> bool {
    s.len() == 10 && s.chars().skip(1).all(|c| "rwxsStT-".contains(c))
}

/// Every directory a valid tree may contain: ancestors of every leaf, plus the
/// required empty dirs.
fn allowed_dirs(inventory: &ExpectedInventory) -> HashSet<&str> {
    let leaves = inventory.files().iter().map(|f| &f.path);
    let mut dirs: HashSet<&str> = inventory
        .empty_dirs()
        .iter()
        .map(RelativePath::as_str)
        .collect();
    for leaf in leaves.chain(inventory.empty_dirs()) {
        let s = leaf.as_str();
        dirs.extend(s.match_indices('/').map(|(i, _)| &s[..i]));
    }
    dirs
}

/// Per-entry safety checks, then [`ExpectedInventory::listing_mismatches`] with the
/// archive's single top-level folder `top`.
fn validate(
    entries: &[Listed],
    inventory: &ExpectedInventory,
    top: &str,
) -> Result<(), LauncherError> {
    let mut listing = Vec::new();
    let mut entry_keys = HashSet::new();
    // Case-folded path (entry or ancestor) -> first spelling seen.
    let mut spellings: HashMap<String, String> = HashMap::new();
    for entry in entries {
        let raw = prop(entry, "Path");
        let bad = |why: &str| unsafe_entry(format!("archive entry {raw:?}: {why}"));
        if prop(entry, "Anti") == "+" {
            return Err(bad("anti-item"));
        }
        if ["Symbolic Link", "Hard Link", "Link"]
            .iter()
            .any(|k| !prop(entry, k).is_empty())
        {
            return Err(bad("link entry"));
        }
        // `Attributes` is `<Windows letters>[ <POSIX mode or hex>]`; L is a reparse point.
        let attrs = prop(entry, "Attributes");
        let (letters, posix) = attrs.split_once(' ').unwrap_or((attrs, ""));
        if letters.contains('L') {
            return Err(bad("reparse point"));
        }
        if [posix, prop(entry, "Mode")]
            .iter()
            .any(|m| is_posix_mode(m) && !m.starts_with(['-', 'd']))
        {
            return Err(bad("link or special file"));
        }
        let path = RelativePath::new(raw.replace('\\', "/"))
            .map_err(|e| bad(&format!("unsafe path ({e})")))?;
        let s = path.as_str();
        if !entry_keys.insert(s.to_uppercase()) {
            return Err(bad("duplicate entry, possibly differing only in case"));
        }
        let prefixes = s.match_indices('/').map(|(i, _)| &s[..i]).chain([s]);
        for prefix in prefixes {
            let first = spellings
                .entry(prefix.to_uppercase())
                .or_insert_with(|| prefix.to_owned());
            if first != prefix {
                return Err(bad(&format!("differs only in case from {first:?}")));
            }
        }
        let is_dir =
            prop(entry, "Folder") == "+" || letters.contains('D') || posix.starts_with('d');
        let size =
            if is_dir {
                None
            } else {
                let size = prop(entry, "Size");
                Some(size.parse::<u64>().map_err(|_| {
                    mismatch(format!("archive entry {raw:?} declares size {size:?}"))
                })?)
            };
        listing.push((path, size));
    }
    let listing: Vec<(&str, Option<u64>)> = listing.iter().map(|(p, s)| (p.as_str(), *s)).collect();
    let mismatches = inventory.listing_mismatches(top, &listing);
    // An entry with no place in the inventory is unsafe; anything else is a mismatch.
    let unlisted = mismatches
        .iter()
        .find(|m| matches!(m, ListingMismatch::Unlisted { .. }));
    match (unlisted, mismatches.first()) {
        (Some(m), _) => Err(unsafe_entry(format!("archive entry {m}"))),
        (None, Some(m)) => Err(mismatch(format!("archive entry {m}"))),
        (None, None) => Ok(()),
    }
}

/// Validates every entry of the verified archive, then extracts it with the pinned
/// 7-Zip into fresh staging [`TransactionPaths::staging`] (a sibling of the
/// product root, so on its filesystem). The live root is never touched. Call
/// [`verify_staging`] next.
///
/// # Staging left behind (for the transaction, #36)
///
/// * Rejected entries or a failed list: staging is never created.
/// * 7-Zip failure or cancel: `extract` removes staging itself, best effort. If that
///   removal fails (a file held open by a scanner, say) staging stays.
/// * Success, or [`verify_staging`] failing afterwards: staging stays; it is the
///   transaction's to remove (rollback or [`crate::contract::Boundary::CleanedUp`]).
/// * A crash at any point: staging may exist, partly written.
///
/// `extract` never reuses or merges into an existing staging directory: it fails
/// with [`ErrorCode::Internal`] instead. So before extracting, the transaction must
/// remove any staging its journal planned (staging only ever holds archive output,
/// never player or unknown files, so deleting it whole is safe), and must not delete
/// a staging path its journal does not own.
///
/// The archive holds one top-level folder, the `install_root` folder
/// ([`ReleaseManifest::mod_folder`], e.g. `PD2Resurrected/`), and `manifest.inventory`
/// is relative to it. Anything else at the top level is refused. Staging ends up
/// holding that folder's contents, so it mirrors the product root.
///
/// Errors: [`ErrorCode::UnsafeArchiveEntry`] (an unsafe entry, or one the inventory
/// has no place for; nothing written), [`ErrorCode::InventoryMismatch`] (a declared
/// size differs or an inventory entry is missing; nothing written),
/// [`ErrorCode::Cancelled`], [`ErrorCode::Internal`] (7-Zip failure, pin mismatch,
/// staging already exists).
///
/// `progress(done, total)` reports the archive's bytes 7-Zip has unpacked.
pub fn extract(
    seven_zip: &SevenZip,
    manifest: &ReleaseManifest,
    paths: &TransactionPaths,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<(), LauncherError> {
    let archive = manifest
        .archive
        .as_ref()
        .ok_or_else(|| internal("the release has no complete archive"))?;
    extract_kind(
        seven_zip,
        archive.format.into(),
        &manifest.inventory,
        manifest.mod_folder(),
        paths,
        cancel,
        &mut |pct| progress(archive.size * pct / 100, archive.size),
    )
}

/// Schema 4: stages packs `packs` of `manifest`, each already verified in
/// [`TransactionPaths::pack`], into fresh staging, one at a time. Each pack's listing
/// passes the same entry checks as [`extract`] against exactly its members (no
/// empty dirs), is extracted into `unpack/` under [`TransactionPaths::packs`] and
/// merged into staging. Then every required empty dir is created, and, when
/// `local_root` is given (clean install, where staging becomes the whole live
/// root), every inventory file still missing from staging is copied from there:
/// the planner only leaves out packs whose files it found there with the release's
/// bytes, and [`verify_staging`] checks every staged file afterwards.
///
/// Staging left behind, errors and `progress` (over the packs' bytes together)
/// are as for [`extract`].
///
/// `source`: a release of another product whose pack `i` is the same asset as
/// `manifest`'s (Alpha League's packs are Standard's). That pack is checked against
/// `source`'s listing and its `<source folder>.mpq` lands as `<mod folder>.mpq`;
/// files whose bytes differ between the two (the `modinfo.json` files) then fail
/// [`verify_staging`] unless the caller replaces them.
#[allow(clippy::too_many_arguments)]
pub fn extract_packs(
    seven_zip: &SevenZip,
    manifest: &ReleaseManifest,
    packs: &[usize],
    paths: &TransactionPaths,
    local_root: Option<&Path>,
    source: Option<&ReleaseManifest>,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<(), LauncherError> {
    let top = manifest.mod_folder();
    let staging = paths.staging();
    let unpack = paths.packs().join("unpack");
    let mut listed = Vec::with_capacity(packs.len());
    // Every listing first, so a bad pack is refused before anything is written.
    for &i in packs {
        let pack = manifest
            .packs
            .get(i)
            .ok_or_else(|| internal(format!("the release has no pack {i}")))?;
        let archive = paths.pack(&pack.archive);
        let kind: Kind = pack.archive.format.into();
        let (listing, from) = match source.and_then(|s| s.packs.get(i).map(|p| (s, p))) {
            Some((s, p)) if p.archive.sha256 == pack.archive.sha256 => {
                (&p.inventory, s.mod_folder())
            }
            _ => (&pack.inventory, top),
        };
        validate(&seven_zip.list(&archive, kind)?, listing, from)?;
        listed.push((archive, kind, pack.archive.size, from));
    }
    // Clean install copies what no fetched pack holds from the live root; those
    // bytes count toward unpacking too.
    let fetched: std::collections::HashSet<_> = (packs.iter())
        .flat_map(|&i| manifest.packs[i].inventory.files())
        .map(|f| &f.path)
        .collect();
    let local: u64 = match local_root {
        Some(_) => (manifest.inventory.files().iter())
            .filter(|f| !fetched.contains(&f.path))
            .map(|f| f.size)
            .sum(),
        None => 0,
    };
    let total = listed.iter().map(|l| l.2).sum::<u64>() + local;
    let mpq = |folder: &str| format!("{folder}.mpq");
    let mut done = 0;
    fs::create_dir(staging).map_err(|e| io_error("creating staging", staging, e))?;
    let result = (|| {
        for (archive, kind, size, from) in &listed {
            if fs::symlink_metadata(&unpack).is_ok() {
                fs::remove_dir_all(&unpack).map_err(|e| io_error("removing", &unpack, e))?;
            }
            fs::create_dir(&unpack).map_err(|e| io_error("creating", &unpack, e))?;
            let mut unpacked = |pct| progress(done + size * pct / 100, total);
            seven_zip.extract_all(archive, *kind, &unpack, cancel, &mut unpacked)?;
            done += size;
            let tree = unpack.join(from);
            if *from != top && fs::symlink_metadata(tree.join(mpq(from))).is_ok() {
                fs::rename(tree.join(mpq(from)), tree.join(mpq(top)))
                    .map_err(|e| io_error("renaming", &tree, e))?;
            }
            merge(&tree, staging)?;
            fs::remove_dir_all(&unpack).map_err(|e| io_error("removing", &unpack, e))?;
        }
        for d in manifest.inventory.empty_dirs() {
            let p = under(staging, d);
            fs::create_dir_all(&p).map_err(|e| io_error("creating", &p, e))?;
        }
        let Some(live) = local_root else {
            return Ok(());
        };
        for f in manifest.inventory.files() {
            let to = under(staging, &f.path);
            if fs::symlink_metadata(&to).is_ok() {
                continue;
            }
            if cancel.load(Ordering::Relaxed) {
                return Err(LauncherError::new(
                    ErrorCode::Cancelled,
                    "cancelled by the user",
                ));
            }
            let from = under(live, &f.path);
            if let Some(parent) = to.parent() {
                fs::create_dir_all(parent).map_err(|e| io_error("creating", parent, e))?;
            }
            fs::copy(&from, &to).map_err(|e| io_error("copying", &from, e))?;
            done = (done + f.size).min(total);
            progress(done, total);
        }
        progress(total, total);
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(staging);
        let _ = fs::remove_dir_all(&unpack);
    }
    result
}

/// Moves the tree under `from` into `to`, merging directories that already exist
/// (packs share ancestors). Pack members are disjoint, so no file is replaced.
fn merge(from: &Path, to: &Path) -> Result<(), LauncherError> {
    for entry in fs::read_dir(from).map_err(|e| io_error("reading", from, e))? {
        let entry = entry.map_err(|e| io_error("reading", from, e))?;
        let (src, dst) = (entry.path(), to.join(entry.file_name()));
        let meta = fs::symlink_metadata(&src).map_err(|e| io_error("reading", &src, e))?;
        let into_dir = fs::symlink_metadata(&dst).is_ok_and(|m| m.is_dir() && !is_link(&m));
        if meta.is_dir() && !is_link(&meta) && into_dir {
            merge(&src, &dst)?;
        } else {
            fs::rename(&src, &dst).map_err(|e| io_error("moving into staging", &dst, e))?;
        }
    }
    Ok(())
}

fn extract_kind(
    seven_zip: &SevenZip,
    kind: Kind,
    inventory: &ExpectedInventory,
    top: &str,
    paths: &TransactionPaths,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64),
) -> Result<(), LauncherError> {
    let archive = paths.archive();
    validate(&seven_zip.list(archive, kind)?, inventory, top)?;
    let staging = paths.staging();
    // create_dir, not create_dir_all: never extract into an existing directory.
    fs::create_dir(staging).map_err(|e| io_error("creating staging", staging, e))?;
    let result = seven_zip
        .extract_all(archive, kind, staging, cancel, progress)
        .and_then(|()| strip_top(staging, top));
    if result.is_err() {
        // std's remove_dir_all does not follow links or junctions.
        let _ = fs::remove_dir_all(staging);
    }
    result
}

/// Moves the contents of `staging/<top>` up into staging and removes the folder.
fn strip_top(staging: &Path, top: &str) -> Result<(), LauncherError> {
    let folder = staging.join(top);
    let names = fs::read_dir(&folder)
        .and_then(|d| {
            d.map(|e| e.map(|e| e.file_name()))
                .collect::<Result<Vec<_>, _>>()
        })
        .map_err(|e| io_error("reading", &folder, e))?;
    // A child spelled like `top` (as Windows compares) would land on its own parent,
    // so first rename the folder to a name no child has.
    let fold = |n: &OsStr| n.to_string_lossy().to_uppercase();
    let mut aside = OsString::from(top);
    while names.iter().any(|n| fold(n) == fold(&aside)) {
        aside.push("_");
    }
    let from = staging.join(&aside);
    if from != folder {
        fs::rename(&folder, &from).map_err(|e| io_error("renaming", &folder, e))?;
    }
    for name in names {
        let to = staging.join(&name);
        fs::rename(from.join(&name), &to).map_err(|e| io_error("moving into staging", &to, e))?;
    }
    fs::remove_dir(&from).map_err(|e| io_error("removing", &from, e))
}

fn is_link(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

fn walk(
    dir: &Path,
    prefix: &str,
    files: &mut HashSet<String>,
    dirs: &mut HashSet<String>,
) -> Result<(), LauncherError> {
    for entry in fs::read_dir(dir).map_err(|e| io_error("reading", dir, e))? {
        let entry = entry.map_err(|e| io_error("reading", dir, e))?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|n| mismatch(format!("non-Unicode name {n:?} in staging")))?;
        let rel = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        let path = entry.path();
        let meta = fs::symlink_metadata(&path).map_err(|e| io_error("reading", &path, e))?;
        if is_link(&meta) {
            return Err(unsafe_entry(format!("{rel} is a link or reparse point")));
        } else if meta.is_dir() {
            walk(&path, &rel, files, dirs)?;
            dirs.insert(rel);
        } else if meta.is_file() {
            files.insert(rel);
        } else {
            return Err(unsafe_entry(format!("{rel} is not a regular file")));
        }
    }
    Ok(())
}

/// Checks that staging holds exactly `inventory`: every file present with its size
/// and SHA-256 and spelled exactly as listed, every required empty dir present, no
/// extra file or directory, and no link or reparse point anywhere.
///
/// `progress(done, total)` reports files hashed.
///
/// Errors: [`ErrorCode::InventoryMismatch`], [`ErrorCode::UnsafeArchiveEntry`]
/// (a link), [`ErrorCode::Cancelled`].
pub fn verify_staging(
    paths: &TransactionPaths,
    inventory: &ExpectedInventory,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<(), LauncherError> {
    let staging = paths.staging();
    let (mut files, mut dirs) = (HashSet::new(), HashSet::new());
    walk(staging, "", &mut files, &mut dirs)?;
    // Hashed in parallel first; a file that failed is hashed again below, so it
    // reports its own error (#300).
    let mut hashed = Files::default();
    let listed: Vec<_> = (inventory.files().iter())
        .map(|f| (under(staging, &f.path), f.path.to_string()))
        .collect();
    let total = listed.len() as u64;
    hashed.prefetch(&listed, cancel, &mut |done| progress(done, total));
    for (expected, (path, _)) in inventory.files().iter().zip(&listed) {
        let rel = expected.path.as_str();
        if !files.remove(rel) {
            return Err(mismatch(format!("{rel} is missing from staging")));
        }
        let (size, digest) = match hashed.cached(path, rel) {
            Some(d) => d,
            None => hash_file(path, cancel)?,
        };

        if size != expected.size || &digest != expected.sha256.as_bytes() {
            return Err(mismatch(format!(
                "{rel} differs from the release inventory"
            )));
        }
    }
    progress(total, total);
    if let Some(extra) = files.iter().min() {
        return Err(mismatch(format!("unexpected file {extra} in staging")));
    }
    if let Some(missing) = inventory
        .empty_dirs()
        .iter()
        .find(|d| !dirs.contains(d.as_str()))
    {
        return Err(mismatch(format!("required directory {missing} is missing")));
    }
    let allowed = allowed_dirs(inventory);
    if let Some(extra) = dirs.iter().filter(|d| !allowed.contains(d.as_str())).min() {
        return Err(mismatch(format!("unexpected directory {extra} in staging")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::ExpectedFile;
    use crate::install::download::tests::{disposable_root, sha256};

    fn bundled() -> SevenZip {
        let exe = Path::new(env!("CARGO_MANIFEST_DIR")).join("resources/7zip/7za.exe");
        SevenZip::bundled(&exe).expect("pinned 7-Zip is bundled")
    }

    fn inventory(files: &[(&str, &[u8])], empty_dirs: &[&str]) -> ExpectedInventory {
        ExpectedInventory::new(
            files
                .iter()
                .map(|(p, b)| ExpectedFile {
                    path: RelativePath::new(*p).unwrap(),
                    size: b.len() as u64,
                    sha256: sha256(b),
                })
                .collect(),
            empty_dirs
                .iter()
                .map(|d| RelativePath::new(*d).unwrap())
                .collect(),
        )
        .unwrap()
    }

    // ---- fixture archive writers (stored zip, ustar) ----

    /// The archive's top-level folder in these tests; [`file`] and [`dir`] put
    /// entries under it, [`raw`] does not.
    const TOP: &str = "mod";

    struct ZipEntry<'a> {
        name: String,
        data: &'a [u8],
        made_by: u16,
        attr: u32,
    }

    fn raw<'a>(name: &str, data: &'a [u8]) -> ZipEntry<'a> {
        ZipEntry {
            name: name.to_owned(),
            data,
            made_by: 20,
            attr: 0,
        }
    }

    fn file<'a>(name: &str, data: &'a [u8]) -> ZipEntry<'a> {
        raw(&format!("{TOP}/{name}"), data)
    }

    fn dir(name: &str) -> ZipEntry<'static> {
        ZipEntry {
            attr: 0x10,
            ..file(name, b"")
        }
    }

    fn crc32(data: &[u8]) -> u32 {
        let mut c = !0u32;
        for &b in data {
            c ^= u32::from(b);
            for _ in 0..8 {
                c = if c & 1 != 0 {
                    (c >> 1) ^ 0xEDB8_8320
                } else {
                    c >> 1
                };
            }
        }
        !c
    }

    fn zip(entries: &[ZipEntry]) -> Vec<u8> {
        let (mut out, mut central) = (Vec::new(), Vec::new());
        for e in entries {
            let offset = out.len() as u32;
            let (crc, size, name) = (crc32(e.data), e.data.len() as u32, e.name.as_bytes());
            // version 20, UTF-8 names, stored, 1980-01-01 00:00.
            let common = |v: &mut Vec<u8>| {
                for x in [20u16, 0x0800, 0, 0, 0x21] {
                    v.extend(x.to_le_bytes());
                }
                for x in [crc, size, size] {
                    v.extend(x.to_le_bytes());
                }
                v.extend((name.len() as u16).to_le_bytes());
                v.extend(0u16.to_le_bytes());
            };
            out.extend(0x0403_4b50u32.to_le_bytes());
            common(&mut out);
            out.extend(name);
            out.extend(e.data);
            central.extend(0x0201_4b50u32.to_le_bytes());
            central.extend(e.made_by.to_le_bytes());
            common(&mut central);
            for x in [0u16, 0, 0] {
                central.extend(x.to_le_bytes());
            }
            central.extend(e.attr.to_le_bytes());
            central.extend(offset.to_le_bytes());
            central.extend(name);
        }
        let (cd_offset, cd_size, n) =
            (out.len() as u32, central.len() as u32, entries.len() as u16);
        out.extend(central);
        out.extend(0x0605_4b50u32.to_le_bytes());
        for x in [0u16, 0, n, n] {
            out.extend(x.to_le_bytes());
        }
        out.extend(cd_size.to_le_bytes());
        out.extend(cd_offset.to_le_bytes());
        out.extend(0u16.to_le_bytes());
        out
    }

    fn tar(entries: &[(&str, u8, &str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        for (name, kind, link, data) in entries {
            let mut h = [0u8; 512];
            let mut put = |at: usize, s: &[u8]| h[at..at + s.len()].copy_from_slice(s);
            put(0, format!("{TOP}/{name}").as_bytes());
            put(100, b"0000644\0");
            put(108, b"0000000\0");
            put(116, b"0000000\0");
            put(124, format!("{:011o}\0", data.len()).as_bytes());
            put(136, b"00000000000\0");
            put(148, b"        ");
            put(156, &[*kind]);
            put(157, link.as_bytes());
            put(257, b"ustar\0");
            put(263, b"00");
            let sum: u32 = h.iter().map(|&b| u32::from(b)).sum();
            h[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
            out.extend(h);
            out.extend(*data);
            out.resize(out.len().div_ceil(512) * 512, 0);
        }
        out.resize(out.len() + 1024, 0);
        out
    }

    fn run(
        archive: &[u8],
        kind: Kind,
        inv: &ExpectedInventory,
    ) -> (
        tempfile::TempDir,
        TransactionPaths,
        Result<(), LauncherError>,
    ) {
        let (dir, _guard, paths) = disposable_root();
        fs::write(paths.archive(), archive).unwrap();
        let result = extract_kind(
            &bundled(),
            kind,
            inv,
            TOP,
            &paths,
            &AtomicBool::new(false),
            &mut |_| {},
        );
        (dir, paths, result)
    }

    #[test]
    fn release_archive_extracts_into_staging_matching_inventory() {
        let inv = inventory(
            &[
                ("Data/global/excel/a.txt", b"alpha"),
                ("ünï/файл.txt", b"beta"),
                ("top.dll", b""),
            ],
            &["Saves"],
        );
        let archive = zip(&[
            dir(""),
            dir("Data/"),
            dir("Data/global/"),
            file("Data/global/excel/a.txt", b"alpha"),
            file("ünï/файл.txt", b"beta"),
            file("top.dll", b""),
            dir("Saves/"),
        ]);
        let (dir, paths, result) = run(&archive, Kind::Zip, &inv);
        result.unwrap();
        verify_staging(&paths, &inv, &AtomicBool::new(false), &mut |_, _| {}).unwrap();
        let live: Vec<_> = fs::read_dir(dir.path().join("Product")).unwrap().collect();
        assert_eq!(live.len(), 1, "live product root holds only the sentinel");
    }

    #[test]
    fn release_archive_in_7z_format_extracts_without_its_top_folder() {
        let src = tempfile::tempdir().unwrap();
        fs::create_dir_all(src.path().join("mod/data")).unwrap();
        fs::write(src.path().join("mod/data/x.txt"), b"seven").unwrap();
        let (dir, _guard, paths) = disposable_root();
        let status = Command::new(&bundled().exe)
            .current_dir(src.path())
            .args(["a", "-t7z", "-bso0", "-bsp0"])
            .arg(paths.archive())
            .arg("mod")
            .status()
            .unwrap();
        assert!(status.success());
        let inv = inventory(&[("data/x.txt", b"seven")], &[]);
        let cancel = AtomicBool::new(false);
        extract_kind(
            &bundled(),
            Kind::SevenZ,
            &inv,
            TOP,
            &paths,
            &cancel,
            &mut |_| {},
        )
        .unwrap();
        verify_staging(&paths, &inv, &cancel, &mut |_, _| {}).unwrap();
        assert_eq!(
            fs::read(paths.staging().join("data/x.txt")).unwrap(),
            b"seven"
        );
        drop(dir);
    }

    #[test]
    fn a_child_spelled_like_the_top_folder_survives_the_strip() {
        let inv = inventory(&[("MOD/x.txt", b"x"), ("y.txt", b"y")], &[]);
        let archive = zip(&[file("MOD/x.txt", b"x"), file("y.txt", b"y")]);
        let (_dir, paths, result) = run(&archive, Kind::Zip, &inv);
        result.unwrap();
        verify_staging(&paths, &inv, &AtomicBool::new(false), &mut |_, _| {}).unwrap();
    }

    #[test]
    fn malicious_release_archive_entries_are_rejected_before_extraction() {
        let symlink = ZipEntry {
            data: b"../../evil",
            made_by: 3 << 8 | 20,
            attr: 0o120_777 << 16,
            ..file("link.txt", b"")
        };
        let reparse = ZipEntry {
            attr: 0x400,
            ..file("link.txt", b"x")
        };
        let cases: Vec<(&str, Vec<ZipEntry>, &str)> = vec![
            ("traversal", vec![file("../up.txt", b"x")], "DotComponent"),
            (
                "nested traversal",
                vec![file("ok/../../up.txt", b"x")],
                "DotComponent",
            ),
            (
                "backslash traversal",
                vec![file("..\\up.txt", b"x")],
                "DotComponent",
            ),
            (
                "top traversal",
                vec![raw("../up.txt", b"x")],
                "DotComponent",
            ),
            ("absolute", vec![raw("/abs.txt", b"x")], "Absolute"),
            ("drive absolute", vec![raw("C:/drive.txt", b"x")], "Colon"),
            ("drive relative", vec![raw("C:rel.txt", b"x")], "Colon"),
            (
                "alternate data stream",
                vec![file("ok.txt:stream", b"x")],
                "Colon",
            ),
            (
                "reserved device name",
                vec![file("CON.txt", b"x")],
                "ReservedName",
            ),
            (
                "reserved device dir",
                vec![file("aux/a.txt", b"x")],
                "ReservedName",
            ),
            (
                "trailing dot",
                vec![file("dot.", b"x")],
                "TrailingDotOrSpace",
            ),
            (
                "trailing space",
                vec![file("space ", b"x")],
                "TrailingDotOrSpace",
            ),
            (
                "case-conflicting duplicate",
                vec![file("OK.TXT", b"x")],
                "duplicate",
            ),
            ("exact duplicate", vec![file("ok.txt", b"x")], "duplicate"),
            (
                "case-conflicting parent",
                vec![file("Data/a.txt", b"x"), file("data/b.txt", b"x")],
                "differs only in case",
            ),
            ("symlink", vec![symlink], "link or special"),
            ("reparse point", vec![reparse], "reparse point"),
            (
                "case-conflicting top folder",
                vec![raw("MOD/Data/a.txt", b"x")],
                "differs only in case",
            ),
            (
                "not in the file list",
                vec![file("extra.txt", b"x")],
                "mod/extra.txt is not in the manifest",
            ),
            (
                "directory not in the file list",
                vec![dir("stray/")],
                "directory mod/stray is not in the manifest",
            ),
            (
                "file beside the top folder",
                vec![raw("ok.txt", b"x")],
                "entry ok.txt is not in the manifest",
            ),
            (
                "second top folder",
                vec![raw("other/ok.txt", b"x")],
                "other/ok.txt is not in the manifest",
            ),
        ];
        let inv = inventory(
            &[("ok.txt", b"x"), ("Data/a.txt", b"x"), ("link.txt", b"x")],
            &[],
        );
        for (class, extra, why) in cases {
            let mut entries = vec![file("ok.txt", b"x")];
            entries.extend(extra);
            let (_dir, paths, result) = run(&zip(&entries), Kind::Zip, &inv);
            let err = result.expect_err(class);
            assert_eq!(err.code, ErrorCode::UnsafeArchiveEntry, "{class}: {err}");
            assert!(err.message.contains(why), "{class}: {err}");
            assert!(!paths.staging().exists(), "{class}: nothing written");
        }
    }

    #[test]
    fn release_archive_hard_and_symbolic_links_are_rejected() {
        let inv = inventory(&[("f.txt", b"x"), ("l.txt", b"")], &[]);
        for kind in [b'1', b'2'] {
            let archive = tar(&[("f.txt", b'0', "", b"x"), ("l.txt", kind, "f.txt", b"")]);
            let (_dir, paths, result) = run(&archive, Kind::Tar, &inv);
            let err = result.unwrap_err();
            assert_eq!(err.code, ErrorCode::UnsafeArchiveEntry, "{err}");
            assert!(err.message.contains("link entry"), "{err}");
            assert!(!paths.staging().exists());
        }
    }

    #[test]
    fn release_archive_entry_with_wrong_declared_size_is_rejected() {
        let inv = inventory(&[("ok.txt", b"x")], &[]);
        let (_dir, paths, result) = run(&zip(&[file("ok.txt", b"xx")]), Kind::Zip, &inv);
        assert_eq!(result.unwrap_err().code, ErrorCode::InventoryMismatch);
        assert!(!paths.staging().exists());
    }

    #[test]
    fn release_archive_missing_an_inventory_entry_is_rejected_before_extraction() {
        let inv = inventory(&[("a.txt", b"a"), ("b.txt", b"b")], &["empty"]);
        for (entries, why) in [
            (
                vec![file("a.txt", b"a"), dir("empty/")],
                "mod/b.txt is missing",
            ),
            (
                vec![file("a.txt", b"a"), file("b.txt", b"b")],
                "mod/empty/ is missing",
            ),
            // The pre-#67 layout: the tree at the archive root, no top folder.
            (
                vec![raw("a.txt", b"a"), raw("b.txt", b"b")],
                "not in the manifest",
            ),
        ] {
            let (_dir, paths, result) = run(&zip(&entries), Kind::Zip, &inv);
            let err = result.unwrap_err();
            assert!(err.message.contains(why), "{err}");
            assert!(!paths.staging().exists());
        }
    }

    #[test]
    fn missing_file_after_extraction_fails_inventory_verification() {
        let inv = inventory(&[("a.txt", b"a"), ("b.txt", b"b")], &["empty"]);
        let archive = zip(&[file("a.txt", b"a"), file("b.txt", b"b"), dir("empty/")]);
        let (_dir, paths, result) = run(&archive, Kind::Zip, &inv);
        result.unwrap();
        fs::remove_file(paths.staging().join("b.txt")).unwrap();
        let err =
            verify_staging(&paths, &inv, &AtomicBool::new(false), &mut |_, _| {}).unwrap_err();
        assert_eq!(err.code, ErrorCode::InventoryMismatch);
        assert!(err.message.contains("b.txt is missing"), "{err}");

        fs::write(paths.staging().join("b.txt"), b"b").unwrap();
        fs::remove_dir(paths.staging().join("empty")).unwrap();
        let err =
            verify_staging(&paths, &inv, &AtomicBool::new(false), &mut |_, _| {}).unwrap_err();
        assert!(err.message.contains("required directory empty"), "{err}");
    }

    #[test]
    fn extra_or_differing_files_after_extraction_fail_inventory_verification() {
        let inv = inventory(&[("a.txt", b"a")], &[]);
        let (_dir, paths, result) = run(&zip(&[file("a.txt", b"a")]), Kind::Zip, &inv);
        result.unwrap();
        let ok = || verify_staging(&paths, &inv, &AtomicBool::new(false), &mut |_, _| {});
        ok().unwrap();

        fs::write(paths.staging().join("extra.txt"), b"?").unwrap();
        assert!(ok()
            .unwrap_err()
            .message
            .contains("unexpected file extra.txt"));
        fs::remove_file(paths.staging().join("extra.txt")).unwrap();

        fs::create_dir(paths.staging().join("stray")).unwrap();
        assert!(ok()
            .unwrap_err()
            .message
            .contains("unexpected directory stray"));
        fs::remove_dir(paths.staging().join("stray")).unwrap();

        fs::write(paths.staging().join("a.txt"), b"b").unwrap();
        let err = ok().unwrap_err();
        assert_eq!(err.code, ErrorCode::InventoryMismatch);
        assert!(err.message.contains("differs"), "{err}");

        fs::remove_file(paths.staging().join("a.txt")).unwrap();
        fs::write(paths.staging().join("A.TXT"), b"a").unwrap();
        assert!(
            ok().unwrap_err().message.contains("a.txt is missing"),
            "case must match exactly"
        );
    }

    // #307: 7-Zip's `-bsp1` output, as it prints it to a pipe.
    #[test]
    fn extraction_progress_is_the_last_percent_7zip_printed() {
        assert_eq!(parse_percent(b"  0M Scan"), None);
        assert_eq!(parse_percent(b" 97% 3 - PD2R\\a 50%.txt"), Some(97));
        assert_eq!(parse_percent(b"101%"), None);
        let percent = AtomicU64::new(0);
        let out: &[u8] = b"  0M Scan\r         \r 17%\r    \r 39%\x08\x08\x0899% 12 - a\r    ";
        read_percent(out, &percent);
        assert_eq!(percent.load(Ordering::Relaxed), 99);
    }

    #[test]
    fn release_archive_extraction_reports_progress_up_to_the_whole_archive() {
        let payload: Vec<(String, Vec<u8>)> = (0..200)
            .map(|i| (format!("f{i}.txt"), vec![b'x'; 4096]))
            .collect();
        let files: Vec<(&str, &[u8])> = payload
            .iter()
            .map(|(n, d)| (n.as_str(), d.as_slice()))
            .collect();
        let inv = inventory(&files, &[]);
        let (_dir, _guard, paths) = disposable_root();
        let entries: Vec<_> = files.iter().map(|(n, d)| file(n, d)).collect();
        fs::write(paths.archive(), zip(&entries)).unwrap();
        let mut seen = Vec::new();
        extract_kind(
            &bundled(),
            Kind::Zip,
            &inv,
            TOP,
            &paths,
            &AtomicBool::new(false),
            &mut |p| seen.push(p),
        )
        .unwrap();
        assert_eq!(seen.last(), Some(&100), "the final count is sent");
        assert!(seen.windows(2).all(|w| w[0] <= w[1]), "{seen:?}");
        assert!(seen.iter().all(|p| *p <= 100), "{seen:?}");
    }

    #[test]
    fn release_archive_extraction_cancels_and_leaves_no_staging() {
        let inv = inventory(&[("a.txt", b"a")], &[]);
        let (_dir, _guard, paths) = disposable_root();
        fs::write(paths.archive(), zip(&[file("a.txt", b"a")])).unwrap();
        let err = extract_kind(
            &bundled(),
            Kind::Zip,
            &inv,
            TOP,
            &paths,
            &AtomicBool::new(true),
            &mut |_| {},
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::Cancelled);
        assert!(!paths.staging().exists());
    }

    #[test]
    fn existing_staging_is_never_reused() {
        let inv = inventory(&[("a.txt", b"a")], &[]);
        let (_dir, _guard, paths) = disposable_root();
        fs::write(paths.archive(), zip(&[file("a.txt", b"a")])).unwrap();
        fs::create_dir(paths.staging()).unwrap();
        fs::write(paths.staging().join("left.txt"), b"old").unwrap();
        let err = extract_kind(
            &bundled(),
            Kind::Zip,
            &inv,
            TOP,
            &paths,
            &AtomicBool::new(false),
            &mut |_| {},
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::Internal);
        assert!(
            paths.staging().join("left.txt").exists(),
            "not removed either"
        );
    }

    #[test]
    fn bundled_7zip_not_matching_the_pin_is_refused() {
        let exe = Path::new(env!("CARGO_MANIFEST_DIR")).join("resources/7zip/7za.exe");
        let dir = tempfile::tempdir().unwrap();
        let copy = dir.path().join("7za.exe");
        let mut bytes = fs::read(exe).unwrap();
        bytes[5000] ^= 1;
        fs::write(&copy, bytes).unwrap();
        assert_eq!(
            SevenZip::bundled(&copy).unwrap_err().code,
            ErrorCode::Internal
        );
    }

    #[test]
    fn bundled_7zip_changed_after_locating_is_refused_before_use() {
        let exe = Path::new(env!("CARGO_MANIFEST_DIR")).join("resources/7zip/7za.exe");
        let dir = tempfile::tempdir().unwrap();
        let copy = dir.path().join("7za.exe");
        fs::copy(exe, &copy).unwrap();
        let seven_zip = SevenZip::bundled(&copy).unwrap();
        let mut bytes = fs::read(&copy).unwrap();
        bytes[5000] ^= 1;
        fs::write(&copy, bytes).unwrap();

        let inv = inventory(&[("a.txt", b"a")], &[]);
        let (_root, _guard, paths) = disposable_root();
        fs::write(paths.archive(), zip(&[file("a.txt", b"a")])).unwrap();
        let err = extract_kind(
            &seven_zip,
            Kind::Zip,
            &inv,
            TOP,
            &paths,
            &AtomicBool::new(false),
            &mut |_| {},
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::Internal);
        assert!(err.message.contains("does not match the pinned"), "{err}");
        assert!(!paths.staging().exists());
    }

    #[cfg(windows)]
    #[test]
    fn junction_in_staging_fails_inventory_verification() {
        let inv = inventory(&[("a.txt", b"a")], &[]);
        let (dir, paths, result) = run(&zip(&[file("a.txt", b"a")]), Kind::Zip, &inv);
        result.unwrap();
        // A junction needs no privilege, unlike a symlink. Its target is outside staging.
        let outside = dir.path().join("outside");
        fs::create_dir(&outside).unwrap();
        let status = Command::new("cmd")
            .arg("/C")
            .arg("mklink")
            .arg("/J")
            .arg(paths.staging().join("j"))
            .arg(&outside)
            .stdout(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "mklink /J failed");
        let err =
            verify_staging(&paths, &inv, &AtomicBool::new(false), &mut |_, _| {}).unwrap_err();
        assert_eq!(err.code, ErrorCode::UnsafeArchiveEntry, "{err}");
        assert!(
            err.message.contains("j is a link or reparse point"),
            "{err}"
        );
    }
}
