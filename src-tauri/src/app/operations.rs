//! Install operation commands (#40): one command per user intent, built on
//! [`crate::install::ops`]. The frontend sends product IDs, operation kinds,
//! consents and the token of the inspection it showed; everything else (the D2R
//! location, release manifests, the downloader, 7-Zip) is native state.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Emitter, Runtime, State};

use crate::catalog::DEFAULT_FEED_URL;
use crate::catalog::{
    manifest_identity, Availability, CatalogManifest, Feed, FileListKey, ReleaseManifest,
    ReleaseMetadata, FEED_IDENTITY, MAX_SCHEMA5_MANIFEST_SIZE,
};
use crate::contract::{
    Boundary, CancelRequest, ErrorCode, ExpectedInventory, FaultInjector, FaultPoint, GameLocation,
    InjectedFault, LauncherError, NoFaults, OperationKind, OperationOutcome, OperationRequest,
    OutcomeReport, Phase, ProductId, ProgressEvent, RelativePath, RunningGame, Sha256Digest,
    Versioned,
};
use crate::game::process::running_under;
use crate::game::readiness::BuildHashCache;
use crate::game::GameHost;
use crate::install::download::Downloader;
use crate::install::extract::SevenZip;
use crate::install::journal::{has_pending_journals, refuse_pending_journal};
use crate::install::ops::{self, Env};
use crate::install::paths::conflicting_roots;
use crate::install::plan::{self, Conflict, Inspection, Request};
use crate::install::preflight::Host;
use crate::install::transaction::Recovery;
use crate::state::{FileListCache, InstalledRelease, StateStore};

use super::game::{CatalogState, Desktop, StartupFailed, HANDOFF_GRACE, STARTUP_WINDOW};
use super::settings::Exported;

/// Byte and file counts are emitted at most this often, plus the final one.
const COUNT_INTERVAL: Duration = Duration::from_millis(100);

/// How many recent operation errors diagnostics keep.
const RECENT_ERRORS: usize = 10;

/// Event carrying `Versioned<ProgressEvent>` while an operation runs.
pub const PROGRESS_EVENT: &str = "operation-progress";
/// Event carrying the final `Versioned<OperationOutcome>` of an operation.
pub const OUTCOME_EVENT: &str = "operation-outcome";

/// A validated release manifest and the SHA-256 of its bytes.
#[derive(Debug, Clone)]
pub struct Release<M = ReleaseManifest> {
    pub manifest: M,
    pub sha256: Sha256Digest,
}

pub type CatalogRelease = Release<CatalogManifest>;

impl From<Release> for CatalogRelease {
    fn from(release: Release) -> Self {
        Self {
            manifest: CatalogManifest::Inline(release.manifest),
            sha256: release.sha256,
        }
    }
}

/// Where commands get release manifests. Production: [`CachedReleases`]; tests
/// supply manifests whose archives point at the fixture server.
pub trait Releases: Send + Sync {
    /// The release the feed recommends for `product`.
    fn recommended(
        &self,
        state: &mut StateStore,
        product: &ProductId,
    ) -> Result<CatalogRelease, LauncherError>;
    /// The manifest of the release `record` says is installed.
    fn installed(
        &self,
        state: &mut StateStore,
        record: &InstalledRelease,
    ) -> Result<CatalogRelease, LauncherError>;
    /// Every other release manifest of `product` the launcher holds, except
    /// `release_id`: clean install's evidence of what older releases shipped
    /// (#134). Unreadable or invalid ones are skipped. Takes State unlocked: the
    /// manifests are read and parsed without holding it (#302).
    fn earlier(
        &self,
        _state: &Mutex<StateStore>,
        _product: &ProductId,
        _release_id: &str,
    ) -> Vec<CatalogManifest> {
        Vec::new()
    }
    /// Prepares later reads without holding `state` for long. Default: nothing.
    fn warm(&self, _state: &Mutex<StateStore>) {}
}

/// Reads the feed (`feed`) and manifests (`manifest/<product>/<release>`) from
/// State's metadata cache. Each manifest is parsed once per session and kept by
/// SHA-256 (#302); [`Releases::warm`] parses the ones installed or recommended
/// outside the State lock and drops the rest.
#[derive(Default)]
pub struct CachedReleases {
    parsed: Mutex<HashMap<Sha256Digest, Arc<CatalogManifest>>>,
    /// Manifest parses so far, for tests.
    parses: AtomicUsize,
    /// Runs before each parse, for tests.
    #[cfg(test)]
    on_parse: Option<Box<dyn Fn() + Send + Sync>>,
}

fn metadata(why: String) -> LauncherError {
    LauncherError::new(ErrorCode::MetadataInvalid, why)
}

fn read_compact_manifest(digest: &Sha256Digest, path: &Path) -> Option<CatalogManifest> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(MAX_SCHEMA5_MANIFEST_SIZE + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_SCHEMA5_MANIFEST_SIZE
        || Sha256Digest::from_bytes(Sha256::digest(&bytes).into()) != Some(*digest)
    {
        return None;
    }
    CatalogManifest::parse(&bytes).ok()
}

pub(super) fn invalid(why: impl Into<String>) -> LauncherError {
    LauncherError::new(ErrorCode::InvalidRequest, why)
}

impl CachedReleases {
    fn parsed(&self) -> MutexGuard<'_, HashMap<Sha256Digest, Arc<CatalogManifest>>> {
        self.parsed.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The manifest cached under `identity`: parsed before, else read and parsed.
    fn manifest(
        &self,
        state: &mut StateStore,
        identity: &str,
    ) -> Option<Result<(Sha256Digest, Arc<CatalogManifest>), LauncherError>> {
        let (sha256, _) = state.cached_blob(identity)?;
        if let Some(m) = self.parsed().get(&sha256) {
            return Some(Ok((sha256, Arc::clone(m))));
        }
        let cached = state.cached(identity)?;
        Some(
            self.parse(cached.sha256, &cached.bytes)
                .map(|m| (cached.sha256, m)),
        )
    }

    fn parse_bytes(&self, bytes: &[u8]) -> Result<CatalogManifest, LauncherError> {
        #[cfg(test)]
        if let Some(hook) = &self.on_parse {
            hook();
        }
        self.parses.fetch_add(1, Ordering::Relaxed);
        Ok(CatalogManifest::parse(bytes)?)
    }

    fn parse(
        &self,
        sha256: Sha256Digest,
        bytes: &[u8],
    ) -> Result<Arc<CatalogManifest>, LauncherError> {
        let m = Arc::new(self.parse_bytes(bytes)?);
        self.parsed().insert(sha256, Arc::clone(&m));
        Ok(m)
    }

    /// The blob at `path`, read without holding State and checked against
    /// `sha256`; `None` when it is gone, damaged or invalid by then.
    fn read_blob(&self, sha256: Sha256Digest, path: &Path) -> Option<CatalogManifest> {
        let bytes = std::fs::read(path).ok()?;
        if Sha256Digest::from_bytes(Sha256::digest(&bytes).into()) != Some(sha256) {
            return None;
        }
        self.parse_bytes(&bytes).ok()
    }

    fn cached_manifest(
        &self,
        state: &mut StateStore,
        product: &ProductId,
        release_id: &str,
        sha256: &Sha256Digest,
    ) -> Result<CatalogRelease, LauncherError> {
        let unavailable = || metadata(format!("release manifest {release_id} is not available"));
        let (sha, manifest) = self
            .manifest(state, &manifest_identity(product, release_id))
            .ok_or_else(unavailable)??;
        if &sha != sha256 {
            return Err(unavailable());
        }
        if &manifest.product_id != product || manifest.release_id != release_id {
            return Err(metadata(format!("cached manifest is not {release_id}")));
        }
        Ok(Release {
            manifest: (*manifest).clone(),
            sha256: sha,
        })
    }
}

impl Releases for CachedReleases {
    fn recommended(
        &self,
        state: &mut StateStore,
        product: &ProductId,
    ) -> Result<CatalogRelease, LauncherError> {
        let bytes = state
            .cached("feed")
            .ok_or_else(|| metadata("the release feed is not available".into()))?
            .bytes;
        let feed = Feed::parse(&bytes)?;
        let entry = feed.product(product).ok_or_else(|| {
            LauncherError::new(
                ErrorCode::UnknownProduct,
                format!("{} is unknown", product.0),
            )
        })?;
        let Availability::Available(pointer) = &entry.availability else {
            return Err(invalid(format!("{} is coming soon", product.0)));
        };
        let release = self.cached_manifest(
            state,
            product,
            &pointer.release_id,
            &pointer.manifest_sha256,
        )?;
        entry.check_manifest(&release.manifest)?;
        Ok(release)
    }

    fn installed(
        &self,
        state: &mut StateStore,
        record: &InstalledRelease,
    ) -> Result<CatalogRelease, LauncherError> {
        self.cached_manifest(
            state,
            &record.product_id,
            &record.release_id,
            &record.manifest_sha256,
        )
    }

    fn earlier(
        &self,
        state: &Mutex<StateStore>,
        product: &ProductId,
        release_id: &str,
    ) -> Vec<CatalogManifest> {
        let prefix = format!("manifest/{}/", product.0);
        let blobs: Vec<_> = {
            let state = state.lock().unwrap_or_else(|e| e.into_inner());
            state
                .cached_identities(&prefix)
                .iter()
                .filter(|i| i[prefix.len()..] != *release_id)
                .filter_map(|i| state.cached_blob(i))
                .collect()
        };
        // Older releases are not kept parsed: each would stay in memory until `warm`.
        blobs
            .into_iter()
            .filter_map(|(sha256, path)| {
                let hit = self.parsed().get(&sha256).map(|m| (**m).clone());
                hit.or_else(|| self.read_blob(sha256, &path))
            })
            .filter(|m| &m.product_id == product)
            .collect()
    }

    fn warm(&self, state: &Mutex<StateStore>) {
        let wanted: Vec<_> = {
            let mut state = state.lock().unwrap_or_else(|e| e.into_inner());
            let mut ids: Vec<String> = state
                .installed_releases()
                .iter()
                .map(|r| manifest_identity(&r.product_id, &r.release_id))
                .collect();
            let feed = state.cached(FEED_IDENTITY).map(|c| Feed::parse(&c.bytes));
            for p in feed.and_then(Result::ok).iter().flat_map(|f| &f.products) {
                if let Availability::Available(r) = &p.availability {
                    ids.push(manifest_identity(&p.product_id, &r.release_id));
                }
            }
            ids.iter().filter_map(|i| state.cached_blob(i)).collect()
        };
        self.parsed()
            .retain(|sha, _| wanted.iter().any(|(w, _)| w == sha));
        for (sha256, path) in wanted {
            if self.parsed().contains_key(&sha256) {
                continue;
            }
            if let Some(m) = self.read_blob(sha256, &path) {
                self.parsed().insert(sha256, Arc::new(m));
            }
        }
    }
}

/// Native state behind the commands, managed by Tauri as `Arc<Launcher>`.
pub struct Launcher {
    pub state: Mutex<StateStore>,
    pub releases: Box<dyn Releases>,
    pub downloader: Downloader,
    file_lists: FileListCache,
    pub seven_zip: SevenZip,
    pub host: Box<dyn Host>,
    pub game: Box<dyn GameHost>,
    pub(super) desktop: Box<dyn Desktop>,
    /// Where `refresh_catalog` downloads the feed: [`DEFAULT_FEED_URL`] unless a
    /// test points it elsewhere.
    pub feed_url: String,
    /// Where `get_news` downloads `news.json`: [`super::news::DEFAULT_NEWS_URL`]
    /// unless a test points it elsewhere.
    pub news_url: String,
    /// The session's news file and the links of the last replies.
    pub(super) news: Mutex<super::news::NewsHeld>,
    /// Running operations and recoveries. Also the app operation lock:
    /// `start_operation` and recovery reserve under it, and `play_product` holds
    /// it from assessment to spawn.
    running: Mutex<Running>,
    pub(super) hashes: BuildHashCache,
    pub(super) catalog: Mutex<CatalogState>,
    /// Set once startup recovery finished; Play is refused before.
    pub(super) recovered: AtomicBool,
    /// Exit watchers running now. The game watcher announces a game only while
    /// none runs, so a Play (which starts its own) is not announced twice.
    pub(super) exit_watches: AtomicUsize,
    /// The last `detect_game_locations` reply, for `select_game_location`.
    pub(super) detected: Mutex<Vec<GameLocation>>,
    /// Products whose last Play ended within the startup window.
    pub(super) startup: Mutex<HashMap<ProductId, StartupFailed>>,
    /// How long a Play's watcher waits for the game after the loader exited
    /// cleanly: [`HANDOFF_GRACE`] unless a test shortens it.
    pub handoff_grace: Duration,
    /// A game gone this soon after Play failed to start: [`STARTUP_WINDOW`]
    /// unless a test shortens it.
    pub startup_window: Duration,
    /// Recent operation errors, oldest first, for diagnostics.
    pub(super) recent_errors: Mutex<Vec<LauncherError>>,
    /// The last previewed and the last saved diagnostics report.
    pub(super) exported: Mutex<Exported>,
}

/// What runs per product, behind the app operation lock.
#[derive(Default)]
pub(super) struct Running {
    /// Started operations: cancel flag and kind.
    pub(super) ops: HashMap<ProductId, (Arc<AtomicBool>, OperationKind)>,
    roots: HashMap<ProductId, (PathBuf, bool)>,
    /// Products whose restart recovery is running.
    pub(super) recovering: HashSet<ProductId>,
    /// Set for good by Quit: `AppHandle::exit` only requests the exit, so nothing
    /// may start while the event loop winds down.
    pub(super) quitting: bool,
}

fn quitting() -> LauncherError {
    LauncherError::new(ErrorCode::OperationInProgress, "the launcher is quitting")
}

impl Running {
    /// [`ErrorCode::OperationInProgress`] while `product` has an operation or
    /// recovery running, or the launcher is quitting.
    fn refuse(&self, product: &ProductId) -> Result<(), LauncherError> {
        if self.quitting {
            return Err(quitting());
        }
        if self.ops.contains_key(product) || self.recovering.contains(product) {
            return Err(LauncherError::new(
                ErrorCode::OperationInProgress,
                format!("{} already has an operation running", product.0),
            ));
        }
        Ok(())
    }

    /// [`ErrorCode::OperationInProgress`] while any operation or recovery runs,
    /// or the launcher is quitting. The refusal names the busy product.
    pub(super) fn refuse_any(&self) -> Result<(), Refusal> {
        if self.quitting {
            return Err(Refusal {
                error: quitting(),
                product: None,
            });
        }
        match self.ops.keys().chain(&self.recovering).next() {
            Some(p) => Err(Refusal {
                error: LauncherError::new(
                    ErrorCode::OperationInProgress,
                    format!("{} has an operation or recovery running", p.0),
                ),
                product: Some(p.clone()),
            }),
            None => Ok(()),
        }
    }
}

/// Why [`Running::refuse_any`] (and so [`Launcher::begin_quit`]) refused.
#[derive(Debug)]
pub struct Refusal {
    pub error: LauncherError,
    /// The product with an operation or recovery running; `None` when the
    /// launcher is already quitting. Tray Quit asks about it (#75).
    pub product: Option<ProductId>,
}

impl From<Refusal> for LauncherError {
    fn from(r: Refusal) -> Self {
        r.error
    }
}

/// The install host plus whole-process tracking: every preflight (and its
/// recheck before the first live mutation) also refuses with `GameRunning` while
/// any process runs under the D2R root.
struct GameAware<'a> {
    host: &'a dyn Host,
    game: &'a dyn GameHost,
    d2r: &'a Path,
}

impl Host for GameAware<'_> {
    fn free_space(&self, dir: &Path) -> std::io::Result<u64> {
        self.host.free_space(dir)
    }

    fn processes_using(&self, files: &[PathBuf]) -> Vec<String> {
        let mut found = self.host.processes_using(files);
        match running_under(self.d2r, self.game) {
            Ok(games) => found.extend(games.iter().map(describe)),
            // Fail closed: an enumeration failure counts as a running game.
            Err(e) => found.push(e.message),
        }
        found
    }
}

pub(super) fn describe(g: &RunningGame) -> String {
    format!("{} (pid {}) is running", g.image.display(), g.pid)
}

pub(super) fn locked<T>(m: &Mutex<T>) -> Result<MutexGuard<'_, T>, LauncherError> {
    m.lock()
        .map_err(|_| LauncherError::new(ErrorCode::Internal, "lock poisoned"))
}

/// Everything an [`ops`] request borrows, resolved from native state.
struct Resolved {
    kind: OperationKind,
    d2r: PathBuf,
    release: Release,
    installed: Option<Release>,
    earlier: Vec<ReleaseManifest>,
    history: Vec<ReleaseMetadata>,
    acknowledge_save_breaking: bool,
    consent_clean_install: bool,
}

impl Resolved {
    fn request(&self) -> Request<'_> {
        Request {
            kind: self.kind,
            d2r: &self.d2r,
            release: &self.release.manifest,
            release_sha256: self.release.sha256,
            installed: self.installed.as_ref().map(|r| &r.manifest),
            earlier: &self.earlier,
            history: &self.history,
            acknowledge_save_breaking: self.acknowledge_save_breaking,
            consent_clean_install: self.consent_clean_install,
        }
    }
}

impl Launcher {
    fn recovery_manifest(
        &self,
        product: &ProductId,
        d2r: &Path,
    ) -> Result<CatalogManifest, LauncherError> {
        let current = self.manifest_of(product).map(|r| r.manifest);
        if current
            .as_ref()
            .is_ok_and(|m| refuse_pending_journal(&plan::product_root(d2r, m)).is_err())
            || !has_pending_journals(d2r)
        {
            return current;
        }

        // A first install can leave a journal before a record exists. A later
        // recommendation may point to a different root. Check cached roots of
        // this product without resolving their lists.
        let current_id = current.as_ref().map_or("", |m| m.release_id.as_str());
        let earlier = self.releases.earlier(&self.state, product, current_id);
        let current_uses_lists = current.as_ref().is_ok_and(|m| m.schema_version == 5);
        let mut pending = earlier.into_iter().filter(|m| {
            (m.schema_version == 5 || current_uses_lists)
                && refuse_pending_journal(&plan::product_root(d2r, m)).is_err()
        });
        let Some(release) = pending.next() else {
            return current;
        };
        if pending.any(|other| {
            other.install_root.as_str().to_uppercase()
                != release.install_root.as_str().to_uppercase()
        }) {
            return Err(LauncherError::new(
                ErrorCode::RecoveryRequired,
                "more than one interrupted installation for this product",
            ));
        }
        Ok(release)
    }

    pub(super) fn cached_pending_products(&self, d2r: &Path) -> HashSet<ProductId> {
        if !has_pending_journals(d2r) {
            return HashSet::new();
        }
        let candidates =
            locked(&self.state).map_or_else(|_| Vec::new(), |s| s.compact_manifest_blobs());
        candidates
            .into_iter()
            .filter_map(|(digest, path)| read_compact_manifest(&digest, &path))
            .filter(|m| {
                m.schema_version == 5
                    && refuse_pending_journal(&plan::product_root(d2r, m)).is_err()
            })
            .map(|m| m.product_id.clone())
            .collect()
    }

    pub fn new(
        state: StateStore,
        releases: Box<dyn Releases>,
        downloader: Downloader,
        seven_zip: SevenZip,
        host: Box<dyn Host>,
        game: Box<dyn GameHost>,
        desktop: Box<dyn Desktop>,
    ) -> Self {
        let file_lists = state.file_list_cache();
        Self {
            file_lists,
            state: Mutex::new(state),
            releases,
            downloader,
            seven_zip,
            host,
            game,
            desktop,
            feed_url: DEFAULT_FEED_URL.to_owned(),
            news_url: super::news::DEFAULT_NEWS_URL.to_owned(),
            news: Mutex::default(),
            running: Mutex::new(Running::default()),
            hashes: BuildHashCache::default(),
            catalog: Mutex::new(CatalogState::NotRefreshed),
            recovered: AtomicBool::new(false),
            exit_watches: AtomicUsize::new(0),
            detected: Mutex::default(),
            startup: Mutex::default(),
            handoff_grace: HANDOFF_GRACE,
            startup_window: STARTUP_WINDOW,
            recent_errors: Mutex::default(),
            exported: Mutex::default(),
        }
    }

    fn note_error(&self, error: &LauncherError) {
        let mut recent = self.recent_errors.lock().unwrap_or_else(|e| e.into_inner());
        recent.push(error.clone());
        let excess = recent.len().saturating_sub(RECENT_ERRORS);
        recent.drain(..excess);
    }

    fn env<'a>(
        &'a self,
        host: &'a dyn Host,
        injector: &'a dyn FaultInjector,
        cancel: &'a AtomicBool,
    ) -> Env<'a> {
        Env {
            downloader: &self.downloader,
            seven_zip: &self.seven_zip,
            state: &self.state,
            host,
            injector,
            cancel,
        }
    }

    /// The running map. Entries are only added and removed whole (removal by drop
    /// guards), so a poisoned lock is still consistent.
    pub(super) fn running(&self) -> MutexGuard<'_, Running> {
        self.running.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The processes under `d2r`. A listing failure is [`ErrorCode::GameRunning`]:
    /// fails closed, never "nothing runs".
    pub(super) fn games_under(&self, d2r: &Path) -> Result<Vec<RunningGame>, LauncherError> {
        running_under(d2r, &*self.game).map_err(|e| {
            LauncherError::new(
                ErrorCode::GameRunning,
                format!("cannot tell whether the game is running: {}", e.message),
            )
        })
    }

    /// [`ErrorCode::GameRunning`] while any process runs under `d2r`, or when that
    /// cannot be listed.
    pub(super) fn refuse_if_game_running(&self, d2r: &Path) -> Result<(), LauncherError> {
        match self.games_under(d2r)?.first() {
            Some(g) => Err(LauncherError::new(ErrorCode::GameRunning, describe(g))),
            None => Ok(()),
        }
    }

    /// The selected D2R root, refused when it or a parent folder is a link.
    pub(super) fn d2r_root(&self, state: &StateStore) -> Result<PathBuf, LauncherError> {
        let d2r = state
            .preferences()
            .d2r_location
            .clone()
            .ok_or_else(|| invalid("no D2R location is selected"))?;
        super::game::refuse_linked_root(&d2r)?;
        Ok(d2r)
    }

    /// The D2R location from Preferences and the manifests `req` acts on: the
    /// recommended release for install, adopt, update and clean install; the
    /// installed one for repair and uninstall.
    fn resolve(
        &self,
        req: &OperationRequest,
        cancel: &AtomicBool,
        reserve_root: bool,
    ) -> Result<Resolved, LauncherError> {
        use OperationKind::*;
        let (d2r, installed, release) = {
            let mut state = locked(&self.state)?;
            let d2r = self.d2r_root(&state)?;
            let record = state.installed_release(&req.product_id).cloned();
            let installed = match &record {
                Some(r) => Some(self.releases.installed(&mut state, r)?),
                None => None,
            };
            let release = match req.kind {
                Repair | Uninstall => installed
                    .clone()
                    .ok_or_else(|| invalid(format!("{} is not installed", req.product_id.0)))?,
                Install | Adopt | Update | CleanInstall => {
                    self.releases.recommended(&mut state, &req.product_id)?
                }
            };
            (d2r, installed, release)
        };
        if installed.as_ref().is_some_and(|old| {
            (old.manifest.schema_version == 5 || release.manifest.schema_version == 5)
                && old.manifest.install_root.as_str().to_uppercase()
                    != release.manifest.install_root.as_str().to_uppercase()
        }) {
            return Err(metadata(
                "a release cannot change its installed product root".into(),
            ));
        }
        let uses_file_lists = release.manifest.schema_version == 5
            || installed
                .as_ref()
                .is_some_and(|old| old.manifest.schema_version == 5);
        self.check_product_root(&d2r, &release.manifest, uses_file_lists, reserve_root)?;
        if has_pending_journals(&d2r) {
            let recovering = self.recovery_manifest(&req.product_id, &d2r)?;
            refuse_pending_journal(&plan::product_root(&d2r, &recovering))?;
        }
        let resolving_history =
            installed.is_some() && matches!(req.kind, Install | Update | CleanInstall);
        let earlier = if req.kind == CleanInstall || resolving_history {
            self.releases
                .earlier(&self.state, &req.product_id, &release.manifest.release_id)
        } else {
            Vec::new()
        };
        let history = if resolving_history {
            earlier
                .iter()
                .map(|manifest| (**manifest).clone())
                .collect()
        } else {
            Vec::new()
        };
        let mut verified = HashMap::new();
        let earlier = if req.kind == CleanInstall {
            earlier
                .into_iter()
                .filter_map(|manifest| {
                    self.resolve_inventory(manifest, false, cancel, &mut verified)
                        .ok()
                })
                .collect()
        } else {
            Vec::new()
        };
        let same = installed.as_ref().is_some_and(|r| {
            r.sha256 == release.sha256 && r.manifest.release_id == release.manifest.release_id
        });
        let allow_network = !req.record_only && !req.metadata_cache_only;
        let release = Release {
            manifest: self.resolve_inventory(
                release.manifest,
                allow_network,
                cancel,
                &mut verified,
            )?,
            sha256: release.sha256,
        };
        let installed = if same {
            Some(release.clone())
        } else {
            installed
                .map(|r| {
                    Ok::<_, LauncherError>(Release {
                        manifest: self.resolve_inventory(
                            r.manifest,
                            allow_network,
                            cancel,
                            &mut verified,
                        )?,
                        sha256: r.sha256,
                    })
                })
                .transpose()?
        };
        Ok(Resolved {
            kind: req.kind,
            d2r,
            release,
            installed,
            earlier,
            history,
            acknowledge_save_breaking: req.acknowledge_save_breaking,
            consent_clean_install: req.consent_clean_install,
        })
    }

    fn resolve_inventory(
        &self,
        manifest: CatalogManifest,
        allow_network: bool,
        cancel: &AtomicBool,
        verified: &mut HashMap<FileListKey, ExpectedInventory>,
    ) -> Result<ReleaseManifest, LauncherError> {
        match manifest {
            CatalogManifest::Inline(m) => Ok(m),
            CatalogManifest::FileLists(m) => m.resolve_packs(|pack| {
                let key = pack.verification_key();
                if let Some(inventory) = verified.get(&key) {
                    return Ok(pack.with_inventory(inventory.clone()));
                }
                let resolved = self.file_lists.load(
                    pack,
                    allow_network.then_some(&self.downloader),
                    cancel,
                )?;
                verified.insert(key, resolved.inventory.clone());
                Ok(resolved)
            }),
        }
    }

    fn check_product_root(
        &self,
        d2r: &Path,
        metadata: &ReleaseMetadata,
        uses_file_lists: bool,
        reserve: bool,
    ) -> Result<(), LauncherError> {
        let mut running = self.running();
        let root = plan::product_root(d2r, metadata);
        let check = |other: &ProductId, other_root: &Path, other_uses_file_lists| {
            if (uses_file_lists || other_uses_file_lists) && conflicting_roots(&root, other_root) {
                return Err(LauncherError::new(
                    ErrorCode::MetadataInvalid,
                    format!(
                        "{} conflicts with {}'s product root or transaction paths",
                        metadata.product_id.0, other.0
                    ),
                ));
            }
            Ok(())
        };
        for (other, (path, external)) in &running.roots {
            if *other != metadata.product_id {
                check(other, path, *external)?;
            }
        }
        let mut state = locked(&self.state)?;
        let others: Vec<_> = state
            .installed_releases()
            .iter()
            .filter(|r| {
                r.product_id != metadata.product_id && (r.is_at(d2r) || r.d2r_location.is_none())
            })
            .cloned()
            .collect();
        for record in &others {
            // Without the pinned manifest we cannot establish a separate
            // destination, even for an incoming inline release.
            let other = self.releases.installed(&mut state, record)?;
            check(
                &record.product_id,
                &plan::product_root(d2r, &other.manifest),
                other.manifest.schema_version == 5,
            )?;
        }
        if reserve {
            running
                .roots
                .insert(metadata.product_id.clone(), (root, uses_file_lists));
        }
        Ok(())
    }

    pub(super) fn prune_file_lists(&self) {
        if !self.file_lists.exists() {
            return;
        }
        let Ok(state) = locked(&self.state) else {
            return;
        };
        let candidates = state.compact_manifest_blobs();
        drop(state);
        let mut referenced = HashSet::new();
        for (digest, path) in &candidates {
            let Some(manifest) = read_compact_manifest(digest, path) else {
                return;
            };
            if let CatalogManifest::FileLists(m) = manifest {
                referenced.extend(m.references().map(|r| r.sha256));
            }
        }
        let running = self.running();
        // With a live or pending transaction, its captured inventory may
        // predate the current State snapshot. Leave cleanup to a later refresh.
        if running.refuse_any().is_err() || !self.recovered.load(Ordering::SeqCst) {
            return;
        }
        let Ok(state) = locked(&self.state) else {
            return;
        };
        let pending = state
            .preferences()
            .d2r_location
            .as_deref()
            .into_iter()
            .chain(
                state
                    .installed_releases()
                    .iter()
                    .filter_map(|r| r.d2r_location.as_deref()),
            )
            .any(has_pending_journals);
        if !pending && state.compact_manifest_blobs() == candidates {
            self.file_lists.prune(&referenced);
        }
    }

    /// `record_only`: plan only from the installed-file record, refused when there
    /// is none, so nothing is hashed (#300).
    fn inspect(
        &self,
        resolved: &Resolved,
        record_only: bool,
    ) -> Result<(Inspection, String), LauncherError> {
        let req = resolved.request();
        let cancel = AtomicBool::new(false);
        let env = self.env(&*self.host, &NoFaults, &cancel);
        let insp = if record_only {
            ops::inspect_from_record(&env, &req)?.ok_or_else(|| {
                invalid("no record of the installed files to plan from; the operation checks them")
            })?
        } else {
            ops::inspect(&env, &req)?
        };
        let root = plan::product_root(req.d2r, req.release);
        // Everything the plan decides, but not `plan.record`: its `installed_at` is
        // the inspection's wall-clock time. Debug of these Vec-only types is
        // deterministic within one build, and tokens never outlive the process.
        let p = &insp.plan;
        let stable = (
            (&root, req.release_sha256.to_string(), p.kind),
            (
                &p.to_backup,
                &p.to_keep,
                &p.to_live,
                &p.carry_forward,
                &p.prune_if_empty,
                p.space,
            ),
            (&insp.preserved, &insp.backup_only, &insp.conflicts),
            &insp.settings_reset,
            (&insp.save_breaking_notice, insp.breaks_saves, &insp.expect),
        );
        let digest = Sha256::digest(format!("{stable:?}"));
        let token = digest.iter().map(|b| format!("{b:02x}")).collect();
        Ok((insp, token))
    }
}

/// A release as the UI names it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseSummary {
    pub release_id: String,
    pub display_version: String,
    pub save_breaking: bool,
}

impl ReleaseSummary {
    pub(super) fn of(m: &ReleaseMetadata) -> Self {
        Self {
            release_id: m.release_id.clone(),
            display_version: m.display_version.clone(),
            save_breaking: m.is_save_breaking(),
        }
    }
}

/// Why an operation would pause; mirrors [`Conflict`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ConflictView {
    Setting {
        file: RelativePath,
        key: String,
        required: String,
        found: Option<String>,
    },
    UnknownFile {
        path: RelativePath,
    },
}

/// Reply to `inspect_operation`: what the operation would do. `start_operation`
/// runs only with this `token`, and refuses if a fresh inspection differs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InspectionView {
    pub product_id: ProductId,
    pub kind: OperationKind,
    pub release: ReleaseSummary,
    /// Managed files replaced or removed (moved to the recovery copy).
    pub files_replaced_or_removed: usize,
    /// Uninstall: changed managed files that move to a labelled backup (#266).
    pub files_to_backup: usize,
    /// Release files put in place.
    pub files_added: usize,
    /// Release files already in place and left as they are (#126): with no
    /// installed release, an existing installation the launcher did not make.
    pub files_kept: usize,
    pub preserved: Vec<RelativePath>,
    /// Clean install: files that stay only in the labelled backup.
    pub backup_only: Vec<RelativePath>,
    /// Clean install: mandatory settings an edited default in `backup_only`
    /// fails; the release's default goes live in its place (#134).
    pub settings_reset: Vec<ConflictView>,
    /// Non-empty: start is refused until resolved.
    pub conflicts: Vec<ConflictView>,
    pub save_breaking_notice: Option<String>,
    /// The target release is save-breaking or the update skips over a save-breaking
    /// release: the player must acknowledge before the update starts (#213).
    pub breaks_saves: bool,
    pub space_needed: u64,
    /// Bytes this operation downloads: the complete archive (schema 3) or only the
    /// packs it needs (schema 4, #295).
    pub download_bytes: u64,
    pub token: String,
}

impl InspectionView {
    fn of(req: &OperationRequest, release: &Release, insp: Inspection, token: String) -> Self {
        Self {
            product_id: req.product_id.clone(),
            kind: req.kind,
            release: ReleaseSummary::of(&release.manifest),
            files_replaced_or_removed: insp.plan.to_backup.len() + insp.plan.to_keep.len(),
            files_to_backup: insp.plan.to_keep.len(),
            files_added: insp.plan.to_live.len(),
            files_kept: insp.kept,
            preserved: insp.preserved,
            backup_only: insp.backup_only,
            settings_reset: insp.settings_reset.into_iter().map(view).collect(),
            conflicts: insp.conflicts.into_iter().map(view).collect(),
            save_breaking_notice: insp.save_breaking_notice,
            breaks_saves: insp.breaks_saves,
            space_needed: insp.plan.space.total(),
            download_bytes: insp.plan.space.download,
            token,
        }
    }
}

fn view(c: Conflict) -> ConflictView {
    match c {
        Conflict::Setting {
            file,
            key,
            required,
            found,
        } => ConflictView::Setting {
            file,
            key,
            required,
            found,
        },
        Conflict::UnknownFile { path } => ConflictView::UnknownFile { path },
    }
}

/// Reply to `recover_product`; mirrors [`Recovery`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryView {
    Nothing,
    RolledBack,
    RolledForward,
}

/// Turns the transaction's boundary checks and counts into progress events;
/// never injects.
struct Progress<F> {
    product_id: ProductId,
    kind: OperationKind,
    reached: Mutex<Option<Boundary>>,
    /// The phase of the step running, which counts are reported in (#307).
    phase: Mutex<Phase>,
    /// When a count was last emitted, for [`COUNT_INTERVAL`].
    counted: Mutex<Option<Instant>>,
    emit: F,
}

impl<F: Fn(ProgressEvent)> Progress<F> {
    fn new(product_id: ProductId, kind: OperationKind, emit: F) -> Self {
        Self {
            product_id,
            kind,
            reached: Mutex::new(None),
            phase: Mutex::new(Phase::Planning),
            counted: Mutex::new(None),
            emit,
        }
    }

    fn event(&self, phase: Phase, boundary: Option<Boundary>) -> ProgressEvent {
        ProgressEvent {
            product_id: self.product_id.clone(),
            kind: self.kind,
            phase,
            boundary,
            bytes_done: None,
            bytes_total: None,
            files_done: None,
            files_total: None,
        }
    }

    /// Emits `(done, total)` as bytes or files of the running step's phase,
    /// rate-limited except the final one.
    fn count(&self, done: u64, total: u64, files: bool) {
        // Each lock is released before the emit.
        let (Ok(boundary), Ok(phase)) = (
            self.reached.lock().map(|b| *b),
            self.phase.lock().map(|p| *p),
        ) else {
            return;
        };
        {
            let Ok(mut counted) = self.counted.lock() else {
                return;
            };
            let recent = counted.is_some_and(|t| t.elapsed() < COUNT_INTERVAL);
            // An unknown total (0) is rate-limited throughout.
            if recent && (total == 0 || done < total) {
                return;
            }
            *counted = Some(Instant::now());
        }
        let mut e = self.event(phase, boundary);
        if files {
            (e.files_done, e.files_total) = (Some(done), Some(total));
        } else {
            (e.bytes_done, e.bytes_total) = (Some(done), Some(total));
        }
        (self.emit)(e)
    }
}

fn phase(b: Boundary) -> Phase {
    use Boundary::*;
    match b {
        TransactionOpened => Phase::Planning,
        DownloadComplete => Phase::Downloading,
        Staged => Phase::Extracting,
        StagedInventoryVerified | LiveVerified => Phase::Verifying,
        LiveMovedToBackup
        | CleanInstallBackupMade
        | StagedMovedToLive
        | PlayerFilesCarriedForward => Phase::Activating,
        InstalledRecordCommitted => Phase::Committing,
        CleanedUp => Phase::CleaningUp,
        RollbackStarted | NewEntriesRemovedFromLive | BackupRestoredToLive | RollbackVerified => {
            Phase::Recovering
        }
    }
}

impl<F: Fn(ProgressEvent) + Send + Sync> FaultInjector for Progress<F> {
    fn check(&self, b: Boundary, point: FaultPoint) -> Result<(), InjectedFault> {
        let Ok(mut reached) = self.reached.lock() else {
            return Ok(());
        };
        match point {
            FaultPoint::BeforeStep => {
                if let Ok(mut current) = self.phase.lock() {
                    *current = phase(b);
                }
                // A new step's first count is never held back by the last step's.
                if let Ok(mut counted) = self.counted.lock() {
                    *counted = None;
                }
                (self.emit)(self.event(phase(b), *reached))
            }
            FaultPoint::AfterStep => *reached = Some(b),
            _ => {}
        }
        Ok(())
    }

    fn bytes(&self, done: u64, total: u64) {
        self.count(done, total, false)
    }

    fn files(&self, done: u64, total: u64) {
        self.count(done, total, true)
    }
}

/// `inspect_operation`: the plan the player confirms before `start_operation`.
/// Consents in the request are ignored here; `start_operation` checks them.
#[tauri::command(rename_all = "snake_case")]
pub async fn inspect_operation(
    launcher: State<'_, Arc<Launcher>>,
    request: Versioned<OperationRequest>,
) -> Result<Versioned<InspectionView>, LauncherError> {
    let req = request.into_current()?;
    let resolved = launcher.resolve(&req, &AtomicBool::new(false), false)?;
    let (insp, token) = launcher.inspect(&resolved, req.record_only)?;
    Ok(Versioned::new(InspectionView::of(
        &req,
        &resolved.release,
        insp,
        token,
    )))
}

/// `start_operation`: runs the inspected operation on a worker thread. Returns
/// once it started; progress and the outcome arrive as [`PROGRESS_EVENT`] and
/// [`OUTCOME_EVENT`]. Refused with [`ErrorCode::InventoryMismatch`] when a fresh
/// inspection no longer matches `inspection_token`, and with
/// [`ErrorCode::OperationInProgress`] while this product has one running.
#[tauri::command(rename_all = "snake_case")]
pub async fn start_operation<R: Runtime>(
    app: AppHandle<R>,
    launcher: State<'_, Arc<Launcher>>,
    request: Versioned<OperationRequest>,
    inspection_token: String,
) -> Result<(), LauncherError> {
    let req = request.into_current()?;
    let cancel = Arc::new(AtomicBool::new(false));
    // Reserved under the app operation lock before anything is read, so two
    // starts cannot both pass and no Play or location change starts from here on.
    let reservation = {
        let mut running = launcher.running();
        running.refuse(&req.product_id)?;
        running
            .ops
            .insert(req.product_id.clone(), (cancel.clone(), req.kind));
        Reservation {
            launcher: Arc::clone(&launcher),
            product_id: req.product_id.clone(),
        }
    };
    // While reserved the selected D2R root cannot change (#97), so the root
    // resolved and checked here is the one the operation runs on.
    let resolved = launcher.resolve(&req, &cancel, true)?;
    launcher.refuse_if_game_running(&resolved.d2r)?;
    match launcher.inspect(&resolved, false) {
        Ok((_, token)) if token == inspection_token => {}
        Ok(_) => {
            return Err(LauncherError::new(
                ErrorCode::InventoryMismatch,
                "the product changed since it was inspected; inspect again",
            ))
        }
        Err(e) => return Err(e),
    }
    let launcher = Arc::clone(&launcher);
    let mut finish = Finish {
        app,
        reservation: Some(reservation),
        product_id: req.product_id,
        kind: req.kind,
        outcome: None,
    };
    std::thread::spawn(move || {
        let (product_id, kind) = (finish.product_id.clone(), finish.kind);
        let app = finish.app.clone();
        let host = GameAware {
            host: &*launcher.host,
            game: &*launcher.game,
            d2r: &resolved.d2r,
        };
        let progress = Progress::new(product_id.clone(), kind, move |e| {
            let _ = app.emit(PROGRESS_EVENT, Versioned::new(e));
        });
        let result = ops::run(
            &launcher.env(&host, &progress, &cancel),
            &resolved.request(),
        );
        finish.outcome = Some(match result {
            Ok(r) => {
                // A completed operation (e.g. Repair) is the way out of a startup
                // failure (#171): cleared before the outcome, so the UI rereads Play.
                if let Ok(mut startup) = locked(&launcher.startup) {
                    startup.remove(&product_id);
                }
                OperationOutcome::Succeeded {
                    product_id,
                    kind,
                    report: OutcomeReport {
                        preserved: r.preserved,
                        remaining: r.remaining,
                        clean_install_backups: r.clean_install_backups,
                    },
                }
            }
            Err(e) if e.code == ErrorCode::Cancelled => {
                OperationOutcome::Cancelled { product_id, kind }
            }
            Err(error) => {
                launcher.note_error(&error);
                OperationOutcome::Failed {
                    product_id,
                    kind,
                    error,
                }
            }
        });
    });
    Ok(())
}

/// Frees a product's `running` entry when dropped, so a panic or error between
/// reserving and starting never leaves it reserved (#53 item 6).
struct Reservation {
    launcher: Arc<Launcher>,
    product_id: ProductId,
}

impl Drop for Reservation {
    fn drop(&mut self) {
        let mut running = self.launcher.running();
        running.ops.remove(&self.product_id);
        running.roots.remove(&self.product_id);
    }
}

/// Ends a started operation even if it panics: frees the product, then emits the
/// outcome (`Failed` with `Internal` when none was recorded).
struct Finish<R: Runtime> {
    app: AppHandle<R>,
    reservation: Option<Reservation>,
    product_id: ProductId,
    kind: OperationKind,
    outcome: Option<OperationOutcome>,
}

impl<R: Runtime> Drop for Finish<R> {
    fn drop(&mut self) {
        // Freed before the outcome, so state read on the outcome is not running.
        drop(self.reservation.take());
        let outcome = self
            .outcome
            .take()
            .unwrap_or_else(|| OperationOutcome::Failed {
                product_id: self.product_id.clone(),
                kind: self.kind,
                error: LauncherError::new(
                    ErrorCode::Internal,
                    "the operation stopped unexpectedly",
                ),
            });
        let _ = self.app.emit(OUTCOME_EVENT, Versioned::new(outcome));
    }
}

/// `cancel_operation`: asks the running operation to stop. During activation it
/// rolls back safely; the outcome event reports when it has.
#[tauri::command(rename_all = "snake_case")]
pub async fn cancel_operation(
    launcher: State<'_, Arc<Launcher>>,
    request: Versioned<CancelRequest>,
) -> Result<(), LauncherError> {
    let req = request.into_current()?;
    let running = launcher.running();
    let (cancel, _) = running
        .ops
        .get(&req.product_id)
        .ok_or_else(|| invalid(format!("{} has no operation running", req.product_id.0)))?;
    cancel.store(true, Ordering::Relaxed);
    Ok(())
}

/// `recover_product`: startup recovery before Play is enabled, and the way out of
/// [`ErrorCode::RecoveryRequired`]. Refused with [`ErrorCode::GameRunning`] while
/// any process runs under the D2R root.
#[tauri::command(rename_all = "snake_case")]
pub async fn recover_product(
    launcher: State<'_, Arc<Launcher>>,
    product_id: ProductId,
) -> Result<Versioned<RecoveryView>, LauncherError> {
    launcher.recover(&product_id).map(Versioned::new)
}

impl Launcher {
    /// Reserves `product_id` as recovering under the app operation lock (so no
    /// Play, location change or operation on it starts meanwhile), then recovers.
    pub(super) fn recover(&self, product_id: &ProductId) -> Result<RecoveryView, LauncherError> {
        let d2r = {
            let mut running = self.running();
            running.refuse(product_id)?;
            let d2r = self.d2r_root(&*locked(&self.state)?)?;
            self.refuse_if_game_running(&d2r)?;
            running.recovering.insert(product_id.clone());
            d2r
        };
        let _reserved = Recovering(self, product_id);
        let manifest = self.recovery_manifest(product_id, &d2r)?;
        self.check_product_root(&d2r, &manifest, manifest.schema_version == 5, true)?;
        let cancel = AtomicBool::new(false);
        let host = GameAware {
            host: &*self.host,
            game: &*self.game,
            d2r: &d2r,
        };
        let env = self.env(&host, &NoFaults, &cancel);
        Ok(match ops::recover(&env, &d2r, &manifest)? {
            Recovery::Nothing => RecoveryView::Nothing,
            Recovery::RolledBack => RecoveryView::RolledBack,
            Recovery::RolledForward => RecoveryView::RolledForward,
        })
    }
}

/// Frees a product's recovery reservation when dropped, even on a panic.
struct Recovering<'a>(&'a Launcher, &'a ProductId);

impl Drop for Recovering<'_> {
    fn drop(&mut self) {
        let mut running = self.0.running();
        running.recovering.remove(self.1);
        running.roots.remove(self.1);
    }
}

#[cfg(test)]
mod earlier_tests {
    use super::*;

    fn fixture(rel: &str) -> Vec<u8> {
        let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../fixtures/catalog")
            .join(rel);
        std::fs::read(p).unwrap()
    }

    /// #134: clean install's evidence is every other cached manifest of the product,
    /// never the target itself, another product's, or bytes that fail validation.
    #[test]
    fn earlier_lists_other_valid_cached_manifests_of_the_product() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = StateStore::open(dir.path());
        let pd2r = ProductId("pd2r".into());
        let old = fixture("real/pd2r-0.1.0-alpha/release-manifest.json");
        let target = fixture("valid/release-manifest.json");
        state
            .put_cached("manifest/pd2r/pd2r-0.1.0-alpha", &old)
            .unwrap();
        state
            .put_cached("manifest/pd2r/pd2r-0.4.0-alpha.1", &target)
            .unwrap();
        state.put_cached("manifest/pd2r/broken", b"{}").unwrap();
        state
            .put_cached("manifest/pd2rx/pd2r-0.1.0-alpha", &old)
            .unwrap();
        state.put_cached("feed", b"{}").unwrap();

        let earlier =
            CachedReleases::default().earlier(&Mutex::new(state), &pd2r, "pd2r-0.4.0-alpha.1");

        let ids: Vec<_> = earlier.iter().map(|m| m.release_id.as_str()).collect();
        assert_eq!(ids, ["pd2r-0.1.0-alpha"]);
    }

    /// #302: a manifest is parsed once per SHA-256; new bytes are parsed again.
    #[test]
    fn a_cached_manifest_is_parsed_once_per_sha256() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = StateStore::open(dir.path());
        let pd2r = ProductId("pd2r".into());
        let id = "pd2r-0.4.0-alpha.1";
        let bytes = fixture("valid/release-manifest.json");
        let releases = CachedReleases::default();
        let parses = || releases.parses.load(Ordering::Relaxed);

        let sha = state
            .put_cached(&format!("manifest/pd2r/{id}"), &bytes)
            .unwrap();
        releases
            .cached_manifest(&mut state, &pd2r, id, &sha)
            .unwrap();
        releases
            .cached_manifest(&mut state, &pd2r, id, &sha)
            .unwrap();
        assert_eq!(parses(), 1);

        let changed = [bytes.as_slice(), b"\n"].concat();
        let new_sha = state
            .put_cached(&format!("manifest/pd2r/{id}"), &changed)
            .unwrap();
        assert!(releases
            .cached_manifest(&mut state, &pd2r, id, &sha)
            .is_err());
        releases
            .cached_manifest(&mut state, &pd2r, id, &new_sha)
            .unwrap();
        assert_eq!(parses(), 2);
    }

    /// #302: warm parses the recommended manifest outside State and keeps only
    /// the installed and recommended ones.
    #[test]
    fn warm_parses_the_recommended_manifest_and_drops_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = StateStore::open(dir.path());
        let pd2r = ProductId("pd2r".into());
        let old = fixture("real/pd2r-0.1.0-alpha/release-manifest.json");
        state
            .put_cached("manifest/pd2r/pd2r-0.1.0-alpha", &old)
            .unwrap();
        let sha = state
            .put_cached(
                "manifest/pd2r/pd2r-0.4.0-alpha.1",
                &fixture("valid/release-manifest.json"),
            )
            .unwrap();
        state
            .put_cached("feed", &fixture("valid/feed.json"))
            .unwrap();
        let releases = CachedReleases::default();
        let old_sha = state
            .cached_blob("manifest/pd2r/pd2r-0.1.0-alpha")
            .unwrap()
            .0;
        releases
            .cached_manifest(&mut state, &pd2r, "pd2r-0.1.0-alpha", &old_sha)
            .unwrap();
        assert_eq!(releases.parsed().len(), 1);

        let state = Mutex::new(state);
        releases.warm(&state);
        assert_eq!(releases.parsed().keys().collect::<Vec<_>>(), [&sha]);
        let mut state = state.into_inner().unwrap();
        let id = "pd2r-0.4.0-alpha.1";
        releases
            .cached_manifest(&mut state, &pd2r, id, &sha)
            .unwrap();
        assert_eq!(releases.parses.load(Ordering::Relaxed), 2);
    }

    /// #302: older manifests are parsed without the State lock and never kept.
    #[test]
    fn earlier_parses_outside_the_state_lock_and_keeps_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = StateStore::open(dir.path());
        let pd2r = ProductId("pd2r".into());
        let old = fixture("real/pd2r-0.1.0-alpha/release-manifest.json");
        for n in 1..=3 {
            let bytes = [old.as_slice(), &vec![b' '; n]].concat();
            state
                .put_cached(&format!("manifest/pd2r/old-{n}"), &bytes)
                .unwrap();
        }
        let state = Arc::new(Mutex::new(state));
        let probe = Arc::clone(&state);
        let releases = CachedReleases {
            on_parse: Some(Box::new(move || {
                assert!(probe.try_lock().is_ok(), "parsed with State locked")
            })),
            ..Default::default()
        };

        let earlier = releases.earlier(&state, &pd2r, "pd2r-0.4.0-alpha.1");
        assert_eq!(earlier.len(), 3);
        assert_eq!(releases.parses.load(Ordering::Relaxed), 3);
        assert!(releases.parsed().is_empty());
    }
}
