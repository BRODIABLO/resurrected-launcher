//! PD2R's local MPQ is a physical representation of the same release inventory.
//! Only the managed files under `<mod>.mpq` enter the archive: `PD2Resurrected.mpq`
//! for Standard, `PD2RLeague.mpq` for Alpha League. The journal
//! owns the candidate and activation just as it owns other staged entries.

use std::path::Path;

use super::journal::Paths;
use super::plan::{Inspection, Request, Want};
use super::preserve::Digest;
use super::transaction::RecordChange;
use crate::alpha::LEAGUE;
use crate::catalog::{Ownership, ReleaseManifest};
use crate::contract::{ErrorCode, LauncherError, OperationKind, RelativePath};
use crate::state::{InstalledRelease, PackedArchive};

#[cfg(all(windows, feature = "packed-mpq"))]
mod storm;

/// The products that may pack, with their mod folders.
const PRODUCTS: [(&str, &str); 2] = [
    (LEAGUE.project, LEAGUE.standard_folder),
    (LEAGUE.product, LEAGUE.folder),
];
const WORK: &str = ".resurrected-mpq-work";
#[cfg(all(windows, feature = "packed-mpq"))]
const V1_LIMIT: u64 = 1 << 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Source {
    pub digest: Option<Digest>,
    pub reusable: bool,
}

pub(super) fn entry(path: &str) -> Option<&str> {
    let (outer, entry) = path.split_once('/')?;
    PRODUCTS
        .iter()
        .any(|(_, folder)| outer.eq_ignore_ascii_case(&format!("{folder}.mpq")))
        .then_some(entry)
}

/// The MPQ of the product root `root` (or of a manifest's mod folder): `<folder>.mpq`.
pub(crate) fn name(folder: impl AsRef<Path>) -> String {
    let folder = folder.as_ref();
    let folder = folder.file_name().unwrap_or(folder.as_os_str());
    format!("{}.mpq", folder.to_string_lossy())
}

pub(super) fn logical_manifest(m: &ReleaseManifest) -> bool {
    // Exclude player-editable defaults, custom directories, and settings that
    // must remain directly addressable by the launcher.
    let archive = name(m.mod_folder());
    let prefix = format!("{archive}/");
    PRODUCTS.contains(&(m.product_id.0.as_str(), m.mod_folder()))
        && !m.packs.is_empty()
        && m.inventory
            .files()
            .iter()
            .any(|f| entry(f.path.as_str()) == Some("modinfo.json"))
        && m.inventory.files().iter().all(|f| {
            entry(f.path.as_str()).is_none_or(|name| {
                f.path.as_str().starts_with(&prefix)
                    && (name == "modinfo.json" || name.starts_with("data/"))
                    && name.is_ascii()
                    && m.ownership_of(&f.path) == Ownership::Managed
            }) && !f.path.as_str().eq_ignore_ascii_case(&archive)
        })
        && m.inventory
            .empty_dirs()
            .iter()
            .all(|p| !p.as_str().eq_ignore_ascii_case(&archive) && entry(p.as_str()).is_none())
        && super::preserve::mandatory_settings(m).all(|s| entry(s.file.as_str()).is_none())
}

/// Older plugin builds expect loose tables. Keep them on their original path.
pub(crate) fn supported(m: &ReleaseManifest) -> bool {
    let version = m
        .display_version
        .split(['-', '+'])
        .next()
        .unwrap_or_default();
    let mut parts = version.split('.').map(str::parse::<u32>);
    matches!((parts.next(), parts.next(), parts.next(), parts.next()),
        (Some(Ok(major)), Some(Ok(minor)), Some(Ok(_)), None) if (major, minor) >= (0, 8))
        && cfg!(all(windows, feature = "packed-mpq"))
        && logical_manifest(m)
        && m.inventory.files().iter().any(|file| {
            file.path.as_str() == "d2rloader/packed-mpq-v1.txt"
                && m.ownership_of(&file.path) == Ownership::Managed
        })
}

pub(super) fn loose_compatible(m: &ReleaseManifest) -> bool {
    m.inventory
        .files()
        .iter()
        .all(|f| entry(f.path.as_str()).is_none() || m.ownership_of(&f.path) == Ownership::Managed)
}

pub(super) fn requested(req: &Request, root: &Path, source: Option<Source>) -> bool {
    match req.kind {
        OperationKind::Install => {
            supported(req.release)
                && std::fs::symlink_metadata(root.join(name(root)))
                    .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        }
        OperationKind::Update => {
            source.is_some()
                || (supported(req.release) && req.installed.is_some_and(loose_compatible))
        }
        OperationKind::Repair => source.is_some(),
        _ => false,
    }
}

// A directory rename moves even unlisted files. Reject links, unknown names and
// non-Unicode entries (the normal preservation walk deliberately skips them).
// Run again in rollback storage before anything in it may be discarded.
pub(super) fn check_tree(
    root: &Path,
    installed: &ReleaseManifest,
    backup: Option<&[(String, Want)]>,
) -> Result<(), LauncherError> {
    use std::{collections::HashSet, fs};
    let mut names = HashSet::new();
    let mut dirs = HashSet::new();
    for file in installed.inventory.files() {
        if let Some(name) = entry(file.path.as_str()) {
            if installed.ownership_of(&file.path) != Ownership::Managed {
                return Err(failure(
                    "Player files inside the loose mod require a loose installation",
                ));
            }
            for (i, _) in name.match_indices('/') {
                dirs.insert(name[..i].to_ascii_lowercase());
            }
            names.insert(name.to_ascii_lowercase());
        }
    }
    // A missing file may be supplied by a pack. A new file appearing in its
    // place during assembly was never inspected and must force rollback.
    if let Some(expected) = backup {
        names = expected
            .iter()
            .filter_map(|(p, _)| entry(p).map(str::to_ascii_lowercase))
            .collect();
    }
    let archive = name(installed.mod_folder());
    let base = root.join(&archive);
    let mut pending = vec![base.clone()];
    while let Some(dir) = pending.pop() {
        let io = |e| super::journal::io_error("checking loose content", &dir, e);
        if !super::journal::real_dir(&fs::symlink_metadata(&dir).map_err(io)?) {
            return Err(failure("Expected a regular loose content directory"));
        }
        for item in fs::read_dir(&dir).map_err(io)? {
            let item = item.map_err(io)?;
            let path = item.path();
            let name = path
                .strip_prefix(&base)
                .unwrap()
                .to_str()
                .ok_or_else(|| failure("Unrecognized name in loose mod"))?
                .replace('\\', "/")
                .to_ascii_lowercase();
            let meta = item.metadata().map_err(io)?;
            if super::journal::real_dir(&meta) && dirs.remove(&name) {
                pending.push(path);
            } else if !meta.is_file() || !names.remove(&name) {
                return Err(failure(format!(
                    "Move the custom override {archive}/{name} outside the mod before updating"
                )));
            }
        }
    }
    Ok(())
}

pub(super) fn path(root: &Path) -> RelativePath {
    RelativePath::new(name(root)).expect("a product root names a valid MPQ path")
}

pub(super) fn digest(archive: PackedArchive) -> Digest {
    (archive.size, *archive.sha256.as_bytes())
}

pub(super) fn failure(message: impl Into<String>) -> LauncherError {
    LauncherError::new(ErrorCode::InventoryMismatch, message)
}

pub(super) enum Preparation {
    Unchanged,
    Packed(Metrics),
    SeedFallback(LauncherError),
    LooseFallback(LauncherError),
}

pub(super) fn prepare(
    req: &Request,
    paths: &Paths,
    inspection: &mut Inspection,
    seed_mpq: Option<&super::reuse::SeedMpq>,
    cancel: &std::sync::atomic::AtomicBool,
    host: &dyn super::preflight::Host,
    progress: &dyn crate::contract::FaultInjector,
) -> Result<Preparation, LauncherError> {
    if !requested(req, &paths.root, inspection.packed_source) {
        return Ok(Preparation::Unchanged);
    }
    let scratch = paths.staging.join(WORK);
    // create_dir refuses a collision with any staged release entry.
    std::fs::create_dir(&scratch).map_err(|e| super::journal::io_error("creating", &scratch, e))?;
    let archive = name(&paths.root);
    let candidate = scratch.join(&archive);
    let built = match seed_mpq {
        Some(seed) => patch(req, paths, seed, &candidate, cancel, host, progress),
        None => build(
            req,
            paths,
            inspection.packed_source,
            &candidate,
            cancel,
            host,
            progress,
        ),
    };
    let (receipt, metrics) = match built {
        Ok(result) => result,
        Err(error) => {
            std::fs::remove_dir_all(&scratch)
                .map_err(|e| super::journal::io_error("removing", &scratch, e))?;
            if error.code == ErrorCode::Cancelled {
                return Err(error);
            }
            if seed_mpq.is_some() {
                return Ok(Preparation::SeedFallback(error));
            }
            return if req.kind == OperationKind::Install {
                Ok(Preparation::LooseFallback(error))
            } else {
                Err(error)
            };
        }
    };

    let RecordChange::Set(value) = &mut inspection.plan.record else {
        return Err(failure(
            "packed staging requires an installed-release record",
        ));
    };
    let mut record: InstalledRelease =
        serde_json::from_value(value.clone()).map_err(|e| failure(e.to_string()))?;
    record.packed_archive = Some(receipt);
    *value = serde_json::to_value(record).map_err(|e| failure(e.to_string()))?;

    let staged_content = paths.staging.join(&archive);
    if staged_content.is_dir() {
        // The staged inventory has already been verified and contains only pack members.
        std::fs::remove_dir_all(&staged_content)
            .map_err(|e| super::journal::io_error("removing", &staged_content, e))?;
    }
    std::fs::rename(&candidate, &staged_content)
        .map_err(|e| super::journal::io_error("activating in staging", &candidate, e))?;
    std::fs::remove_dir(&scratch).map_err(|e| super::journal::io_error("removing", &scratch, e))?;

    let plan = &mut inspection.plan;
    plan.to_live.retain(|p| entry(p.as_str()).is_none());
    plan.to_backup.retain(|p| entry(p.as_str()).is_none());
    plan.prune_if_empty
        .retain(|p| entry(p.as_str()).is_none() && p.as_str() != archive);
    plan.to_live.push(path(&paths.root));
    inspection
        .expect
        .retain(|(p, _)| entry(p).is_none() && *p != archive);
    inspection
        .expect
        .push((archive.clone(), Want::File(digest(receipt))));
    if inspection.loose_tree {
        // One same-volume rename keeps the complete previous tree recoverable.
        plan.to_backup.push(path(&paths.root));
    } else {
        inspection.expect_backup.retain(|(p, _)| entry(p).is_none());
    }
    Ok(Preparation::Packed(metrics))
}

#[derive(Debug)]
pub(super) struct Metrics {
    pub bytes: u64,
    pub assembly: std::time::Duration,
    pub verification: std::time::Duration,
    pub method: &'static str,
}

#[cfg(all(windows, feature = "packed-mpq"))]
use storm::{build, patch};
#[cfg(all(windows, feature = "packed-mpq"))]
pub(crate) use storm::{read_member, unpack};

#[cfg(not(all(windows, feature = "packed-mpq")))]
pub(crate) fn read_member(_: &Path, _: &str) -> Result<Vec<u8>, LauncherError> {
    Err(failure(
        "this launcher build does not include local MPQ support",
    ))
}

#[cfg(not(all(windows, feature = "packed-mpq")))]
pub(crate) fn unpack(
    _: &Path,
    _: &[(&str, std::path::PathBuf, u64)],
    _: &std::sync::atomic::AtomicBool,
) -> Result<(), LauncherError> {
    Err(failure(
        "this launcher build does not include local MPQ support",
    ))
}

#[cfg(not(all(windows, feature = "packed-mpq")))]
fn build(
    _: &Request,
    _: &Paths,
    _: Option<Source>,
    _: &Path,
    _: &std::sync::atomic::AtomicBool,
    _: &dyn super::preflight::Host,
    _: &dyn crate::contract::FaultInjector,
) -> Result<(PackedArchive, Metrics), LauncherError> {
    Err(failure(
        "this launcher build does not include local MPQ support",
    ))
}

#[cfg(not(all(windows, feature = "packed-mpq")))]
fn patch(
    _: &Request,
    _: &Paths,
    _: &super::reuse::SeedMpq,
    _: &Path,
    _: &std::sync::atomic::AtomicBool,
    _: &dyn super::preflight::Host,
    _: &dyn crate::contract::FaultInjector,
) -> Result<(PackedArchive, Metrics), LauncherError> {
    Err(failure(
        "this launcher build does not include local MPQ support",
    ))
}

#[cfg(all(test, windows, feature = "packed-mpq"))]
mod tests {
    use super::*;
    use crate::contract::{NoFaults, Sha256Digest};
    use crate::install::reuse::SeedMpq;
    use std::collections::BTreeSet;
    use std::io;
    use std::sync::atomic::AtomicBool;

    struct NoSpace;
    impl super::super::preflight::Host for NoSpace {
        fn free_space(&self, _: &Path) -> io::Result<u64> {
            Ok(0)
        }
        fn processes_using(&self, _: &[std::path::PathBuf]) -> Vec<String> {
            Vec::new()
        }
    }

    fn fixture_manifest() -> ReleaseManifest {
        use sha2::{Digest as _, Sha256};
        let sha_hex = "02".repeat(32);
        let modinfo_len = crate::alpha::ALPHA_MODINFO.len();
        let identity = format!(
            "d2r-pack-content-v1\nPD2RLeague.mpq/modinfo.json\t{modinfo_len}\t{sha_hex}\nd2rloader/packed-mpq-v1.txt\t1\t{sha_hex}\n"
        );
        let content_id: String = Sha256::digest(identity.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let url = format!(
            "https://github.com/synpoox/pd2-resurrected/releases/download/v0.8.1/pack-{content_id}.7z"
        );
        let raw = serde_json::json!({
            "schema_version": 4,
            "product_id": "pd2r-alpha",
            "release_id": "pd2r-alpha-0.8.1",
            "display_version": "0.8.1",
            "release_date": "2026-11-01",
            "status": "alpha",
            "release_notes": "Unit test fixture.",
            "min_launcher_version": "0.1.0",
            "install_root": "mods/PD2RLeague",
            "packs": [
                {
                    "name": "core",
                    "content_id": content_id,
                    "archive": {
                        "url": url,
                        "format": "7z",
                        "size": 128,
                        "sha256": sha_hex,
                        "file_count": 2,
                        "total_size": modinfo_len + 1
                    }
                }
            ],
            "files": [
                {
                    "path": "PD2RLeague.mpq/modinfo.json",
                    "size": modinfo_len,
                    "sha256": sha_hex,
                    "ownership": "managed",
                    "pack": 0
                },
                {
                    "path": "d2rloader/packed-mpq-v1.txt",
                    "size": 1,
                    "sha256": sha_hex,
                    "ownership": "managed",
                    "pack": 0
                }
            ],
            "empty_dirs": [],
            "compatibility": {
                "game_builds": [
                    {
                        "build": "3.4.95032",
                        "platform": "windows_x64",
                        "executable": "D2R.exe",
                        "size": 1,
                        "sha256": sha_hex
                    }
                ],
                "loader_versions": ["1.3.1-beta"],
                "loader_builds": [
                    {
                        "version": "1.3.1-beta",
                        "file": "D2RLoader.exe",
                        "size": 1,
                        "sha256": sha_hex
                    }
                ],
                "required_settings": []
            },
            "saves": {
                "folder": "PD2RLeague",
                "save_breaking": false,
                "incompatibility_notice": null
            }
        });
        ReleaseManifest::parse(&serde_json::to_vec(&raw).unwrap()).unwrap()
    }

    fn empty_inspection(kind: OperationKind) -> Inspection {
        Inspection {
            retired: Vec::new(),
            plan: super::super::transaction::Plan {
                kind,
                to_backup: vec![],
                to_live: vec![],
                to_keep: vec![],
                carry_forward: vec![],
                prune_if_empty: vec![],
                record: RecordChange::Remove,
                space: super::super::preflight::SpaceNeeds {
                    download: 0,
                    staging: 0,
                    recovery_copy: 0,
                },
            },
            packs: vec![],
            preserved: vec![],
            backup_only: vec![],
            settings_reset: vec![],
            kept: 0,
            conflicts: vec![],
            expect: vec![],
            expect_backup: vec![],
            files: Default::default(),
            packed_source: None,
            loose_tree: false,
        }
    }

    #[test]
    fn insufficient_space_routes_seed_fast_path_through_seed_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("mods/PD2RLeague");
        let staging = dir.path().join("staging");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&staging).unwrap();
        let paths = Paths {
            root,
            staging,
            backup: dir.path().join("backup"),
            archive: dir.path().join("archive.7z"),
            clean_backup: None,
        };
        let manifest = fixture_manifest();
        let req = Request {
            kind: OperationKind::Install,
            d2r: dir.path(),
            release: &manifest,
            release_sha256: Sha256Digest::from_bytes([1; 32]).unwrap(),
            installed: None,
            earlier: &[],
            consent_clean_install: false,
        };
        let seed_mpq = SeedMpq {
            path: dir.path().join("missing.mpq"),
            receipt: PackedArchive {
                size: 32,
                sha256: Sha256Digest::from_bytes([3; 32]).unwrap(),
            },
            replace: vec![],
            deferred: BTreeSet::new(),
        };
        let cancel = AtomicBool::new(false);

        // Seeded fast path hitting InsufficientSpace returns SeedFallback so ops.rs
        // runs fill_deferred and falls back to prepare(None).
        let mut insp = empty_inspection(OperationKind::Install);
        let res = prepare(
            &req,
            &paths,
            &mut insp,
            Some(&seed_mpq),
            &cancel,
            &NoSpace,
            &NoFaults,
        )
        .unwrap();
        match res {
            Preparation::SeedFallback(e) => assert_eq!(e.code, ErrorCode::InsufficientSpace),
            _ => panic!("expected SeedFallback on seeded InsufficientSpace"),
        }
        assert!(!paths.staging.join(WORK).exists());

        // Subsequent prepare(None) on Install still falls back to loose files.
        let mut insp = empty_inspection(OperationKind::Install);
        let res = prepare(&req, &paths, &mut insp, None, &cancel, &NoSpace, &NoFaults).unwrap();
        match res {
            Preparation::LooseFallback(e) => assert_eq!(e.code, ErrorCode::InsufficientSpace),
            _ => panic!("expected LooseFallback on Install InsufficientSpace"),
        }

        // Update with InsufficientSpace on prepare(None) still returns an error.
        let update_req = Request {
            kind: OperationKind::Update,
            installed: Some(&manifest),
            ..req
        };
        let mut insp = empty_inspection(OperationKind::Update);
        let err = match prepare(
            &update_req,
            &paths,
            &mut insp,
            None,
            &cancel,
            &NoSpace,
            &NoFaults,
        ) {
            Err(e) => e,
            Ok(_) => panic!("expected Err on Update InsufficientSpace"),
        };
        assert_eq!(err.code, ErrorCode::InsufficientSpace);

        // Cancellation is never masked by SeedFallback.
        cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        let mut insp = empty_inspection(OperationKind::Install);
        let err = match prepare(
            &req,
            &paths,
            &mut insp,
            Some(&seed_mpq),
            &cancel,
            &NoSpace,
            &NoFaults,
        ) {
            Err(e) => e,
            Ok(_) => panic!("expected Cancelled error"),
        };
        assert_eq!(err.code, ErrorCode::Cancelled);
    }
}
