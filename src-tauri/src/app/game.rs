//! Slice 3 commands (#60): the D2R location, readiness, catalog refresh, loader
//! guidance and Play. The frontend sends product IDs only: the location comes from
//! the native folder picker, the download page from a fixed constant.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, Runtime, State};

use super::operations::{
    invalid, locked, Launcher, RecoveryView, Release, ReleaseSummary, Running,
};
use super::winapi::{self, ProcessHandle};
use crate::account::companion::Companion;
use crate::account::whispers::Whispers;
use crate::account::{Account, AccountStatus};
use crate::catalog::{self, Availability, Feed, FEED_IDENTITY};
use crate::contract::{
    ErrorCode, GameLocation, LauncherError, LoaderGuidance, OperationKind, ProductId, Readiness,
    RunningGame, Versioned, LOADER_RELEASES_PAGE,
};
use crate::game::process::{wait_until_exited, wait_until_exited_after_handoff};
use crate::game::readiness::{self, Facts};
use crate::game::{detect, launch, loader_setup, read_ahead};
use crate::install::journal::refuse_pending_journal;
use crate::install::plan::product_root;
use crate::state::InstalledRelease;

/// Event (`Versioned<()>`) telling the UI to read `get_product_state` again:
/// startup recovery finished, a catalog refresh ended, a game started outside Play
/// or exited, or the D2R location changed (#123: every view of product state rereads it, not only
/// the one that asked for the change).
pub const STATE_EVENT: &str = "product-state-changed";

/// How often the exit watcher looks for processes under the D2R root.
const EXIT_POLL: Duration = Duration::from_secs(1);

/// How often the game watcher looks for a game started outside Play (#153).
const START_POLL: Duration = Duration::from_secs(2);

/// How long a Play's watcher keeps looking for the game after the loader exited
/// cleanly (it hands off to D2R.exe, which may show up after the loader is gone).
pub(super) const HANDOFF_GRACE: Duration = Duration::from_secs(4);

/// A game that exits this soon after Play failed to start.
/// shortcut: a fixed threshold; make it configurable only if real crashes show otherwise.
pub(super) const STARTUP_WINDOW: Duration = Duration::from_secs(30);

/// The native UI the commands use. Production: [`SystemDesktop`]; tests a fake.
pub trait Desktop: Send + Sync {
    /// The native folder picker; `None` when the player cancels.
    fn pick_folder(&self) -> Option<PathBuf>;
    /// Opens an `https` URL in the default browser: a link from a validated
    /// `news.json`, a bundled product page or the loader page, never one from the frontend.
    fn open_link(&self, url: &str) -> io::Result<()>;
    /// Opens `dir` in Explorer. Paths are built natively only.
    fn open_folder(&self, dir: &Path) -> io::Result<()>;
    /// Opens Explorer with `file` selected.
    fn show_in_folder(&self, file: &Path) -> io::Result<()>;
    /// The native save dialog for a diagnostics report; `None` when cancelled.
    fn pick_save_file(&self, default_name: &str) -> Option<PathBuf>;
    /// The `Saved Games` known folder.
    fn saved_games(&self) -> io::Result<PathBuf>;
    /// The launcher's value under the per-user Run key, `None` when absent.
    fn run_value(&self) -> io::Result<Option<String>>;
    /// Writes the launcher's Run value, or deletes it for `None`.
    fn set_run_value(&self, value: Option<&str>) -> io::Result<()>;
}

/// Only an `https://` URL with no NUL reaches the shell; every caller passes one.
fn https_link(url: &str) -> io::Result<()> {
    if url.starts_with("https://") && !url.contains('\0') {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected an https URL",
        ))
    }
}

fn explorer() -> std::process::Command {
    let windows = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    std::process::Command::new(Path::new(&windows).join("explorer.exe"))
}

/// The real desktop: the dialog plugin's folder picker (Rust side only; no JS
/// permission is granted) and the Windows shell.
pub struct SystemDesktop(pub AppHandle);

impl Desktop for SystemDesktop {
    fn pick_folder(&self) -> Option<PathBuf> {
        use tauri_plugin_dialog::DialogExt;
        self.0
            .dialog()
            .file()
            .set_title("Choose the Diablo II: Resurrected folder")
            .blocking_pick_folder()?
            .into_path()
            .ok()
    }

    fn open_link(&self, url: &str) -> io::Result<()> {
        https_link(url)?;
        // The registered https handler, not explorer.exe: Explorer can take a long
        // OAuth URL for a folder. "open" with no parameters: nothing else is parsed.
        #[cfg(windows)]
        {
            #[link(name = "shell32")]
            extern "system" {
                fn ShellExecuteW(
                    hwnd: isize,
                    verb: *const u16,
                    file: *const u16,
                    parameters: *const u16,
                    directory: *const u16,
                    show: i32,
                ) -> isize;
            }
            let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
            let (verb, target) = (wide("open"), wide(url));
            let null = std::ptr::null();
            // SAFETY: both strings are NUL-terminated and outlive the call. 1 = SW_SHOWNORMAL.
            let result = unsafe { ShellExecuteW(0, verb.as_ptr(), target.as_ptr(), null, null, 1) };
            // Per the API, a value above 32 is success.
            if result <= 32 {
                return Err(io::Error::other(format!(
                    "could not open the default browser ({result})"
                )));
            }
            Ok(())
        }
        #[cfg(not(windows))]
        Err(io::Error::new(io::ErrorKind::Unsupported, "Windows only"))
    }

    fn open_folder(&self, dir: &Path) -> io::Result<()> {
        explorer().arg(dir).spawn().map(drop)
    }

    fn show_in_folder(&self, file: &Path) -> io::Result<()> {
        let mut cmd = explorer();
        // Explorer wants `/select,"<path>"` verbatim; Windows paths cannot hold `"`.
        #[cfg(windows)]
        std::os::windows::process::CommandExt::raw_arg(
            &mut cmd,
            format!("/select,\"{}\"", file.display()),
        );
        cmd.spawn().map(drop)
    }

    fn pick_save_file(&self, default_name: &str) -> Option<PathBuf> {
        use tauri_plugin_dialog::DialogExt;
        self.0
            .dialog()
            .file()
            .set_title("Save diagnostics")
            .set_file_name(default_name)
            .add_filter("Text", &["txt"])
            .blocking_save_file()?
            .into_path()
            .ok()
    }

    fn saved_games(&self) -> io::Result<PathBuf> {
        winapi::saved_games()
    }

    fn run_value(&self) -> io::Result<Option<String>> {
        winapi::hkcu_value(winapi::RUN_KEY, &self.0.config().identifier)
    }

    fn set_run_value(&self, value: Option<&str>) -> io::Result<()> {
        winapi::set_hkcu_value(winapi::RUN_KEY, &self.0.config().identifier, value)
    }
}

/// A [`GameLocation`] as the commands reply with it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocationView {
    #[serde(flatten)]
    pub location: GameLocation,
    /// Products whose install folder exists under this root.
    pub installed_products: Vec<ProductId>,
}

/// The tracked game exited within [`STARTUP_WINDOW`] of Play.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartupFailed {
    /// From `GetExitCodeProcess` when the started process could be opened.
    pub exit_code: Option<i32>,
}

/// The last catalog refresh in this launcher run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum CatalogState {
    NotRefreshed,
    Refreshing,
    /// The feed refreshed. `product_errors` are products whose own manifest failed
    /// (404, too new for this launcher, ...); each keeps its cached release and
    /// reads as [`CatalogState::Failed`] in its own `ProductState`.
    Refreshed {
        #[serde(skip)]
        product_errors: Vec<(ProductId, LauncherError)>,
    },
    /// Offline or invalid metadata, or (in a product's own state) that product's
    /// manifest failing: `error.code` tells `launcher_update_required` from the
    /// rest. The last valid cached metadata stays in use.
    Failed {
        error: LauncherError,
    },
}

impl CatalogState {
    /// This state as `product` sees it: [`CatalogState::Failed`] with its own error
    /// when only its manifest failed in the last refresh.
    fn for_product(self, product: &ProductId) -> Self {
        match self {
            Self::Refreshed { product_errors } => product_errors
                .into_iter()
                .find(|(id, _)| id == product)
                .map_or(
                    Self::Refreshed {
                        product_errors: Vec::new(),
                    },
                    |(_, error)| Self::Failed { error },
                ),
            other => other,
        }
    }
}

#[cfg(test)]
mod catalog_state_tests {
    use super::*;
    use crate::contract::ErrorCode;

    #[test]
    fn only_https_links_without_nul_reach_the_shell() {
        assert!(https_link("https://discord.com/oauth2/authorize?client_id=1&state=s").is_ok());
        for bad in [
            "http://discord.com/",
            "HTTPS://discord.com/",
            "file:///C:/Windows",
            "C:\\Windows",
            "",
            "https://discord.com/\0x",
        ] {
            let e = https_link(bad).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::InvalidInput, "{bad:?}");
        }
    }

    #[test]
    fn a_failed_product_reads_failed_with_its_own_error_and_the_others_refreshed() {
        let error = LauncherError::new(ErrorCode::LauncherUpdateRequired, "too old");
        let state = CatalogState::Refreshed {
            product_errors: vec![(ProductId("pd2rx".into()), error.clone())],
        };
        assert_eq!(
            state.clone().for_product(&ProductId("pd2rx".into())),
            CatalogState::Failed { error }
        );
        assert_eq!(
            state.for_product(&ProductId("09".into())),
            CatalogState::Refreshed {
                product_errors: Vec::new()
            }
        );
    }
}

/// Reply to `get_product_state`.
///
/// Offline/no-catalog: `installed` and `recommended` are both null (nothing was
/// ever installed and no valid feed is cached), so there is no release to offer;
/// `catalog` says why. Readiness is then `not_installed` or an earlier reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProductState {
    pub product_id: ProductId,
    pub installed: Option<InstalledRelease>,
    /// `None` when the feed or manifest is unavailable or invalid.
    pub recommended: Option<ReleaseSummary>,
    /// The operation running on this product, if any.
    pub running: Option<OperationKind>,
    /// A cancel was requested and the running operation has not ended yet.
    pub cancelling: bool,
    /// This product's D2R location, `None` when none is selected or it no longer validates.
    pub location: Option<LocationView>,
    pub readiness: Readiness,
    /// The earliest-started process under the D2R root, any product.
    pub running_game: Option<RunningGame>,
    /// Set when readiness is `loader_missing`, `loader_unsupported` or `loader_modified`.
    pub loader_guidance: Option<LoaderGuidance>,
    pub catalog: CatalogState,
    /// The last Play's game exited within 30 s; the next Play clears it.
    pub startup_failed: Option<StartupFailed>,
    /// The installed release's folder is gone: Play is refused until Repair restores it.
    #[serde(default)]
    pub mod_missing: bool,
    /// Not installed, and the last valid feed offers no release of it yet.
    #[serde(default)]
    pub coming_soon: bool,
    /// While a game runs in this product's D2R folder: the product the launcher
    /// started there, `None` when the game was started another way.
    #[serde(default)]
    pub running_product: Option<ProductId>,
}

/// What one fresh assessment found.
pub(super) struct Assessed {
    record: Option<InstalledRelease>,
    pub(super) location: Option<GameLocation>,
    pub(super) installed: Option<Release>,
    recommended: Option<Release>,
    pub(super) readiness: Readiness,
    running: Vec<RunningGame>,
    guidance: Option<LoaderGuidance>,
    /// A release is installed but its product folder is gone (deleted outside the launcher).
    pub(super) mod_missing: bool,
}

/// Refuses a D2R root that is, or lies inside, a symlink or junction (#66 review):
/// writes would land somewhere other than the folder the player chose.
pub(super) fn refuse_linked_root(d2r: &Path) -> Result<(), LauncherError> {
    let abs = std::path::absolute(d2r).unwrap_or_else(|_| d2r.to_path_buf());
    for dir in abs.ancestors() {
        if std::fs::symlink_metadata(dir).is_ok_and(|m| detect::is_link(&m)) {
            return Err(LauncherError::new(
                ErrorCode::D2rNotFound,
                format!(
                    "{} is a link or junction. Choose the real Diablo II: Resurrected folder.",
                    dir.display()
                ),
            ));
        }
    }
    Ok(())
}

fn internal(e: impl std::fmt::Display) -> LauncherError {
    LauncherError::new(ErrorCode::Internal, e.to_string())
}

impl Launcher {
    /// Gathers fresh [`Facts`] and assesses `product`. Guidance gets the same
    /// manifest readiness used: the installed one, else the recommended one.
    pub(super) fn assess(&self, product: &ProductId) -> Result<Assessed, LauncherError> {
        let (remembered, record, installed, recommended) = {
            let mut state = locked(&self.state)?;
            let remembered = state
                .preferences()
                .location_of(product)
                .map(Path::to_path_buf);
            let record = state.installed_release(product).cloned();
            let installed = match &record {
                Some(r) => Some(self.releases.installed(&mut state, r)?),
                None => None,
            };
            // An unavailable feed only hides the update offer; it never implies readiness.
            let recommended = self.releases.recommended(&mut state, product).ok();
            (remembered, record, installed, recommended)
        };
        // A remembered folder later replaced by a link is refused like a picked one (#95).
        let location = remembered
            .and_then(|p| detect::validate(&p, &*self.game).ok())
            .filter(|l| refuse_linked_root(&l.path).is_ok());
        let manifest = installed
            .as_ref()
            .or(recommended.as_ref())
            .map(|r| &r.manifest);
        // A listing failure blocks like a running game (below), never "not running".
        let (running, listing_failed) = match &location {
            Some(l) => match self.games_under(&l.path) {
                Ok(games) => (games, false),
                Err(_) => (Vec::new(), true),
            },
            None => (Vec::new(), false),
        };
        // Fails closed like Play's own recheck: an uncheckable journal is pending.
        let journal = match (&location, manifest) {
            (Some(l), Some(m)) => refuse_pending_journal(&product_root(&l.path, m)).is_err(),
            _ => false,
        };
        let facts = Facts {
            location: location.as_ref(),
            installed: installed.as_ref().map(|r| &r.manifest),
            recommended: recommended.as_ref().map(|r| &r.manifest),
            // Until startup recovery finished, every product waits for it.
            recovery_pending: journal || !self.recovered.load(Ordering::SeqCst),
            unverified: record.as_ref().is_some_and(|r| !r.verified),
            running: &running,
        };
        let mod_missing = matches!((&location, &installed), (Some(l), Some(i))
            if !product_root(&l.path, &i.manifest).is_dir());
        let readiness = match readiness::assess(&facts, &self.hashes, &*self.game) {
            Ok(Readiness::D2rMissing) => Readiness::D2rMissing,
            // shortcut: `since: 0` when the processes could not be listed at all.
            Ok(_) if listing_failed => Readiness::Running { since: 0 },
            // The mod folder was deleted outside the launcher: Play would start -mod with no mod.
            Ok(Readiness::Ready | Readiness::UpdateAvailable) if mod_missing => {
                Readiness::RepairNeeded
            }
            Ok(Readiness::Ready)
                if record.as_ref().is_some_and(|r| r.packed_archive.is_none())
                    && recommended.as_ref().is_some_and(|r| {
                        record
                            .as_ref()
                            .is_some_and(|i| i.manifest_sha256 == r.sha256)
                            && crate::install::packed::supported(&r.manifest)
                    }) =>
            {
                Readiness::UpdateAvailable
            }
            Ok(r) => r,
            // A pinned loader file could not be hashed: unverified, so not playable.
            Err(_) => Readiness::BuildUnsupported {
                found: location
                    .as_ref()
                    .map(|l| l.build.clone())
                    .unwrap_or_default(),
                update_fixes: false,
            },
        };
        let mut guidance = manifest.and_then(|m| loader_setup::guidance(&readiness, m));
        if let (Some(g), Some(l), Readiness::LoaderUnsupported { found, .. }) =
            (&mut guidance, &location, &readiness)
        {
            g.needed_by = self.needing_loader(product, &l.path, found);
        }
        Ok(Assessed {
            record,
            location,
            installed,
            recommended,
            readiness,
            running,
            guidance,
            mod_missing,
        })
    }

    /// The other products installed at `d2r` whose release allows its loader `found`.
    fn needing_loader(&self, product: &ProductId, d2r: &Path, found: &str) -> Vec<ProductId> {
        let mut others = self.known_products();
        others.retain(|p| p != product);
        let Ok(mut state) = locked(&self.state) else {
            return Vec::new();
        };
        others.retain(|p| {
            let record = state.installed_release(p).filter(|r| r.is_at(d2r)).cloned();
            record
                .and_then(|r| self.releases.installed(&mut state, &r).ok())
                .is_some_and(|r| r.manifest.compatibility.allows_loader(found))
        });
        others
    }

    /// The exit watch running for `root`, if any: the product its Play started.
    pub(super) fn watched(&self, root: &Path) -> Option<Option<ProductId>> {
        let key = detect::same_folder_key(root);
        self.exit_watches
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|(r, _)| detect::same_folder_key(r) == key)
            .map(|(_, p)| p.clone())
            .max()
    }

    /// Every product State knows, each once: installed ones, then the cached feed's.
    /// A product installed in several D2R folders has several records.
    pub fn known_products(&self) -> Vec<ProductId> {
        let mut products: Vec<ProductId> = Vec::new();
        if let Ok(mut s) = locked(&self.state) {
            // Alpha League is an internal product of PD2R (#329), never listed.
            let mut ids: Vec<ProductId> = s
                .installed_releases()
                .iter()
                .map(|r| r.product_id.clone())
                .filter(|p| p.0 != crate::alpha::ALPHA_PRODUCT)
                .collect();
            let feed = s
                .cached(FEED_IDENTITY)
                .and_then(|c| Feed::parse(&c.bytes).ok());
            ids.extend(
                feed.into_iter()
                    .flat_map(|f| f.products)
                    .map(|p| p.product_id),
            );
            for id in ids {
                if !products.contains(&id) {
                    products.push(id);
                }
            }
        }
        products
    }

    /// Whether no release of `product` is installed and the cached feed offers none
    /// (coming soon, or not listed), so it has no manifest to recover against.
    fn is_coming_soon(&self, product: &ProductId) -> bool {
        let Ok(mut s) = locked(&self.state) else {
            return false;
        };
        if s.installed_release(product).is_some() {
            return false;
        }
        s.cached(FEED_IDENTITY)
            .and_then(|c| Feed::parse(&c.bytes).ok())
            .is_some_and(|f| {
                !matches!(
                    f.product(product).map(|p| &p.availability),
                    Some(Availability::Available(_))
                )
            })
    }

    /// `location` with the known products whose install folder exists under it.
    pub(super) fn view(&self, location: GameLocation) -> LocationView {
        let installed_products = self
            .known_products()
            .into_iter()
            .filter(|p| {
                self.manifest_of(p)
                    .is_ok_and(|r| product_root(&location.path, &r.manifest).is_dir())
            })
            .collect();
        LocationView {
            location,
            installed_products,
        }
    }

    /// The installed release's manifest, else the recommended one.
    pub(super) fn manifest_of(&self, product: &ProductId) -> Result<Release, LauncherError> {
        let mut state = locked(&self.state)?;
        match state.installed_release(product).cloned() {
            Some(record) => self.releases.installed(&mut state, &record),
            None => self.releases.recommended(&mut state, product),
        }
    }

    pub(super) fn state_of(&self, product: &ProductId) -> Result<ProductState, LauncherError> {
        let (running, cancelling) = match self.running().ops.get(product) {
            Some((cancel, kind)) => (Some(*kind), cancel.load(Ordering::Relaxed)),
            None => (None, false),
        };
        let assessed = self.assess(product)?;
        let catalog = self
            .catalog
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let catalog = catalog.for_product(product);
        let coming_soon = running.is_none() && self.is_coming_soon(product);
        let running_product = match (&assessed.readiness, &assessed.location) {
            (Readiness::Running { .. }, Some(l)) => self.watched(&l.path).flatten(),
            _ => None,
        }
        // Alpha League is an internal product of PD2R (#329).
        .map(|p| match p.0 == crate::alpha::ALPHA_PRODUCT {
            true => ProductId(crate::alpha::STANDARD_PRODUCT.to_owned()),
            false => p,
        });
        Ok(ProductState {
            product_id: product.clone(),
            installed: assessed.record,
            recommended: assessed
                .recommended
                .map(|r| ReleaseSummary::of(&r.manifest)),
            running,
            cancelling,
            location: assessed.location.map(|l| self.view(l)),
            readiness: assessed.readiness,
            running_game: assessed.running.into_iter().min_by_key(|g| g.since),
            loader_guidance: assessed.guidance,
            catalog,
            startup_failed: locked(&self.startup)?.get(product).copied(),
            mod_missing: assessed.mod_missing,
            coming_soon,
            running_product,
        })
    }

    /// `OperationInProgress` while any operation or recovery runs, `GameRunning`
    /// while a game runs under `product`'s current root.
    fn refuse_location_change(
        &self,
        running: &Running,
        product: &ProductId,
    ) -> Result<(), LauncherError> {
        running.refuse_any()?;
        let current = locked(&self.state)?
            .preferences()
            .location_of(product)
            .map(Path::to_path_buf);
        match current {
            Some(d2r) => self.refuse_if_game_running(&d2r),
            None => Ok(()),
        }
    }

    fn set_location(
        &self,
        product: &ProductId,
        picked: &Path,
    ) -> Result<GameLocation, LauncherError> {
        if super::news::product_page(product).is_none() && self.manifest_of(product).is_err() {
            return Err(invalid(format!("unknown product {}", product.0)));
        }
        let bundled = super::news::product_pages().iter();
        let mut others: Vec<_> = bundled.map(|(id, _)| ProductId(id.clone())).collect();
        others.extend(self.known_products());
        // Held so no operation or Play starts while the location changes.
        let running = self.running();
        self.refuse_location_change(&running, product)?;
        let location = detect::validate(picked, &*self.game)?;
        refuse_linked_root(&location.path)?;
        self.refuse_if_game_running(&location.path)?;
        let mut state = locked(&self.state)?;
        let mut prefs = state.preferences().clone();
        prefs.set_location(product, &location.path, &others);
        state.set_preferences(prefs)?;
        drop(state);
        self.stamp_records();
        Ok(location)
    }

    /// Records from before they carried a location (#260) belong to the product's
    /// location only when the product's folder is there; otherwise they stay unknown.
    pub(super) fn stamp_records(&self) {
        let Ok(mut state) = locked(&self.state) else {
            return;
        };
        let unknown: Vec<InstalledRelease> = state
            .installed_releases()
            .iter()
            .filter(|r| r.d2r_location.is_none())
            .cloned()
            .collect();
        for r in unknown {
            // No cached manifest: the folder can't be found, so the record stays unknown.
            let Ok(release) = self.releases.installed(&mut state, &r) else {
                continue;
            };
            let selected = state.preferences().location_of(&r.product_id);
            let Some(selected) = selected.map(Path::to_path_buf) else {
                continue;
            };
            if product_root(&selected, &release.manifest).is_dir() {
                let _ = state.stamp_location(&r.product_id, &selected);
            }
        }
    }

    /// Play under the app operation lock: no operation may run, and two Plays
    /// cannot both pass the recheck in [`launch::play`].
    pub(super) fn play<R: Runtime>(
        self: &Arc<Self>,
        app: &AppHandle<R>,
        product: &ProductId,
        account: Option<&Arc<Account>>,
    ) -> Result<RunningGame, LauncherError> {
        // Do network I/O outside the operation lock. Offline Standard always works.
        let pd2r = account.filter(|_| product.0 == crate::alpha::STANDARD_PRODUCT);
        let grant = pd2r.and_then(|account| match account.status() {
            AccountStatus::SignedIn { account_id, .. } => {
                let grant = account.launch_grant(&account_id);
                // No companion (a pipe error): the launch handoff alone, as before.
                let companion = Companion::start(Arc::clone(account), &account_id).ok();
                let env = launch::grant_env(grant, companion.as_ref());
                Some((account, account_id, env, companion))
            }
            _ => None,
        });
        // Signed out, or the account changed before spawn: the game owns nothing (#432).
        let signed_out = pd2r.map_or_else(Vec::new, |_| launch::no_grant_env());
        let running = self.running();
        running.refuse_any()?;
        // Private Standard (#340) would write this profile's own saves.
        super::private_stage::refuse_personal_profile(
            super::private_stage::private(),
            self.desktop.saved_games(),
        )?;
        let a = self.assess(product)?;
        let refused = |code| LauncherError::new(code, format!("not playable: {:?}", a.readiness));
        if let Some(code) = a.readiness.play_refusal() {
            return Err(refused(code));
        }
        if a.mod_missing {
            return Err(refused(ErrorCode::ProductNotInstalled));
        }
        // Playable readiness implies both; Internal only guards that invariant.
        let (Some(location), Some(installed)) = (a.location, a.installed) else {
            return Err(refused(ErrorCode::Internal));
        };
        // Global extensions an Alpha game set aside (#353) come back first; never
        // start Standard without them.
        if crate::alpha::held::pending(&location.path) {
            self.refuse_running_game(&location.path)?;
            crate::alpha::held::restore(&location.path).map_err(super::alpha::refused)?;
        }
        // Keep sign-out serialized with spawn. Only a failed account check
        // falls back to ordinary Play. Never retry a failed spawn.
        let start = |env: &[(String, String)]| {
            launch::play_env(
                &location,
                &installed.manifest,
                &a.readiness,
                &*self.game,
                env,
            )
        };
        // The companion lives with the game it was started for, or not at all.
        let (game, companion) = match grant {
            Some((account, id, env, companion)) => {
                match account.while_signed_in_as(&id, || Ok(start(&env))) {
                    Ok(game) => (game, companion),
                    Err(_) => (start(&signed_out), None),
                }
            }
            None => (start(&signed_out), None),
        };
        let game = game.map_err(|e| match e.code {
            // play's only Internal is a process-listing failure: fail closed.
            ErrorCode::Internal => LauncherError::new(ErrorCode::GameRunning, e.message),
            _ => e,
        })?;
        // Opened at once, so the exit code is still readable after the exit.
        let mut tracked = Tracked {
            product: product.clone(),
            started: Instant::now(),
            process: ProcessHandle::open(game.pid),
            read_ahead: None,
            after_exit: None,
            companion,
            whispers: None,
        };
        locked(&self.startup)?.remove(product);
        let launcher = Arc::clone(self);
        tracked.read_ahead =
            read_ahead::start(location.path.clone(), installed.manifest, move |line| {
                launcher.log(&line);
            });
        // Still under the operation lock, so the game watcher never sees this
        // game without its exit watch and announces it again.
        self.watch_exit(app, location.path.clone(), Some(tracked));
        drop(running);
        Ok(game)
    }

    /// Emits [`STATE_EVENT`] once nothing runs under `root` any more. A `tracked`
    /// Play that ended within [`STARTUP_WINDOW`] is recorded as a startup failure.
    pub(super) fn watch_exit<R: Runtime>(
        self: &Arc<Self>,
        app: &AppHandle<R>,
        root: PathBuf,
        tracked: Option<Tracked>,
    ) {
        let (launcher, app) = (Arc::clone(self), app.clone());
        let watch = (root.clone(), tracked.as_ref().map(|t| t.product.clone()));
        self.exit_watches
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(watch.clone());
        std::thread::spawn(move || {
            // An enumeration failure ends the watch; the UI then reads the state.
            let mut images = Vec::new();
            let mut tracked = tracked;
            let exited = match &tracked {
                // The loader exits 0 once it has started the game (#200); only a
                // loader that crashed (non-zero) ends the watch without a hand-off.
                // Its exit code is only known once it has exited, so the grace is
                // decided each time the root goes empty, not at spawn.
                Some(t) => wait_until_exited_after_handoff(
                    &root,
                    &*launcher.game,
                    EXIT_POLL,
                    &mut || {
                        if t.process
                            .as_ref()
                            .and_then(|p| p.exit_code())
                            .is_some_and(|c| c != 0)
                        {
                            Duration::ZERO
                        } else {
                            launcher.handoff_grace
                        }
                    },
                    &mut |running| {
                        for g in running {
                            let name = g
                                .image
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned());
                            if let Some(name) = name.filter(|n| !images.contains(n)) {
                                images.push(name);
                            }
                        }
                    },
                ),
                None => {
                    wait_until_exited(&root, &*launcher.game, EXIT_POLL).map(|()| Instant::now())
                }
            }
            .ok();
            let mut upload = None;
            if let Some(t) = &mut tracked {
                // Stop the optional reads and the companion before advertising
                // the game as exited.
                drop(t.read_ahead.take());
                drop(t.companion.take());
                drop(t.whispers.take());
                // Always run: a failed watch must still stop what the Play started.
                if let Some(after) = t.after_exit.take() {
                    upload = after(exited.is_some());
                }
            }
            {
                let mut watches = launcher
                    .exit_watches
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if let Some(i) = watches.iter().position(|w| *w == watch) {
                    watches.remove(i);
                }
            }
            // The window runs to the moment the root went empty, not to the end of
            // the grace that confirmed it.
            let window = launcher.startup_window;
            if let Some((t, emptied)) = tracked
                .zip(exited)
                .filter(|(t, at)| at.saturating_duration_since(t.started) < window)
            {
                let failed = StartupFailed {
                    exit_code: t.process.and_then(|p| p.exit_code()),
                };
                // So a report shows what ran under the root before it ended (#200).
                launcher.log(&format!(
                    "{} closed {}s after Play (exit code {:?}); processes seen: {}",
                    t.product.0,
                    emptied.saturating_duration_since(t.started).as_secs(),
                    failed.exit_code,
                    images.join(", ")
                ));
                if let Ok(mut startup) = locked(&launcher.startup) {
                    startup.insert(t.product, failed);
                }
            }
            let _ = app.emit(STATE_EVENT, Versioned::new(()));
            if let Some(upload) = upload {
                upload();
            }
        });
    }

    /// Game watcher (#153): every [`START_POLL`], announces a game that started
    /// under a product's D2R root outside Play (no exit watch runs there) with
    /// [`STATE_EVENT`], then watches its exit. Without it the UI would not reread
    /// state, so Restart to update and the product page would not show the hold.
    /// Runs until the launcher exits.
    fn watch_games<R: Runtime>(self: &Arc<Self>, app: &AppHandle<R>) {
        let (launcher, app) = (Arc::clone(self), app.clone());
        std::thread::spawn(move || loop {
            launcher.announce_started_game(&app);
            std::thread::sleep(START_POLL);
        });
    }

    fn announce_started_game<R: Runtime>(self: &Arc<Self>, app: &AppHandle<R>) {
        let Ok(roots) = locked(&self.state).map(|s| s.preferences().locations()) else {
            return;
        };
        // Under the operation lock, like Play's spawn and exit watch.
        let _running = self.running();
        for root in roots {
            // A listing failure already reads as running; nothing to announce.
            if self.watched(&root).is_none() && self.games_under(&root).is_ok_and(|g| !g.is_empty())
            {
                let _ = app.emit(STATE_EVENT, Versioned::new(()));
                self.watch_exit(app, root, None);
            }
        }
    }

    /// Startup (blocking; `run` calls it on a worker thread): recovers every
    /// installed product and every product of the cached feed (an interrupted
    /// first install has a journal but no record), then enables Play, watches a
    /// game already running under a root and any started later, and refreshes
    /// the catalog in the background.
    pub fn start_up<R: Runtime>(self: &Arc<Self>, app: &AppHandle<R>) {
        self.stamp_records();
        let roots = match locked(&self.state) {
            Ok(state) => {
                state.log(&format!("launcher {} started", app.package_info().version));
                for i in state.issues() {
                    let aside = i.quarantined_as.as_deref().unwrap_or("left in place");
                    state.log(&format!(
                        "state file {}: {:?}, {} ({aside})",
                        i.file, i.problem, i.detail
                    ));
                }
                state.preferences().locations()
            }
            Err(_) => Vec::new(),
        };
        for product in &self.known_products() {
            // Coming soon and not installed: nothing to recover, nothing to log (#234).
            if self.is_coming_soon(product) {
                continue;
            }
            // A failure leaves the journal; readiness then reports recovery_required.
            // Without a D2R location there is nothing to recover, so that refusal
            // is not logged on every start.
            match (self.recover(product), roots.is_empty()) {
                (Err(e), false) => self.log(&format!("recovery of {} failed: {e}", product.0)),
                // Logged so a report shows how an interrupted operation ended (#155).
                (Ok(how @ (RecoveryView::RolledBack | RecoveryView::RolledForward)), _) => {
                    self.log(&format!("recovery of {}: {how:?}", product.0))
                }
                _ => {}
            }
        }
        for root in &roots {
            self.restore_held_at_start(root);
        }
        self.recovered.store(true, Ordering::SeqCst);
        for root in roots {
            if self.games_under(&root).is_ok_and(|g| !g.is_empty()) {
                self.watch_exit(app, root, None);
            }
        }
        let _ = app.emit(STATE_EVENT, Versioned::new(()));
        self.watch_games(app);
        self.refresh_in_background(app);
    }

    /// What a crash or quit left set aside by an Alpha game (#353), put back under
    /// the operation lock when no game runs under `root`.
    pub(super) fn restore_held_at_start(&self, root: &Path) {
        let _op = self.running();
        if crate::alpha::held::pending(root) && self.refuse_running_game(root).is_ok() {
            self.restore_held(root);
        }
    }

    /// Appends one line to `launcher.log` (#125). Never call it with State locked.
    pub fn log(&self, line: &str) {
        if let Ok(state) = locked(&self.state) {
            state.log(line);
        }
    }

    /// Starts a catalog refresh unless one is running; emits [`STATE_EVENT`] when
    /// it ends.
    fn refresh_in_background<R: Runtime>(self: &Arc<Self>, app: &AppHandle<R>) {
        {
            let mut catalog = self.catalog.lock().unwrap_or_else(|e| e.into_inner());
            if *catalog == CatalogState::Refreshing {
                return;
            }
            *catalog = CatalogState::Refreshing;
        }
        let (launcher, app) = (Arc::clone(self), app.clone());
        std::thread::spawn(move || {
            launcher.releases.warm(&launcher.state);
            let done = match launcher.refresh_catalog() {
                Ok(product_errors) => {
                    for (product, error) in &product_errors {
                        launcher.log(&format!("catalog: {} manifest failed: {error}", product.0));
                    }
                    CatalogState::Refreshed { product_errors }
                }
                Err(error) => {
                    launcher.log(&format!("catalog refresh failed: {error}"));
                    CatalogState::Failed { error }
                }
            };
            launcher.releases.warm(&launcher.state);
            *launcher.catalog.lock().unwrap_or_else(|e| e.into_inner()) = done;
            let _ = app.emit(STATE_EVENT, Versioned::new(()));
        });
    }

    /// [`crate::catalog::refresh`] with its downloads ([`catalog::fetch`]) done
    /// before State is locked, so `get_product_state` never waits on the network;
    /// only [`catalog::apply`] runs under the lock.
    fn refresh_catalog(&self) -> Result<Vec<(ProductId, LauncherError)>, LauncherError> {
        let cancel = AtomicBool::new(false);
        let fetched = catalog::fetch(
            &self.feed_url,
            &mut |url, expect| self.downloader.fetch_bytes(url, expect, &cancel),
            &mut |identity| {
                let mut state = locked(&self.state).ok()?;
                state.cached(identity).map(|c| c.sha256)
            },
        )?;
        let failures = fetched.failures().to_vec();
        catalog::apply(&mut *locked(&self.state)?, fetched)?;
        Ok(failures)
    }
}

/// Runs once the watch ends, before the exit is announced (Alpha sync, #329):
/// `true` once the game is gone, `false` when the watch failed (it may still run).
/// Local work only. What it returns may wait on the network: it runs after the
/// exit is announced (#419).
pub(super) type AfterExit = Box<dyn FnOnce(bool) -> Option<Box<dyn FnOnce() + Send>> + Send>;

/// A Play whose game the exit watcher times against [`STARTUP_WINDOW`].
pub(super) struct Tracked {
    pub(super) product: ProductId,
    pub(super) started: Instant,
    pub(super) process: Option<ProcessHandle>,
    pub(super) read_ahead: Option<read_ahead::ReadAhead>,
    pub(super) after_exit: Option<AfterExit>,
    /// This game's account companion (#400), stopped when the watch ends.
    pub(super) companion: Option<Companion>,
    /// This League game's whisper pipe (#405), stopped with it too.
    pub(super) whispers: Option<Whispers>,
}

/// `get_product_state`: installed and recommended releases, the running operation,
/// the selected location, readiness, the running game, loader guidance and the
/// catalog state. Assessed fresh on every call ("Check again").
#[tauri::command(rename_all = "snake_case")]
pub async fn get_product_state(
    launcher: State<'_, Arc<Launcher>>,
    product_id: ProductId,
) -> Result<Versioned<ProductState>, LauncherError> {
    launcher.state_of(&product_id).map(Versioned::new)
}

/// `detect_game_locations`: valid D2R locations, `product_id`'s first, then the
/// other products' and Battle.net's. Writes nothing; `select_game_location` picks from this reply.
#[tauri::command(rename_all = "snake_case")]
pub async fn detect_game_locations(
    launcher: State<'_, Arc<Launcher>>,
    product_id: ProductId,
) -> Result<Versioned<Vec<LocationView>>, LauncherError> {
    let prefs = locked(&launcher.state)?.preferences().clone();
    let all = prefs.locations();
    let remembered = prefs.location_of(&product_id).into_iter();
    let found = detect::candidates(
        remembered.chain(all.iter().map(PathBuf::as_path)),
        &*launcher.game,
    );
    *locked(&launcher.detected)? = found.clone();
    Ok(Versioned::new(
        found.into_iter().map(|l| launcher.view(l)).collect(),
    ))
}

/// `select_game_location`: remembers, for `product_id` only, entry `index` of the latest
/// `detect_game_locations` reply, validated again. `InvalidRequest` for an index
/// out of range (or before any detection); otherwise the same refusals as
/// `choose_game_location`, including `GameRunning` under either location.
/// [`STATE_EVENT`] follows a remembered choice.
#[tauri::command(rename_all = "snake_case")]
pub async fn select_game_location<R: Runtime>(
    app: AppHandle<R>,
    launcher: State<'_, Arc<Launcher>>,
    product_id: ProductId,
    index: usize,
) -> Result<Versioned<LocationView>, LauncherError> {
    let picked = locked(&launcher.detected)?
        .get(index)
        .map(|l| l.path.clone())
        .ok_or_else(|| invalid(format!("no detected location {index}; detect again")))?;
    let location = launcher.set_location(&product_id, &picked)?;
    location_changed(&app);
    Ok(Versioned::new(launcher.view(location)))
}

/// A remembered location changed: tells every view to reread product state.
fn location_changed<R: Runtime>(app: &AppHandle<R>) {
    let _ = app.emit(STATE_EVENT, Versioned::new(()));
}

/// `choose_game_location`: opens the native folder picker and remembers the
/// validated choice for `product_id` only. `None` when the player cancels. Refused with
/// `GameRunning` while a game runs under the current location and
/// `OperationInProgress` while an operation runs; `D2rNotFound` for a folder
/// without a valid `D2R.exe` or behind a link. [`STATE_EVENT`] follows a
/// remembered choice.
#[tauri::command(rename_all = "snake_case")]
pub async fn choose_game_location<R: Runtime>(
    app: AppHandle<R>,
    launcher: State<'_, Arc<Launcher>>,
    product_id: ProductId,
) -> Result<Versioned<Option<LocationView>>, LauncherError> {
    launcher.refuse_location_change(&launcher.running(), &product_id)?;
    let picker = Arc::clone(&launcher);
    let picked = tauri::async_runtime::spawn_blocking(move || picker.desktop.pick_folder())
        .await
        .map_err(internal)?;
    let Some(path) = picked else {
        return Ok(Versioned::new(None));
    };
    let location = launcher.set_location(&product_id, &path)?;
    location_changed(&app);
    Ok(Versioned::new(Some(launcher.view(location))))
}

/// `refresh_catalog`: starts a background refresh of the feed and manifests and
/// returns at once; [`STATE_EVENT`] follows, and `get_product_state`'s `catalog`
/// reports the result. Also run at startup.
#[tauri::command(rename_all = "snake_case")]
pub async fn refresh_catalog<R: Runtime>(
    app: AppHandle<R>,
    launcher: State<'_, Arc<Launcher>>,
) -> Result<(), LauncherError> {
    launcher.refresh_in_background(&app);
    Ok(())
}

/// `play_product`: launches the installed release (offline single-player) and
/// returns the started loader process. Refused with readiness's reason
/// (`d2r_not_found`, `game_running`, `recovery_required`, `game_build_unsupported`,
/// `loader_not_ready`, `product_not_installed`), `operation_in_progress`, or
/// `launch_failed`. [`STATE_EVENT`] follows when the game exits.
#[tauri::command(rename_all = "snake_case")]
pub async fn play_product<R: Runtime>(
    app: AppHandle<R>,
    launcher: State<'_, Arc<Launcher>>,
    product_id: ProductId,
) -> Result<Versioned<RunningGame>, LauncherError> {
    let launcher = Arc::clone(&launcher);
    tauri::async_runtime::spawn_blocking(move || {
        let account = app.try_state::<Arc<Account>>();
        launcher.play(&app, &product_id, account.as_deref())
    })
    .await
    .map_err(|e| LauncherError::new(ErrorCode::Internal, e.to_string()))?
    .map(Versioned::new)
}

/// `open_loader_download_page`: opens the official D2RLoader page for the loader
/// `product_id`'s installed (else offered) release pins, in the default browser.
/// Takes no URL.
#[tauri::command(rename_all = "snake_case")]
pub async fn open_loader_download_page(
    launcher: State<'_, Arc<Launcher>>,
    product_id: ProductId,
) -> Result<(), LauncherError> {
    let url = launcher.manifest_of(&product_id).map_or_else(
        |_| LOADER_RELEASES_PAGE.to_string(),
        |r| loader_setup::download_page(&r.manifest.compatibility),
    );
    launcher
        .desktop
        .open_link(&url)
        .map_err(|e| internal(format!("opening {url}: {e}")))
}
