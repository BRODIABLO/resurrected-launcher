//! Private matched Standard staging (#340): an operator-only, offline route that
//! installs one unpublished Standard release, pinned at build time beside its
//! matching Alpha release, through the ordinary verified install transaction into
//! a clean D2R folder recorded in an isolated launcher data folder. The private
//! launcher built with the same pins then reads that record and provisions the
//! matching Alpha on its first eligible Play (#338).
//!
//! Every shipped build pins nothing: the flag then refuses before reading or
//! writing anything, and the launcher keeps its ordinary data folder.
//!
//! A private build is a separate app (#340 review): its own Tauri identifier
//! ([`PRIVATE_IDENTIFIER`], enforced at startup by [`check_identifier`]), so
//! single instance, the AppUserModelID, the Run value and WebView2 storage never
//! reach the personal launcher; its data folder must not overlap personal data
//! ([`isolated`]); it never self-updates or starts with Windows, and Standard
//! Play needs a disposable Windows profile ([`refuse_personal_profile`]).

use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::alpha::refused;
use super::alpha_install::{not_installed, read_manifest, release_changed, STAGED_ARCHIVE};
use super::alpha_install::{ALPHA_MANIFEST_SHA256, STAGED_MANIFEST};
use super::operations::{locked, GameAware, Launcher};
use crate::alpha::{self, STANDARD_PRODUCT};
use crate::catalog::{manifest_identity, ReleaseManifest};
use crate::contract::{
    ErrorCode, FaultInjector, LauncherError, NoFaults, OperationKind, ProductId, Sha256Digest,
};
use crate::install::download::{io_error, Downloader};
use crate::install::journal::{canonical_root, refuse_pending_journal, write_atomic, Journal};
use crate::install::ops::{self, Env};
use crate::install::plan::{self, Request};
use crate::install::transaction::RecordChange;
use crate::state::InstalledRelease;

/// The identifier of every shipped build (`tauri.conf.json`).
pub const PUBLIC_IDENTIFIER: &str = "com.brodiablo.pd2rx.launcher";
/// The identifier a private build must carry (`tauri.private.conf.json`).
pub const PRIVATE_IDENTIFIER: &str = "com.projectd2r.launcher.private";
/// Marker file under `<Saved Games>\Diablo II Resurrected` that a disposable
/// Windows profile holds; private Standard Play refuses without it.
pub const DISPOSABLE_MARKER: &str = "PD2R-PRIVATE-REHEARSAL";
/// Durable proof, in [`STAGING_DIR`], that a pending journal is this stage's own.
const CLAIM: &str = "stage-claim.json";

/// The command-line flag: stage, log the outcome, exit. Nothing else starts.
pub const FLAG: &str = "--stage-private-standard";
/// SHA-256 of the one staged Standard manifest this build may install.
pub const STANDARD_MANIFEST_SHA256: Option<&str> = option_env!("PROJECT_STANDARD_MANIFEST_SHA256");
/// Absolute launcher data folder of a private build, used instead of the
/// per-user one so staging and the private launcher never touch personal state.
pub const DATA_DIR: Option<&str> = option_env!("PROJECT_PRIVATE_DATA_DIR");
/// Staged Standard inputs, `manifest.json` and `archive.7z`, in the data folder.
pub const STAGING_DIR: &str = "standard-staging";

/// The launcher data folder: [`DATA_DIR`] when pinned, else `default`. A pin that
/// is not absolute fails startup rather than fall back to personal state.
pub fn data_dir(default: PathBuf) -> Result<PathBuf, String> {
    match DATA_DIR {
        None => Ok(default),
        Some(d) if Path::new(d).is_absolute() => Ok(PathBuf::from(d)),
        Some(d) => Err(format!("PROJECT_PRIVATE_DATA_DIR {d} is not absolute")),
    }
}

/// Whether this is a private build (its data folder is pinned).
pub fn private() -> bool {
    DATA_DIR.is_some()
}

/// Whether this process was started to stage.
pub fn requested() -> bool {
    std::env::args().skip(1).any(|a| a == FLAG)
}

/// A private build must run as [`PRIVATE_IDENTIFIER`] and a shipped one never
/// does, so neither shares single instance, AUMID, Run value or app data.
pub fn check_identifier(private: bool, identifier: &str) -> Result<(), String> {
    match (private, identifier == PRIVATE_IDENTIFIER) {
        (true, false) => Err(format!(
            "a private build must be built with tauri.private.conf.json (identifier {PRIVATE_IDENTIFIER}), not {identifier}"
        )),
        (false, true) => Err(format!("{PRIVATE_IDENTIFIER} is only for private builds")),
        _ => Ok(()),
    }
}

/// Refuses a private data folder equal to, inside or containing any `personal`
/// folder, or with `..` in it. Compared case-insensitively, as Windows does.
pub fn isolated(data: &Path, personal: &[PathBuf]) -> Result<(), String> {
    let parts = |p: &Path| -> Vec<String> {
        p.components()
            .filter(|c| !matches!(c, Component::CurDir))
            .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
            .collect()
    };
    if data.components().any(|c| c == Component::ParentDir) {
        return Err(format!("{} must not contain ..", data.display()));
    }
    let d = parts(data);
    for p in personal {
        let p2 = parts(p);
        if d.starts_with(&p2) || p2.starts_with(&d) {
            return Err(format!(
                "the private data folder {} overlaps personal data {}",
                data.display(),
                p.display()
            ));
        }
    }
    Ok(())
}

/// Private Standard Play writes game-controlled saves into the Windows
/// profile's Saved Games: refuse unless that profile is marked disposable.
pub fn refuse_personal_profile(
    private: bool,
    saved_games: std::io::Result<PathBuf>,
) -> Result<(), LauncherError> {
    if !private {
        return Ok(());
    }
    let marked = saved_games.is_ok_and(|s| {
        fs::symlink_metadata(s.join("Diablo II Resurrected").join(DISPOSABLE_MARKER))
            .is_ok_and(|m| m.is_file())
    });
    if marked {
        Ok(())
    } else {
        Err(refuse(
            ErrorCode::InvalidRequest,
            format!("a private build plays Standard only in a disposable Windows profile marked with Saved Games\\Diablo II Resurrected\\{DISPOSABLE_MARKER}"),
        ))
    }
}

/// Holds the private build's single-instance mutex for this staging process, so
/// staging never forwards to a running launcher (which would exit 0 without
/// staging) and no private launcher starts meanwhile. `Err` is the exit code:
/// 2 not a private build, 3 a private launcher or stage already runs.
pub fn exclusive(identifier: &str) -> Result<(), i32> {
    if pins().is_none() {
        eprintln!("{FLAG}: this build stages nothing");
        return Err(2);
    }
    // The name tauri-plugin-single-instance 2.5 uses on Windows.
    if super::winapi::hold_named_mutex(&format!("{identifier}-sim")) {
        Ok(())
    } else {
        eprintln!("{FLAG}: the private launcher or another stage is running; quit it first");
        Err(3)
    }
}

/// The proof [`Launcher::stage_private_standard`] writes durably before its
/// transaction opens. A pending journal is recovered only when its install
/// record is for this claim's root, product and pin and was planned after it.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Claim {
    root: PathBuf,
    product: ProductId,
    manifest_sha256: Sha256Digest,
    at: u64,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// `Ok` only when `root`'s pending journal is this stage's own transaction;
/// anything unknown, malformed or unclaimed refuses and is left as is.
fn own_journal(
    claim: &Path,
    root: &Path,
    d2r: &Path,
    product: &ProductId,
    pin: &Sha256Digest,
    release_id: &str,
) -> Result<(), LauncherError> {
    let foreign = |why: &str| {
        refuse(
            ErrorCode::RecoveryRequired,
            format!(
                "{} has an interrupted transaction this stage did not start ({why}); recover it with the launcher that did",
                root.display()
            ),
        )
    };
    // Journals record the canonical root, as the transaction spells it.
    let journal =
        Journal::load(&canonical_root(root)?)?.ok_or_else(|| foreign("no readable journal"))?;
    let claim: Claim = fs::read(claim)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .ok_or_else(|| foreign("no stage claim"))?;
    let RecordChange::Set(value) = &journal.plan.record else {
        return Err(foreign("not an install"));
    };
    let record: InstalledRelease =
        serde_json::from_value(value.clone()).map_err(|_| foreign("unknown record"))?;
    let ours = journal.kind == OperationKind::Install
        && claim.root == d2r
        && claim.product == *product
        && claim.manifest_sha256 == *pin
        && record.product_id == *product
        && record.manifest_sha256 == *pin
        && record.release_id == release_id
        && record.d2r_location.as_deref() == Some(d2r)
        && record.installed_at >= claim.at;
    if ours {
        Ok(())
    } else {
        Err(foreign(
            "its release, folder or time is not this stage's claim",
        ))
    }
}

fn remove_claim(claim: &Path) -> Result<(), LauncherError> {
    match fs::remove_file(claim) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(io_error("removing", claim, e)),
        _ => Ok(()),
    }
}

/// Both manifest pins and the private data folder, or `None` (every shipped build).
fn pins() -> Option<(Sha256Digest, Sha256Digest)> {
    DATA_DIR?;
    Some((
        STANDARD_MANIFEST_SHA256?.parse().ok()?,
        ALPHA_MANIFEST_SHA256?.parse().ok()?,
    ))
}

/// Runs the stage for the started process and returns its exit code: 0 staged,
/// 1 refused, 2 not a private staging build. The outcome goes to the private
/// data folder's log; an unpinned build writes nothing.
pub fn run(launcher: &Arc<Launcher>, data: &Path) -> i32 {
    let Some((standard, alpha)) = pins() else {
        eprintln!("{FLAG}: this build stages nothing");
        return 2;
    };
    let outcome = launcher.stage_private_standard(
        standard,
        alpha,
        &data.join(STAGING_DIR),
        &data.join("alpha").join("staging"),
    );
    let (line, code) = match &outcome {
        Ok(release) => (
            format!("private stage: {release} installed and verified"),
            0,
        ),
        Err(e) => (
            format!("private stage refused ({:?}): {}", e.code, e.message),
            1,
        ),
    };
    eprintln!("{line}");
    if let Ok(state) = locked(&launcher.state) {
        state.log(&line);
    }
    code
}

fn refuse(code: ErrorCode, why: impl Into<String>) -> LauncherError {
    LauncherError::new(code, why)
}

impl Launcher {
    /// Installs the pinned Standard from `staging` into the selected D2R folder
    /// and returns its release id. Before any write: both staged manifests
    /// against their pins, the matching pair (`alpha::check_release`), a plain
    /// staged archive, then under the operation reservation the Alpha game build
    /// and no game running. Refuses a state with any installed record and a
    /// Standard folder with content, so it never replaces or adopts anything;
    /// only its own interrupted stage (a pending journal its durable claim
    /// binds, [`own_journal`]) is recovered first. The archive is only copied
    /// locally and checked against the manifest's size and SHA-256 before
    /// extraction: no network path.
    pub(super) fn stage_private_standard(
        self: &Arc<Self>,
        pin: Sha256Digest,
        alpha_pin: Sha256Digest,
        staging: &Path,
        alpha_staging: &Path,
    ) -> Result<String, LauncherError> {
        self.stage_with(pin, alpha_pin, staging, alpha_staging, &NoFaults)
    }

    /// [`Self::stage_private_standard`] with a fault injector, for crash tests.
    pub(super) fn stage_with(
        self: &Arc<Self>,
        pin: Sha256Digest,
        alpha_pin: Sha256Digest,
        staging: &Path,
        alpha_staging: &Path,
        injector: &dyn FaultInjector,
    ) -> Result<String, LauncherError> {
        let product = ProductId(STANDARD_PRODUCT.to_owned());
        let bytes = read_manifest(&staging.join(STAGED_MANIFEST), &pin)?;
        let manifest = ReleaseManifest::parse(&bytes)?;
        let alpha_manifest = ReleaseManifest::parse(&read_manifest(
            &alpha_staging.join(STAGED_MANIFEST),
            &alpha_pin,
        )?)?;
        // Also refuses unless the products are Alpha and Standard.
        alpha::check_release(&alpha_manifest, &manifest).map_err(refused)?;
        let archive = staging.join(STAGED_ARCHIVE);
        if !fs::symlink_metadata(&archive).is_ok_and(|m| m.is_file()) {
            return Err(not_installed("no staged Standard archive"));
        }

        let cancel = Arc::new(AtomicBool::new(false));
        let _reserved = self.reserve_alpha(&product, &cancel)?;
        let d2r = self.d2r_root(
            &*locked(&self.state)?,
            &ProductId(STANDARD_PRODUCT.to_owned()),
        )?;
        alpha::check_game_build(&d2r, &alpha_manifest).map_err(refused)?;
        self.refuse_running_game(&d2r)?;
        let host = GameAware {
            host: &*self.host,
            game: &*self.game,
            d2r: &d2r,
        };
        let root = plan::product_root(&d2r, &manifest);
        let identity = manifest_identity(&product, &manifest.release_id);

        // Only this stage's own interrupted transaction is recovered; any other
        // journal (a public Standard, or one it cannot read) is never touched.
        let claim = staging.join(CLAIM);
        if refuse_pending_journal(&root).is_err() {
            own_journal(&claim, &root, &d2r, &product, &pin, &manifest.release_id)?;
            let env = Env {
                downloader: &self.downloader,
                seven_zip: &self.seven_zip,
                state: &self.state,
                host: &host,
                injector,
                cancel: &cancel,
            };
            ops::recover(&env, &d2r, &manifest)?;
        }
        // No transaction is pending now, so a leftover claim proves nothing.
        remove_claim(&claim)?;
        {
            let state = locked(&self.state)?;
            if let [r] = state.installed_releases() {
                if r.product_id == product
                    && r.manifest_sha256 == pin
                    && r.verified
                    && r.is_at(&d2r)
                {
                    // Rolled forward: the interrupted stage finished.
                    return Ok(r.release_id.clone());
                }
            }
            if !state.installed_releases().is_empty() {
                return Err(refuse(
                    ErrorCode::InvalidRequest,
                    "the private launcher data already holds an installed release; stage only into fresh data",
                ));
            }
        }
        let has_content = match fs::symlink_metadata(&root) {
            Err(_) => false,
            Ok(m) if m.is_dir() => fs::read_dir(&root)
                .map_err(|e| crate::install::download::io_error("reading", &root, e))?
                .next()
                .is_some(),
            Ok(_) => true,
        };
        if has_content {
            return Err(refuse(
                ErrorCode::InventoryMismatch,
                format!(
                    "{} already has content; stage only into a D2R folder without Standard",
                    root.display()
                ),
            ));
        }

        // Readiness and Alpha preflight read the installed manifest from the cache.
        {
            let mut state = locked(&self.state)?;
            match state.cached(&identity) {
                Some(c) if c.sha256 == pin => {}
                Some(_) => return Err(release_changed(&manifest.release_id)),
                None => {
                    state.put_cached(&identity, &bytes)?;
                }
            }
        }
        let downloader = Downloader::local(archive);
        let env = Env {
            downloader: &downloader,
            seven_zip: &self.seven_zip,
            state: &self.state,
            host: &host,
            injector,
            cancel: &cancel,
        };
        let proof = Claim {
            root: d2r.clone(),
            product: product.clone(),
            manifest_sha256: pin,
            at: now(),
        };
        let proof = serde_json::to_vec(&proof)
            .map_err(|e| LauncherError::new(ErrorCode::Internal, e.to_string()))?;
        write_atomic(&claim, &proof).map_err(|e| io_error("writing", &claim, e))?;
        let result = ops::run(
            &env,
            &Request {
                kind: OperationKind::Install,
                d2r: &d2r,
                release: &manifest,
                release_sha256: pin,
                installed: None,
                earlier: &[],
                consent_clean_install: false,
            },
        );
        // The claim stays only while its own journal is pending.
        if refuse_pending_journal(&root).is_ok() {
            remove_claim(&claim)?;
        }
        result?;
        Ok(manifest.release_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifiers_keep_private_and_shipped_builds_apart() {
        let conf = |f: &str| -> serde_json::Value {
            let p = Path::new(env!("CARGO_MANIFEST_DIR")).join(f);
            serde_json::from_slice(&fs::read(p).unwrap()).unwrap()
        };
        assert_eq!(conf("tauri.conf.json")["identifier"], PUBLIC_IDENTIFIER);
        assert_eq!(
            conf("tauri.private.conf.json")["identifier"],
            PRIVATE_IDENTIFIER
        );
        assert!(check_identifier(false, PUBLIC_IDENTIFIER).is_ok());
        assert!(check_identifier(true, PRIVATE_IDENTIFIER).is_ok());
        assert!(check_identifier(true, PUBLIC_IDENTIFIER).is_err());
        assert!(check_identifier(false, PRIVATE_IDENTIFIER).is_err());
    }

    #[test]
    fn private_data_must_not_overlap_personal_data() {
        let personal = [
            PathBuf::from(r"C:\profile\AppData\Local\com.projectd2r.launcher"),
            PathBuf::from(r"C:\profile\Saved Games\Diablo II Resurrected"),
        ];
        assert!(isolated(Path::new(r"D:\pd2r-private\data"), &personal).is_ok());
        for bad in [
            r"C:\profile\AppData\Local\com.projectd2r.launcher",
            r"c:\PROFILE\appdata\local\COM.PROJECTD2R.LAUNCHER\private",
            r"C:\profile\AppData\Local",
            r"C:\profile\Saved Games\Diablo II Resurrected\mods",
            r"D:\x\..\Users\u",
        ] {
            assert!(isolated(Path::new(bad), &personal).is_err(), "{bad}");
        }
    }

    #[test]
    fn private_standard_play_needs_a_marked_disposable_profile() {
        let saved = tempfile::tempdir().unwrap();
        let games = || -> std::io::Result<PathBuf> { Ok(saved.path().to_path_buf()) };
        let err = |r: Result<(), LauncherError>| r.unwrap_err().code;
        assert!(
            refuse_personal_profile(false, games()).is_ok(),
            "shipped builds"
        );
        assert_eq!(
            err(refuse_personal_profile(true, games())),
            ErrorCode::InvalidRequest
        );
        let unknown = Err(std::io::Error::other("no Saved Games"));
        assert_eq!(
            err(refuse_personal_profile(true, unknown)),
            ErrorCode::InvalidRequest
        );
        let d2r = saved.path().join("Diablo II Resurrected");
        fs::create_dir_all(d2r.join(DISPOSABLE_MARKER)).unwrap();
        assert!(
            refuse_personal_profile(true, games()).is_err(),
            "a folder is no marker"
        );
        fs::remove_dir(d2r.join(DISPOSABLE_MARKER)).unwrap();
        fs::write(d2r.join(DISPOSABLE_MARKER), b"").unwrap();
        assert!(refuse_personal_profile(true, games()).is_ok());
    }
}
