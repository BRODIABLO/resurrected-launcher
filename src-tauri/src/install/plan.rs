//! Inspect/plan (#8 pipeline step 1): decides, from the request, the installed
//! record and the live product root, exactly which release files a transaction
//! moves, what the player keeps and what conflicts stop it. Reads disk; writes
//! nothing.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use std::time::{SystemTime, UNIX_EPOCH};

use super::journal::io_error;
use super::packed;
use super::paths::{cached_pack, pack_cache, pack_cache_exists, under};
use super::preflight::SpaceNeeds;
use super::preserve::{self, at, fate, is, mandatory_settings, Digest, Fate, Files, OnDisk};
use super::record::{self, Stamps};
use super::transaction::{Plan, RecordChange};
use crate::catalog::{Ownership, ReleaseManifest};
use crate::contract::{
    ErrorCode, ExpectedFile, LauncherError, OperationKind, RelativePath, Sha256Digest,
    DISPOSABLE_SENTINEL,
};
use crate::state::{InstalledRelease, StateStore};

/// One operation on one product, as the UI commands (#40) and tests ask for it.
#[derive(Debug, Clone, Copy)]
pub struct Request<'a> {
    pub kind: OperationKind,
    /// The selected D2R installation; the product root is its `install_root`.
    pub d2r: &'a Path,
    /// The release acted on: the target of install, adopt, update and clean
    /// install; the installed release for repair and uninstall.
    pub release: &'a ReleaseManifest,
    /// SHA-256 of `release`'s manifest bytes, stored in the installed record.
    pub release_sha256: Sha256Digest,
    /// The installed release's manifest (State's cache). Required exactly when
    /// State records an installed release of this product. Its published hashes
    /// are the baseline that tells untouched shipped defaults from edited ones.
    pub installed: Option<&'a ReleaseManifest>,
    /// Other manifests of this product the launcher has (State's cache), for
    /// clean install: a file holding bytes one of them published is an older
    /// release's, not the player's (#134). May be empty.
    pub earlier: &'a [ReleaseManifest],
    /// Explicit consent for [`OperationKind::CleanInstall`].
    pub consent_clean_install: bool,
}

/// Why an operation is paused before it changes anything.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Conflict {
    /// A kept (edited) shipped default does not hold a setting the release needs.
    /// The player's file is never overwritten; they edit it, or clean install
    /// (which leaves it in the labelled backup).
    Setting {
        file: RelativePath,
        key: String,
        required: String,
        found: Option<String>,
    },
    /// The release needs this path, but a file the launcher did not install is
    /// there. Unknown files are never replaced; clean install (with consent) is the
    /// way out.
    UnknownFile { path: RelativePath },
}

/// What live verification requires of one path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Want {
    File(Digest),
    /// Unknown files: present, same size (not re-hashed).
    Size(u64),
    Absent,
    Dir,
}

/// The result of inspecting a request against disk.
#[derive(Debug, Clone)]
pub struct Inspection {
    /// The transaction plan.
    pub plan: Plan,
    /// Non-empty: the operation is refused until they are resolved.
    pub conflicts: Vec<Conflict>,
    /// Edited shipped defaults kept in place (uninstall: also changed managed
    /// files it could not positively identify; update: also changed files the new
    /// release drops), or carried forward by clean install.
    pub preserved: Vec<RelativePath>,
    /// Clean install: files that stay only in the labelled backup (unknown files,
    /// and edited defaults that fail a mandatory setting).
    pub backup_only: Vec<RelativePath>,
    /// Install, update, repair: the release's `retired_files` found in the live
    /// root, which the operation moves to the backup.
    pub retired: Vec<RelativePath>,
    /// Clean install: the mandatory settings that an edited default in
    /// [`Self::backup_only`] fails, so the release's default goes live instead.
    /// Named to the player before they consent (#6 item 4, #134).
    pub settings_reset: Vec<Conflict>,
    /// Release files already in the live root that stay as they are: the
    /// release's own bytes, or an edited shipped default kept in place. With no
    /// installed record, a non-zero count is an existing installation the
    /// launcher did not make (#126). Always 0 for uninstall.
    pub kept: usize,
    /// Schema 4: indices into the release's `packs`, ascending, of the packs this
    /// operation downloads: those holding a file staging needs that the live root
    /// does not already have with the release's bytes. Empty for schema 3, adopt,
    /// uninstall and an operation with nothing to fetch.
    pub packs: Vec<usize>,
    /// `/`-separated path -> what `LiveVerified` requires.
    pub(crate) expect: Vec<(String, Want)>,
    /// `to_backup` path -> the bytes inspection found; `LiveVerified` requires them
    /// in backup `B`, so a player edit made after the recheck rolls back, not lost.
    pub(crate) expect_backup: Vec<(String, Want)>,
    /// Every release file read, with the size and modified time it had (#300).
    pub(crate) files: Stamps,
    pub(crate) loose_tree: bool,
    pub(crate) packed_source: Option<packed::Source>,
}

fn invalid(why: impl Into<String>) -> LauncherError {
    LauncherError::new(ErrorCode::InvalidRequest, why)
}

/// The product root of `manifest` in the D2R installation `d2r`.
pub fn product_root(d2r: &Path, manifest: &ReleaseManifest) -> PathBuf {
    under(d2r, &manifest.install_root)
}

fn fold(p: &str) -> String {
    p.to_uppercase()
}

fn files_by_fold(m: &ReleaseManifest) -> HashMap<String, &ExpectedFile> {
    m.inventory
        .files()
        .iter()
        .map(|f| (fold(f.path.as_str()), f))
        .collect()
}

/// Directories a release creates: every file's ancestors and its empty dirs.
fn dirs(m: &ReleaseManifest) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let paths = m.inventory.files().iter().map(|f| f.path.as_str());
    for p in paths {
        for (i, _) in p.match_indices('/') {
            out.insert(p[..i].to_owned());
        }
    }
    out.extend(m.inventory.empty_dirs().iter().map(|d| d.to_string()));
    out
}

fn check_request(state: &StateStore, req: &Request) -> Result<(), LauncherError> {
    use OperationKind::*;
    let m = req.release;
    let record = state.installed_release(&m.product_id);
    match (record, req.installed) {
        (Some(r), Some(i)) if i.release_id == r.release_id && i.product_id == m.product_id => {}
        (None, None) => {}
        _ => {
            return Err(invalid(
                "the installed manifest must match the installed-release record",
            ))
        }
    }
    if record.is_some_and(|r| !r.is_at(req.d2r)) {
        return Err(invalid(
            "the installed-release record belongs to another D2R location",
        ));
    }
    let installed_id = record.map(|r| r.release_id.as_str());
    let ok = match req.kind {
        Install | Adopt => installed_id.is_none(),
        Update => installed_id.is_some_and(|id| {
            id != m.release_id
                || (record.is_some_and(|r| {
                    r.packed_archive.is_none() && r.manifest_sha256 == req.release_sha256
                }) && packed::supported(m))
        }),
        Repair | Uninstall => installed_id == Some(m.release_id.as_str()),
        CleanInstall => true,
    };
    if ok {
        Ok(())
    } else {
        Err(invalid(format!(
            "{:?} of {} does not fit installed release {installed_id:?}",
            req.kind, m.release_id
        )))
    }
}

fn lock(state: &Mutex<StateStore>) -> Result<std::sync::MutexGuard<'_, StateStore>, LauncherError> {
    state
        .lock()
        .map_err(|_| LauncherError::new(ErrorCode::Internal, "state lock poisoned"))
}

/// The installed-file record that may stand in for reading `req`'s files (#300):
/// only the verified installed release's, at the selected D2R location, and never
/// for Repair, which hashes everything.
pub(crate) fn trusted_record(
    state: &Mutex<StateStore>,
    req: &Request,
) -> Result<Option<Stamps>, LauncherError> {
    if req.kind == OperationKind::Repair {
        return Ok(None);
    }
    let root = product_root(req.d2r, req.release);
    let (path, installed) = {
        let s = lock(state)?;
        let installed = s.installed_release(&req.release.product_id).cloned();
        (s.file_record_path(&root), installed)
    };
    let matches = |r: &InstalledRelease| {
        r.verified
            && r.is_at(req.d2r)
            && req.installed.is_some_and(|m| m.release_id == r.release_id)
    };
    Ok(installed
        .filter(matches)
        .and_then(|r| record::load(&path, &root, &r)))
}

/// Decides the plan for `req` against the live root `root` (the guarded product
/// root). Refusals of the request itself are errors; conflicts are data. A file
/// whose size and modified time match `trusted` is not read (#300).
///
/// State is locked only to check the request, never while the disk is read and
/// hashed, so Play and page reads don't wait on an inspection (#298).
pub(crate) fn inspect(
    state: &Mutex<StateStore>,
    req: &Request,
    root: &Path,
    trusted: Stamps,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<Inspection, LauncherError> {
    use OperationKind::*;
    let (kind, new) = (req.kind, req.release);
    let receipt = {
        let state = lock(state)?;
        check_request(&state, req)?;
        state
            .installed_release(&new.product_id)
            .and_then(|r| r.packed_archive)
    };
    let archive = packed::name(root);
    let migrating = kind == Update && receipt.is_none() && packed::requested(req, root, None);
    let loose_tree = migrating
        && match std::fs::symlink_metadata(root.join(&archive)) {
            Ok(_) => {
                packed::check_tree(root, req.installed.expect("update requires baseline"), None)?;
                true
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            Err(e) => return Err(io_error("checking loose mod", root, e)),
        };
    let mut files = Files::trusting(trusted);
    let packed_source = if let Some(receipt) = receipt.filter(|_| kind != CleanInstall) {
        if matches!(kind, Update | Repair) && !packed::logical_manifest(new) {
            return Err(packed::failure(
                "the target cannot be installed as a packed MPQ",
            ));
        }
        let digest = match files.on_disk(&root.join(&archive), &archive)? {
            OnDisk::File(digest) => Some(digest),
            OnDisk::Absent => None,
            OnDisk::Other => {
                return Err(packed::failure(
                    "the installed MPQ path is no longer a regular file",
                ))
            }
        };
        Some(packed::Source {
            digest,
            reusable: digest == Some(packed::digest(receipt)),
        })
    } else {
        None
    };
    let old_members = req.installed.map(files_by_fold).unwrap_or_default();
    let read_live = |files: &mut Files, f: &ExpectedFile| {
        if let Some(source) = packed_source {
            if packed::entry(f.path.as_str()).is_some() {
                let existing = old_members
                    .get(&fold(f.path.as_str()))
                    .filter(|_| source.reusable);
                return Ok(existing.map_or(OnDisk::Absent, |old| {
                    OnDisk::File((old.size, *old.sha256.as_bytes()))
                }));
            }
        }
        // A clean install can replace the whole packed root with a loose root.
        if receipt.is_some() && kind == CleanInstall && packed::entry(f.path.as_str()).is_some() {
            return Ok(OnDisk::Absent);
        }
        files.on_disk(&under(root, &f.path), f.path.as_str())
    };
    // Files the record does not vouch for are hashed in parallel up front (#300).
    let mut listed = BTreeSet::new();
    let paths: Vec<_> = (req.release.inventory.files().iter())
        .chain(req.installed.into_iter().flat_map(|m| m.inventory.files()))
        .filter(|f| receipt.is_none() || packed::entry(f.path.as_str()).is_none())
        .filter(|f| listed.insert(fold(f.path.as_str())))
        .map(|f| (under(root, &f.path), f.path.to_string()))
        .collect();
    let total = paths.len() as u64;
    files.prefetch(&paths, &AtomicBool::new(false), &mut |done| {
        progress(done, total)
    });
    // Repair restores the installed release, so it is its own baseline.
    let baseline = if kind == Repair {
        Some(new)
    } else {
        req.installed
    };
    let mut insp = Inspection {
        plan: Plan {
            kind,
            to_backup: Vec::new(),
            to_keep: Vec::new(),
            to_live: Vec::new(),
            carry_forward: Vec::new(),
            prune_if_empty: Vec::new(),
            record: RecordChange::Remove,
            space: SpaceNeeds::default(),
        },
        conflicts: Vec::new(),
        preserved: Vec::new(),
        backup_only: Vec::new(),
        retired: Vec::new(),
        settings_reset: Vec::new(),
        kept: 0,
        packs: Vec::new(),
        expect: Vec::new(),
        expect_backup: Vec::new(),
        files: Stamps::new(),
        packed_source,
        loose_tree,
    };
    let (plan, expect) = (&mut insp.plan, &mut insp.expect);
    let mut known: BTreeSet<String> = new
        .inventory
        .files()
        .iter()
        .map(|f| fold(f.path.as_str()))
        .collect();
    if let Some(source) = packed_source {
        known.insert(fold(&archive));
        if let Some(digest) = source.digest {
            if kind == Uninstall && !source.reusable {
                plan.to_keep.push(packed::path(root));
            } else {
                plan.to_backup.push(packed::path(root));
                insp.expect_backup
                    .push((archive.clone(), Want::File(digest)));
            }
        }
        expect.push((archive.clone(), Want::Absent));
    }

    if kind == Uninstall {
        // Byte-identical release files are removed; other managed files (changed,
        // damaged) go to the labelled backup; edited shipped defaults stay (#266).
        for f in new.inventory.files() {
            if packed_source.is_some() && packed::entry(f.path.as_str()).is_some() {
                continue;
            }
            match read_live(&mut files, f)? {
                OnDisk::File(d) if is(&d, f) => {
                    plan.to_backup.push(f.path.clone());
                    insp.expect_backup.push((f.path.to_string(), Want::File(d)));
                    expect.push((f.path.to_string(), Want::Absent));
                }
                OnDisk::File(_) if new.ownership_of(&f.path) == Ownership::Managed => {
                    plan.to_keep.push(f.path.clone());
                    expect.push((f.path.to_string(), Want::Absent));
                }
                OnDisk::File(d) => {
                    insp.preserved.push(f.path.clone());
                    expect.push((f.path.to_string(), Want::File(d)));
                }
                _ => {}
            }
        }
        plan.prune_if_empty = dirs(new)
            .into_iter()
            .map(RelativePath::new)
            .collect::<Result<_, _>>()
            .map_err(|e| invalid(format!("release dir: {e}")))?;
    } else {
        let old = baseline.map(files_by_fold).unwrap_or_default();
        // Clean install: files already live with the release's bytes, which staging
        // can copy instead of downloading their pack.
        let mut local = BTreeSet::new();
        for f in new.inventory.files() {
            let disk = read_live(&mut files, f)?;
            let base = old.get(&fold(f.path.as_str())).map(|o| {
                (
                    *o,
                    baseline.map_or(Ownership::Unknown, |b| b.ownership_of(&o.path)),
                )
            });
            if loose_tree && packed::entry(f.path.as_str()).is_some() {
                if let OnDisk::File(d) = disk {
                    if !base.is_some_and(|(old, _)| is(&d, old)) {
                        return Err(packed::failure(format!(
                            "Move the edited override {} outside the mod before updating",
                            f.path
                        )));
                    }
                    insp.expect_backup.push((f.path.to_string(), Want::File(d)));
                }
            }
            let want = Want::File((f.size, *f.sha256.as_bytes()));
            let mut fate = match kind {
                // Adopt changes nothing; LiveVerified checks managed files match.
                Adopt => match (disk, new.ownership_of(&f.path)) {
                    (OnDisk::File(d), Ownership::ShippedDefault) if !is(&d, f) => Fate::KeepEdited,
                    _ => Fate::Keep,
                },
                _ => fate(disk, f, new.ownership_of(&f.path), base),
            };
            // Preserve edited companion settings even when older manifests
            // labelled them as managed. An untouched default can still update.
            if (migrating || packed_source.is_some())
                && kind == Update
                && f.path.as_str().starts_with("d2rloader/config/")
                && matches!(disk, OnDisk::File(d) if !is(&d, f) && base.is_some_and(|(old, _)| !is(&d, old)))
            {
                fate = Fate::KeepEdited;
            }
            // Clean install: an older release's untouched file is not carried
            // forward or listed; the new release's goes live (#134).
            if kind == CleanInstall && matches!(fate, Fate::KeepEdited | Fate::Conflict) {
                if let OnDisk::File(d) = disk {
                    if published_before(req, &f.path, &d) {
                        fate = Fate::Replace;
                    }
                }
            }
            if matches!(fate, Fate::Keep | Fate::KeepEdited) {
                insp.kept += 1;
            }
            if matches!(fate, Fate::Keep) {
                local.insert(fold(f.path.as_str()));
            }
            match fate {
                Fate::Keep => expect.push((f.path.to_string(), want)),
                Fate::Add => {
                    plan.to_live.push(f.path.clone());
                    expect.push((f.path.to_string(), want));
                }
                Fate::Replace => {
                    let d = file_digest(disk)?;
                    plan.to_backup.push(f.path.clone());
                    if !loose_tree || packed::entry(f.path.as_str()).is_none() {
                        insp.expect_backup.push((f.path.to_string(), Want::File(d)));
                    }
                    plan.to_live.push(f.path.clone());
                    expect.push((f.path.to_string(), want));
                }
                Fate::KeepEdited => {
                    let d = file_digest(disk)?;
                    let bad = if matches!(kind, Install | Update | CleanInstall) {
                        setting_conflicts(new, root, &f.path)?
                    } else {
                        Vec::new()
                    };
                    if kind == CleanInstall && !bad.is_empty() {
                        // The new default goes live; the player's file stays in the backup.
                        insp.backup_only.push(f.path.clone());
                        insp.settings_reset.extend(bad);
                        expect.push((f.path.to_string(), want));
                    } else {
                        insp.preserved.push(f.path.clone());
                        expect.push((f.path.to_string(), Want::File(d)));
                        if kind == CleanInstall {
                            plan.carry_forward.push(f.path.clone());
                        }
                        insp.conflicts.extend(bad);
                    }
                }
                Fate::Conflict if kind == CleanInstall => {
                    insp.backup_only.push(f.path.clone());
                    expect.push((f.path.to_string(), want));
                }
                Fate::Conflict => insp.conflicts.push(Conflict::UnknownFile {
                    path: f.path.clone(),
                }),
            }
        }
        for d in new.inventory.empty_dirs() {
            match std::fs::symlink_metadata(under(root, d)) {
                Ok(m) if super::journal::real_dir(&m) => {}
                Err(_) if kind == Adopt => {}
                Err(_) => {
                    if kind != CleanInstall {
                        plan.to_live.push(d.clone());
                    }
                }
                Ok(_) if kind == CleanInstall => {}
                Ok(_) => insp
                    .conflicts
                    .push(Conflict::UnknownFile { path: d.clone() }),
            }
            expect.push((d.to_string(), Want::Dir));
        }
        if kind == Update {
            if let Some(b) = baseline {
                let current = files_by_fold(new);
                for f in b.inventory.files() {
                    let key = fold(f.path.as_str());
                    if current.contains_key(&key) {
                        continue;
                    }
                    known.insert(key);
                    // Removed by the new release: only the old release's exact bytes go.
                    if let OnDisk::File(d) = read_live(&mut files, f)? {
                        if is(&d, f) {
                            plan.to_backup.push(f.path.clone());
                            insp.expect_backup.push((f.path.to_string(), Want::File(d)));
                            expect.push((f.path.to_string(), Want::Absent));
                        } else {
                            if loose_tree && packed::entry(f.path.as_str()).is_some() {
                                return Err(packed::failure(format!(
                                    "Move the edited override {} outside the mod before updating",
                                    f.path
                                )));
                            }
                            insp.preserved.push(f.path.clone());
                            expect.push((f.path.to_string(), Want::File(d)));
                        }
                    }
                }
                let keep = dirs(new);
                plan.prune_if_empty = dirs(b)
                    .difference(&keep)
                    .map(|d| RelativePath::new(d.as_str()))
                    .collect::<Result<_, _>>()
                    .map_err(|e| invalid(format!("release dir: {e}")))?;
            }
        }
        // The release's `retired_files` (BRODIABLO/Diablo#1226): files the launcher
        // never installed (a stray plugin DLL) that must not stay active. Whatever
        // bytes they hold, they go to the labelled backup beside the root (`to_keep`); a path an earlier release listed
        // keeps the update rule above. Clean install already backs up the whole root.
        if matches!(kind, Install | Update | Repair) {
            for p in &new.retired_files {
                let key = fold(p.as_str());
                if !known.insert(key) {
                    continue;
                }
                if let OnDisk::File(_) = files.on_disk(&under(root, p), p.as_str())? {
                    plan.to_keep.push(p.clone());
                    expect.push((p.to_string(), Want::Absent));
                    insp.retired.push(p.clone());
                }
            }
        }
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let record = InstalledRelease {
            product_id: new.product_id.clone(),
            release_id: new.release_id.clone(),
            display_version: new.display_version.clone(),
            manifest_sha256: req.release_sha256,
            installed_at: secs,
            verified: true,
            packed_archive: None,
            d2r_location: Some(req.d2r.to_path_buf()),
        };
        plan.record =
            RecordChange::Set(serde_json::to_value(record).map_err(|e| invalid(e.to_string()))?);
        if kind != Adopt {
            let all: u64 = new.inventory.files().iter().map(|f| f.size).sum();
            if new.packs.is_empty() {
                plan.space.download = new.archive.as_ref().map_or(0, |a| a.size);
                plan.space.staging = all;
            } else {
                // Staging needs what moves live; clean install moves staging whole.
                let need: BTreeSet<String> = if kind == CleanInstall {
                    let every = new.inventory.files().iter().map(|f| fold(f.path.as_str()));
                    every.filter(|p| !local.contains(p)).collect()
                } else {
                    plan.to_live.iter().map(|p| fold(p.as_str())).collect()
                };
                insp.packs = (0..new.packs.len())
                    .filter(|&i| {
                        let members = new.packs[i].inventory.files();
                        members
                            .iter()
                            .any(|f| need.contains(&fold(f.path.as_str())))
                    })
                    .collect();
                let chosen = insp.packs.iter().map(|&i| &new.packs[i]);
                // Packs a failed attempt left in the cache are reused, not fetched.
                // Size only: inspection runs several times per operation, and
                // the download step hashes each cached pack once before it is used.
                let cache = pack_cache(root);
                let cached = pack_cache_exists(&cache).unwrap_or(false);
                plan.space.download = chosen
                    .clone()
                    .filter(|p| {
                        let a = &p.archive;
                        !(cached
                            && std::fs::symlink_metadata(cached_pack(&cache, a))
                                .is_ok_and(|m| m.is_file() && m.len() == a.size))
                    })
                    .map(|p| p.archive.size)
                    .sum();
                plan.space.staging = if kind == CleanInstall {
                    all
                } else {
                    let members = chosen.flat_map(|p| p.inventory.files());
                    members.map(|f| f.size).sum()
                };
            }
        }
    }
    if packed::requested(req, root, packed_source) {
        let scratch = match packed_source.filter(|s| s.reusable).and_then(|s| s.digest) {
            Some(_) => new
                .inventory
                .files()
                .iter()
                .map(|f| f.size)
                .max()
                .unwrap_or_default(),
            None => 0,
        };
        plan.space.staging = plan
            .space
            .staging
            .saturating_add(1 << 32)
            .saturating_add(scratch);
    }
    if kind == CleanInstall {
        // The whole old root becomes the labelled backup; nothing moves file by file.
        plan.to_backup.clear();
        insp.expect_backup.clear();
        plan.to_live.clear();
    }
    if packed_source.is_some() {
        // The packed entries are verified individually in staging. Only the
        // physical MPQ may move to backup or be pruned in the live tree.
        plan.to_backup
            .retain(|p| packed::entry(p.as_str()).is_none());
        insp.expect_backup
            .retain(|(p, _)| packed::entry(p).is_none());
        plan.prune_if_empty
            .retain(|p| packed::entry(p.as_str()).is_none() && p.as_str() != archive);
    }

    // Unknown files (saves, plugins, anything unlisted) must still be there after.
    // Clean install leaves them only in the labelled backup, and says so.
    if std::fs::symlink_metadata(root).is_ok() {
        let unknown = |rel: &str| !known.contains(&fold(rel));
        for (rel, size) in preserve::walk(root, &unknown)? {
            if known.contains(&fold(&rel)) {
                continue;
            }
            if kind != CleanInstall {
                expect.push((rel, Want::Size(size)));
            } else if rel != DISPOSABLE_SENTINEL {
                let p =
                    RelativePath::new(rel).map_err(|e| invalid(format!("unknown file: {e}")))?;
                // An old-release file with its published bytes is not the player's.
                if let OnDisk::File(d) = files.on_disk(&under(root, &p), p.as_str())? {
                    if published_before(req, &p, &d) {
                        continue;
                    }
                }
                insp.backup_only.push(p);
            }
        }
    }
    insp.files = files.seen;
    progress(total, total);
    Ok(insp)
}

/// Whether `d` at `path` is bytes an earlier release of the product published
/// there: the installed release's file, a file of a cached manifest
/// ([`Request::earlier`]), or a `previous_default_sha256` of the target or of
/// one of those manifests. Such a file is not the player's (#134).
fn published_before(req: &Request, path: &RelativePath, d: &Digest) -> bool {
    let key = fold(path.as_str());
    let known = req.installed.into_iter().chain(req.earlier);
    let listed = known.clone().any(|m| {
        m.inventory
            .files()
            .iter()
            .any(|f| fold(f.path.as_str()) == key && is(d, f))
    });
    listed
        || std::iter::once(req.release).chain(known).any(|m| {
            m.previous_default_hashes(path)
                .iter()
                .any(|h| h.as_bytes() == &d.1)
        })
}

/// The digest of `disk`; [`fate`] only replaces or keeps edited a regular file.
fn file_digest(disk: OnDisk) -> Result<Digest, LauncherError> {
    match disk {
        OnDisk::File(d) => Ok(d),
        _ => Err(LauncherError::new(
            ErrorCode::Internal,
            "a replaced or edited path is not a regular file",
        )),
    }
}

/// Mandatory settings of `m` that the kept file `path` under `root` fails.
fn setting_conflicts(
    m: &ReleaseManifest,
    root: &Path,
    path: &RelativePath,
) -> Result<Vec<Conflict>, LauncherError> {
    let mut out = Vec::new();
    for s in mandatory_settings(m).filter(|s| fold(s.file.as_str()) == fold(path.as_str())) {
        let p = under(root, &s.file);
        let bytes = std::fs::read(&p).map_err(|e| io_error("reading", &p, e))?;
        // Lossy: an ANSI INI (a non-UTF-8 comment) still has its ASCII keys read.
        let text = String::from_utf8_lossy(&bytes);
        let found = preserve::setting_value(&text, &s.key);
        if found != Some(s.value.as_str()) {
            out.push(Conflict::Setting {
                file: s.file.clone(),
                key: s.key.clone(),
                required: s.value.clone(),
                found: found.map(str::to_owned),
            });
        }
    }
    Ok(out)
}

/// Checks `root` against `expect` (the `LiveVerified` boundary).
/// A file whose stamp matches `files.trusted` is not read; the others are hashed
/// in parallel first, with `progress` told how many of the files are done (#300).
/// Errors: [`ErrorCode::InventoryMismatch`], [`ErrorCode::Cancelled`].
pub(crate) fn verify_live(
    root: &Path,
    expect: &[(String, Want)],
    files: &mut Files,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<(), LauncherError> {
    let paths: Vec<_> = (expect.iter())
        .filter(|(_, w)| matches!(w, Want::File(_)))
        .map(|(rel, _)| (at(root, rel), rel.clone()))
        .collect();
    let total = paths.len() as u64;
    files.prefetch(&paths, cancel, &mut |done| progress(done, total));
    if cancel.load(Ordering::Relaxed) {
        return Err(LauncherError::new(
            ErrorCode::Cancelled,
            "cancelled by the user",
        ));
    }
    for (rel, want) in expect {
        let p = at(root, rel);
        let meta = || std::fs::symlink_metadata(&p);
        let ok = match want {
            Want::File(d) => files.on_disk(&p, rel)? == OnDisk::File(*d),
            Want::Size(n) => meta().is_ok_and(|m| m.is_file() && m.len() == *n),
            Want::Absent => meta().is_err(),
            Want::Dir => meta().is_ok_and(|m| super::journal::real_dir(&m)),
        };
        if !ok {
            return Err(LauncherError::new(
                ErrorCode::InventoryMismatch,
                format!("{rel} in the live root is not as planned ({want:?})"),
            ));
        }
    }
    progress(total, total);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_check_counts_files_only_and_honours_cancel() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a"), b"x").unwrap();
        std::fs::create_dir(dir.path().join("d")).unwrap();
        let expect = [
            ("a".to_string(), Want::File((1, [0; 32]))),
            ("d".to_string(), Want::Dir),
            ("gone".to_string(), Want::Absent),
        ];
        let mut counts = Vec::new();
        let stop = AtomicBool::new(true);
        let e = verify_live(
            dir.path(),
            &expect,
            &mut Files::default(),
            &stop,
            &mut |d, t| counts.push((d, t)),
        )
        .unwrap_err();
        assert_eq!(e.code, ErrorCode::Cancelled);
        assert!(counts.iter().all(|&(_, t)| t == 1), "{counts:?}");
    }
}
