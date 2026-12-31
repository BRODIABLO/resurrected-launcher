//! First eligible Alpha Play provisions (or, on a new release, updates) the
//! hidden `pd2r-alpha` profile with the ordinary install transaction. A build
//! pinning a staged manifest hash (#338) installs from private staging inputs
//! in the launcher's own data. Every other build (#354) derives the release from
//! the verified Standard installation's trusted cached manifest
//! ([`alpha::derive_manifest`]), takes Standard's matching files and downloads
//! only the Standard packs holding the rest ([`ops::run_seeded`]). A current
//! record with a pending journal recovers on authorized Play from its trusted
//! cached manifest without staging inputs.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use tauri::{AppHandle, Emitter, Runtime};

use super::alpha::refused;
use super::game::STATE_EVENT;
use super::operations::{
    locked, GameAware, Launcher, Progress, Release, Reservation, OUTCOME_EVENT, PROGRESS_EVENT,
};
use crate::account::Account;
use crate::alpha::sync::AlphaSync;
use crate::alpha::{self, Refusal, ALPHA_PRODUCT, STANDARD_PRODUCT};
use crate::catalog::{manifest_identity, ReleaseManifest};
use crate::contract::{
    ErrorCode, LauncherError, OperationKind, OperationOutcome, OutcomeReport, Phase, ProductId,
    Sha256Digest, Versioned,
};
use crate::game::detect::same_folder_key;
use crate::install::download::Downloader;
use crate::install::journal::refuse_pending_journal;
use crate::install::ops::{self, Env};
use crate::install::plan::{self, Conflict, Request};
use crate::state::{InstalledRelease, StateStore};

/// Result of `update_alpha` (#367): whether the shared Standard base and/or the
/// matching Alpha League profile were updated in this run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlphaUpdateResult {
    pub standard_updated: bool,
    pub alpha_updated: bool,
    pub release_id: String,
    pub display_version: String,
}

/// SHA-256 of the one staged Alpha manifest this build may install. Unset in
/// every shipped build.
pub const ALPHA_MANIFEST_SHA256: Option<&str> = option_env!("PROJECT_ALPHA_MANIFEST_SHA256");
/// Staged inputs in [`AlphaSync::staging_dir`].
pub const STAGED_MANIFEST: &str = "manifest.json";
pub const STAGED_ARCHIVE: &str = "archive.7z";
/// A staged manifest is a few MiB (0.8.1: 32558 files); anything larger is refused unread.
const MAX_MANIFEST: u64 = 64 << 20;

/// The pinned manifest hash; a malformed pin provisions nothing.
#[cfg_attr(test, allow(dead_code))]
pub fn pinned() -> Option<Sha256Digest> {
    ALPHA_MANIFEST_SHA256.and_then(|h| h.parse().ok())
}

pub(super) fn not_installed(why: &str) -> LauncherError {
    LauncherError::new(
        ErrorCode::ProductNotInstalled,
        format!("Alpha League is not installed: {why}"),
    )
}

pub(super) fn release_changed(release_id: &str) -> LauncherError {
    LauncherError::new(
        ErrorCode::ReleaseChanged,
        format!("Alpha release {release_id} already exists with a different manifest hash"),
    )
}

/// Refuses when `release_id` is already recorded installed (at any location) or
/// cached with a different manifest SHA-256 than `pin`, so `put_cached` can
/// never clobber a live release's cached manifest.
fn check_immutable_release(
    state: &mut StateStore,
    product: &ProductId,
    release_id: &str,
    pin: &Sha256Digest,
) -> Result<(), LauncherError> {
    if state.installed_releases().iter().any(|r| {
        &r.product_id == product && r.release_id == release_id && &r.manifest_sha256 != pin
    }) {
        return Err(release_changed(release_id));
    }
    let identity = manifest_identity(product, release_id);
    if state.cached(&identity).is_some_and(|c| &c.sha256 != pin) {
        return Err(release_changed(release_id));
    }
    Ok(())
}

/// The staged manifest's bytes, only if they are the pinned ones; never followed
/// through a link.
pub(super) fn read_manifest(path: &Path, pin: &Sha256Digest) -> Result<Vec<u8>, LauncherError> {
    let meta = fs::symlink_metadata(path).map_err(|_| not_installed("no staged manifest"))?;
    if !meta.is_file() || meta.len() > MAX_MANIFEST {
        return Err(not_installed("the staged manifest is not a file"));
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .and_then(|f| f.take(MAX_MANIFEST + 1).read_to_end(&mut bytes))
        .map_err(|e| crate::install::download::io_error("reading", path, e))?;
    if Sha256::digest(&bytes).as_slice() != pin.as_bytes() {
        return Err(LauncherError::new(
            ErrorCode::VerificationFailed,
            "the staged manifest is not the one this build pins",
        ));
    }
    Ok(bytes)
}

/// Emits the terminal setup outcome for the hidden Alpha product so the UI
/// knows whether provisioning finished before any later launch step ran (#365).
fn emit_alpha_outcome<R: Runtime>(
    app: &AppHandle<R>,
    product: &ProductId,
    kind: OperationKind,
    result: &Result<OutcomeReport, LauncherError>,
) {
    let outcome = match result {
        Ok(report) => OperationOutcome::Succeeded {
            product_id: product.clone(),
            kind,
            report: report.clone(),
        },
        Err(e) if e.code == ErrorCode::Cancelled => OperationOutcome::Cancelled {
            product_id: product.clone(),
            kind,
        },
        Err(error) => OperationOutcome::Failed {
            product_id: product.clone(),
            kind,
            error: error.clone(),
        },
    };
    let _ = app.emit(OUTCOME_EVENT, Versioned::new(outcome));
}

/// The SHA-256 identity of manifest bytes.
fn digest(bytes: &[u8]) -> Sha256Digest {
    Sha256Digest::from_bytes(Sha256::digest(bytes).into()).expect("a real SHA-256 is never zero")
}

impl Launcher {
    /// The pinned Alpha manifest hash for this build, if any.
    pub(super) fn alpha_pin(&self) -> Option<Sha256Digest> {
        #[cfg(not(test))]
        {
            pinned()
        }
        #[cfg(test)]
        {
            *self
                .alpha_manifest
                .lock()
                .unwrap_or_else(|e| e.into_inner())
        }
    }

    /// Cheap O(1) local check: true when Alpha League is already installed at
    /// the selected D2R folder and is behind either the build's pin or the
    /// verified Standard installation (#367). Never touches the network or
    /// re-parses large manifests.
    pub(super) fn alpha_update_available(&self) -> bool {
        let pin = self.alpha_pin();
        let Ok(state) = locked(&self.state) else {
            return false;
        };
        let Some(d2r) = state
            .preferences()
            .d2r_location
            .clone()
            .filter(|p| super::game::refuse_linked_root(p).is_ok())
        else {
            return false;
        };
        let alpha_product = ProductId(ALPHA_PRODUCT.to_owned());
        let Some(alpha_rec) = state
            .installed_release(&alpha_product)
            .filter(|r| r.is_at(&d2r))
        else {
            return false;
        };
        if let Some(pin) = pin {
            return alpha_rec.manifest_sha256 != pin;
        }
        let std_product = ProductId(STANDARD_PRODUCT.to_owned());
        let Some(std_rec) = state
            .installed_release(&std_product)
            .filter(|r| r.verified && r.is_at(&d2r))
        else {
            return false;
        };
        alpha_rec.display_version != std_rec.display_version
            || alpha_rec.release_id != format!("{ALPHA_PRODUCT}-{}", std_rec.display_version)
    }

    /// Reads cached raw manifest bytes verified against `sha256`.
    fn cached_manifest_bytes(
        &self,
        state: &mut StateStore,
        product: &ProductId,
        release_id: &str,
        sha256: &Sha256Digest,
    ) -> Result<Vec<u8>, LauncherError> {
        state
            .cached(&manifest_identity(product, release_id))
            .filter(|c| &c.sha256 == sha256)
            .map(|c| c.bytes)
            .ok_or_else(|| not_installed(&format!("manifest {release_id} is not cached")))
    }

    /// Derives the Alpha release manifest and its SHA-256 from a Standard
    /// [`Release`] whose raw bytes are cached in State.
    fn alpha_from_standard_release(
        &self,
        standard_release: &Release,
    ) -> Result<(ReleaseManifest, Vec<u8>, Sha256Digest), LauncherError> {
        let bytes = {
            let mut state = locked(&self.state)?;
            self.cached_manifest_bytes(
                &mut state,
                &standard_release.manifest.product_id,
                &standard_release.manifest.release_id,
                &standard_release.sha256,
            )?
        };
        let (alpha, alpha_bytes) = alpha::derive_manifest(&bytes).map_err(refused)?;
        let pin = digest(&alpha_bytes);
        Ok((alpha, alpha_bytes, pin))
    }

    /// The Alpha release of the verified Standard installed at the selected D2R
    /// folder (#354): its manifest, bytes and their SHA-256, then Standard's own
    /// manifest. Derived from the bytes State cached for that Standard record and
    /// still hashing to it, so its packs are always Standard's real ones.
    pub(super) fn derived_alpha(
        &self,
    ) -> Result<(ReleaseManifest, Vec<u8>, Sha256Digest, ReleaseManifest), LauncherError> {
        let cached = {
            let mut state = locked(&self.state)?;
            let d2r = self.d2r_root(&state, &ProductId(STANDARD_PRODUCT.to_owned()))?;
            let record = state
                .installed_release(&ProductId(STANDARD_PRODUCT.to_owned()))
                .filter(|r| r.verified && r.is_at(&d2r))
                .cloned()
                .ok_or_else(|| not_installed("Standard is not installed here"))?;
            state
                .cached(&manifest_identity(&record.product_id, &record.release_id))
                .filter(|c| c.sha256 == record.manifest_sha256)
                .ok_or_else(|| not_installed("Standard's release manifest is not cached"))?
        };
        let standard = ReleaseManifest::parse(&cached.bytes)?;
        let (alpha, bytes) = alpha::derive_manifest(&cached.bytes).map_err(refused)?;
        let pin = digest(&bytes);
        Ok((alpha, bytes, pin, standard))
    }

    /// Reserves the hidden Alpha product under the app operation lock while no
    /// other operation or recovery runs, blocking location changes and Standard
    /// operations until the returned [`Reservation`] drops.
    pub(super) fn reserve_alpha(
        self: &Arc<Self>,
        product: &ProductId,
        cancel: &Arc<AtomicBool>,
    ) -> Result<Reservation, LauncherError> {
        self.reserve_alpha_kind(product, OperationKind::Install, cancel)
    }

    fn reserve_alpha_kind(
        self: &Arc<Self>,
        product: &ProductId,
        kind: OperationKind,
        cancel: &Arc<AtomicBool>,
    ) -> Result<Reservation, LauncherError> {
        let mut running = self.running();
        running.refuse_any()?;
        running
            .ops
            .insert(product.clone(), (Arc::clone(cancel), kind));
        Ok(Reservation {
            launcher: Arc::clone(self),
            product_id: product.clone(),
        })
    }

    /// Reads the selected D2R root and its verified Standard record, then checks
    /// that `manifest` matches that Standard release and the Alpha game build.
    /// When `expected_d2r` is set (under reservation after network auth), a
    /// changed root is refused before reading either root.
    fn verified_target(
        &self,
        manifest: &ReleaseManifest,
        expected_d2r: Option<&Path>,
    ) -> Result<(PathBuf, InstalledRelease), LauncherError> {
        let (d2r, record, standard) = {
            let mut state = locked(&self.state)?;
            let d2r = self.d2r_root(&state, &ProductId(STANDARD_PRODUCT.to_owned()))?;
            if expected_d2r.is_some_and(|prev| same_folder_key(&d2r) != same_folder_key(prev)) {
                return Err(LauncherError::new(
                    ErrorCode::InvalidRequest,
                    "the D2R location changed; try again",
                ));
            }
            let record = state
                .installed_release(&ProductId(STANDARD_PRODUCT.to_owned()))
                .filter(|r| r.verified && r.is_at(&d2r))
                .cloned()
                .ok_or_else(|| not_installed("Standard is not installed here"))?;
            let standard = self.releases.installed(&mut state, &record)?.manifest;
            (d2r, record, standard)
        };
        alpha::check_release(manifest, &standard).map_err(refused)?;
        alpha::check_game_build(&d2r, manifest).map_err(refused)?;
        Ok((d2r, record))
    }

    /// Under reservation immediately before any recover/cache/install write,
    /// rechecks the D2R root, verified Standard record and manifest, game build,
    /// signed-in account and running game state after `check_access`.
    fn recheck_target(
        &self,
        manifest: &ReleaseManifest,
        before_d2r: &Path,
        before_standard: &InstalledRelease,
        account: &Account,
        account_id: &str,
    ) -> Result<PathBuf, LauncherError> {
        let (d2r, standard_now) = self.verified_target(manifest, Some(before_d2r))?;
        if standard_now.release_id != before_standard.release_id
            || standard_now.manifest_sha256 != before_standard.manifest_sha256
        {
            return Err(LauncherError::new(
                ErrorCode::InventoryMismatch,
                "the Standard install changed; try again",
            ));
        }
        account.while_signed_in_as(account_id, || Ok(()))?;
        self.refuse_running_game(&d2r)?;
        Ok(d2r)
    }

    /// Recovers a pending journal for the currently installed `pd2r-alpha`
    /// profile using its trusted cached manifest, with no staging manifest or
    /// archive required. Runs only after target and access checks pass, and
    /// rechecks everything under the operation reservation before touching disk.
    pub(super) fn recover_current_alpha<R: Runtime>(
        self: &Arc<Self>,
        app: &AppHandle<R>,
        account: &Account,
        sync: &AlphaSync,
        account_id: &str,
    ) -> Result<(), LauncherError> {
        let product = ProductId(ALPHA_PRODUCT.to_owned());
        let kind = OperationKind::Repair;
        let progress = Progress::new(product.clone(), kind, |e| {
            let _ = app.emit(PROGRESS_EVENT, Versioned::new(e));
        });
        progress.set_phase(Phase::Recovering);
        let result = (|| -> Result<OutcomeReport, LauncherError> {
            let (before_record, manifest) = {
                let mut state = locked(&self.state)?;
                let record = state
                    .installed_release(&product)
                    .cloned()
                    .ok_or_else(|| not_installed("Alpha League is not installed"))?;
                let manifest = self.releases.installed(&mut state, &record)?.manifest;
                (record, manifest)
            };
            if manifest.product_id != product {
                return Err(refused(Refusal::NotAlphaRelease(
                    "not an Alpha manifest".into(),
                )));
            }
            let (before_d2r, before_standard) = self.verified_target(&manifest, None)?;
            sync.check_access(account, account_id, &manifest.release_id)?;

            let cancel = Arc::new(AtomicBool::new(false));
            let _reserved = self.reserve_alpha(&product, &cancel)?;
            let d2r = self.recheck_target(
                &manifest,
                &before_d2r,
                &before_standard,
                account,
                account_id,
            )?;
            let still_same = locked(&self.state)?
                .installed_release(&product)
                .is_some_and(|r| {
                    r.release_id == before_record.release_id
                        && r.manifest_sha256 == before_record.manifest_sha256
                        && r.is_at(&d2r)
                });
            if !still_same {
                return Err(LauncherError::new(
                    ErrorCode::InvalidRequest,
                    "the Alpha install changed; try again",
                ));
            }
            let host = GameAware {
                host: &*self.host,
                game: &*self.game,
                d2r: &d2r,
            };
            let env = Env {
                downloader: &self.downloader,
                seven_zip: &self.seven_zip,
                state: &self.state,
                host: &host,
                injector: &progress,
                cancel: &cancel,
            };
            ops::recover(&env, &d2r, &manifest)?;
            Ok(OutcomeReport::default())
        })();
        emit_alpha_outcome(app, &product, kind, &result);
        result.map(drop)
    }

    /// Installs `pd2r-alpha` beside the verified Standard when it has no record,
    /// or updates it when its record is not the wanted distinct release: the
    /// staged one `pin` names, or with no pin the one derived from Standard. Before
    /// any write: the pinned manifest, the matching Standard release, the Alpha
    /// game build and the account's eligibility for that release. Then, under
    /// the operation reservation with no other operation or game running, all
    /// targets are rechecked before recovery, cache write or transaction run.
    /// Recovery needs no staged archive; a same-`release_id` re-pin with a
    /// different SHA is refused before overwriting the metadata cache.
    pub(super) fn provision_alpha<R: Runtime>(
        self: &Arc<Self>,
        app: &AppHandle<R>,
        pin: Option<Sha256Digest>,
        account: &Account,
        sync: &AlphaSync,
        account_id: &str,
    ) -> Result<(), LauncherError> {
        let product = ProductId(ALPHA_PRODUCT.to_owned());
        let kind = if locked(&self.state)?.installed_release(&product).is_some() {
            OperationKind::Update
        } else {
            OperationKind::Install
        };
        let progress = Progress::new(product.clone(), kind, |e| {
            let _ = app.emit(PROGRESS_EVENT, Versioned::new(e));
        });
        progress.set_phase(if pin.is_some() {
            Phase::Planning
        } else {
            Phase::Reusing
        });
        let result = (|| -> Result<OutcomeReport, LauncherError> {
            let staging = sync.staging_dir();
            // `standard` is set when derived: seed from it and download its packs.
            let (manifest, bytes, pin, standard) = match pin {
                Some(pin) => {
                    let bytes = read_manifest(&staging.join(STAGED_MANIFEST), &pin)?;
                    (ReleaseManifest::parse(&bytes)?, bytes, pin, None)
                }
                None => {
                    let (m, bytes, pin, standard) = self.derived_alpha()?;
                    (m, bytes, pin, Some(standard))
                }
            };
            let staged = standard.is_none();
            if manifest.product_id != product {
                return Err(refused(Refusal::NotAlphaRelease(
                    "not an Alpha manifest".into(),
                )));
            }
            let (before_d2r, before_standard) = self.verified_target(&manifest, None)?;
            let archive = staging.join(STAGED_ARCHIVE);
            let pending_before =
                refuse_pending_journal(&plan::product_root(&before_d2r, &manifest)).is_err();
            if !pending_before {
                let mut state = locked(&self.state)?;
                check_immutable_release(&mut state, &product, &manifest.release_id, &pin)?;
                drop(state);
                if staged && !fs::symlink_metadata(&archive).is_ok_and(|m| m.is_file()) {
                    return Err(not_installed("no staged archive"));
                }
            }
            sync.check_access(account, account_id, &manifest.release_id)?;

            let cancel = Arc::new(AtomicBool::new(false));
            let _reserved = self.reserve_alpha(&product, &cancel)?;
            let d2r = self.recheck_target(
                &manifest,
                &before_d2r,
                &before_standard,
                account,
                account_id,
            )?;
            sync.drain_progress(account, account_id, &manifest.release_id)?;
            account.while_signed_in_as(account_id, || Ok(()))?;
            self.refuse_running_game(&d2r)?;
            let host = GameAware {
                host: &*self.host,
                game: &*self.game,
                d2r: &d2r,
            };
            let result = self.provision_alpha_inner(
                &d2r,
                &manifest,
                &bytes,
                pin,
                standard.as_ref(),
                &archive,
                staged,
                &host,
                &progress,
                &cancel,
            );
            result.map(|(_, report)| report)
        })();
        emit_alpha_outcome(app, &product, kind, &result);
        result.map(drop)
    }

    /// Core Alpha recovery + immutability + cache + seeded install/update step,
    /// executed while the caller holds the operation reservation. Returns
    /// `(changed, report)` where `changed` is `false` when Alpha already matched
    /// `pin` after recovery.
    #[allow(clippy::too_many_arguments)]
    fn provision_alpha_inner(
        self: &Arc<Self>,
        d2r: &Path,
        manifest: &ReleaseManifest,
        bytes: &[u8],
        pin: Sha256Digest,
        standard: Option<&ReleaseManifest>,
        archive: &Path,
        staged: bool,
        host: &GameAware<'_>,
        progress: &Progress<impl Fn(crate::contract::ProgressEvent) + Send + Sync>,
        cancel: &AtomicBool,
    ) -> Result<(bool, OutcomeReport), LauncherError> {
        let product = ProductId(ALPHA_PRODUCT.to_owned());
        // The hidden product has no startup recovery: an interrupted earlier
        // provisioning is resolved here before any cache or install write, with
        // no staged archive prerequisite.
        let recover_env = Env {
            downloader: &self.downloader,
            seven_zip: &self.seven_zip,
            state: &self.state,
            host,
            injector: progress,
            cancel,
        };
        ops::recover(&recover_env, d2r, manifest)?;

        // Read the post-recovery installed record and manifest BEFORE any cache
        // write so a same-release_id re-pin with a different SHA never clobbers
        // the live cached manifest.
        let identity = manifest_identity(&product, &manifest.release_id);
        let installed = {
            let mut state = locked(&self.state)?;
            match state.installed_release(&product).cloned() {
                Some(r) if r.manifest_sha256 == pin => {
                    // Rolled forward to the pinned manifest; ensure its cache entry
                    // exists without overwriting any different bytes.
                    if r.release_id == manifest.release_id {
                        match state.cached(&identity) {
                            Some(c) if c.sha256 == pin => {}
                            Some(_) => return Err(release_changed(&manifest.release_id)),
                            None => {
                                state.put_cached(&identity, bytes)?;
                            }
                        }
                    }
                    return Ok((false, OutcomeReport::default()));
                }
                Some(r) => {
                    check_immutable_release(&mut state, &product, &manifest.release_id, &pin)?;
                    Some(self.releases.installed(&mut state, &r)?.manifest)
                }
                None => {
                    check_immutable_release(&mut state, &product, &manifest.release_id, &pin)?;
                    None
                }
            }
        };

        if staged && !fs::symlink_metadata(archive).is_ok_and(|m| m.is_file()) {
            return Err(not_installed("no staged archive"));
        }
        // Readiness and preflight read the installed manifest from the cache.
        {
            let mut state = locked(&self.state)?;
            match state.cached(&identity) {
                Some(c) if c.sha256 == pin => {}
                Some(_) => return Err(release_changed(&manifest.release_id)),
                None => {
                    state.put_cached(&identity, bytes)?;
                }
            }
        }

        let seed = match standard {
            Some(standard) => Some(
                alpha::seed(&self.state, d2r, standard)?
                    .ok_or_else(|| not_installed("Standard is not installed here"))?,
            ),
            None => None,
        };
        let local;
        let downloader = if staged {
            local = Downloader::local(archive.to_path_buf());
            &local
        } else {
            &self.downloader
        };
        let tx_kind = if installed.is_some() {
            OperationKind::Update
        } else {
            OperationKind::Install
        };
        let env = Env {
            downloader,
            seven_zip: &self.seven_zip,
            state: &self.state,
            host,
            injector: progress,
            cancel,
        };
        let report = ops::run_seeded(
            &env,
            &Request {
                kind: tx_kind,
                d2r,
                release: manifest,
                release_sha256: pin,
                installed: installed.as_ref(),
                earlier: &[],
                consent_clean_install: false,
            },
            seed.as_ref(),
        )?;
        self.log(&format!(
            "alpha install: release={} kind={tx_kind:?} source={} downloaded_bytes={}",
            manifest.release_id,
            if staged { "staged" } else { "standard" },
            report.downloaded_bytes
        ));
        Ok((
            true,
            OutcomeReport {
                preserved: report.preserved,
                remaining: report.remaining,
                clean_install_backups: report.clean_install_backups,
            },
        ))
    }

    /// Updates directly from Alpha League mode (#367): checks eligibility for
    /// the target Alpha release before touching disk, updates the shared
    /// Standard base once if needed (skipping download/update when Standard is
    /// already current), then prepares and verifies the matching Alpha profile
    /// using the seeded copy-and-patch fast path (#366) when available. Both
    /// modes' player saves stay untouched.
    pub fn update_alpha<R: Runtime>(
        self: &Arc<Self>,
        app: &AppHandle<R>,
        account: &Arc<Account>,
        sync: &Arc<AlphaSync>,
    ) -> Result<AlphaUpdateResult, LauncherError> {
        if !sync.available() {
            return Err(LauncherError::new(
                ErrorCode::AccountUnavailable,
                "this launcher build cannot update Alpha League",
            ));
        }
        let account_id = match account.status() {
            crate::account::AccountStatus::SignedIn { account_id, .. } => account_id,
            crate::account::AccountStatus::Unavailable => {
                return Err(LauncherError::new(
                    ErrorCode::AccountUnavailable,
                    "this build has no account service",
                ));
            }
            _ => {
                return Err(LauncherError::new(ErrorCode::NotSignedIn, "not signed in"));
            }
        };
        let Some(_launching) = sync.try_launch() else {
            return Err(LauncherError::new(
                ErrorCode::OperationInProgress,
                "Alpha League is already updating or starting",
            ));
        };
        let std_product = ProductId(STANDARD_PRODUCT.to_owned());
        let alpha_product = ProductId(ALPHA_PRODUCT.to_owned());
        let pin = self.alpha_pin();
        let kind = OperationKind::Update;
        let progress = Progress::new(alpha_product.clone(), kind, |e| {
            let _ = app.emit(PROGRESS_EVENT, Versioned::new(e));
        });
        let mut standard_updated = false;
        let mut alpha_updated = false;
        let mut updated_release: Option<(String, String)> = None;

        let result = (|| -> Result<OutcomeReport, LauncherError> {
            let (before_d2r, before_std_rec, std_installed, std_recommended) = {
                let mut state = locked(&self.state)?;
                let d2r = self.d2r_root(&state, &ProductId(STANDARD_PRODUCT.to_owned()))?;
                let record = state
                    .installed_release(&std_product)
                    .filter(|r| r.verified && r.is_at(&d2r))
                    .cloned()
                    .ok_or_else(|| not_installed("Standard is not installed here"))?;
                let installed = self.releases.installed(&mut state, &record)?;
                let recommended = self.releases.recommended(&mut state, &std_product).ok();
                (d2r, record, installed, recommended)
            };

            let std_target = match std_recommended {
                Some(rec) => rec,
                None => std_installed.clone(),
            };
            let same_sha = before_std_rec.manifest_sha256 == std_target.sha256;
            let needs_pack_upgrade = same_sha
                && before_std_rec.packed_archive.is_none()
                && crate::install::packed::supported(&std_target.manifest);
            let needs_standard_update = !same_sha || needs_pack_upgrade;

            let staging = sync.staging_dir();
            let archive = staging.join(STAGED_ARCHIVE);
            let (alpha_manifest, alpha_bytes, alpha_pin, staged) = match pin {
                Some(pin) => {
                    let bytes = read_manifest(&staging.join(STAGED_MANIFEST), &pin)?;
                    (ReleaseManifest::parse(&bytes)?, bytes, pin, true)
                }
                None => {
                    let (m, bytes, pin) = self.alpha_from_standard_release(&std_target)?;
                    (m, bytes, pin, false)
                }
            };
            if alpha_manifest.product_id != alpha_product {
                return Err(refused(Refusal::NotAlphaRelease(
                    "not an Alpha manifest".into(),
                )));
            }
            alpha::check_release(&alpha_manifest, &std_target.manifest).map_err(refused)?;
            alpha::check_game_build(&before_d2r, &alpha_manifest).map_err(refused)?;

            let pending_alpha =
                refuse_pending_journal(&plan::product_root(&before_d2r, &alpha_manifest)).is_err();
            if !pending_alpha {
                let mut state = locked(&self.state)?;
                check_immutable_release(
                    &mut state,
                    &alpha_product,
                    &alpha_manifest.release_id,
                    &alpha_pin,
                )?;
                drop(state);
                if staged && !fs::symlink_metadata(&archive).is_ok_and(|m| m.is_file()) {
                    return Err(not_installed("no staged archive"));
                }
            }

            // Verify Alpha Tester eligibility for the target release BEFORE
            // touching Standard or Alpha on disk.
            sync.check_access(account, &account_id, &alpha_manifest.release_id)?;

            let cancel = Arc::new(AtomicBool::new(false));
            let _reserved = self.reserve_alpha_kind(&alpha_product, kind, &cancel)?;

            // Recheck location, account and running games under the reservation.
            let d2r = {
                let state = locked(&self.state)?;
                let d2r = self.d2r_root(&state, &ProductId(STANDARD_PRODUCT.to_owned()))?;
                if same_folder_key(&d2r) != same_folder_key(&before_d2r) {
                    return Err(LauncherError::new(
                        ErrorCode::InvalidRequest,
                        "the D2R location changed; try again",
                    ));
                }
                let rec = state
                    .installed_release(&std_product)
                    .filter(|r| r.verified && r.is_at(&d2r))
                    .cloned()
                    .ok_or_else(|| not_installed("Standard is not installed here"))?;
                if rec.release_id != before_std_rec.release_id
                    || rec.manifest_sha256 != before_std_rec.manifest_sha256
                {
                    return Err(LauncherError::new(
                        ErrorCode::InventoryMismatch,
                        "the Standard install changed; try again",
                    ));
                }
                d2r
            };
            account.while_signed_in_as(&account_id, || Ok(()))?;
            self.refuse_running_game(&d2r)?;

            sync.drain_progress(account, &account_id, &alpha_manifest.release_id)?;
            account.while_signed_in_as(&account_id, || Ok(()))?;
            self.refuse_running_game(&d2r)?;
            let host = GameAware {
                host: &*self.host,
                game: &*self.game,
                d2r: &d2r,
            };

            if needs_standard_update {
                progress.set_phase(Phase::Planning);
                let std_req = Request {
                    kind: OperationKind::Update,
                    d2r: &d2r,
                    release: &std_target.manifest,
                    release_sha256: std_target.sha256,
                    installed: Some(&std_installed.manifest),
                    earlier: &[],
                    consent_clean_install: false,
                };
                let std_env = Env {
                    downloader: &self.downloader,
                    seven_zip: &self.seven_zip,
                    state: &self.state,
                    host: &host,
                    injector: &progress,
                    cancel: &cancel,
                };
                let insp = ops::inspect(&std_env, &std_req)?;
                if !insp.conflicts.is_empty() {
                    let has_setting = insp
                        .conflicts
                        .iter()
                        .any(|c| matches!(c, Conflict::Setting { .. }));
                    return Err(LauncherError::new(
                        if has_setting {
                            ErrorCode::MandatorySettingConflict
                        } else {
                            ErrorCode::InventoryMismatch
                        },
                        "Standard has modified files or settings that block an automatic update; update from Standard mode",
                    ));
                }
                ops::run(&std_env, &std_req)?;
                if let Ok(mut startup) = locked(&self.startup) {
                    startup.remove(&std_product);
                }
                standard_updated = true;
                // Let the UI refresh Standard to the new version immediately,
                // even if Alpha preparation fails next.
                let _ = app.emit(STATE_EVENT, Versioned::new(()));
            }

            // Recheck running game and target Standard record before preparing Alpha.
            self.refuse_running_game(&d2r)?;
            let std_now_matches = locked(&self.state)?
                .installed_release(&std_product)
                .is_some_and(|r| {
                    r.verified && r.is_at(&d2r) && r.manifest_sha256 == std_target.sha256
                });
            if !std_now_matches {
                return Err(LauncherError::new(
                    ErrorCode::InventoryMismatch,
                    "the Standard install changed; try again",
                ));
            }

            progress.set_phase(if staged {
                Phase::Planning
            } else {
                Phase::Reusing
            });
            let (changed, report) = self.provision_alpha_inner(
                &d2r,
                &alpha_manifest,
                &alpha_bytes,
                alpha_pin,
                if staged {
                    None
                } else {
                    Some(&std_target.manifest)
                },
                &archive,
                staged,
                &host,
                &progress,
                &cancel,
            )?;
            alpha_updated = changed;
            updated_release = Some((
                alpha_manifest.release_id.clone(),
                alpha_manifest.display_version.clone(),
            ));
            Ok(report)
        })();

        emit_alpha_outcome(app, &alpha_product, kind, &result);
        let _ = app.emit(STATE_EVENT, Versioned::new(()));
        result.map(|_| {
            let (release_id, display_version) = updated_release.unwrap_or_default();
            AlphaUpdateResult {
                standard_updated,
                alpha_updated,
                release_id,
                display_version,
            }
        })
    }
}
