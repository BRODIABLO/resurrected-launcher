//! The operation interface (#37): install, adopt, repair, update, uninstall and
//! clean install, plus restart recovery. The UI commands (#40) and the tests call
//! only [`inspect`], [`run`] and [`recover`]; files move only through
//! [`transaction::run`] and [`transaction::recover`].
//!
//! [`run`] follows the #8 pipeline: plan ([`super::plan`]), download/verify,
//! confined staging, staging inventory plus a fresh preservation and conflict
//! check, journaled activation, live verification, record commit, cleanup.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};

use super::download::Downloader;
use super::extract::{extract, extract_packs, verify_staging, SevenZip};
use super::journal::{refuse_pending_journal, Paths};
use super::lock::OperationLock;
use super::paths::{pack_cache_exists, sibling_exists, TransactionPaths};
use super::plan::{self, Conflict, Inspection, Request};
use super::preflight::Host;
use super::preserve::{walk, Files};
use super::record::{self, Stamps};
use super::transaction::{self, Context, InstalledRecordSink, Plan, RecordChange, Recovery, Steps};
use crate::catalog::ReleaseMetadata;
use crate::contract::{
    Boundary, ErrorCode, ExpectedInventory, FaultInjector, LauncherError, OperationKind, ProductId,
    RelativePath, WriteGuard,
};
use crate::state::{InstalledRelease, StateStore};

/// Everything an operation needs besides the request. Production passes
/// [`crate::contract::NoFaults`] and [`super::preflight::SystemHost`].
pub struct Env<'a> {
    pub downloader: &'a Downloader,
    pub seven_zip: &'a SevenZip,
    pub state: &'a Mutex<StateStore>,
    pub host: &'a dyn Host,
    pub injector: &'a dyn FaultInjector,
    /// Set to cancel; honoured before each caller-owned step and during download
    /// and extraction. Activation is never interrupted, only rolled back.
    pub cancel: &'a AtomicBool,
}

/// What a committed operation did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub kind: OperationKind,
    pub product_root: PathBuf,
    /// [`Inspection::preserved`]: player-edited shipped defaults kept or carried
    /// forward, and changed files update and uninstall left in place.
    pub preserved: Vec<RelativePath>,
    /// Uninstall: every file still in the product root (player and unknown files).
    pub remaining: Vec<String>,
    /// Every labelled clean-install backup beside the product root. They are never
    /// deleted by the launcher.
    pub clean_install_backups: Vec<PathBuf>,
}

fn lock(state: &Mutex<StateStore>) -> Result<MutexGuard<'_, StateStore>, LauncherError> {
    state
        .lock()
        .map_err(|_| LauncherError::new(ErrorCode::Internal, "state lock poisoned"))
}

/// Writes the installed-release record of one product to State.
struct Records<'a> {
    state: &'a Mutex<StateStore>,
    product: &'a ProductId,
}

impl InstalledRecordSink for Records<'_> {
    fn check_recovery(&self, plan: &Plan) -> Result<(), LauncherError> {
        let different = plan
            .product_id
            .as_ref()
            .is_some_and(|id| id != self.product)
            || matches!(&plan.record, RecordChange::Set(value)
                if value.get("product_id").and_then(serde_json::Value::as_str) != Some(self.product.0.as_str()));
        if different {
            return Err(LauncherError::new(
                ErrorCode::RecoveryRequired,
                "the journal belongs to another product",
            ));
        }
        Ok(())
    }

    fn commit(&self, _root: &Path, change: &RecordChange) -> Result<(), LauncherError> {
        let mut state = lock(self.state)?;
        match change {
            RecordChange::Set(value) => {
                let record: InstalledRelease = serde_json::from_value(value.clone())
                    .map_err(|e| LauncherError::new(ErrorCode::Internal, e.to_string()))?;
                if &record.product_id != self.product {
                    return Err(LauncherError::new(
                        ErrorCode::Internal,
                        "journaled record names another product",
                    ));
                }
                state.mark_installed(record)
            }
            RecordChange::Remove => state.remove_installed(self.product),
        }
    }
}

/// Reads the plan for `req` without changing any product file: what would move,
/// what the player keeps, and any conflict that would pause it.
///
/// A file the installed-file record (#300) vouches for, by its size and modified
/// time, is not read. With no such record every file is hashed once and the
/// record is written, so the next plan only reads file times.
pub fn inspect(env: &Env, req: &Request) -> Result<Inspection, LauncherError> {
    let root = plan::product_root(req.d2r, req.release);
    if let Some(trusted) = plan::trusted_record(env.state, req)? {
        return plan_and_refresh(env, req, &root, trusted);
    }
    // Held while files are read, so no operation moves one before the record is
    // written. Taken only when a record could be written: an inspection with a
    // record, or one for an install with no verified release here (Install,
    // Adopt), never blocks the player's click.
    let held = can_remember(env.state, req)?
        .then(|| WriteGuard::check(&root).ok())
        .flatten()
        .and_then(|g| OperationLock::try_existing(&g).map(|l| (g, l)));
    let insp = plan::inspect(env.state, req, &root, Stamps::new(), &mut |_, _| {})?;
    if let Some((guard, _lock)) = held {
        if refuse_pending_journal(guard.root()).is_ok() {
            remember(env.state, req, &insp.files);
        }
    }
    Ok(insp)
}

/// [`inspect`] only from the installed-file record: `None`, having read nothing,
/// when there is no record to trust (#300). For figures shown before the player
/// asks for the operation: it reads file times and hashes only the files that
/// changed since the record.
pub fn inspect_from_record(env: &Env, req: &Request) -> Result<Option<Inspection>, LauncherError> {
    let root = plan::product_root(req.d2r, req.release);
    match plan::trusted_record(env.state, req)? {
        Some(trusted) => plan_and_refresh(env, req, &root, trusted).map(Some),
        None => Ok(None),
    }
}

/// Plans from `trusted`, then records what it hashed anew (a file edited or
/// touched, or one the racy-time rule left out), so the next plan reads only
/// file times again.
fn plan_and_refresh(
    env: &Env,
    req: &Request,
    root: &Path,
    trusted: Stamps,
) -> Result<Inspection, LauncherError> {
    let insp = plan::inspect(env.state, req, root, trusted.clone(), &mut |_, _| {})?;
    let new = (insp.files.iter()).any(|(k, v)| trusted.get(k) != Some(v));
    if !new || !can_remember(env.state, req)? {
        return Ok(insp);
    }
    let Ok(guard) = WriteGuard::check(root) else {
        return Ok(insp);
    };
    // Files were read without the lock. Every operation drops the record before
    // it moves a file, so the record we planned from, still in place under the
    // lock with no journal pending, means no operation moved one since.
    if let Some(_lock) = OperationLock::try_existing(&guard) {
        let same = plan::trusted_record(env.state, req).ok().flatten() == Some(trusted);
        if same && refuse_pending_journal(guard.root()).is_ok() {
            remember(env.state, req, &insp.files);
        }
    }
    Ok(insp)
}

/// Whether a record could be written for `req`: its product's installed release
/// is verified and at `req`'s D2R location.
fn can_remember(state: &Mutex<StateStore>, req: &Request) -> Result<bool, LauncherError> {
    Ok(lock(state)?
        .installed_release(&req.release.product_id)
        .is_some_and(|r| r.verified && r.is_at(req.d2r)))
}

fn record_path(state: &Mutex<StateStore>, req: &Request) -> Result<PathBuf, LauncherError> {
    Ok(lock(state)?.file_record_path(&plan::product_root(req.d2r, req.release)))
}

/// Best effort: writes `files` as the installed-file record of the product's
/// installed release, if it is verified and at `req`'s D2R location. The caller
/// holds the operation lock; a failed write only means the next plan hashes.
fn remember(state: &Mutex<StateStore>, req: &Request, files: &Stamps) {
    let Ok(s) = lock(state) else { return };
    let root = plan::product_root(req.d2r, req.release);
    let path = s.file_record_path(&root);
    let installed = s.installed_release(&req.release.product_id).cloned();
    drop(s);
    if let Some(r) = installed.filter(|r| r.verified && r.is_at(req.d2r)) {
        let _ = record::save(&path, &root, &r, files);
    }
}

fn refuse(conflicts: &[Conflict]) -> Result<(), LauncherError> {
    let settings: Vec<String> = conflicts
        .iter()
        .filter_map(|c| match c {
            Conflict::Setting {
                file,
                key,
                required,
                found,
            } => Some(format!("{file}: {key} must be {required}, found {found:?}")),
            _ => None,
        })
        .collect();
    if !settings.is_empty() {
        return Err(LauncherError::new(
            ErrorCode::MandatorySettingConflict,
            settings.join("; "),
        ));
    }
    if let Some(Conflict::UnknownFile { path }) = conflicts.first() {
        return Err(LauncherError::new(
            ErrorCode::InventoryMismatch,
            format!("{path} is a file the launcher did not install; clean install can replace it"),
        ));
    }
    Ok(())
}

struct OpSteps<'a> {
    env: &'a Env<'a>,
    req: &'a Request<'a>,
    guard: &'a WriteGuard,
    insp: Inspection,
    /// What live verification read, for the installed-file record (#300).
    live: Stamps,
}

impl Steps for OpSteps<'_> {
    fn perform(&mut self, b: Boundary, paths: &Paths) -> Result<(), LauncherError> {
        let cancel = self.env.cancel;
        if cancel.load(Ordering::Relaxed) {
            return Err(LauncherError::new(
                ErrorCode::Cancelled,
                "cancelled by the user",
            ));
        }
        let tx = TransactionPaths::of(self.guard);
        if tx.archive() != paths.archive || tx.staging() != paths.staging {
            return Err(LauncherError::new(
                ErrorCode::Internal,
                "download/extract paths differ from the journal's",
            ));
        }
        let m = self.req.release;
        let packs = &self.insp.packs;
        let injector = self.env.injector;
        match b {
            Boundary::DownloadComplete if m.packs.is_empty() => {
                let archive = m.archive.as_ref().ok_or_else(|| {
                    LauncherError::new(ErrorCode::Internal, "the release has no archive")
                })?;
                self.env
                    .downloader
                    .fetch(archive, &tx, cancel, &mut |done, total| {
                        injector.bytes(done, total)
                    })
                    .map(drop)
            }
            // Schema 4: only the planned packs, one after another, never the complete
            // archive. Progress counts their bytes together.
            Boundary::DownloadComplete => {
                let total: u64 = packs.iter().map(|&i| m.packs[i].archive.size).sum();
                // Bound the cache to this plan: drop packs of other releases or
                // earlier attempts, keep the verified ones this plan reuses.
                let keep: Vec<_> = packs
                    .iter()
                    .map(|&i| tx.pack(&m.packs[i].archive))
                    .collect();
                if pack_cache_exists(tx.packs())? {
                    for entry in std::fs::read_dir(tx.packs())
                        .map_err(|e| super::journal::io_error("reading", tx.packs(), e))?
                        .flatten()
                    {
                        let path = entry.path();
                        if !keep.contains(&path) {
                            // Best effort: a leftover only costs disk, never correctness.
                            let _ = if entry.file_type().is_ok_and(|t| t.is_dir()) {
                                std::fs::remove_dir_all(&path)
                            } else {
                                std::fs::remove_file(&path)
                            };
                        }
                    }
                }
                if !packs.is_empty() {
                    std::fs::create_dir_all(tx.packs())
                        .map_err(|e| super::journal::io_error("creating", tx.packs(), e))?;
                }
                let mut done = 0;
                for &i in packs {
                    let a = &m.packs[i].archive;
                    let dest = tx.pack(a);
                    // Never read through a link at a cached pack's name.
                    sibling_exists(&dest, false)?;
                    let mut partial = dest.clone().into_os_string();
                    partial.push(".partial");
                    self.env.downloader.fetch_verified(
                        a,
                        &dest,
                        Path::new(&partial),
                        cancel,
                        &mut |n, _| injector.bytes(done + n, total),
                    )?;
                    done += a.size;
                    injector.bytes(done, total);
                }
                Ok(())
            }
            Boundary::Staged if m.packs.is_empty() => {
                extract(self.env.seven_zip, m, &tx, cancel, &mut |d, t| {
                    injector.bytes(d, t)
                })
            }
            Boundary::Staged => {
                let clean = self.req.kind == OperationKind::CleanInstall;
                let local = clean.then_some(paths.root.as_path());
                let mut unpacked = |d, t| injector.bytes(d, t);
                extract_packs(
                    self.env.seven_zip,
                    m,
                    packs,
                    &tx,
                    local,
                    cancel,
                    &mut unpacked,
                )
            }
            Boundary::StagedInventoryVerified => {
                let inventory = staged_inventory(self.req, packs)?;
                verify_staging(&tx, &inventory, cancel, &mut |d, t| injector.files(d, t))?;
                // Recheck preservation right before the first live mutation; a file
                // unchanged since the first inspection, by size and time, is not reread.
                let trusted = if self.req.kind == OperationKind::Repair {
                    Stamps::new()
                } else {
                    self.insp.files.clone()
                };
                let mut rechecked = |d, t| injector.files(d, t);
                let fresh = plan::inspect(
                    self.env.state,
                    self.req,
                    &paths.root,
                    trusted,
                    &mut rechecked,
                )?;
                refuse(&fresh.conflicts)?;
                let moves = |i: &Inspection| {
                    let p = &i.plan;
                    (
                        p.to_backup.clone(),
                        p.to_live.clone(),
                        p.carry_forward.clone(),
                    )
                };
                if moves(&fresh) != moves(&self.insp) {
                    return Err(LauncherError::new(
                        ErrorCode::InventoryMismatch,
                        "the product folder changed during the operation",
                    ));
                }
                self.insp = fresh;
                // Files move next: the record stops vouching until the commit rewrites it.
                record::drop_record(&record_path(self.env.state, self.req)?)
            }
            Boundary::LiveVerified => {
                // What moved to `B` is what was inspected; else roll back, putting it back.
                // A real I/O error surfaces as itself.
                let mut backup = Files::default();
                let expect_backup = &self.insp.expect_backup;
                plan::verify_live(
                    &paths.backup,
                    expect_backup,
                    &mut backup,
                    cancel,
                    &mut |_, _| {},
                )
                .map_err(|e| {
                    if e.code != ErrorCode::InventoryMismatch {
                        return e;
                    }
                    LauncherError::new(
                        ErrorCode::InventoryMismatch,
                        "the product folder changed during the operation",
                    )
                })?;
                // A file the plan left in place that kept its size and time is not
                // reread (#300). Repair rereads all; clean install swapped the root.
                let kind = self.req.kind;
                let mut files = Files::default();
                if !matches!(kind, OperationKind::Repair | OperationKind::CleanInstall) {
                    files.trusted = self.insp.files.clone();
                    let p = &self.insp.plan;
                    for moved in p.to_live.iter().chain(&p.to_backup) {
                        files.trusted.remove(&moved.as_str().to_uppercase());
                    }
                }
                let expect = &self.insp.expect;
                // Cancel still rolls back here: nothing is committed before this step.
                let mut progress = |d, t| injector.files(d, t);
                plan::verify_live(&paths.root, expect, &mut files, cancel, &mut progress)?;
                self.live = files.seen;

                Ok(())
            }
            _ => Err(LauncherError::new(
                ErrorCode::Internal,
                format!("{b:?} is not a caller step"),
            )),
        }
    }
}

/// What staging must hold exactly: the whole inventory for schema 3 and clean
/// install (staging becomes the live root), otherwise the members of the packs
/// fetched plus every required empty dir. Only the planned entries move live.
fn staged_inventory(req: &Request, packs: &[usize]) -> Result<ExpectedInventory, LauncherError> {
    let m = req.release;
    if m.packs.is_empty() || req.kind == OperationKind::CleanInstall {
        return Ok(m.inventory.clone());
    }
    let files = packs
        .iter()
        .flat_map(|&i| m.packs[i].inventory.files())
        .cloned()
        .collect();
    ExpectedInventory::new(files, m.inventory.empty_dirs().to_vec())
        .map_err(|e| LauncherError::new(ErrorCode::Internal, e.to_string()))
}

/// Labelled clean-install backups beside `root`, oldest first.
pub fn clean_install_backups(root: &Path) -> Vec<PathBuf> {
    let (Some(parent), Some(name)) = (root.parent(), root.file_name()) else {
        return Vec::new();
    };
    let prefix = format!("{}.clean-install-backup-", name.to_string_lossy());
    let mut found: Vec<PathBuf> = std::fs::read_dir(parent)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(&prefix))
        .map(|e| e.path())
        .collect();
    found.sort();
    found
}

/// Runs one operation to commit. Refusals before any change:
/// [`ErrorCode::CleanInstallConsentRequired`], [`ErrorCode::SaveBreakingNotAcknowledged`],
/// [`ErrorCode::MandatorySettingConflict`], [`ErrorCode::InventoryMismatch`] (an
/// unknown file where the release needs a path), [`ErrorCode::RecoveryRequired`]
/// (an interrupted transaction), and the guard, lock and preflight errors. A later
/// failure or [`ErrorCode::Cancelled`] restores the previous installation; see
/// [`transaction::run`].
pub fn run(env: &Env, req: &Request) -> Result<Report, LauncherError> {
    use OperationKind::*;
    if req.kind == CleanInstall && !req.consent_clean_install {
        return Err(LauncherError::new(
            ErrorCode::CleanInstallConsentRequired,
            "clean install needs explicit consent",
        ));
    }
    // ADR 0001: warn and require acknowledgement; saves are never converted.
    let installs_new = matches!(req.kind, Install | Update | CleanInstall);
    if installs_new && req.breaks_saves() && !req.acknowledge_save_breaking {
        return Err(LauncherError::new(
            ErrorCode::SaveBreakingNotAcknowledged,
            format!("{} is save-breaking", req.release.release_id),
        ));
    }
    let product_root = plan::product_root(req.d2r, req.release);
    // A real D2R folder may have no `mods` yet; the guard needs the parent to exist.
    // A failed or cancelled install may leave an empty `mods`, which D2R ignores.
    let d2r_exe = std::fs::symlink_metadata(req.d2r.join("D2R.exe"));
    if d2r_exe.is_ok_and(|m| m.is_file() && !m.file_type().is_symlink()) {
        if let Some(parent) = product_root.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| super::journal::io_error("creating", parent, e))?;
        }
    }
    let guard = WriteGuard::check(&product_root)?;
    let op_lock = OperationLock::acquire(&guard)?;
    refuse_pending_journal(guard.root())?;
    TransactionPaths::of(&guard).refuse_links()?;
    let trusted = plan::trusted_record(env.state, req)?.unwrap_or_default();
    let insp = plan::inspect(env.state, req, guard.root(), trusted, &mut |_, _| {})?;
    refuse(&insp.conflicts)?;
    let preserved = insp.preserved.clone();
    let kept_files = !insp.plan.to_keep.is_empty();
    let sink = Records {
        state: env.state,
        product: &req.release.product_id,
    };
    let ctx = Context {
        injector: env.injector,
        host: env.host,
        sink: &sink,
    };
    let tx_plan = insp.plan.clone();
    if req.kind == Repair {
        // Before the journal: ended at any point from here, the product stays
        // flagged for Repair; the commit's fresh record clears it (#155).
        lock(env.state)?.mark_unverified(&req.release.product_id)?;
    }
    if matches!(req.kind, Uninstall | Adopt) {
        // No staging step to drop the record before files move (#300).
        record::drop_record(&record_path(env.state, req)?)?;
    }
    let mut steps = OpSteps {
        env,
        req,
        guard: &guard,
        insp,
        live: Stamps::new(),
    };
    transaction::run(&guard, &op_lock, tx_plan, &mut steps, &ctx)?;
    if req.kind != Uninstall {
        // Committed and verified: the next plan reads only file times (#300).
        remember(env.state, req, &steps.live);
    }

    // Committed: packs kept for a retry are no longer needed. Best effort; a failed
    // or interrupted operation leaves them for the next attempt to reuse.
    let packs = TransactionPaths::of(&guard).packs().to_path_buf();
    if std::fs::symlink_metadata(&packs).is_ok_and(|m| m.is_dir()) {
        let _ = std::fs::remove_dir_all(&packs);
    }
    let root = guard.root().to_path_buf();
    let remaining = if req.kind == Uninstall {
        // A product folder deleted by hand has nothing left to report.
        if std::fs::symlink_metadata(&root).is_ok() {
            walk(&root, &|_| false)?
                .into_iter()
                .map(|(rel, _)| rel)
                .collect()
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    };
    Ok(Report {
        kind: req.kind,
        // Uninstall reports only the backup it made, never older clean-install ones.
        clean_install_backups: match (req.kind == Uninstall, kept_files) {
            (false, _) => clean_install_backups(&root),
            (true, true) => clean_install_backups(&root).pop().into_iter().collect(),
            (true, false) => Vec::new(),
        },
        product_root: root,
        preserved,
        remaining,
    })
}

/// Startup recovery of `manifest`'s product in `d2r`, before Play is enabled:
/// resolves an interrupted transaction to the complete previous installation, or
/// the complete new one once it was verified. Any release manifest of the product
/// will do; only its product ID and install root are used.
pub fn recover(
    env: &Env,
    d2r: &Path,
    manifest: &ReleaseMetadata,
) -> Result<Recovery, LauncherError> {
    let sink = Records {
        state: env.state,
        product: &manifest.product_id,
    };
    let ctx = Context {
        injector: env.injector,
        host: env.host,
        sink: &sink,
    };
    let root = plan::product_root(d2r, manifest);
    let recovery = transaction::recover(&root, &ctx)?;
    if recovery != Recovery::Nothing {
        // Already dropped before files moved; dropped again so no record outlives
        // an interrupted operation (#300). Best effort: one left behind is still
        // only a stamp-keyed cache. Rolled back, it describes the restored files
        // (moved back with their times); rolled forward, it names the previous
        // release, so it is not trusted.
        let s = lock(env.state)?;
        if let Err(e) = record::drop_record(&s.file_record_path(&root)) {
            s.log(&format!(
                "recovery could not drop the installed-file record: {}",
                e.message
            ));
        }
    }
    Ok(recovery)
}
