//! The journaled update transaction and restart recovery (#36), implementing the
//! "Direction and recovery rule" of [`crate::contract::Boundary`].
//!
//! [`run`] walks [`Boundary::sequence`] for the plan's kind. The engine performs the
//! file-moving boundaries itself; the caller performs `DownloadComplete`, `Staged`,
//! `StagedInventoryVerified` and `LiveVerified` through [`Steps`]. Every
//! multi-entry step writes its complete planned entry list to the journal at
//! `BeforeStep`, and every entry is decided from disk, so a crash anywhere is
//! resolved by [`recover`]: roll forward once `LiveVerified` is journaled, otherwise
//! roll back to the previous complete installation. The installed-release record is
//! written only at `InstalledRecordCommitted`, after `LiveVerified`.
//!
//! `RollbackVerified` is decided from the journal and disk: every planned live
//! entry moved to `B` (or `L` moved to `K`) is back in place and every incoming
//! entry is back in `S`. Activation only renames, never rewrites, so this proves the
//! previous installation's bytes are what they were.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::journal::{
    canonical_root, clean_backup_path, confined, Direction, Entry, Journal, Paths, StepRecord,
    JOURNAL_VERSION,
};
use super::lock::OperationLock;
use super::preflight::{self, Host, SpaceNeeds};
use crate::contract::{
    Boundary, EntryOnDisk, ErrorCode, FaultInjector, FaultPoint, InjectedFault, LauncherError,
    OperationKind, PlannedCopy, PlannedRename, RelativePath, WriteGuard, DISPOSABLE_SENTINEL,
};

/// How often a multi-entry step rewrites its per-entry progress hint.
const PROGRESS_HINT_INTERVAL: Duration = Duration::from_secs(1);

/// The installed-release record change committed at `InstalledRecordCommitted`.
/// The value is the record State (#34) stores, carried verbatim in the journal so
/// that roll-forward after a restart can commit it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordChange {
    Set(serde_json::Value),
    Remove,
}

/// Where the installed-release record lives (#34; wired by #37). `commit` must be
/// idempotent: recovery repeats it if a crash hid whether it finished.
pub trait InstalledRecordSink {
    fn commit(&self, product_root: &Path, change: &RecordChange) -> Result<(), LauncherError>;
}

/// What the transaction does, decided by the caller (#37) before it opens. Paths
/// are relative to `L`, `S`, `B` or `K` as named.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    pub kind: OperationKind,
    /// Managed regular files moved `L` -> `B` (replaced or removed). Never player
    /// or unknown files.
    pub to_backup: Vec<RelativePath>,
    /// Uninstall: managed files whose bytes differ from the release, moved `L` -> `K`
    /// (the labelled backup) instead of `B`, so the player can still get them back.
    /// Install, update and repair: the release's retired files (BRODIABLO/Diablo#1226).
    #[serde(default)]
    pub to_keep: Vec<RelativePath>,
    /// Entries moved `S` -> `L`. Ignored by clean install, which moves `S` whole.
    pub to_live: Vec<RelativePath>,
    /// Clean install: recognised player files copied `K` -> new `L`.
    pub carry_forward: Vec<RelativePath>,
    /// Dirs in `L` removed after commit if they are empty (uninstall's managed
    /// dirs, required empty dirs the new release dropped).
    pub prune_if_empty: Vec<RelativePath>,
    pub record: RecordChange,
    pub space: SpaceNeeds,
}

/// The caller-owned boundaries. `perform` is called once for each of
/// `DownloadComplete`, `Staged`, `StagedInventoryVerified` and `LiveVerified` in the
/// kind's sequence. An error rolls the transaction back (return
/// [`ErrorCode::Cancelled`] to cancel); after `LiveVerified` nothing is asked.
pub trait Steps {
    fn perform(&mut self, boundary: Boundary, paths: &Paths) -> Result<(), LauncherError>;

    /// Physical inventory finalized by staging, before any live move is journaled.
    fn prepared_plan(&self) -> Option<&Plan> {
        None
    }
}

/// Injected dependencies. Production: [`crate::contract::NoFaults`],
/// [`preflight::SystemHost`] and the State record sink.
pub struct Context<'a> {
    pub injector: &'a dyn FaultInjector,
    pub host: &'a dyn Host,
    pub sink: &'a dyn InstalledRecordSink,
}

/// What [`recover`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recovery {
    /// No interrupted transaction.
    Nothing,
    /// The previous complete installation was restored.
    RolledBack,
    /// Activation had been verified; the new release was committed.
    RolledForward,
}

impl From<InjectedFault> for LauncherError {
    fn from(f: InjectedFault) -> Self {
        LauncherError::new(ErrorCode::Internal, f.to_string())
    }
}

/// Why a step stopped: a simulated crash (return at once, touch nothing) or an error.
enum Halt {
    Fault(InjectedFault),
    Error(LauncherError),
}

impl From<LauncherError> for Halt {
    fn from(e: LauncherError) -> Self {
        Halt::Error(e)
    }
}

fn recovery_required(why: impl std::fmt::Display) -> LauncherError {
    LauncherError::new(ErrorCode::RecoveryRequired, why.to_string())
}

/// `base` joined with a `/`-separated relative path, one component at a time
/// (verbatim `\\?\` paths do not accept `/`).
fn under(base: &Path, rel: &RelativePath) -> PathBuf {
    rel.as_str()
        .split('/')
        .fold(base.to_path_buf(), |p, c| p.join(c))
}

fn present(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok()
}

struct Tx<'a> {
    j: Journal,
    ctx: &'a Context<'a>,
}

impl Tx<'_> {
    fn check(&self, b: Boundary, p: FaultPoint) -> Result<(), Halt> {
        self.ctx.injector.check(b, p).map_err(Halt::Fault)
    }

    fn record(&self, b: Boundary) -> impl Iterator<Item = &Entry> {
        self.j
            .steps
            .iter()
            .filter(move |s| s.boundary == b)
            .flat_map(|s| &s.entries)
    }

    fn renames(&self, b: Boundary) -> impl Iterator<Item = &PlannedRename> {
        self.record(b).filter_map(|e| match e {
            Entry::Rename(r) => Some(r),
            _ => None,
        })
    }

    /// The undo of forward step `b`'s planned entries, last entry first.
    fn reversed(&self, b: Boundary) -> Vec<Entry> {
        let entries: Vec<_> = self.record(b).collect();
        entries
            .into_iter()
            .rev()
            .filter_map(Entry::reversed)
            .collect()
    }

    fn moved_files(&self) -> Vec<PathBuf> {
        let root = &self.j.paths.root;
        self.j
            .plan
            .to_backup
            .iter()
            .chain(&self.j.plan.to_keep)
            .map(|x| under(root, x))
            .collect()
    }

    /// Bytes the carry-forward copies write: new files, not renames (still in the live root here).
    fn carry_forward_bytes(&self) -> u64 {
        let root = &self.j.paths.root;
        (self.j.plan.carry_forward.iter())
            .filter_map(|x| std::fs::metadata(under(root, x)).ok())
            .map(|m| m.len())
            .sum()
    }

    /// The complete planned entry list of multi-entry step `b`.
    fn plan_entries(&self, b: Boundary) -> Result<Vec<Entry>, LauncherError> {
        let (p, plan) = (&self.j.paths, &self.j.plan);
        let keep = || {
            p.clean_backup.clone().ok_or_else(|| {
                LauncherError::new(ErrorCode::Internal, "clean install without backup path")
            })
        };
        let mut entries = Vec::new();
        let mpq = super::packed::path(&p.root);
        let swaps_mpq = plan.to_live.contains(&mpq)
            && plan.to_backup.contains(&mpq)
            && p.root.join(mpq.as_str()).is_file()
            && matches!(&plan.record, RecordChange::Set(record)
                if record.get("packed_archive").is_some_and(|v| !v.is_null()));
        match b {
            Boundary::LiveMovedToBackup => {
                for x in &plan.to_backup {
                    if swaps_mpq && x == &mpq {
                        continue;
                    }
                    let from = confined(&p.root, x)?;
                    let loose = x == &mpq
                        && plan.to_live.contains(&mpq)
                        && plan.kind == OperationKind::Update;
                    if !std::fs::symlink_metadata(&from)
                        .is_ok_and(|m| m.is_file() || (loose && super::journal::real_dir(&m)))
                    {
                        return Err(LauncherError::new(
                            ErrorCode::InventoryMismatch,
                            format!("managed file {x} is not a regular file in the live root"),
                        ));
                    }
                    let to = confined(&p.backup, x)?;
                    entries.push(Entry::Rename(PlannedRename { from, to }));
                }
                for x in &plan.to_keep {
                    let from = confined(&p.root, x)?;
                    if !std::fs::symlink_metadata(&from).is_ok_and(|m| m.is_file()) {
                        return Err(LauncherError::new(
                            ErrorCode::InventoryMismatch,
                            format!("managed file {x} is not a regular file in the live root"),
                        ));
                    }
                    let to = confined(&keep()?, x)?;
                    entries.push(Entry::Rename(PlannedRename { from, to }));
                }
            }
            Boundary::CleanInstallBackupMade => {
                let keep = keep()?;
                // Only a disposable root has the sentinel; a real mod folder (passed
                // as `<D2R>\mods\<folder>`) has none to carry into `S` (#137).
                let sentinel = p.root.join(DISPOSABLE_SENTINEL);
                if std::fs::symlink_metadata(&sentinel).is_ok_and(|m| m.is_file()) {
                    entries.push(Entry::Copy(PlannedCopy::plan(
                        sentinel,
                        p.staging.join(DISPOSABLE_SENTINEL),
                    )?));
                }
                entries.push(Entry::Rename(PlannedRename {
                    from: p.root.clone(),
                    to: keep,
                }));
            }
            Boundary::StagedMovedToLive if plan.kind == OperationKind::CleanInstall => {
                entries.push(Entry::Rename(PlannedRename {
                    from: p.staging.clone(),
                    to: p.root.clone(),
                }));
            }
            Boundary::StagedMovedToLive => {
                let mut made = HashSet::new();
                // First install at this location: the root itself is journaled too.
                if !present(&p.root) {
                    entries.push(Entry::MakeDir {
                        path: p.root.clone(),
                    });
                }
                for x in &plan.to_live {
                    if swaps_mpq && x == &mpq {
                        entries.push(Entry::SwapMpq { rollback: false });
                        continue;
                    }
                    let to = confined(&p.root, x)?;
                    // Live dirs this step creates are journaled so rollback removes them.
                    let mut missing: Vec<_> = to
                        .ancestors()
                        .skip(1)
                        .take_while(|d| *d != p.root && !present(d))
                        .map(Path::to_path_buf)
                        .collect();
                    missing.reverse();
                    for d in missing {
                        if made.insert(d.clone()) {
                            entries.push(Entry::MakeDir { path: d });
                        }
                    }
                    entries.push(Entry::Rename(PlannedRename {
                        from: confined(&p.staging, x)?,
                        to,
                    }));
                }
            }
            Boundary::PlayerFilesCarriedForward => {
                let keep = keep()?;
                for x in &plan.carry_forward {
                    let copy = PlannedCopy::plan(confined(&keep, x)?, confined(&p.root, x)?)?;
                    entries.push(Entry::Copy(copy));
                }
            }
            Boundary::NewEntriesRemovedFromLive => {
                entries = self.reversed(Boundary::StagedMovedToLive);
            }
            Boundary::BackupRestoredToLive => {
                entries = self.reversed(Boundary::LiveMovedToBackup);
                entries.extend(self.reversed(Boundary::CleanInstallBackupMade));
            }
            Boundary::CleanedUp => {
                // After rollback `L` is the old root again; stray temps went to `S` with the new tree.
                let forward = self.j.direction == Direction::Forward;
                for s in self.j.steps.iter().filter(|_| forward) {
                    for e in &s.entries {
                        if let Entry::Copy(c) = e {
                            if c.temp_is_reserved() {
                                entries.push(Entry::Delete {
                                    path: c.temp.clone(),
                                });
                            }
                        }
                    }
                }
                for path in [&p.staging, &p.backup, &p.archive] {
                    entries.push(Entry::Delete { path: path.clone() });
                }
                if self.j.direction == Direction::Forward {
                    let mut prune: Vec<_> = plan
                        .prune_if_empty
                        .iter()
                        .map(|x| confined(&p.root, x))
                        .collect::<Result<_, _>>()?;
                    prune.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
                    entries.extend(prune.into_iter().map(|path| Entry::RemoveDir { path }));
                } else if p.clean_backup.is_some() {
                    // Rolled back: the changed files are home again, so `K` is empty dirs.
                    entries.extend(
                        p.clean_backup
                            .iter()
                            .map(|path| Entry::Delete { path: path.clone() }),
                    );
                }
            }
            _ => unreachable!("{b:?} is not multi-entry"),
        }
        Ok(entries)
    }

    /// Performs boundary `b` with every fault point, then journals it as reached.
    fn step(&mut self, b: Boundary, steps: Option<&mut dyn Steps>) -> Result<(), Halt> {
        let first_live_mutation = matches!(
            b,
            Boundary::LiveMovedToBackup | Boundary::CleanInstallBackupMade
        );
        if first_live_mutation && self.j.direction == Direction::Forward {
            let needs = self.carry_forward_bytes();
            preflight::check(&self.j.paths, needs, &self.moved_files(), self.ctx.host)?;
        }
        if b.is_multi_entry() {
            let entries = self.plan_entries(b)?;
            self.j.steps.retain(|s| s.boundary != b);
            self.j.steps.push(StepRecord {
                boundary: b,
                entries: entries.clone(),
            });
            self.j.save()?;
            self.j.save_progress(b, 0)?;
            self.check(b, FaultPoint::BeforeStep)?;
            let mut saved = Instant::now();
            for (i, entry) in entries.iter().enumerate() {
                self.check(b, FaultPoint::BeforeEntry(i))?;
                match entry.on_disk_in(&self.j.paths) {
                    EntryOnDisk::NotDone => entry.apply(&self.j.paths)?,
                    EntryOnDisk::Done => {}
                    EntryOnDisk::Conflict => {
                        return Err(Halt::Error(recovery_required(format!(
                            "{b:?} entry {i} matches neither state on disk: {entry:?}"
                        ))))
                    }
                }
                self.check(b, FaultPoint::AfterEntry(i))?;
                // A diagnostics hint recovery never reads: a durable write per entry
                // cost ~9 ms each, minutes on a 30,000-file release (#307).
                if i + 1 == entries.len() || saved.elapsed() >= PROGRESS_HINT_INTERVAL {
                    self.j.save_progress(b, i + 1)?;
                    saved = Instant::now();
                }
                // Cleanup's few whole-folder deletes are no measure of its time.
                if b != Boundary::CleanedUp {
                    self.ctx.injector.files(i as u64 + 1, entries.len() as u64);
                }
            }
        } else {
            self.check(b, FaultPoint::BeforeStep)?;
            match b {
                Boundary::TransactionOpened | Boundary::RollbackStarted => {}
                Boundary::InstalledRecordCommitted => self
                    .ctx
                    .sink
                    .commit(&self.j.paths.root, &self.j.plan.record)?,
                Boundary::RollbackVerified => self.verify_rollback()?,
                _ => match steps {
                    Some(s) => {
                        s.perform(b, &self.j.paths)?;
                        if b == Boundary::StagedInventoryVerified {
                            if let Some(plan) = s.prepared_plan() {
                                self.j.plan = plan.clone();
                            }
                        }
                    }
                    None => {
                        return Err(Halt::Error(LauncherError::new(
                            ErrorCode::Internal,
                            format!("{b:?} cannot be performed during recovery"),
                        )))
                    }
                },
            }
        }
        self.check(b, FaultPoint::AfterStep)?;
        if b == Boundary::CleanedUp {
            self.j.close()?;
        } else {
            self.j.reached = Some(b);
            self.j.save()?;
        }
        Ok(())
    }

    fn verify_rollback(&self) -> Result<(), LauncherError> {
        if self
            .record(Boundary::StagedMovedToLive)
            .any(|entry| matches!(entry, Entry::SwapMpq { .. }))
            && (Entry::SwapMpq { rollback: true }).on_disk_in(&self.j.paths) != EntryOnDisk::Done
        {
            return Err(recovery_required(
                "the previous MPQ is not back in the live root",
            ));
        }
        let out_of_live: Vec<_> = self
            .renames(Boundary::LiveMovedToBackup)
            .chain(self.renames(Boundary::CleanInstallBackupMade))
            .collect();
        let restored: HashSet<_> = out_of_live.iter().map(|r| &r.from).collect();
        for r in &out_of_live {
            if r.on_disk() != EntryOnDisk::NotDone {
                return Err(recovery_required(format!(
                    "{} is not back in the live root",
                    r.from.display()
                )));
            }
        }
        for r in self.renames(Boundary::StagedMovedToLive) {
            if !present(&r.from) || (present(&r.to) && !restored.contains(&r.to)) {
                return Err(recovery_required(format!(
                    "{} is not back in staging",
                    r.to.display()
                )));
            }
        }
        Ok(())
    }

    /// `LiveVerified` is journaled: from here the transaction rolls forward.
    fn rolls_forward(&self) -> bool {
        self.j.direction == Direction::Forward
            && matches!(
                self.j.reached,
                Some(Boundary::LiveVerified | Boundary::InstalledRecordCommitted)
            )
    }

    fn finish_forward(&mut self) -> Result<(), Halt> {
        let seq = Boundary::sequence(self.j.kind);
        let next = self
            .j
            .reached
            .and_then(|r| seq.iter().position(|b| *b == r))
            .map_or(0, |i| i + 1);
        for &b in &seq[next..] {
            self.step(b, None)?;
        }
        Ok(())
    }

    /// Switches the journal to rollback (once) and resumes [`Boundary::ROLLBACK`]
    /// after the last rollback boundary reached.
    fn rollback(&mut self, reason: &str) -> Result<(), Halt> {
        if self.j.direction == Direction::Forward {
            self.j.direction = Direction::Rollback;
            self.j.rollback_reason = Some(reason.to_owned());
            self.j.save()?;
        }
        let next = self
            .j
            .reached
            .and_then(|r| Boundary::ROLLBACK.iter().position(|b| *b == r))
            .map_or(0, |i| i + 1);
        for &b in &Boundary::ROLLBACK[next..] {
            self.step(b, None)?;
        }
        Ok(())
    }
}

/// An error that stops recovery (or a rollback) leaves the journal for the next
/// recovery and is reported as [`ErrorCode::RecoveryRequired`].
fn stuck(h: Halt) -> LauncherError {
    match h {
        Halt::Fault(f) => f.into(),
        Halt::Error(e) if e.code == ErrorCode::RecoveryRequired => e,
        Halt::Error(e) => recovery_required(e),
    }
}

/// The error of a forward step whose rollback finished. A conflict found on disk is
/// [`ErrorCode::RecoveryRequired`] while the journal is open, but once rollback
/// verified the previous installation and closed the journal nothing needs
/// recovery: it is reported as [`ErrorCode::InventoryMismatch`] (#143).
fn rolled_back(e: LauncherError) -> LauncherError {
    if e.code != ErrorCode::RecoveryRequired {
        return e;
    }
    LauncherError::new(
        ErrorCode::InventoryMismatch,
        format!("{}; the previous installation was restored", e.message),
    )
}

/// Runs `plan` as one journaled transaction on `guard`'s root, which `lock` must
/// hold. Preflight runs first and again before the first live mutation; a refusal
/// there leaves the installation unchanged. On a failure before `LiveVerified` the
/// previous installation is restored and the failure returned (never as
/// [`ErrorCode::RecoveryRequired`], see [`rolled_back`]); if that restore
/// cannot finish, or a failure comes after `LiveVerified`, the result is
/// [`ErrorCode::RecoveryRequired`] and [`recover`] resolves it. An injected fault
/// returns at once, as if the process died.
pub fn run(
    guard: &WriteGuard,
    lock: &OperationLock,
    plan: Plan,
    steps: &mut dyn Steps,
    ctx: &Context,
) -> Result<(), LauncherError> {
    let root = guard.root();
    if lock.root() != root {
        return Err(LauncherError::new(
            ErrorCode::InvalidRequest,
            "the operation lock is for another product root",
        ));
    }
    if Journal::load(root)?.is_some() {
        return Err(recovery_required(
            "an interrupted transaction needs recovery",
        ));
    }
    let mut paths = Paths::for_root(root);
    if plan.kind == OperationKind::CleanInstall
        || (plan.kind != OperationKind::Adopt && !plan.to_keep.is_empty())
    {
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        paths.clean_backup = Some(clean_backup_path(root, secs));
    }
    let scratch = [&paths.staging, &paths.backup, &paths.archive];
    if let Some(left) = scratch
        .into_iter()
        .chain(&paths.clean_backup)
        .find(|p| present(p))
    {
        return Err(LauncherError::new(
            ErrorCode::InvalidRequest,
            format!("{} already exists", left.display()),
        ));
    }
    let mut tx = Tx {
        j: Journal {
            version: JOURNAL_VERSION,
            kind: plan.kind,
            paths,
            plan,
            direction: Direction::Forward,
            reached: None,
            rollback_reason: None,
            steps: Vec::new(),
        },
        ctx,
    };
    preflight::check(
        &tx.j.paths,
        tx.j.plan
            .space
            .total()
            .saturating_add(tx.carry_forward_bytes()),
        &tx.moved_files(),
        ctx.host,
    )?;
    tx.j.save()?;

    let mut forward = || -> Result<(), Halt> {
        for &b in Boundary::sequence(tx.j.kind) {
            tx.step(b, Some(&mut *steps))?;
        }
        Ok(())
    };
    match forward() {
        Ok(()) => Ok(()),
        Err(Halt::Fault(f)) => Err(f.into()),
        Err(Halt::Error(e)) if tx.rolls_forward() => Err(recovery_required(e)),
        Err(Halt::Error(e)) => match tx.rollback(&e.message) {
            Ok(()) => Err(rolled_back(e)),
            Err(h) => Err(stuck(h)),
        },
    }
}

/// Startup recovery for one product root, run before Play is enabled: resolves an
/// interrupted transaction to the complete previous installation or, when
/// `LiveVerified` was journaled, the complete new one. Takes the root's operation
/// lock itself. Idempotent; a crash during recovery is resolved by calling it again.
pub fn recover(product_root: &Path, ctx: &Context) -> Result<Recovery, LauncherError> {
    let root = canonical_root(product_root)?;
    let Some(peek) = Journal::load(&root)? else {
        return Ok(Recovery::Nothing);
    };
    // Mid clean install the root may be absent while `K` holds the sentinel.
    let guard = match &peek.paths.clean_backup {
        Some(keep) => WriteGuard::check_with_backup(&root, keep)?,
        None => WriteGuard::check(&root)?,
    };
    let _lock = OperationLock::acquire(&guard)?;
    let Some(j) = Journal::load(guard.root())? else {
        return Ok(Recovery::Nothing);
    };
    let mut tx = Tx { j, ctx };
    // A game started since the caller's check would hold managed files open;
    // refuse before touching anything, so the journal stays for a retry.
    let running = ctx.host.processes_using(&tx.moved_files());
    if !running.is_empty() {
        return Err(LauncherError::new(
            ErrorCode::GameRunning,
            running.join("; "),
        ));
    }
    if tx.rolls_forward() {
        tx.finish_forward().map_err(stuck)?;
        Ok(Recovery::RolledForward)
    } else {
        tx.rollback("restart recovery").map_err(stuck)?;
        Ok(Recovery::RolledBack)
    }
}

#[cfg(test)]
mod tests;
